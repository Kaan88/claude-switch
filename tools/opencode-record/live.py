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
import secrets
import subprocess
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from isolation import MAGIC_PLUGIN, IsolatedRoot, IsolatedServer
from stub_llm import StubLLMServer


def _write_service_json(srv: IsolatedServer, run: str, name: str = "service.json") -> dict[str, Any]:
    proof = srv.proof
    if (not proof or not proof.service_json_absent or not srv.proc
            or srv.proc.poll() is not None or proof.reported_pid != srv.proc.pid):
        raise RuntimeError("Refusing registration without a verified live child")
    path = srv.isolated.root / name
    child = {"root": proof.temp_root, "url": proof.listen_url, "pid": proof.child_pid}
    payload = {**child, "run": run, "password": srv.isolated.password}
    if proof.reported_version:
        payload["version"] = proof.reported_version
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")
    os.replace(tmp, path)
    return child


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
        run: str,
    ) -> None:
        self._lock = threading.Lock()
        self._binary = binary
        self._stub_base_url = stub_base_url
        self._crash_root = crash_root
        self._crash_srv = crash_srv
        self._run = run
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
            new_srv.start(wait_for_models=True)
            self._crash_srv = new_srv
            # Rust verifies the replacement before publishing it to the reconnecting hub.
            return _write_service_json(new_srv, self._run, "restart.json")

    def _spawn_cold(self) -> dict[str, Any]:
        with self._lock:
            cold_root = IsolatedRoot.create(self._stub_base_url, live=True)
            cold_srv = IsolatedServer(binary=self._binary, isolated=cold_root)
            try:
                cold_srv.start(wait_for_models=False)
            except Exception:
                cold_srv.stop()
                cold_root.cleanup()
                raise
            self._extra_servers.append((cold_srv, cold_root))
            return _write_service_json(cold_srv, self._run)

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


def build_tests() -> Path:
    # Build before changing HOME. Run only the test executable with isolated Switch state.
    output = subprocess.check_output([
        "cargo", "test", "-p", "claude-switch", "--locked", "--no-run",
        "--message-format=json-render-diagnostics",
    ], text=True, encoding="utf-8")
    exe, = (row["executable"] for row in map(json.loads, output.splitlines())
            if row.get("executable") and row["target"]["name"] == "claude-switch")
    return Path(exe)


def plugin_installed(root: IsolatedRoot, timeout: float = 30) -> bool:
    # Installation is asynchronous. Both supported CLIs publish a versioned npm directory
    # by renaming a .staging-* directory. Never use a desktop cache or test RPC to decide
    # availability: an installed plugin with a broken RPC must still fail live_20.
    package, _, version = MAGIC_PLUGIN.rpartition("@")
    cache = root.xdg_cache / "opencode" / "npm" / MAGIC_PLUGIN
    deadline = time.monotonic() + timeout
    while True:
        for manifest in cache.glob(f"*/node_modules/{package}/package.json"):
            if not root.is_inside_root(str(manifest)) or any(p.startswith(".staging-") for p in manifest.parts):
                continue
            metadata = json.loads(manifest.read_text(encoding="utf-8"))
            if metadata.get("name") != package or metadata.get("version") != version:
                raise RuntimeError("Unexpected Magic Context package metadata")
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.2)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run ignored Rust live tests against an isolated OpenCode server.")
    parser.add_argument("--binary", type=Path, nargs="?", help="Path to opencode executable")
    parser.add_argument(
        "--filter",
        type=str,
        default="opencode_chat::live_tests",
        help="Cargo test filter (default: opencode_chat::live_tests)",
    )
    parser.add_argument(
        "--magic-context-plugin",
        choices=[MAGIC_PLUGIN], nargs="?", const=None,
        help="Enable the pinned plugin for live_20",
    )
    parser.add_argument("--shots", type=Path, help="Directory for offscreen live test PNGs")
    args = parser.parse_args(argv)
    if not args.binary or not args.binary.is_file():
        print("[live] SKIP: no OpenCode executable supplied or file missing")
        return 0
    plugin_test = "opencode_chat::live_tests::live_20_magic_context_plugin_sidebar_and_detail_reach_switch"
    if not args.magic_context_plugin and plugin_test.startswith(args.filter):
        print(f"[live] SKIP live_20: supply --magic-context-plugin {MAGIC_PLUGIN}")
        if "live_20" in args.filter:
            return 0
    if not args.filter.startswith("opencode_chat::live_tests"):
        parser.error("only OpenCode live tests are supported")

    binary = args.binary.resolve()
    run = secrets.token_hex(32)
    exe = build_tests()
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
        main_child = _write_service_json(main_srv, run)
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
        alt_child = _write_service_json(alt_srv, run)
        print(
            f"[live] alt server ready ({alt_flag}): version={alt_proof.reported_version} "
            f"pid={alt_proof.reported_pid} url={alt_proof.listen_url}",
            flush=True,
        )

        # Dedicated server + DB for scenario 8 (kill mid-turn and restart on new port with same DB).
        crash_proof = crash_srv.start(wait_for_models=True)
        crash_child = _write_service_json(crash_srv, run)
        print(
            f"[live] crash server ready: version={crash_proof.reported_version} "
            f"pid={crash_proof.reported_pid} url={crash_proof.listen_url}",
            flush=True,
        )

        ctrl = LiveControlServer(binary, stub.base_url, crash_root, crash_srv, run)
        ctrl.start()

        plugin = args.magic_context_plugin
        if plugin and plugin_test.startswith(args.filter) and not plugin_installed(main_root):
            print(f"[live] SKIP live_20: {MAGIC_PLUGIN} unavailable in the private cache")
            if "live_20" in args.filter:
                return 0
            plugin = None
        env = main_root.build_env()
        env["OPENCODE_LIVE_RUN"] = json.dumps({
            "token": run, "temp": str(Path(tempfile.gettempdir()).resolve()),
            "main": main_child, "alt": alt_child, "crash": crash_child,
            "binary": str(binary), "control": ctrl.url, "plugin": plugin,
        })
        if args.shots:
            args.shots.mkdir(parents=True, exist_ok=True)
            env["OPENCODE_LIVE_SHOTS"] = str(args.shots.resolve())
        env["OPENCODE_LIVE_MAIN_CODEMODE"] = "1" if main_fc else "0"

        cmd = [
            str(exe),
            args.filter,
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ]
        if not plugin:
            cmd.extend(["--skip", "live_20"])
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
