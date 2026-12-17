"""Deterministic fixture sanitizer and leak checker for OpenCode recordings.

Usage as checker:
    python tools/opencode-record/sanitize.py --check crates/opencode/tests/fixtures
"""

from __future__ import annotations

import argparse
import getpass
import json
import os
import re
import socket
import sys
import urllib.parse
from pathlib import Path
from typing import Any


# Patterns for dynamic IDs to replace consistently within a fixture file.
ID_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("ses", re.compile(r"\bses_[A-Za-z0-9_-]{4,}\b")),
    ("msg", re.compile(r"\bmsg_[A-Za-z0-9_-]{4,}\b")),
    ("per", re.compile(r"\bper_[A-Za-z0-9_-]{4,}\b")),
    ("psv", re.compile(r"\bpsv_[A-Za-z0-9_-]{4,}\b")),
    ("frm", re.compile(r"\bfrm_[A-Za-z0-9_-]{4,}\b")),
    ("call", re.compile(r"\bcall_[A-Za-z0-9_-]{4,}\b")),
    ("evt", re.compile(r"\bevt_[A-Za-z0-9_-]{4,}\b")),
    ("prt", re.compile(r"\bprt_[A-Za-z0-9_-]{4,}\b")),
    ("job", re.compile(r"\bjob_[A-Za-z0-9_-]{4,}\b")),
    ("run", re.compile(r"\brun_[A-Za-z0-9_-]{4,}\b")),
    ("cm", re.compile(r"\bcm_[A-Za-z0-9_-]{4,}\b")),
    ("sh", re.compile(r"\bsh_[A-Za-z0-9_-]{4,}\b")),
    ("prj", re.compile(r"\bprj_[A-Za-z0-9_-]{4,}\b")),
    ("perm", re.compile(r"\bperm_[A-Za-z0-9_-]{4,}\b")),
    (
        "uuid",
        re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"),
    ),
]

LOOPBACK_PORT_RE = re.compile(r"127\.0\.0\.1:(\d{2,5})")
# 40-char lowercase hex git/project hashes.
HEX40_RE = re.compile(r"\b[0-9a-f]{40}\b")


