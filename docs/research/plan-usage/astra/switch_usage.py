#!/usr/bin/env python3
"""Read-only local Claude Code usage audit, Python 3.10+ standard library.

python switch_usage.py PATH_TO_ONE_PROJECT_OR_TRANSCRIPT [MORE_PATHS]
python switch_usage.py PATH --by request > requests.csv
python switch_usage.py --benchmark measure-325.txt measure-326.txt
No login, network, model calls, automatic home scan, prompt excerpts or file writes.
All scores are research scenarios, never observed plan percentages. See the report.
"""
import argparse
import csv
import hashlib
import json
import math
import os
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

# Model weights from the historical public Phoebis table, normalized below.
# No dependency on that project. No use of its routing or authentication.
WEIGHTS = {"opus-5-5": 2.2, "sonnet-5-5": 1.5, "haiku-5-5": 0.1,
           "opus-5": 2.75, "opus-4-8": 3.25, "sonnet-5": 1.5,
           "sonnet-4-6": 3, "haiku-4-5": 1, "fable-5-1": 10,
           "fable-5": 10, "fable-5-2": 8}
BASE = ("calls", "fresh", "write5m", "write1h", "write_unknown", "read",
        "output", "thinking_if_reported", "thinking_known_calls", "partial_calls")
DIM = ("session", "stream", "entry", "model", "effort", "version")
def digest(value):
    return hashlib.sha256(str(value).encode()).hexdigest()[:16]

def safe(value):
    return value if isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:+-]{0,89}", value) else "unknown"

def num(v):
    return v if type(v) is int and 0 <= v < 10**13 else None

def obj(o):
    return o if isinstance(o, dict) else {}

def score(i, w5, w1, wu, r, o, args):
    # Unknown TTL is kept separate and uses an explicit fallback weight.
    return i + args.w5*w5 + args.w1*w1 + args.wu*wu + args.read*r + args.output*o

def measure_files(paths):
    """Parse tables and token rows of Bicameral-AI benchmark at deee7585."""
    seen = set()
    for path in paths:
        raw = path.read_text(encoding="utf-8")
        table = [line.replace(",", "").split("|")[1:-1] for line in raw.splitlines()
                 if re.match(r"^\| [CTEM]\d+ \|", line)]
        pattern = (r"^([CTEM]\d+) Code Mode (on|off)\s+(claude-\S+).*?session (\S+)"
                   r".*?tokens: \{'input': (\d+), 'cache_write': (\d+), "
                   r"'cache_read': (\d+), 'output': (\d+)\}")
        blocks = re.findall(pattern, raw, flags=re.S | re.M)
        if not table or len(table) != len(blocks):
            raise ValueError("Unexpected measure.txt format or missing data")
        for row, (task, mode, model, sid, *numbers) in zip(table, blocks):
            row = [v.strip() for v in row]
            i, w, r, o = map(int, numbers)
            if (sid in seen or (task, mode, model) != (row[0], row[1], row[3])
                    or i+w+r != int(row[13]) or i+w+r+o != int(row[14])):
                raise ValueError("Duplicate or inconsistent benchmark row")
            seen.add(sid)
            yield task, mode, model, row[4] == "PASS", int(row[5]), i, w, r, o

def benchmark(args, out):
    # Within-model comparisons. Retain failures in numerator.
    groups = defaultdict(Counter)
    for task, mode, model, passed, calls, i, w, r, o in measure_files(args.paths):
        for kind in ("all", "files" if task[0] in "TE" else "control" if task == "C0" else "MCP",
                     "totals" if task == "M1" else "triage" if task.startswith("M") else None):
            if kind:
                g = groups[model, kind, mode]
                g.update(n=1, passed=int(passed), calls=calls, fresh=i, write=w, read=r, output=o,
                         raw=i+w+r+o, proxy=score(i,0,0,w,r,o,args))
    out.writerow(["model","task","mode","runs","passed","requests","fresh","writes","reads",
                  "output","processed","within_model_proxy","proxy_per_pass","saved_pct_vs_off"])
    for (model, kind, mode), g in sorted(groups.items()):
        ref = groups[model,kind,"off"]
        per = g["proxy"]/g["passed"] if g["passed"] else None
        saved = (100*(1-per*ref["passed"]/ref["proxy"])
                 if per is not None and ref["passed"] and ref["proxy"] else None)
        out.writerow([model,kind,mode]+[g[x] for x in
                     ("n","passed","calls","fresh","write","read","output","raw")]+
                     [round(g["proxy"],3), round(per,2) if per is not None else "",
                      round(saved,2) if saved is not None else ""])

