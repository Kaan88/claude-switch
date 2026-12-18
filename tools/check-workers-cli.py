"""Real interactive CLI, fake model. No user account, remote model or API credentials."""
from contextlib import contextmanager
import http.server
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import uuid


class Endpoint(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        root = self.server.root
        primary = bool(body.get("tools"))
        tool = False
        text = "FINAL"
        if primary:
            self.server.history.append(json.dumps(body["messages"]))
            if len(self.server.history) == 1:
                (root / "busy").touch()
                until = time.monotonic() + 30
                while not (root / "submitted").exists() and time.monotonic() < until:
                    time.sleep(.05)
                time.sleep(.6)
                tool = self.server.tool
                text = "FIRST"
        msg = dict(id="msg_" + uuid.uuid4().hex, type="message", model=body["model"],
                   role="assistant", content=[], stop_reason=None, stop_sequence=None,
                   usage=dict(input_tokens=20, output_tokens=0))
        block = dict(type="text", text="")
        delta = dict(type="text_delta", text=text)
        if tool:
            block = dict(type="tool_use", id="toolu_probe", name="Read", input={})
            delta = dict(type="input_json_delta", partial_json=json.dumps({"file_path":str(root / "fixture.txt")}))
        events = [
            dict(type="message_start", message=msg),
            dict(type="content_block_start", index=0, content_block=block),
            dict(type="content_block_delta", index=0, delta=delta),
            dict(type="content_block_stop", index=0),
            dict(type="message_delta", delta=dict(stop_reason="tool_use" if tool else "end_turn",
                 stop_sequence=None), usage=dict(output_tokens=4)),
            dict(type="message_stop"),
        ]
        if body.get("stream"):
            data = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)
        else:
            data = json.dumps(dict(msg,content=[dict(type="text",text=text)],stop_reason="end_turn"))
        self.send_response(200)
        self.send_header("Content-Type","text/event-stream" if body.get("stream") else "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data.encode())


def check(exe, probe, version, mode, root, server):
    cfg = root / "account"
    cfg.mkdir()
    key = "local-only-probe-api-key"
    settings = dict(hasCompletedOnboarding=True, theme="dark", lastOnboardingVersion=version,
                    customApiKeyResponses=dict(approved=[key[-20:]], rejected=[]),
                    projects={p:dict(hasTrustDialogAccepted=True) for p in
                              (str(root),root.as_posix(),root.as_posix().lower())})
    for folder in [root,cfg]:
        (folder / ".claude.json").write_text(json.dumps(settings))
    (root / "fixture.txt").write_text("LOCAL_FIXTURE_781")
    env = {k:os.environ[k] for k in ["PATH","SYSTEMROOT","COMSPEC","WINDIR","PROGRAMFILES","PROGRAMFILES(X86)"] if k in os.environ}
    env.update({k:str(root) for k in ["HOME","USERPROFILE","APPDATA","LOCALAPPDATA","TEMP","TMP"]})
    env.update(CLAUDE_CONFIG_DIR=str(cfg), CLAUDE_EXE=str(exe), ANTHROPIC_API_KEY=key,
               ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
               PROBE_SESSION=str(uuid.uuid4()), PROBE_MODE=mode)
    server.root, server.tool, server.history = root, mode == "auto", []
    threading.Thread(target=server.serve_forever,daemon=True).start()
    try:
        for resume in (False,True):
            if resume:
                (root / "resume").touch()
            result = subprocess.run([probe],cwd=root,env=env,stdout=subprocess.PIPE,timeout=50,check=True)
            match = re.fullmatch(rb"workers-cli-v1:([0-9a-f]{64}):end",result.stdout.strip())
            if not match:
                raise RuntimeError("missing reader ID")
            latest = server.history[-1]
            required = ["Review tests", "and docs", "Worker request first:"]
            if server.tool:
                required.append("LOCAL_FIXTURE_781")
            if resume:
                required += ["Worker request second:", "FINAL"]
            if any(token not in latest for token in required):
                raise RuntimeError("steering, tool result or prior history missing from model request")
            print(f"{mode} resume={resume}: verified transcript and model request")
        return match[1].decode()
    finally:
        server.shutdown()


@contextmanager
def probe_directory():
    folder = tempfile.TemporaryDirectory()
    try:
        yield folder.name
    finally:
        # Windows may briefly retain the probe's working directory after exit.
        for attempt in range(6):
            try:
                folder.cleanup()
                break
            except PermissionError as exc:
                if getattr(exc, "winerror", None) not in (5, 32) or attempt == 5:
                    raise
                time.sleep(0.1 * 2**attempt)


if __name__ == "__main__":
    exe, probe = map(lambda p: Path(p).resolve(strict=True),sys.argv[1:3])
    version = sys.argv[3]
    ids = set()
    for mode in ("dontAsk","auto"):
        with probe_directory() as tmp, http.server.ThreadingHTTPServer(("127.0.0.1",0),Endpoint) as server:
            ids.add(check(exe,probe,version,mode,Path(tmp),server))
    if len(ids) != 1:
        raise RuntimeError("reader changed during probe")
    print("reader=" + ids.pop())
