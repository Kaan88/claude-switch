"""Scripted local OpenAI-compatible HTTP stub for recording OpenCode server behavior.

Binds strictly to 127.0.0.1 on an ephemeral port using only the Python standard library.
Decides what to stream purely from [SCENARIO:...] markers in the conversation messages.
"""

from __future__ import annotations

import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any


SCENARIO_RE = re.compile(r"\[SCENARIO:([a-zA-Z0-9_.:-]+)\]")


def _extract_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for item in content:
            if isinstance(item, dict) and isinstance(item.get("text"), str):
                parts.append(item["text"])
        return "\n".join(parts)
    return ""


def _advertised_tool_names(body: dict[str, Any]) -> set[str]:
    names: set[str] = set()
    for tool in body.get("tools") or []:
        if not isinstance(tool, dict):
            continue
        fn = tool.get("function")
        if isinstance(fn, dict) and isinstance(fn.get("name"), str):
            names.add(fn["name"])
        elif isinstance(tool.get("name"), str):
            names.add(tool["name"])
    return names


def _is_compaction_request(messages: list[dict[str, Any]], _tools: set[str]) -> bool:
    # OpenCode keeps the session's tool definitions in the compaction request to preserve
    # prompt cache prefixes, and appends a compaction instruction as the latest user message.
    last_user = ""
    for m in reversed(messages):
        if m.get("role") == "user":
            last_user = _extract_text(m.get("content")).lower()
            break
    if not last_user:
        return False
    return (
        "summarize the conversation above into a structured summary" in last_user
        or "update the existing checkpoint in the conversation above" in last_user
        or "did not fill in the required summary template" in last_user
        or "provide a detailed prompt for continuing our conversation" in last_user
    )


def _analyze_messages(messages: list[dict[str, Any]]) -> tuple[str | None, int, str]:
    """Return (scenario_tag, tool_results_since_last_user, last_user_text)."""
    last_user_idx = -1
    last_user_text = ""
    for i, msg in enumerate(messages):
        if msg.get("role") == "user":
            last_user_idx = i
            last_user_text = _extract_text(msg.get("content"))

    if last_user_idx == -1:
        return None, 0, ""

    # Count tool result messages after the last user message.
    tool_count = sum(1 for msg in messages[last_user_idx + 1 :] if msg.get("role") == "tool")

    # Check if the latest user message itself has a [SCENARIO:...] tag or background-result.
    m = SCENARIO_RE.search(last_user_text)
    if m:
        return m.group(1), tool_count, last_user_text
    if "<background-result" in last_user_text:
        return "background-result", tool_count, last_user_text

    # Otherwise check earlier user messages for a scenario tag.
    for msg in reversed(messages[:last_user_idx]):
        if msg.get("role") == "user":
            txt = _extract_text(msg.get("content"))
            m2 = SCENARIO_RE.search(txt)
            if m2:
                return m2.group(1), tool_count, last_user_text

    return None, tool_count, last_user_text


