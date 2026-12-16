"""Live integration runner for Claude Switch's native OpenCode chat (`hub` + `session::Chat`).

Starts strictly isolated `opencode serve --hostname 127.0.0.1 --port 0` instances paired with
`stub_llm.py`, writes `service.json`-shaped registrations ONLY inside temporary roots, runs the
ignored Rust live tests against them, and always stops every process it started.

Never reads, writes, or connects to `~/.local/state/opencode` or any pre-existing OpenCode server.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import subprocess
import sys
import threading
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from isolation import IsolatedRoot, IsolatedServer
from stub_llm import StubLLMServer


def _write_service_json(path: Path, srv: IsolatedServer, isolated: IsolatedRoot) -> None:
    assert srv.proof is not None
    payload: dict[str, Any] = {
        "url": srv.base_url,
        "password": isolated.password,
        "pid": srv.proof.reported_pid,
    }
    if srv.proof.reported_version:
        payload["version"] = srv.proof.reported_version
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")
    os.replace(tmp, path)


def _detect_full_codemode(srv: IsolatedServer, isolated: IsolatedRoot) -> bool:
    token = base64.b64encode(f"opencode:{isolated.password}".encode("utf-8")).decode("ascii")
    q = urllib.parse.urlencode({"location[directory]": str(isolated.workspace)})
    req = urllib.request.Request(
        f"{srv.base_url}/api/experimental/flag?{q}",
        headers={"Authorization": f"Basic {token}"},
        method="GET",
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(req, timeout=10) as resp:
        body = json.loads(resp.read().decode("utf-8"))
    data = body.get("data") or {}
    fc = data.get("full_codemode")
    if isinstance(fc, bool):
        return fc
    if isinstance(fc, dict) and isinstance(fc.get("enabled"), bool):
        return fc["enabled"]
    return False


class LiveControlServer:
    """Tiny local control endpoint on 127.0.0.1 for crash/restart and cold-start live scenarios."""

    def __init__(
        self,
        binary: Path,
        stub_base_url: str,
        crash_root: IsolatedRoot,
        crash_srv: IsolatedServer,
        crash_reg_path: Path,
    ) -> None:
        self._lock = threading.Lock()
        self._binary = binary
        self._stub_base_url = stub_base_url
        self._crash_root = crash_root
        self._crash_srv = crash_srv
        self._crash_reg_path = crash_reg_path
        self._extra_servers: list[tuple[IsolatedServer, IsolatedRoot]] = []
        self._httpd = ThreadingHTTPServer(("127.0.0.1", 0), self._make_handler())
        self.url = f"http://127.0.0.1:{self._httpd.server_address[1]}"
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop_all(self) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=5)
        with self._lock:
            self._crash_srv.stop()
            for srv, root in self._extra_servers:
                srv.stop()
                root.cleanup()
            self._extra_servers.clear()

    def _restart_crash(self) -> dict[str, Any]:
        with self._lock:
            self._crash_srv.kill_hard()
            self._crash_srv.stop()
            new_srv = IsolatedServer(binary=self._binary, isolated=self._crash_root)
            proof = new_srv.start(wait_for_models=True)
            self._crash_srv = new_srv
            _write_service_json(self._crash_reg_path, new_srv, self._crash_root)
            return {
                "url": new_srv.base_url,
                "pid": proof.reported_pid,
                "version": proof.reported_version,
            }

    def _spawn_cold(self) -> dict[str, Any]:
        with self._lock:
            cold_root = IsolatedRoot.create(self._stub_base_url, live=True)
            cold_srv = IsolatedServer(binary=self._binary, isolated=cold_root)
            try:
                proof = cold_srv.start(wait_for_models=False)
            except Exception:
                cold_srv.stop()
                cold_root.cleanup()
                raise
            reg_path = cold_root.root / "service.json"
            _write_service_json(reg_path, cold_srv, cold_root)
            self._extra_servers.append((cold_srv, cold_root))
            return {
                "service_json": str(reg_path),
                "workspace": str(cold_root.workspace),
                "pid": proof.reported_pid,
                "version": proof.reported_version,
            }

    def _make_handler(self) -> type[BaseHTTPRequestHandler]:
        ctrl = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                pass

            def _send(self, status: int, body: dict[str, Any]) -> None:
                raw = json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(raw)

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                if length > 0:
                    _ = self.rfile.read(length)
                try:
                    if self.path == "/restart-crash":
                        self._send(200, ctrl._restart_crash())
                    elif self.path == "/spawn-cold":
                        self._send(200, ctrl._spawn_cold())
                    else:
                        self._send(404, {"error": f"unknown control route {self.path}"})
                except Exception as exc:
                    self._send(500, {"error": str(exc)})

        return Handler


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run ignored Rust live tests against an isolated OpenCode server.")
    parser.add_argument("--binary", type=Path, required=True, help="Path to opencode executable")
    parser.add_argument(
        "--filter",
        type=str,
        default="opencode_chat::live_tests",
        help="Cargo test filter (default: opencode_chat::live_tests)",
    )
    parser.add_argument(
        "--magic-context-plugin",
        type=str,
        help="Load this plugin only in the isolated main server and expose its isolated storage to live_20",
    )
    args = parser.parse_args(argv)

    binary = args.binary.resolve()
    if not binary.is_file():
        print(f"[live] binary not found: {binary}", file=sys.stderr)
        return 2

    stub = StubLLMServer()
    stub.start()
    print(f"[live] stub listening on {stub.base_url}", flush=True)

    main_root = IsolatedRoot.create(
        stub.base_url, live=True, magic_context_plugin=args.magic_context_plugin
    )
    main_srv = IsolatedServer(binary=binary, isolated=main_root)
    alt_root: IsolatedRoot | None = None
    alt_srv: IsolatedServer | None = None
    crash_root = IsolatedRoot.create(stub.base_url, live=True)
    crash_srv = IsolatedServer(binary=binary, isolated=crash_root)
    ctrl: LiveControlServer | None = None

    try:
        main_proof = main_srv.start(wait_for_models=True)
        main_reg = main_root.root / "service.json"
        _write_service_json(main_reg, main_srv, main_root)
        main_fc = _detect_full_codemode(main_srv, main_root)
        print(
            f"[live] main server ready: version={main_proof.reported_version} pid={main_proof.reported_pid} "
            f"url={main_proof.listen_url} full_codemode={main_fc}",
            flush=True,
        )

        # Start a second isolated server with toggled `full_codemode` so scenario 2 verifies BOTH
        # direct tools (shell/edit diff) and Code Mode `execute` (with failing inner call) on every binary.
        alt_flag = "-full_codemode" if main_fc else "full_codemode"
        alt_root = IsolatedRoot.create(stub.base_url, live=True)
        alt_srv = IsolatedServer(binary=binary, isolated=alt_root, extra_flags=alt_flag)
        alt_proof = alt_srv.start(wait_for_models=True)
        alt_reg = alt_root.root / "service.json"
        _write_service_json(alt_reg, alt_srv, alt_root)
        print(
            f"[live] alt server ready ({alt_flag}): version={alt_proof.reported_version} "
            f"pid={alt_proof.reported_pid} url={alt_proof.listen_url}",
            flush=True,
        )

        # Dedicated server + DB for scenario 8 (kill mid-turn and restart on new port with same DB).
        crash_proof = crash_srv.start(wait_for_models=True)
        crash_reg = crash_root.root / "service.json"
        _write_service_json(crash_reg, crash_srv, crash_root)
        print(
            f"[live] crash server ready: version={crash_proof.reported_version} "
            f"pid={crash_proof.reported_pid} url={crash_proof.listen_url}",
            flush=True,
        )

        ctrl = LiveControlServer(binary, stub.base_url, crash_root, crash_srv, crash_reg)
        ctrl.start()

        env = os.environ.copy()
        env["OPENCODE_LIVE_SERVICE_JSON"] = str(main_reg)
        env["OPENCODE_LIVE_WORKSPACE"] = str(main_root.workspace)
        env["OPENCODE_LIVE_MAIN_CODEMODE"] = "1" if main_fc else "0"
        env["OPENCODE_LIVE_ALT_SERVICE_JSON"] = str(alt_reg)
        env["OPENCODE_LIVE_ALT_WORKSPACE"] = str(alt_root.workspace)
        env["OPENCODE_LIVE_CRASH_SERVICE_JSON"] = str(crash_reg)
        env["OPENCODE_LIVE_CRASH_WORKSPACE"] = str(crash_root.workspace)
        env["OPENCODE_LIVE_CONTROL_URL"] = ctrl.url
        if args.magic_context_plugin:
            env["OPENCODE_LIVE_MAGIC_STORAGE"] = str(main_root.magic_storage)

        cmd = [
            "cargo",
            "test",
            "-p",
            "claude-switch",
            "--locked",
            args.filter,
            "--",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ]
        print(f"[live] running: {' '.join(cmd)}", flush=True)
        result = subprocess.run(cmd, env=env)
        print(f"[live] stub handled {len(stub.requests)} model requests", flush=True)
        return result.returncode
    finally:
        if ctrl is not None:
            ctrl.stop_all()
        else:
            crash_srv.stop()
        crash_root.cleanup()
        if alt_srv is not None:
            alt_srv.stop()
        if alt_root is not None:
            alt_root.cleanup()
        main_srv.stop()
        main_root.cleanup()
        stub.stop()


if __name__ == "__main__":
    raise SystemExit(main())
