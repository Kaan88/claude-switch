"""Strict isolation launcher for `opencode serve --hostname 127.0.0.1 --port 0`.

Guarantees:
- Never contacts, reads, stops, or restarts any existing OpenCode server or user data.
- Runs ONLY `<binary> serve --hostname 127.0.0.1 --port 0` (never `--service` or any other subcommand).
- Isolates all XDG/HOME/USERPROFILE/APPDATA/LOCALAPPDATA/TEMP/TMP/OPENCODE_CONFIG_DIR/OPENCODE_DB
  paths inside a fresh temporary root.
- Strips every inherited OPENCODE_* variable and real provider API keys.
- Verifies BEFORE returning that the listening URL is 127.0.0.1:<port>, /api/info reports our child PID
  and temp-rooted paths, and OPENCODE_DB was created inside the temp root. Aborts and kills our child
  immediately if any check fails.
"""

from __future__ import annotations

import base64
import json
import os
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


LISTEN_RE = re.compile(r"server listening on (http://127\.0\.0\.1:(\d+))")

MAGIC_PLUGIN = "@cortexkit/opencode-magic-context@0.49.143"


# Only OS and executable lookup settings. Never forward arbitrary provider or tool variables.
def system_env() -> dict[str, str]:
    names = ("PATH", "PATHEXT", "SystemRoot", "WINDIR", "COMSPEC", "SystemDrive",
             "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "LANG", "LC_ALL", "TZ")
    return {name: os.environ[name] for name in names if name in os.environ}


def checked_temp_dir() -> Path:
    parent = Path(tempfile.gettempdir()).resolve(strict=True)
    repo = Path(__file__).resolve().parents[2]
    listing = subprocess.check_output(
        ["git", "worktree", "list", "--porcelain", "-z"], cwd=repo, env=system_env()
    )
    roots = {repo}
    for field in listing.split(b"\0"):
        if field.startswith(b"worktree "):
            roots.add(Path(os.fsdecode(field.removeprefix(b"worktree "))).resolve())
    if any(parent.is_relative_to(root) for root in roots):
        raise RuntimeError(f"ISOLATION ABORT: temporary directory {parent} is inside a repository worktree")
    return parent


@dataclass
class IsolationProof:
    temp_root: str
    db_path: str
    db_exists: bool
    db_size: int
    listen_url: str
    child_pid: int
    reported_pid: int | None
    reported_version: str | None
    reported_paths: dict[str, Any]
    service_json_absent: bool


@dataclass
class IsolatedRoot:
    root: Path
    xdg_state: Path
    xdg_data: Path
    xdg_config: Path
    xdg_cache: Path
    config_dir: Path
    home: Path
    appdata: Path
    localappdata: Path
    tmp_dir: Path
    db_path: Path
    workspace: Path
    password: str
    magic_storage: Path

    @classmethod
    def create(
        cls, stub_base_url: str, *, live: bool = False, magic_context_plugin: str | None = None,
    ) -> "IsolatedRoot":
        # OpenCode adds two 40-character hashes under its snapshot directory.
        # Git for Windows rejects a long GIT_DIR even with core.longpaths enabled.
        # Keep live roots short while preserving the recorder's sanitization prefix.
        short = live and os.name == "nt"
        if magic_context_plugin is not None and magic_context_plugin != MAGIC_PLUGIN:
            raise ValueError("Only the pinned Magic Context package is allowed")
        prefix = "oc-" if short else "opencode-record-"
        parent = checked_temp_dir()
        root = Path(tempfile.mkdtemp(prefix=prefix, dir=parent)).resolve(strict=True)
        if root.parent != parent:
            raise RuntimeError("ISOLATION ABORT: temporary root escaped its checked parent")
        xdg_state = root / "xdg_state"
        xdg_data = root / ("d" if short else "xdg_data")
        xdg_config = root / "xdg_config"
        xdg_cache = root / "xdg_cache"
        config_dir = root / "config"
        home = root / "home"
        appdata = root / "appdata"
        localappdata = root / "localappdata"
        tmp_dir = root / "tmp"
        workspace = root / "workspace"
        magic_storage = root / "magic-context"
        for d in (
            xdg_state,
            xdg_data,
            xdg_config,
            xdg_cache,
            config_dir,
            home,
            appdata,
            localappdata,
            tmp_dir,
            workspace,
            magic_storage,
            root / "bun-cache",
            root / "npm-cache",
        ):
            d.mkdir(parents=True, exist_ok=True)

        db_path = (xdg_data / "opencode.db").resolve()
        password = secrets.token_urlsafe(24)

        # Write isolated OpenCode config pointing strictly to our local 127.0.0.1 stub.
        config_obj = {
            "update": "disable",
            "model": "stub/stub-alpha",
            "commands": {
                "ping-stub": {
                    "description": "Stub custom slash command for live test",
                    "template": "[SCENARIO:plain] Custom slash command ran with: $ARGUMENTS",
                }
            },
            "providers": {
                "stub": {
                    "name": "Stub Local",
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": {
                        "baseURL": stub_base_url,
                        "apiKey": "stub-local-only",
                    },
                    "compatibility": {
                        "reasoningField": "reasoning_content",
                    },
                    "models": {
                        "stub-alpha": {
                            "name": "Stub Alpha",
                            "capabilities": {
                                "tools": True,
                                "input": ["text", "image"],
                                "output": ["text"],
                                "reasoning": {"supported": True},
                            },
                            "limit": {"context": 128000, "output": 16384},
                        },
                        "stub-beta": {
                            "name": "Stub Beta",
                            "capabilities": {
                                "tools": True,
                                "input": ["text"],
                                "output": ["text"],
                            },
                            "limit": {"context": 128000, "output": 16384},
                        },
                    },
                }
            },
        }
        if magic_context_plugin:
            config_obj["plugins"] = [magic_context_plugin]
        (config_dir / "opencode.json").write_text(json.dumps(config_obj, indent=2), encoding="utf-8")

        # Seed deterministic fixture files inside workspace.
        (workspace / "sample.txt").write_text(
            "line-one\nline-two-before\ncodemode-before\nline-four\n",
            encoding="utf-8",
        )
        (workspace / "undo_target.txt").write_text(
            "undo-before\n",
            encoding="utf-8",
        )

        # Initialize a local git repo inside the isolated workspace so OpenCode's
        # snapshot engine can track and restore files during revert/stage & redo.
        git_env = {
            **system_env(),
            "HOME": str(home),
            "USERPROFILE": str(home),
            "GIT_CONFIG_GLOBAL": str(home / ".gitconfig"),
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        (home / ".gitconfig").write_text(
            "[user]\n\tname = Stub\n\temail = stub@local\n[core]\n\tlongpaths = true\n",
            encoding="utf-8",
        )
        for git_cmd in (
            ["git", "init", "-q"],
            ["git", "add", "sample.txt", "undo_target.txt"],
            ["git", "commit", "-q", "-m", "seed workspace"],
        ):
            subprocess.run(
                git_cmd,
                cwd=str(workspace),
                env=git_env,
                check=True,
            )

        return cls(
            root=root,
            xdg_state=xdg_state,
            xdg_data=xdg_data,
            xdg_config=xdg_config,
            xdg_cache=xdg_cache,
            config_dir=config_dir,
            home=home,
            appdata=appdata,
            localappdata=localappdata,
            tmp_dir=tmp_dir,
            db_path=db_path,
            workspace=workspace,
            password=password,
            magic_storage=magic_storage,
        )

    def reset_workspace_files(self) -> None:
        (self.workspace / "sample.txt").write_text(
            "line-one\nline-two-before\ncodemode-before\nline-four\n",
            encoding="utf-8",
        )
        (self.workspace / "undo_target.txt").write_text(
            "undo-before\n",
            encoding="utf-8",
        )

    def build_env(self, extra_flags: str | None = None) -> dict[str, str]:
        env = system_env()
        env.update(
            {
                "XDG_STATE_HOME": str(self.xdg_state),
                "XDG_DATA_HOME": str(self.xdg_data),
                "XDG_CONFIG_HOME": str(self.xdg_config),
                "XDG_CACHE_HOME": str(self.xdg_cache),
                "OPENCODE_CONFIG_DIR": str(self.config_dir),
                "MAGIC_CONTEXT_STORAGE_DIR": str(self.magic_storage),
                "OPENCODE_DB": str(self.db_path),
                "OPENCODE_PASSWORD": self.password,
                "OPENCODE_DISABLE_AUTOUPDATE": "1",
                "OPENCODE_DISABLE_MODELS_FETCH": "1",
                "OPENCODE_DISABLE_FREE_MODELS": "1",
                "OPENCODE_DISABLE_CLAUDE_CODE": "1",
                "OPENCODE_DISABLE_FILEWATCHER": "1",
                "OPENCODE_DISABLE_PROJECT_CONFIG": "1",
                "GIT_CONFIG_GLOBAL": str(self.home / ".gitconfig"),
                "GIT_CONFIG_NOSYSTEM": "1",
                "HOME": str(self.home),
                "USERPROFILE": str(self.home),
                "APPDATA": str(self.appdata),
                "LOCALAPPDATA": str(self.localappdata),
                "TEMP": str(self.tmp_dir),
                "TMP": str(self.tmp_dir),
                "TMPDIR": str(self.tmp_dir),
                "BUN_INSTALL_CACHE_DIR": str(self.root / "bun-cache"),
                "NPM_CONFIG_CACHE": str(self.root / "npm-cache"),
            }
        )
        if extra_flags is not None:
            env["OPENCODE_FLAGS"] = extra_flags
        return env

    def is_inside_root(self, candidate: str) -> bool:
        try:
            resolved = Path(candidate).resolve()
            root_resolved = self.root.resolve()
            return resolved == root_resolved or root_resolved in resolved.parents
        except Exception:
            return False

    def cleanup(self) -> None:
        shutil.rmtree(self.root, ignore_errors=True)


@dataclass
class IsolatedServer:
    binary: Path
    isolated: IsolatedRoot
    extra_flags: str | None = None
    proc: subprocess.Popen[str] | None = None
    base_url: str = ""
    port: int = 0
    proof: IsolationProof | None = None
    stdout_lines: list[str] = field(default_factory=list)
    stderr_lines: list[str] = field(default_factory=list)

    def start(self, timeout_s: float = 30.0, wait_for_models: bool = True) -> IsolationProof:
        if not self.binary.is_file():
            raise FileNotFoundError(f"OpenCode binary not found: {self.binary}")

        cmd = [str(self.binary), "serve", "--hostname", "127.0.0.1", "--port", "0"]
        env = self.isolated.build_env(extra_flags=self.extra_flags)

        self.stdout_lines = []
        self.stderr_lines = []
        url_event = threading.Event()
        found_url: list[tuple[str, int]] = []

        self.proc = subprocess.Popen(
            cmd,
            cwd=str(self.isolated.workspace),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )

        def _read_stdout() -> None:
            assert self.proc and self.proc.stdout
            for line in self.proc.stdout:
                stripped = line.rstrip("\r\n")
                self.stdout_lines.append(stripped)
                m = LISTEN_RE.search(stripped)
                if m and not found_url:
                    found_url.append((m.group(1), int(m.group(2))))
                    url_event.set()

        def _read_stderr() -> None:
            assert self.proc and self.proc.stderr
            for line in self.proc.stderr:
                self.stderr_lines.append(line.rstrip("\r\n"))

        threading.Thread(target=_read_stdout, daemon=True).start()
        threading.Thread(target=_read_stderr, daemon=True).start()

        deadline = time.monotonic() + timeout_s
        while not url_event.is_set():
            if self.proc.poll() is not None:
                code = self.proc.returncode
                self.stop()
                raise RuntimeError(
                    f"opencode serve exited early (code={code}).\n"
                    f"stdout: {self.stdout_lines[-10:]}\nstderr: {self.stderr_lines[-10:]}"
                )
            if time.monotonic() > deadline:
                self.stop()
                raise TimeoutError(
                    f"Timed out waiting for opencode serve listening line.\n"
                    f"stdout: {self.stdout_lines[-10:]}\nstderr: {self.stderr_lines[-10:]}"
                )
            time.sleep(0.05)

        self.base_url, self.port = found_url[0]

        # Strict pre-flight isolation verification before any scenario runs.
        try:
            self.proof = self._verify_isolation(wait_for_models=wait_for_models)
        except Exception:
            self.stop()
            raise
        return self.proof

    def _verify_isolation(self, wait_for_models: bool = True) -> IsolationProof:
        assert self.proc is not None
        if not self.base_url.startswith("http://127.0.0.1:") or self.port <= 0:
            raise RuntimeError(f"Refusing non-loopback or zero port URL: {self.base_url}")

        token = base64.b64encode(f"opencode:{self.isolated.password}".encode("utf-8")).decode("ascii")
        req = urllib.request.Request(
            f"{self.base_url}/api/info",
            headers={"Authorization": f"Basic {token}"},
            method="GET",
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(req, timeout=10) as resp:
            if resp.status != 200:
                raise RuntimeError(f"Pre-flight /api/info returned {resp.status}")
            info = json.loads(resp.read().decode("utf-8"))

        reported_pid = info.get("pid")
        reported_version = info.get("version")
        reported_paths = info.get("paths") or {}

        # Verify PID matches our child process.
        if reported_pid != self.proc.pid:
            raise RuntimeError(
                f"ISOLATION ABORT: /api/info pid={reported_pid} does not match child pid={self.proc.pid}"
            )

        # Verify every reported path in /api/info is inside our temporary root.
        for key, val in reported_paths.items():
            if isinstance(val, str) and val:
                if not self.isolated.is_inside_root(val):
                    raise RuntimeError(
                        f"ISOLATION ABORT: /api/info paths.{key}={val!r} is outside temp root {self.isolated.root}"
                    )

        # Trigger DB touch if lazy, or verify DB file already exists inside temp root.
        # Query /api/session?limit=1 (read-only) so SQLite is guaranteed initialized before check.
        req_s = urllib.request.Request(
            f"{self.base_url}/api/session?limit=1",
            headers={"Authorization": f"Basic {token}"},
            method="GET",
        )
        with opener.open(req_s, timeout=10) as resp_s:
            if resp_s.status != 200:
                raise RuntimeError(f"Pre-flight /api/session returned {resp_s.status}")

        db_exists = self.isolated.db_path.is_file()
        db_size = self.isolated.db_path.stat().st_size if db_exists else 0
        if not db_exists or db_size == 0:
            raise RuntimeError(
                f"ISOLATION ABORT: OPENCODE_DB {self.isolated.db_path} was not created (exists={db_exists}, size={db_size})"
            )

        # Verify foreground `serve` did not write a managed service registration file.
        service_json_absent = not (self.isolated.xdg_state / "opencode" / "service.json").exists()

        # Wait briefly for async location plugins to register our configured stub models.
        if wait_for_models:
            q = urllib.parse.urlencode({"location[directory]": str(self.isolated.workspace)})
            ready_deadline = time.monotonic() + 10.0
            while time.monotonic() < ready_deadline:
                req_m = urllib.request.Request(
                    f"{self.base_url}/api/model?{q}",
                    headers={"Authorization": f"Basic {token}"},
                    method="GET",
                )
                with opener.open(req_m, timeout=10) as resp_m:
                    if resp_m.status == 200:
                        models_data = (json.loads(resp_m.read().decode("utf-8")) or {}).get("data") or []
                        if any(m.get("providerID") == "stub" and m.get("id") == "stub-alpha" for m in models_data):
                            break
                time.sleep(0.1)

        return IsolationProof(
            temp_root=str(self.isolated.root),
            db_path=str(self.isolated.db_path),
            db_exists=db_exists,
            db_size=db_size,
            listen_url=self.base_url,
            child_pid=self.proc.pid,
            reported_pid=reported_pid,
            reported_version=reported_version,
            reported_paths=reported_paths,
            service_json_absent=service_json_absent,
        )

    def kill_hard(self) -> None:
        """Abruptly kill ONLY our own child process (for crash/restart scenario)."""
        if self.proc is not None and self.proc.poll() is None:
            self.proc.kill()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass

    def stop(self) -> None:
        """Stop ONLY our own child process cleanly."""
        if self.proc is None:
            return
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
        self.proc = None
