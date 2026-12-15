"""CLI runner that records all 12 OpenCode scenarios against one isolated binary.

Example:
    python tools/opencode-record/record.py ^
        --binary "C:\\Users\\<user>\\.local\\bin\\opencode.exe" ^
        --label 2.5.1
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from isolation import IsolatedRoot, IsolatedServer
from recorder import ScenarioRecorder
from sanitize import FixtureSanitizer, check_fixtures
import scenarios
from stub_llm import StubLLMServer


def _write_jsonl(path: Path, entries: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        for entry in entries:
            fh.write(json.dumps(entry, separators=(",", ":"), ensure_ascii=False))
            fh.write("\n")


def _save_recording(
    out_dir: Path,
    name: str,
    rec: ScenarioRecorder,
    isolated: IsolatedRoot,
    pids: list[int],
    binary: Path,
) -> Path:
    sanitizer = FixtureSanitizer(
        temp_root=isolated.root,
        workspace=isolated.workspace,
        password=isolated.password,
        extra_secrets=["stub-local-only"],
        known_pids=pids,
        binary_path=binary,
    )
    sanitized = sanitizer.sanitize_entries(rec.to_dicts())
    out_path = out_dir / f"{name}.jsonl"
    _write_jsonl(out_path, sanitized)
    size_kb = out_path.stat().st_size / 1024.0
    print(f"  wrote {out_path} ({len(sanitized)} lines, {size_kb:.1f} KiB)")
    return out_path


def _detect_full_codemode(srv: IsolatedServer, isolated: IsolatedRoot) -> bool | None:
    rec = ScenarioRecorder(srv.base_url, isolated.password)
    import urllib.parse

    q = urllib.parse.urlencode({"location[directory]": str(isolated.workspace)})
    st, res = rec.request("GET", f"/api/experimental/flag?{q}")
    if st != 200 or not isinstance(res, dict):
        return None
    data = res.get("data")
    if isinstance(data, dict):
        fc = data.get("full_codemode")
        if isinstance(fc, bool):
            return fc
        if isinstance(fc, dict) and isinstance(fc.get("enabled"), bool):
            return fc["enabled"]
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Record OpenCode server HTTP/SSE behavior into sanitized fixtures.")
    parser.add_argument("--binary", type=Path, required=True, help="Path to opencode executable")
    parser.add_argument("--label", type=str, required=True, help="Version label folder name (e.g. 2.5.1 or dev-1441)")
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("crates/opencode/tests/fixtures"),
        help="Fixtures base directory (default: crates/opencode/tests/fixtures)",
    )
    parser.add_argument(
        "--only",
        type=str,
        default=None,
        help="Comma-separated scenario prefixes to run (e.g. 01,03,11)",
    )
    args = parser.parse_args(argv)

    binary = args.binary.resolve()
    out_dir = (args.out / args.label).resolve()
    only = {s.strip() for s in args.only.split(",") if s.strip()} if args.only else None

    def want(code: str) -> bool:
        return only is None or code in only

    stub = StubLLMServer()
    stub.start()
    print(f"[stub] listening on {stub.base_url}")

    isolated = IsolatedRoot.create(stub.base_url)
    srv = IsolatedServer(binary=binary, isolated=isolated)
    all_secrets: list[str] = [isolated.password]
    proofs: list[dict[str, Any]] = []

    try:
        proof = srv.start()
        proofs.append(proof.__dict__)
        print(
            f"[isolation] VERIFIED main server: version={proof.reported_version} pid={proof.reported_pid} "
            f"url={proof.listen_url} db={proof.db_size}B service_json_absent={proof.service_json_absent}"
        )

        default_fc = _detect_full_codemode(srv, isolated)
        print(f"[detect] default full_codemode={default_fc}")

        def run_on_main(code: str, filename: str, fn: Any, *fn_args: Any) -> None:
            if not want(code):
                return
            print(f"[scenario {code}] {filename} ...")
            rec = ScenarioRecorder(srv.base_url, isolated.password)
            fn(rec, isolated, *fn_args)
            _save_recording(out_dir, filename, rec, isolated, [proof.child_pid], binary)

        run_on_main("01", "01-info-and-auth", scenarios.scenario_01_info_and_auth)
        run_on_main("02", "02-session-stream-and-error", scenarios.scenario_02_session_stream_and_error)

        # Scenario 3: record BOTH direct tools and Code Mode `execute`.
        if want("03"):
            if default_fc is True:
                # Default server has full_codemode ON -> record codemode on main, direct on a -full_codemode server.
                run_on_main("03", "03b-tools-codemode", scenarios.scenario_03_codemode, "default (full_codemode=true)")
                print("[scenario 03] 03a-tools-direct (secondary isolated server with OPENCODE_FLAGS=-full_codemode) ...")
                iso_d = IsolatedRoot.create(stub.base_url)
                all_secrets.append(iso_d.password)
                srv_d = IsolatedServer(binary=binary, isolated=iso_d, extra_flags="-full_codemode")
                try:
                    p_d = srv_d.start()
                    proofs.append(p_d.__dict__)
                    rec_d = ScenarioRecorder(srv_d.base_url, iso_d.password)
                    scenarios.scenario_03_direct_tools(rec_d, iso_d, "OPENCODE_FLAGS=-full_codemode")
                    _save_recording(out_dir, "03a-tools-direct", rec_d, iso_d, [p_d.child_pid], binary)
                finally:
                    srv_d.stop()
                    iso_d.cleanup()
            else:
                # Default server has full_codemode OFF -> record direct on main, codemode on a full_codemode server.
                run_on_main("03", "03a-tools-direct", scenarios.scenario_03_direct_tools, "default (full_codemode=false)")
                print("[scenario 03] 03b-tools-codemode (secondary isolated server with OPENCODE_FLAGS=full_codemode) ...")
                iso_c = IsolatedRoot.create(stub.base_url)
                all_secrets.append(iso_c.password)
                srv_c = IsolatedServer(binary=binary, isolated=iso_c, extra_flags="full_codemode")
                try:
                    p_c = srv_c.start()
                    proofs.append(p_c.__dict__)
                    rec_c = ScenarioRecorder(srv_c.base_url, iso_c.password)
                    scenarios.scenario_03_codemode(rec_c, iso_c, "OPENCODE_FLAGS=full_codemode")
                    _save_recording(out_dir, "03b-tools-codemode", rec_c, iso_c, [p_c.child_pid], binary)
                finally:
                    srv_c.stop()
                    iso_c.cleanup()

        run_on_main("04", "04-permissions", scenarios.scenario_04_permissions)
        run_on_main("05", "05-forms-and-questions", scenarios.scenario_05_forms_and_questions)
        run_on_main("06", "06-model-and-agent", scenarios.scenario_06_model_and_agent)
        run_on_main("07", "07-stop-interrupt", scenarios.scenario_07_stop_interrupt)
        run_on_main("08", "08-inbox-steer-and-queue", scenarios.scenario_08_inbox_steer_and_queue)
        run_on_main("09", "09-same-message-id-retry", scenarios.scenario_09_same_message_id_retry)
        run_on_main("10", "10-sse-reconnect-and-midstream-snapshot", scenarios.scenario_10_sse_reconnect_and_midstream_snapshot)

        if want("11"):
            print("[scenario 11] 11-crash-and-restart ...")
            rec11, iso11, pids11 = scenarios.scenario_11_crash_and_restart(binary, stub.base_url)
            all_secrets.append(iso11.password)
            try:
                _save_recording(out_dir, "11-crash-and-restart", rec11, iso11, pids11, binary)
            finally:
                iso11.cleanup()

        run_on_main("12", "12-subagent", scenarios.scenario_12_subagent)

    finally:
        srv.stop()
        isolated.cleanup()
        stub.stop()

    print(f"[stub] handled {len(stub.requests)} model requests total")

    # Run leak checker immediately against the recorded fixtures.
    errors = check_fixtures(out_dir, extra_forbidden=all_secrets)
    if errors:
        print("[check] FAILED:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    print(f"[check] PASSED: all fixtures under {out_dir} are clean and within size limits.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