class FixtureSanitizer:
    """Replaces temporary paths, ports, PIDs, passwords, and random IDs consistently."""

    def __init__(
        self,
        temp_root: Path,
        workspace: Path,
        password: str,
        extra_secrets: list[str] | None = None,
        known_pids: list[int] | None = None,
        binary_path: Path | None = None,
    ) -> None:
        self.temp_root = temp_root.resolve()
        self.workspace = workspace.resolve()
        self.password = password
        self.extra_secrets = [s for s in (extra_secrets or []) if s]
        self.binary_path = binary_path.resolve() if binary_path else None
        self._hostnames = sorted(
            {
                h
                for h in (socket.gethostname(), os.environ.get("COMPUTERNAME"))
                if h and len(h) >= 3
            },
            key=len,
            reverse=True,
        )

        self._id_maps: dict[str, dict[str, str]] = {}
        self._port_map: dict[str, str] = {}
        self._pid_map: dict[int, int] = {}
        if known_pids:
            for pid in known_pids:
                self._map_pid(pid)

        # Build ordered path replacement pairs (longest first!).
        self._path_pairs: list[tuple[str, str]] = []
        self._add_path_variants(self.workspace, "<WORKSPACE>")
        self._add_path_variants(self.temp_root, "<TEMP_ROOT>")
        if self.binary_path is not None:
            self._add_path_variants(self.binary_path, "<OPENCODE_BIN>")
            self._add_path_variants(self.binary_path.parent, "<OPENCODE_BIN_DIR>")
        # Sort longest first so <WORKSPACE> always matches before <TEMP_ROOT>.
        self._path_pairs.sort(key=lambda kv: len(kv[0]), reverse=True)

    def _add_path_variants(self, p: Path, token: str) -> None:
        raw = str(p)
        fwd = raw.replace("\\", "/")
        # Also include case variants for Windows drive letters (C:\ vs c:\).
        variants = {
            raw,
            fwd,
            raw.lower(),
            fwd.lower(),
            urllib.parse.quote(raw, safe=""),
            urllib.parse.quote(fwd, safe=""),
            urllib.parse.quote(raw, safe="/:"),
            urllib.parse.quote(fwd, safe="/:"),
        }
        if len(raw) >= 2 and raw[1] == ":":
            alt_drive = (raw[0].lower() if raw[0].isupper() else raw[0].upper()) + raw[1:]
            alt_fwd = alt_drive.replace("\\", "/")
            variants.update(
                {
                    alt_drive,
                    alt_fwd,
                    urllib.parse.quote(alt_drive, safe=""),
                    urllib.parse.quote(alt_fwd, safe=""),
                }
            )
        for v in variants:
            if v:
                self._path_pairs.append((v, token))

    def _map_id(self, prefix: str, raw: str) -> str:
        table = self._id_maps.setdefault(prefix, {})
        if raw not in table:
            table[raw] = f"{prefix}_{len(table) + 1:03d}"
        return table[raw]

    def _map_port(self, port_str: str) -> str:
        if port_str not in self._port_map:
            self._port_map[port_str] = f"<PORT_{len(self._port_map) + 1}>"
        return self._port_map[port_str]

    def _map_pid(self, pid: int) -> int:
        if pid not in self._pid_map:
            self._pid_map[pid] = 10001 + len(self._pid_map)
        return self._pid_map[pid]

    def sanitize_string(self, s: str) -> str:
        # 1. Passwords and secrets first.
        if self.password and self.password in s:
            s = s.replace(self.password, "<REDACTED_PASSWORD>")
        for sec in self.extra_secrets:
            if sec in s:
                s = s.replace(sec, "<REDACTED_SECRET>")

        # 2. Path variants (case-insensitive match for Windows paths).
        for raw, token in self._path_pairs:
            if raw in s:
                s = s.replace(raw, token)
            elif raw.lower() in s.lower():
                s = re.sub(re.escape(raw), token, s, flags=re.IGNORECASE)

        # 2b. Machine hostname.
        for host in self._hostnames:
            if host.lower() in s.lower():
                s = re.sub(re.escape(host), "<HOST>", s, flags=re.IGNORECASE)

        # 3. Ephemeral loopback ports.
        s = LOOPBACK_PORT_RE.sub(lambda m: f"127.0.0.1:{self._map_port(m.group(1))}", s)

        # 4. Random prefixed IDs and UUIDs.
        for prefix, pattern in ID_PATTERNS:
            s = pattern.sub(lambda m, p=prefix: self._map_id(p, m.group(0)), s)

        # 5. 40-char hex hashes (e.g. project IDs).
        s = HEX40_RE.sub(lambda m: self._map_id("hash", m.group(0)), s)

        return s

    def sanitize_value(self, value: Any, key_hint: str | None = None) -> Any:
        if isinstance(value, str):
            # OpenCode reports the shell resolved from PATH, which may be under
            # the user's profile (for example a Scoop installation of pwsh).
            if key_hint == "shell" and Path(value).is_absolute():
                value = "<SHELL_DIR>/" + Path(value).name
            return self.sanitize_string(value)
        if isinstance(value, int) and not isinstance(value, bool):
            if key_hint == "pid" and value in self._pid_map:
                return self._pid_map[value]
            if key_hint == "pid" and value > 0:
                return self._map_pid(value)
            return value
        if isinstance(value, list):
            return [self.sanitize_value(item, key_hint=key_hint) for item in value]
        if isinstance(value, dict):
            out: dict[str, Any] = {}
            for k, v in value.items():
                sk = self.sanitize_string(k) if isinstance(k, str) else k
                # Redact any password/apiKey/token/secret field values defensively.
                kl = k.lower() if isinstance(k, str) else ""
                if kl in ("password", "apikey", "api_key", "authorization", "token", "secret") and isinstance(v, str):
                    out[sk] = "<REDACTED>"
                else:
                    out[sk] = self.sanitize_value(v, key_hint=k if isinstance(k, str) else None)
            return out
        return value

    def sanitize_entries(self, entries: list[dict[str, Any]]) -> list[dict[str, Any]]:
        return [self.sanitize_value(e) for e in entries]


MAX_FIXTURE_BYTES = 200 * 1024