class StubLLMServer:
    """In-process scripted OpenAI Chat Completions server on 127.0.0.1."""

    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self._lock = threading.Lock()
        self._call_seq = 0
        self._httpd = ThreadingHTTPServer(("127.0.0.1", 0), self._make_handler())
        self.port: int = self._httpd.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}/v1"
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=5)

    def next_call_id(self) -> str:
        with self._lock:
            self._call_seq += 1
            return f"call_stub_{self._call_seq:04d}"

    def record_request(self, info: dict[str, Any]) -> None:
        with self._lock:
            self.requests.append(info)

    def _make_handler(self) -> type[BaseHTTPRequestHandler]:
        stub = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                pass

            def _send_json(self, status: int, payload: dict[str, Any]) -> None:
                raw = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(raw)

            def _start_sse(self) -> None:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()

            def _write_chunk(self, payload: dict[str, Any]) -> bool:
                line = f"data: {json.dumps(payload, separators=(',', ':'))}\n\n".encode("utf-8")
                try:
                    self.wfile.write(line)
                    self.wfile.flush()
                    return True
                except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, OSError):
                    return False

            def _finish_sse(self, model: str, cmpl_id: str, finish_reason: str) -> None:
                base = {
                    "id": cmpl_id,
                    "object": "chat.completion.chunk",
                    "created": 1700000000,
                    "model": model,
                }
                if not self._write_chunk(
                    {**base, "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]}
                ):
                    return
                if not self._write_chunk(
                    {
                        **base,
                        "choices": [],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 18, "total_tokens": 30},
                    }
                ):
                    return
                try:
                    self.wfile.write(b"data: [DONE]\n\n")
                    self.wfile.flush()
                except OSError:
                    pass

            def _stream_text(
                self,
                model: str,
                cmpl_id: str,
                text_chunks: list[str],
                reasoning_chunks: list[str] | None = None,
                delay_s: float = 0.02,
            ) -> None:
                self._start_sse()
                base = {
                    "id": cmpl_id,
                    "object": "chat.completion.chunk",
                    "created": 1700000000,
                    "model": model,
                }
                first = True
                for rc in reasoning_chunks or []:
                    delta: dict[str, Any] = {"reasoning_content": rc}
                    if first:
                        delta["role"] = "assistant"
                        first = False
                    if not self._write_chunk({**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}):
                        return
                    if delay_s > 0:
                        time.sleep(delay_s)
                for tc in text_chunks:
                    delta = {"content": tc}
                    if first:
                        delta["role"] = "assistant"
                        first = False
                    if not self._write_chunk({**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}):
                        return
                    if delay_s > 0:
                        time.sleep(delay_s)
                self._finish_sse(model, cmpl_id, "stop")

            def _stream_tool_call(
                self,
                model: str,
                cmpl_id: str,
                name: str,
                arguments: dict[str, Any],
                pre_text: str | None = None,
                delay_s: float = 0.02,
            ) -> None:
                self._start_sse()
                base = {
                    "id": cmpl_id,
                    "object": "chat.completion.chunk",
                    "created": 1700000000,
                    "model": model,
                }
                first = True
                if pre_text:
                    delta: dict[str, Any] = {"role": "assistant", "content": pre_text}
                    first = False
                    if not self._write_chunk({**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}):
                        return
                    if delay_s > 0:
                        time.sleep(delay_s)

                call_id = stub.next_call_id()
                args_json = json.dumps(arguments, separators=(",", ":"))
                mid = max(1, len(args_json) // 2)
                part1, part2 = args_json[:mid], args_json[mid:]

                delta1: dict[str, Any] = {
                    "tool_calls": [
                        {
                            "index": 0,
                            "id": call_id,
                            "type": "function",
                            "function": {"name": name, "arguments": part1},
                        }
                    ]
                }
                if first:
                    delta1["role"] = "assistant"
                if not self._write_chunk({**base, "choices": [{"index": 0, "delta": delta1, "finish_reason": None}]}):
                    return
                if delay_s > 0:
                    time.sleep(delay_s)

                if part2:
                    delta2 = {"tool_calls": [{"index": 0, "function": {"arguments": part2}}]}
                    if not self._write_chunk(
                        {**base, "choices": [{"index": 0, "delta": delta2, "finish_reason": None}]}
                    ):
                        return
                    if delay_s > 0:
                        time.sleep(delay_s)

                self._finish_sse(model, cmpl_id, "tool_calls")

            def _shell_call(self, tools: set[str], command: str) -> tuple[str, dict[str, Any]]:
                if "shell" in tools:
                    return "shell", {"command": command}
                if "execute" in tools:
                    code = f"return await tools.shell({{ command: {json.dumps(command)} }});"
                    return "execute", {"code": code}
                return "shell", {"command": command}

            def do_GET(self) -> None:
                if self.path.rstrip("/") in ("/v1/models", "/models"):
                    self._send_json(
                        200,
                        {
                            "object": "list",
                            "data": [
                                {"id": "stub-alpha", "object": "model"},
                                {"id": "stub-beta", "object": "model"},
                            ],
                        },
                    )
                    return
                self._send_json(404, {"error": {"message": f"unknown path {self.path}"}})

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b"{}"
                try:
                    body = json.loads(raw.decode("utf-8"))
                except Exception as exc:
                    self._send_json(400, {"error": {"message": f"bad json: {exc}"}})
                    return

                model = str(body.get("model") or "stub-alpha")
                stream = bool(body.get("stream", False))
                messages = body.get("messages") or []
                tools = _advertised_tool_names(body)
                tag, tool_count, last_user_text = _analyze_messages(messages)
                cmpl_id = f"chatcmpl_stub_{int(time.time() * 1000) % 1000000}"

                stub.record_request(
                    {
                        "path": self.path,
                        "model": model,
                        "stream": stream,
                        "tools": sorted(tools),
                        "tag": tag,
                        "tool_count": tool_count,
                        "message_count": len(messages),
                        "last_user_preview": last_user_text[:120],
                    }
                )

                # Non-streaming requests (e.g. session title generation).
                if not stream:
                    self._send_json(
                        200,
                        {
                            "id": cmpl_id,
                            "object": "chat.completion",
                            "created": 1700000000,
                            "model": model,
                            "choices": [
                                {
                                    "index": 0,
                                    "message": {"role": "assistant", "content": "Stub Session Title"},
                                    "finish_reason": "stop",
                                }
                            ],
                            "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12},
                        },
                    )
                    return

                # Route compaction summarization requests cleanly before scenario tags.
                if _is_compaction_request(messages, tools):
                    self._stream_text(
                        model,
                        cmpl_id,
                        text_chunks=[
                            "## Objective\n- Compacted summary: earlier turns were condensed for continued work.\n\n",
                            "## Requirements\n- (none)\n\n## Decisions\n- (none)\n\n",
                            "## Work State\n### Completed\n- Completed earlier stub turns.\n\n### Active\n- (none)\n\n### Blocked\n- (none)\n\n",
                            "## Next Move\n1. Continue with the next prompt.\n\n## Relevant Files\n- (none)\n\n## Important Context\n- Stub compaction checkpoint.\n",
                        ],
                        delay_s=0.06,
                    )
                    return

                # Route by scenario tag.
                if tag == "error":
                    self._send_json(
                        400,
                        {
                            "error": {
                                "message": "Stub simulated provider error (400)",
                                "type": "invalid_request_error",
                                "code": "stub_error",
                            }
                        },
                    )
                    return

                if tag == "slow-error":
                    # Fails after a pause, so a message can be queued while the step runs.
                    time.sleep(2.0)
                    self._send_json(
                        400,
                        {
                            "error": {
                                "message": "Stub simulated provider error (400)",
                                "type": "invalid_request_error",
                                "code": "stub_error",
                            }
                        },
                    )
                    return

                if tag == "reasoning-and-text":
                    self._stream_text(
                        model,
                        cmpl_id,
                        reasoning_chunks=[
                            "First, check the request. ",
                            "Second, prepare a concise answer.",
                        ],
                        text_chunks=["Hello ", "from ", f"{model}!"],
                        delay_s=0.14,
                    )
                    return

                if tag == "pictures":
                    parts = next(m["content"] for m in reversed(messages) if m["role"] == "user")
                    images = [part["image_url"]["url"] for part in parts
                              if isinstance(part, dict) and part.get("type") == "image_url"]
                    received = sum(url.startswith("data:image/png;base64,iVBOR") for url in images)
                    self._stream_text(model, cmpl_id, text_chunks=[f"Received {received} PNG images."], delay_s=0.0)
                    return

                if tag == "paste":
                    self._stream_text(model, cmpl_id, text_chunks=[last_user_text], delay_s=0.0)
                    return

                if tag == "plain":
                    self._stream_text(model, cmpl_id, text_chunks=["Plain reply from ", f"{model}."], delay_s=0.02)
                    return

                if tag == "fast":
                    self._stream_text(model, cmpl_id, text_chunks=["ok"], delay_s=0.0)
                    return

                if tag == "edit-for-undo":
                    if tool_count == 0:
                        if "edit" in tools:
                            self._stream_tool_call(
                                model,
                                cmpl_id,
                                "edit",
                                {
                                    "path": "undo_target.txt",
                                    "oldString": "undo-before",
                                    "newString": "undo-after",
                                },
                            )
                        else:
                            code = 'return await tools.edit({ path: "undo_target.txt", oldString: "undo-before", newString: "undo-after" });'
                            self._stream_tool_call(model, cmpl_id, "execute", {"code": code})
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Updated undo_target.txt."])
                    return

                if tag == "direct-tools":
                    if tool_count == 0:
                        self._stream_tool_call(model, cmpl_id, "shell", {"command": "echo hello-from-shell"})
                    elif tool_count == 1:
                        self._stream_tool_call(model, cmpl_id, "read", {"path": "sample.txt"})
                    elif tool_count == 2:
                        self._stream_tool_call(
                            model,
                            cmpl_id,
                            "edit",
                            {
                                "path": "sample.txt",
                                "oldString": "line-two-before",
                                "newString": "line-two-after",
                            },
                        )
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["All direct tools completed."])
                    return

                if tag == "codemode":
                    if tool_count == 0:
                        code = "\n".join(
                            [
                                'const a = await tools.read({ path: "sample.txt" });',
                                'const b = await tools.shell({ command: "echo codemode-inner-shell" });',
                                'const c = await tools.edit({ path: "sample.txt", oldString: "codemode-before", newString: "codemode-after" });',
                                'return { readLen: JSON.stringify(a).length, shellOk: Boolean(b), editOk: Boolean(c) };',
                            ]
                        )
                        self._stream_tool_call(model, cmpl_id, "execute", {"code": code})
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Code Mode execute finished."])
                    return

                if tag == "codemode-with-fail":
                    if tool_count == 0:
                        code = "\n".join(
                            [
                                'await tools.read({ path: "sample.txt" });',
                                'await tools.shell({ command: "echo codemode-before-fail" });',
                                'await tools.edit({ path: "sample.txt", oldString: "NO_SUCH_LINE_LIVE_TEST", newString: "nope" });',
                                'return { ok: true };',
                            ]
                        )
                        self._stream_tool_call(model, cmpl_id, "execute", {"code": code})
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Code Mode execute failure handled."])
                    return

                if tag == "perm-once":
                    if tool_count == 0:
                        tname, targs = self._shell_call(tools, "echo perm-once")
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Permission once complete."])
                    return

                if tag == "perm-always":
                    if tool_count == 0:
                        tname, targs = self._shell_call(tools, "echo perm-always")
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    elif tool_count == 1:
                        tname, targs = self._shell_call(tools, "echo perm-always")
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Permission always complete."])
                    return

                if tag == "perm-reject":
                    if tool_count == 0:
                        tname, targs = self._shell_call(tools, "printf perm-reject")
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Permission rejected handled."])
                    return

                if tag == "question-choices":
                    if tool_count == 0:
                        self._stream_tool_call(
                            model,
                            cmpl_id,
                            "question",
                            {
                                "questions": [
                                    {
                                        "header": "Color",
                                        "question": "Pick one color",
                                        "multiple": False,
                                        "options": [
                                            {"label": "Blue", "description": "Cool tone"},
                                            {"label": "Green", "description": "Fresh tone"},
                                        ],
                                    },
                                    {
                                        "header": "Features",
                                        "question": "Pick features",
                                        "multiple": True,
                                        "options": [
                                            {"label": "Logs", "description": "Enable logs"},
                                            {"label": "Cache", "description": "Enable cache"},
                                            {"label": "Trace", "description": "Enable trace"},
                                        ],
                                    },
                                ]
                            },
                        )
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Received question choices."])
                    return

                if tag == "question-custom":
                    if tool_count == 0:
                        self._stream_tool_call(
                            model,
                            cmpl_id,
                            "question",
                            {
                                "questions": [
                                    {
                                        "header": "Note",
                                        "question": "Pick or type a note",
                                        "multiple": False,
                                        "options": [
                                            {"label": "Default", "description": "Standard note"},
                                            {"label": "Empty", "description": "Leave blank"},
                                        ],
                                    }
                                ]
                            },
                        )
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Received custom question answer."])
                    return

                if tag in ("question-cancel", "question-cancel-msg"):
                    if tool_count == 0:
                        self._stream_tool_call(
                            model,
                            cmpl_id,
                            "question",
                            {
                                "questions": [
                                    {
                                        "header": "Confirm",
                                        "question": "Proceed with deployment?",
                                        "multiple": False,
                                        "options": [
                                            {"label": "Yes", "description": "Proceed"},
                                            {"label": "No", "description": "Abort"},
                                        ],
                                    }
                                ]
                            },
                        )
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Handled cancelled question."])
                    return

                if tag == "slow-answer":
                    chunks = [f"chunk-{i:02d} " for i in range(1, 51)]
                    self._stream_text(model, cmpl_id, text_chunks=chunks, delay_s=0.15)
                    return

                if tag == "slow-answer-medium":
                    chunks = [f"part-{i:02d} " for i in range(1, 13)]
                    self._stream_text(model, cmpl_id, text_chunks=chunks, delay_s=0.18)
                    return

                if tag == "slow-tool":
                    if tool_count == 0:
                        cmd = 'python -c "import time; print(\'started\', flush=True); time.sleep(15)"'
                        tname, targs = self._shell_call(tools, cmd)
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Slow tool ended."])
                    return

                if tag == "slow-tool-then-answer":
                    if tool_count == 0:
                        cmd = 'python -c "import time; print(\'step1-running\', flush=True); time.sleep(1.8)"'
                        tname, targs = self._shell_call(tools, cmd)
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Finished step 2 after tool."])
                    return

                if tag == "steer-prompt":
                    self._stream_text(model, cmpl_id, text_chunks=["Handled steered prompt."], delay_s=0.05)
                    return

                if tag == "queue-prompt":
                    self._stream_text(model, cmpl_id, text_chunks=["Handled queued prompt."], delay_s=0.05)
                    return

                if tag == "parallel":
                    if tool_count:
                        self._stream_text(model, cmpl_id, text_chunks=["All launched."])
                        return
                    self._start_sse()
                    calls = []
                    for i in range(13):
                        args = {"agent": "general", "description": f"Check workflow {i+1}",
                                "prompt": "[SCENARIO:parallel-child] Check this workflow."}
                        calls.append({"index": i, "id": stub.next_call_id(), "type": "function",
                                      "function": {"name": "subagent", "arguments": json.dumps(args)}})
                    self._write_chunk({"id": cmpl_id, "object": "chat.completion.chunk", "created": 1700000000,
                                       "model": model, "choices": [{"index": 0, "finish_reason": None,
                                       "delta": {"role": "assistant", "tool_calls": calls}}]})
                    self._finish_sse(model, cmpl_id, "tool_calls")
                    return
                if tag == "parallel-child":
                    self._stream_text(model, cmpl_id, text_chunks=["Checking. "] * 10, delay_s=1)
                    return

                if tag and tag.startswith("subagent:"):
                    sub_agent = tag.split(":", 1)[1]
                    if tool_count == 0:
                        self._stream_tool_call(
                            model,
                            cmpl_id,
                            "subagent",
                            {
                                "agent": sub_agent,
                                "description": "Child shell permission check",
                                "prompt": "[SCENARIO:child-shell] Run a shell echo check.",
                            },
                        )
                    else:
                        self._stream_text(model, cmpl_id, text_chunks=["Subagent launched in background."])
                    return

                if tag == "child-shell":
                    if tool_count == 0:
                        tname, targs = self._shell_call(tools, "printf from-child")
                        self._stream_tool_call(model, cmpl_id, tname, targs)
                    else:
                        # Leave time for the private chat test to reopen the reader mid-stream.
                        self._stream_text(
                            model, cmpl_id, text_chunks=["Child ", "shell ", "check ", "succeeded."], delay_s=1.0
                        )
                    return

                if tag == "background-result":
                    self._stream_text(model, cmpl_id, text_chunks=["Parent received subagent result."])
                    return

                # Fallback plain reply.
                self._stream_text(model, cmpl_id, text_chunks=["Stub default reply."], delay_s=0.01)

        return Handler
