"""HTTP and SSE recording client with monotonic relative timestamps (t_ms)."""

from __future__ import annotations

import base64
import http.client
import json
import threading
import time
import urllib.parse
from dataclasses import dataclass, field
from typing import Any, Callable


@dataclass
class RecordedEntry:
    t_ms: int
    kind: str
    data: dict[str, Any]

    def to_dict(self) -> dict[str, Any]:
        return {"t_ms": self.t_ms, "kind": self.kind, **self.data}


class SSEStream:
    """Background reader for GET /api/event that pushes frames into a ScenarioRecorder."""

    def __init__(self, recorder: "ScenarioRecorder", stream_id: int) -> None:
        self._recorder = recorder
        self.stream_id = stream_id
        self._conn: http.client.HTTPConnection | None = None
        self._stop = threading.Event()
        self._connected = threading.Event()
        self._thread: threading.Thread | None = None
        self.error: str | None = None

    def start(self, timeout_s: float = 10.0) -> None:
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()
        if not self._connected.wait(timeout=timeout_s):
            self.close()
            raise TimeoutError(f"SSE stream {self.stream_id} did not receive server.connected (err={self.error})")

    def close(self) -> None:
        self._stop.set()
        conn = self._conn
        if conn is not None:
            try:
                conn.close()
            except Exception:
                pass
        if self._thread is not None:
            self._thread.join(timeout=2)

    def _run(self) -> None:
        parsed = urllib.parse.urlsplit(self._recorder.base_url)
        assert parsed.hostname == "127.0.0.1" and parsed.port is not None
        conn = http.client.HTTPConnection("127.0.0.1", parsed.port, timeout=30)
        self._conn = conn
        try:
            conn.request(
                "GET",
                "/api/event",
                headers={
                    "Authorization": self._recorder.auth_header(),
                    "Accept": "text/event-stream",
                },
            )
            resp = conn.getresponse()
            if resp.status != 200:
                self.error = f"HTTP {resp.status}"
                return

            data_lines: list[str] = []
            event_name: str | None = None
            while not self._stop.is_set():
                raw_line = resp.readline()
                if not raw_line:
                    break
                line = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
                if line == "":
                    if data_lines:
                        payload_str = "\n".join(data_lines)
                        data_lines = []
                        try:
                            parsed_ev = json.loads(payload_str)
                            self._recorder._add_sse(self.stream_id, parsed_ev, event_name)
                            if isinstance(parsed_ev, dict) and parsed_ev.get("type") == "server.connected":
                                self._connected.set()
                        except json.JSONDecodeError:
                            self._recorder._add_sse(self.stream_id, {"_raw": payload_str}, event_name)
                    event_name = None
                elif line.startswith(":"):
                    # Comment/heartbeat frame.
                    self._recorder.note("sse_comment", {"stream": self.stream_id, "comment": line[1:].strip()})
                elif line.startswith("event:"):
                    event_name = line[6:].strip()
                elif line.startswith("data:"):
                    val = line[5:]
                    if val.startswith(" "):
                        val = val[1:]
                    data_lines.append(val)
        except Exception as exc:
            if not self._stop.is_set():
                self.error = repr(exc)
        finally:
            try:
                conn.close()
            except Exception:
                pass