FORBIDDEN_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("Windows user path", re.compile(r"[A-Za-z]:[\\/]+Users[\\/]+", re.IGNORECASE)),
    ("URL-encoded Windows user path", re.compile(r"[A-Za-z]%3A(%5C|%2F)+Users(%5C|%2F)+", re.IGNORECASE)),
    # Not after a token: "<TEMP_ROOT>/home/.opencode/" is the isolated server's own home, already replaced.
    ("macOS user path", re.compile(r"(?<!>)/Users/[A-Za-z0-9._-]+/")),
    ("Linux user path", re.compile(r"(?<!>)/home/[A-Za-z0-9._-]+/")),
    ("AppData path", re.compile(r"AppData[\\/]+(Local|Roaming)", re.IGNORECASE)),
    ("Temp record dir leak", re.compile(r"opencode-record-[A-Za-z0-9_-]+")),
    ("Basic auth header", re.compile(r"Basic\s+[A-Za-z0-9+/=]{8,}")),
    ("Bearer token", re.compile(r"Bearer\s+[A-Za-z0-9._-]{8,}")),
    ("OpenAI-style key", re.compile(r"\bsk-[A-Za-z0-9_-]{16,}\b")),
    ("Google-style key", re.compile(r"\bAIza[0-9A-Za-z_-]{20,}\b")),
    ("GitHub token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b")),
    ("Stub local key", re.compile(r"stub-local-only")),
]


def check_fixtures(fixtures_root: Path, extra_forbidden: list[str] | None = None) -> list[str]:
    """Return a list of violation messages. Empty list means all fixtures are clean."""
    errors: list[str] = []
    if not fixtures_root.exists():
        return [f"Fixtures directory does not exist: {fixtures_root}"]

    files = sorted(fixtures_root.rglob("*.jsonl"))
    if not files:
        return [f"No .jsonl fixtures found under {fixtures_root}"]

    usernames: set[str] = set()
    for candidate in (
        getpass.getuser(),
        os.environ.get("USERNAME"),
        os.environ.get("USER"),
        socket.gethostname(),
        os.environ.get("COMPUTERNAME"),
    ):
        if candidate and len(candidate) >= 3:
            usernames.add(candidate)

    forbidden_literals = list(extra_forbidden or [])

    for path in files:
        size = path.stat().st_size
        if size == 0:
            errors.append(f"{path}: file is empty")
        if size > MAX_FIXTURE_BYTES:
            errors.append(f"{path}: size {size} bytes exceeds {MAX_FIXTURE_BYTES} byte limit")

        text = path.read_text(encoding="utf-8")
        for lineno, line in enumerate(text.splitlines(), 1):
            if not line.strip():
                continue
            try:
                json.loads(line)
            except json.JSONDecodeError as exc:
                errors.append(f"{path}:{lineno}: invalid JSON ({exc})")

            for label, pat in FORBIDDEN_PATTERNS:
                m = pat.search(line)
                if m:
                    errors.append(f"{path}:{lineno}: forbidden {label} matched {m.group(0)!r}")

            for uname in usernames:
                # Match username as a path segment or standalone word to avoid false positives on short words.
                upat = re.compile(rf"(?:[\\/:\s\"']|^){re.escape(uname)}(?:[\\/:\s\"']|$)", re.IGNORECASE)
                if upat.search(line):
                    errors.append(f"{path}:{lineno}: OS username leaked")

            for lit in forbidden_literals:
                if lit and lit in line:
                    errors.append(f"{path}:{lineno}: forbidden literal leaked")

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check OpenCode JSONL fixtures for leaks and size bounds.")
    parser.add_argument("--check", type=Path, required=True, help="Directory containing fixture .jsonl files")
    args = parser.parse_args(argv)
    errors = check_fixtures(args.check)
    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1
    files = sorted(args.check.rglob("*.jsonl"))
    total_kb = sum(f.stat().st_size for f in files) / 1024.0
    max_file = max(files, key=lambda f: f.stat().st_size)
    print(
        f"OK: checked {len(files)} fixture files ({total_kb:.1f} KiB total; "
        f"largest: {max_file.name} = {max_file.stat().st_size / 1024.0:.1f} KiB). "
        "No absolute user paths, usernames, passwords, or keys found."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