def files(paths):
    for path in paths:
        if path.is_symlink() or not path.exists():
            raise ValueError("Supply existing regular transcript files or directories, without symlinks")
        if path.is_file():
            if path.suffix != ".jsonl":
                raise ValueError("Only .jsonl transcript files are accepted")
            yield path
        elif path.is_dir():
            for root, dirs, names in os.walk(path, followlinks=False, onerror=walk_error):
                dirs[:] = sorted(d for d in dirs if not (Path(root)/d).is_symlink())
                for name in sorted(names):
                    p = Path(root)/name
                    if p.suffix == ".jsonl" and not p.is_symlink() and p.is_file():
                        yield p
        else:
            raise ValueError("Unsupported path type")

def walk_error(error):
    raise error

def read_requests(paths, diag):
    # Merge repeated assistant fragments within a file, then across copies.
    # Distinct request IDs for one message are retained. A message without a
    # request ID is attached to its unique identified attempt if one exists.
    attempts = defaultdict(dict)
    for p in files(paths):
        diag["files"] += 1
        with p.open("rb") as stream:
            for line in stream:
                if not line.strip():
                    continue
                try:
                    row = obj(json.loads(line))
                except (UnicodeError, ValueError, RecursionError):
                    diag["malformed_or_partial_lines"] += 1
                    continue
                if row.get("type") != "assistant":
                    continue
                m = obj(row.get("message"))
                mid = m.get("id")
                rid = row.get("requestId") or row.get("request_id")
                u = obj(m.get("usage"))
                if not u:
                    diag["fragments_without_usage"] += 1
                    continue
                if not (mid or rid):
                    diag["excluded_no_id"] += 1
                    continue
                original = row.get("requestSessionId") or row.get("session_id") or row.get("sessionId") or str(p)
                copied = bool(original and row.get("sessionId") and original != row["sessionId"])
                child = ("subagents" in p.parts or row.get("isSidechain") or row.get("agentId"))
                stamp = str(row.get("timestamp") or "")
                stamp = stamp if re.fullmatch(r"\d{4}-\d\d-\d\dT[\d:.+Z-]+",stamp) else "unknown"
                dims = (digest(original), "child" if child else "main", safe(row.get("entrypoint")),
                        safe(str(m.get("model") or "").removesuffix("[1m]")),safe(row.get("perTurnEffort") or row.get("effort")),
                        safe(row.get("version")))
                vals = [num(u.get(k)) for k in ("input_tokens","cache_creation_input_tokens",
                                                  "cache_read_input_tokens","output_tokens")]
                vals.extend(num(obj(u.get("cache_creation")).get(key))
                            for key in ("ephemeral_5m_input_tokens","ephemeral_1h_input_tokens"))
                vals.append(num(obj(u.get("output_tokens_details")).get("thinking_tokens")))
                if all(v is None for v in vals):
                    diag["empty_usage"] += 1
                    continue
                group = attempts[str(mid or ("request-"+str(rid)))]
                key = str(rid or "")
                if key in group:
                    diag["duplicate_or_stream_fragment"] += 1
                    oldvals, olddims, oldstamp, oldcopy = group[key]
                    if copied and not oldcopy:
                        continue
                    vals = [a if a is not None else b for a,b in zip(vals,oldvals)]
                    dims = tuple(a if a != "unknown" else b for a,b in zip(dims,olddims))
                    if stamp == "unknown":
                        stamp = oldstamp
                group[key] = vals, dims, stamp, copied
    for mid, group in attempts.items():
        if len(group) > 1 and "" in group:
            group.pop("")
            diag["excluded_ambiguous_idless_fragments"] += 1
        for rid, (vals,dims,stamp,copied) in group.items():
            i, w, r, o, w5, w1, thinking = vals
            incomplete_write = w is None and (w5 is None or w1 is None)
            if w is None:
                w = (w5 or 0)+(w1 or 0)
            partial = int(incomplete_write or None in (i,r,o))
            i,w,r,o,w5,w1 = [x or 0 for x in (i,w,r,o,w5,w1)]
            if w5+w1>w:
                w5 = w1 = 0
                diag["ttl_mismatches"] += 1
                partial = 1
            if not i+w+r+o:
                diag["zero_usage"] += 1
                continue
            if o <= 2:
                diag["calls_with_output_at_most_two"] += 1
            yield dims, stamp, digest((mid,rid)), (1,i,w5,w1,w-w5-w1,r,o,thinking or 0,
                                                     int(thinking is not None),partial)