class ScenarioRecorder:
    """Records HTTP calls, SSE events, and notes for one scenario in strict chronological order."""

    def __init__(self, base_url: str, password: str) -> None:
        self.base_url = base_url
        self.password = password
        self._t0 = time.monotonic()
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self.entries: list[RecordedEntry] = []
        self.sse_events: list[dict[str, Any]] = []
        self._streams: list[SSEStream] = []

    def update_endpoint(self, base_url: str) -> None:
        self.base_url = base_url

    def now_ms(self) -> int:
        return int((time.monotonic() - self._t0) * 1000)

    def auth_header(self, password: str | None = None) -> str:
        pw = self.password if password is None else password
        tok = base64.b64encode(f"opencode:{pw}".encode("utf-8")).decode("ascii")
        return f"Basic {tok}"

    def note(self, tag: str, details: dict[str, Any] | None = None) -> None:
        with self._cond:
            payload: dict[str, Any] = {"tag": tag}
            if details:
                payload.update(details)
            self.entries.append(RecordedEntry(self.now_ms(), "note", payload))
            self._cond.notify_all()

    def _add_sse(self, stream_id: int, event: dict[str, Any], event_name: str | None) -> None:
        with self._cond:
            item: dict[str, Any] = {"stream": stream_id, "event": event}
            if event_name:
                item["sse_event"] = event_name
            self.entries.append(RecordedEntry(self.now_ms(), "sse", item))
            self.sse_events.append(event)
            self._cond.notify_all()

    def open_sse(self, stream_id: int | None = None) -> SSEStream:
        sid = stream_id if stream_id is not None else len(self._streams) + 1
        stream = SSEStream(self, sid)
        self._streams.append(stream)
        stream.start()
        return stream

    def close_all_sse(self) -> None:
        for s in self._streams:
            s.close()
        self._streams.clear()

    def sse_count(self) -> int:
        with self._lock:
            return len(self.sse_events)

    def wait_for_event(
        self,
        predicate: Callable[[dict[str, Any]], bool],
        timeout_s: float = 20.0,
        start_index: int = 0,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        with self._cond:
            idx = start_index
            while True:
                while idx < len(self.sse_events):
                    ev = self.sse_events[idx]
                    idx += 1
                    if predicate(ev):
                        return ev
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    recent = [
                        (e.get("type"), (e.get("data") or {}).get("sessionID"))
                        for e in self.sse_events[max(0, len(self.sse_events) - 12) :]
                    ]
                    raise TimeoutError(f"Timed out waiting for SSE event. Recent: {recent}")
                self._cond.wait(timeout=min(remaining, 0.2))

    def request(
        self,
        method: str,
        path: str,
        body: Any | None = None,
        auth: str = "basic",
        timeout_s: float = 20.0,
    ) -> tuple[int, Any]:
        """Make an HTTP request to base_url and record request + response.

        `auth` is one of: "basic", "none", "wrong".
        """
        parsed = urllib.parse.urlsplit(self.base_url)
        assert parsed.hostname == "127.0.0.1" and parsed.port is not None
        headers: dict[str, str] = {}
        if auth == "basic":
            headers["Authorization"] = self.auth_header()
        elif auth == "wrong":
            headers["Authorization"] = self.auth_header("wrong-password-for-401-test")
        elif auth == "none":
            pass
        else:
            raise ValueError(f"Unknown auth mode: {auth}")

        raw_body: bytes | None = None
        if body is not None:
            raw_body = json.dumps(body, separators=(",", ":")).encode("utf-8")
            headers["Content-Type"] = "application/json"

        t_start = self.now_ms()
        conn = http.client.HTTPConnection("127.0.0.1", parsed.port, timeout=timeout_s)
        try:
            conn.request(method, path, body=raw_body, headers=headers)
            resp = conn.getresponse()
            status = resp.status
            ctype = resp.getheader("Content-Type") or ""
            raw_resp = resp.read()
        finally:
            conn.close()

        res_value: Any
        if not raw_resp:
            res_value = None
        elif "text/event-stream" in ctype:
            frames = []
            for block in raw_resp.decode("utf-8", errors="replace").split("\n\n"):
                dlines = []
                for ln in block.splitlines():
                    if ln.startswith("data:"):
                        v = ln[5:]
                        if v.startswith(" "):
                            v = v[1:]
                        dlines.append(v)
                if dlines:
                    txt = "\n".join(dlines)
                    try:
                        frames.append(json.loads(txt))
                    except json.JSONDecodeError:
                        frames.append({"_raw": txt})
            res_value = {"sse_frames": frames}
        elif "json" in ctype:
            try:
                res_value = json.loads(raw_resp.decode("utf-8", errors="replace"))
            except json.JSONDecodeError:
                res_value = raw_resp.decode("utf-8", errors="replace")
        else:
            text = raw_resp.decode("utf-8", errors="replace")
            try:
                res_value = json.loads(text)
            except json.JSONDecodeError:
                res_value = text

        rec: dict[str, Any] = {
            "method": method,
            "path": path,
            "auth": auth,
            "status": status,
        }
        if body is not None:
            rec["req"] = body
        if res_value is not None:
            rec["res"] = res_value

        with self._cond:
            self.entries.append(RecordedEntry(t_start, "http", rec))
            self._cond.notify_all()

        return status, res_value

    def to_dicts(self) -> list[dict[str, Any]]:
        with self._lock:
            return [e.to_dict() for e in self.entries]
