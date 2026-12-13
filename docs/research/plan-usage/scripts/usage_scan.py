"""Scan Claude Code JSONL transcripts: one row per API call (deduped by requestId),
plus tool-result sizes. Writes calls.csv and tools.csv to the output dir."""
import sys, os, json, csv, glob, time
from datetime import datetime
root, out, since = sys.argv[1], sys.argv[2], sys.argv[3]
cut = datetime.fromisoformat(since).timestamp()
files = [f for f in glob.glob(os.path.join(root, '**', '*.jsonl'), recursive=True) if os.path.getmtime(f) >= cut]
calls = open(os.path.join(out, 'calls.csv'), 'w', newline=''); cw = csv.writer(calls)
cw.writerow(['file','sub','ts','model','effort','inp','cw5','cw1h','cr','out','think','req1h'])
tools = open(os.path.join(out, 'tools.csv'), 'w', newline=''); tw = csv.writer(tools)
tw.writerow(['file','sub','ts','tool','chars','err'])
for f in files:
    sub = int('subagents' in f.replace('\\','/'))
    seen = set(); names = {}
    try:
        fh = open(f, encoding='utf-8', errors='replace')
    except OSError: continue
    for line in fh:
        if '"assistant"' not in line and 'tool_result' not in line: continue
        try: d = json.loads(line)
        except Exception: continue
        m = d.get('message') or {}
        if d.get('type') == 'assistant' and isinstance(m, dict):
            for b in m.get('content') or []:
                if isinstance(b, dict) and b.get('type') == 'tool_use':
                    names[b.get('id')] = b.get('name')
            u = m.get('usage'); key = d.get('requestId') or m.get('id')
            if not u or key in seen or m.get('model') == '<synthetic>': continue
            seen.add(key)
            cc = u.get('cache_creation') or {}
            c5 = cc.get('ephemeral_5m_input_tokens'); c1 = cc.get('ephemeral_1h_input_tokens')
            if c5 is None and c1 is None: c5, c1 = u.get('cache_creation_input_tokens', 0), 0
            th = (u.get('output_tokens_details') or {}).get('thinking_tokens', '')
            cw.writerow([f, sub, d.get('timestamp'), m.get('model'), d.get('effort') or '', u.get('input_tokens',0), c5 or 0, c1 or 0,
                         u.get('cache_read_input_tokens',0), u.get('output_tokens',0), th, d.get('promptCacheRequested','')])
        elif d.get('type') == 'user' and isinstance(m, dict) and isinstance(m.get('content'), list):
            for b in m['content']:
                if isinstance(b, dict) and b.get('type') == 'tool_result':
                    c = b.get('content'); n = 0
                    if isinstance(c, str): n = len(c)
                    elif isinstance(c, list):
                        for x in c:
                            if isinstance(x, dict): n += len(x.get('text') or '') + (1600*4 if x.get('type')=='image' else 0)
                    tw.writerow([f, sub, d.get('timestamp'), names.get(b.get('tool_use_id'), '?'), n, int(bool(b.get('is_error')))])
print(len(files), 'files')