def audit(args,out):
    diag, groups = Counter(),defaultdict(Counter)
    for dims,stamp,key,counts in read_requests(args.paths,diag):
        group = dims + ((stamp,key) if args.by == "request" else ())
        g = groups[group]
        g.update(dict(zip(BASE,counts)))
        _,i,w5,w1,wu,r,o,*_ = counts
        g["peak"] = max(g["peak"],i+w5+w1+wu+r)
        if dims[3].startswith("claude-haiku-5-5") and i+w5+w1+wu+r>100000:
            g["haiku_long"] += 1
    if not groups:
        raise ValueError("No identifiable assistant usage found. Check the input selection.")
    out.writerow(list(DIM)+(["timestamp","request_hash"] if args.by=="request" else [])+
                 list(BASE)+["max_context","haiku55_gt100k_calls","within_model_proxy",
                             "opus55_equiv","five_hour_scenario","weekly_scenario"])
    for dims,g in sorted(groups.items(),key=lambda item:(item[0][6:] or item[0],item[0])):
        raw=score(*(g[k] for k in BASE[1:7]),args)
        model=re.sub(r"-\d{8}$","",dims[3].removeprefix("claude-"))
        mult=WEIGHTS.get(model)
        if mult is None:
            diag["unweighted_model_calls"] += g["calls"]
        if dims[2] not in ("cli","sdk-cli"):
            diag["unclassified_engine_calls"] += g["calls"]
        equiv=raw*mult/2.2 if mult is not None else None
        def scenario(factor):
            if equiv is None or dims[2] not in ("cli","sdk-cli"):
                return ""
            return round(equiv*(factor if dims[2]=="sdk-cli" else 1),3)
        out.writerow(list(dims)+[g[k] for k in BASE]+[g["peak"],g["haiku_long"],round(raw,3),
                     "" if equiv is None else round(equiv,3),scenario(args.head5),scenario(args.head7)])
    print(json.dumps(dict(diag),sort_keys=True),file=sys.stderr)

def main():
    ap=argparse.ArgumentParser(description=__doc__,formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("paths",nargs="+",type=Path)
    ap.add_argument("--benchmark",action="store_true",help="Read local Bicameral measure.txt files")
    ap.add_argument("--by",choices=("session","request"),default="session",help="Session rows split by model, role, entry, effort, version")
    for key,value,helptext in [("read",.025,"Cache read"),("w5",1.25,"Five minute write"),
                               ("w1",1.25,"One hour write"),("wu",1.25,"Unspecified write"),
                               ("output",5,"Output"),("head5",1,"Assumed 5h sdk-cli multiplier"),
                               ("head7",1,"Assumed weekly sdk-cli multiplier")]:
        ap.add_argument("--"+key,type=float,default=value,help=f"{helptext} weight, default {value}")
    args=ap.parse_args()
    if any(not math.isfinite(v) or v<0 for v in vars(args).values() if isinstance(v,float)):
        ap.error("Use non-negative finite weights")
    out=csv.writer(sys.stdout,lineterminator="\n")
    try:
        (benchmark if args.benchmark else audit)(args,out)
    except (OSError,ValueError) as exc:
        ap.error(str(exc) if isinstance(exc,ValueError) else "Cannot read selected input")
if __name__=="__main__":
    main()
