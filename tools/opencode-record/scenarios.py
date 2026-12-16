"""The 12 OpenCode HTTP/SSE contract recording scenarios."""

from __future__ import annotations

import secrets
import time
import urllib.parse
from pathlib import Path
from typing import Any

from isolation import IsolatedRoot, IsolatedServer
from recorder import ScenarioRecorder


def _loc_query(workspace: Path) -> str:
    return urllib.parse.urlencode({"location[directory]": str(workspace)})


def _new_ses_id() -> str:
    return f"ses_rec_{secrets.token_hex(6)}"


def _new_msg_id() -> str:
    return f"msg_rec_{secrets.token_hex(6)}"


def _ev_session_id(ev: dict[str, Any]) -> str | None:
    data = ev.get("data")
    if not isinstance(data, dict):
        return None
    if isinstance(data.get("sessionID"), str):
        return data["sessionID"]
    form = data.get("form")
    if isinstance(form, dict) and isinstance(form.get("sessionID"), str):
        return form["sessionID"]
    return None


TERMINAL_EXEC_EVENTS = frozenset(
    {
        "session.execution.succeeded",
        "session.execution.failed",
        "session.execution.interrupted",
        "session.idle",
    }
)


def _wait_idle(rec: ScenarioRecorder, session_id: str, start_idx: int, timeout_s: float = 25.0) -> dict[str, Any]:
    ev = rec.wait_for_event(
        lambda e: e.get("type") in TERMINAL_EXEC_EVENTS and _ev_session_id(e) == session_id,
        timeout_s=timeout_s,
        start_index=start_idx,
    )
    # Brief settle window to capture any trailing events (e.g. session.idle or session.renamed) if emitted.
    time.sleep(0.15)
    return ev


def _create_session(
    rec: ScenarioRecorder,
    workspace: Path,
    *,
    session_id: str | None = None,
    model: dict[str, str] | None = None,
    permissions: list[dict[str, str]] | None = None,
) -> tuple[int, Any, str]:
    body: dict[str, Any] = {
        "location": {"directory": str(workspace)},
        "model": model or {"providerID": "stub", "id": "stub-alpha"},
    }
    if session_id is not None:
        body["id"] = session_id
    if permissions is not None:
        body["permissions"] = permissions
    status, res = rec.request("POST", "/api/session", body=body)
    sid = (res.get("data") or {}).get("id") if isinstance(res, dict) else None
    if not sid:
        raise RuntimeError(f"POST /api/session failed: status={status} res={res}")
    return status, res, sid


def scenario_01_info_and_auth(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    loc_q = _loc_query(isolated.workspace)
    rec.request("GET", "/api/info", auth="none")
    rec.request("GET", "/api/info", auth="wrong")
    rec.request("GET", "/api/info", auth="basic")
    rec.request("GET", f"/api/location?{loc_q}")
    rec.request("GET", f"/api/agent?{loc_q}")
    rec.request("GET", f"/api/model?{loc_q}")
    rec.request("GET", f"/api/model/default?{loc_q}")
    rec.request("GET", "/api/session/active")
    rec.request("GET", f"/api/experimental/flag?{loc_q}")


def scenario_02_session_stream_and_error(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        client_ses = _new_ses_id()
        _create_session(rec, isolated.workspace, session_id=client_ses)
        # Repeat creation with the same client-made ID to verify idempotency.
        rec.note("repeat_session_create_same_id")
        _create_session(rec, isolated.workspace, session_id=client_ses)
        rec.request("GET", f"/api/session/{client_ses}")

        # Turn 1: client-made msg_ ID with streamed reasoning and text.
        client_msg = _new_msg_id()
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{client_ses}/prompt",
            body={"id": client_msg, "text": "[SCENARIO:reasoning-and-text] Say hello with reasoning."},
        )
        _wait_idle(rec, client_ses, idx)
        rec.request("GET", f"/api/session/{client_ses}/message?order=desc&limit=100")

        # Turn 2: model/provider error (HTTP 400 from stub).
        rec.note("trigger_provider_error")
        err_msg = _new_msg_id()
        idx2 = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{client_ses}/prompt",
            body={"id": err_msg, "text": "[SCENARIO:error] Trigger a provider error."},
        )
        _wait_idle(rec, client_ses, idx2)
        rec.request("GET", f"/api/session/{client_ses}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_03_direct_tools(rec: ScenarioRecorder, isolated: IsolatedRoot, flags_note: str) -> None:
    isolated.reset_workspace_files()
    rec.note("mode", {"mode": "direct_tools", "flags": flags_note})
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "*", "resource": "*", "effect": "allow"}],
        )
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:direct-tools] Run shell, read, and edit."},
        )
        _wait_idle(rec, sid, idx, timeout_s=30.0)
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_03_codemode(rec: ScenarioRecorder, isolated: IsolatedRoot, flags_note: str) -> None:
    isolated.reset_workspace_files()
    rec.note("mode", {"mode": "codemode_execute", "flags": flags_note})
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "*", "resource": "*", "effect": "allow"}],
        )
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:codemode] Run execute with read, shell, edit."},
        )
        _wait_idle(rec, sid, idx, timeout_s=30.0)
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_04_permissions(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "shell", "resource": "*", "effect": "ask"}],
        )

        # 1. Once
        rec.note("phase", {"case": "once"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:perm-once] Run shell once."},
        )
        ev = rec.wait_for_event(
            lambda e: e.get("type") == "permission.asked" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        req_id = ev["data"]["id"]
        rec.request("GET", f"/api/session/{sid}/permission")
        rec.request("GET", f"/api/session/{sid}/permission/{req_id}")
        rec.request("POST", f"/api/session/{sid}/permission/{req_id}/reply", body={"decision": "once"})
        _wait_idle(rec, sid, idx)

        # 2. Always (stub calls the same shell command twice; second should not ask!)
        rec.note("phase", {"case": "always"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:perm-always] Run shell twice with always."},
        )
        ev2 = rec.wait_for_event(
            lambda e: e.get("type") == "permission.asked" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        req_id2 = ev2["data"]["id"]
        rec.request("POST", f"/api/session/{sid}/permission/{req_id2}/reply", body={"decision": "always"})
        _wait_idle(rec, sid, idx)
        st_sav, res_sav = rec.request("GET", f"/api/permission/saved?{_loc_query(isolated.workspace)}")

        # 3. Reject with message (model feedback)
        rec.note("phase", {"case": "reject_with_message"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:perm-reject] Reject with message."},
        )
        ev3 = rec.wait_for_event(
            lambda e: e.get("type") == "permission.asked" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        req_id3 = ev3["data"]["id"]
        rec.request(
            "POST",
            f"/api/session/{sid}/permission/{req_id3}/reply",
            body={"decision": "reject", "message": "Denied by user"},
        )
        _wait_idle(rec, sid, idx)

        # 4. Reject without message (hard decline)
        rec.note("phase", {"case": "reject_without_message"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:perm-reject] Reject without message."},
        )
        ev4 = rec.wait_for_event(
            lambda e: e.get("type") == "permission.asked" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        req_id4 = ev4["data"]["id"]
        rec.request("POST", f"/api/session/{sid}/permission/{req_id4}/reply", body={"decision": "reject"})
        _wait_idle(rec, sid, idx)

        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")

        # Clean up saved rules from `always` so later scenarios start clean.
        if st_sav == 200 and isinstance(res_sav, dict):
            for rule in res_sav.get("data") or []:
                rid = rule.get("id") if isinstance(rule, dict) else None
                if rid:
                    rec.request("DELETE", f"/api/permission/saved/{rid}?{_loc_query(isolated.workspace)}")
    finally:
        rec.close_all_sse()


def scenario_05_forms_and_questions(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "question", "resource": "*", "effect": "allow"}],
        )

        # Part A1: question tool with single choice + multi choice, answered.
        rec.note("phase", {"case": "question_tool_single_and_multi"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:question-choices] Ask single and multi choice."},
        )
        ev = rec.wait_for_event(
            lambda e: e.get("type") == "form.created" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        form_id = ev["data"]["form"]["id"]
        rec.request("GET", f"/api/session/{sid}/form")
        rec.request("GET", f"/api/session/{sid}/form/{form_id}")
        rec.request(
            "POST",
            f"/api/session/{sid}/form/{form_id}/reply",
            body={"answer": {"q0": "Blue", "q1": ["Logs", "Trace"]}},
        )
        _wait_idle(rec, sid, idx)
        rec.request("GET", f"/api/session/{sid}/form/{form_id}")

        # Part A2: question tool answered with custom free text.
        rec.note("phase", {"case": "question_tool_custom_free_text"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:question-custom] Ask with custom free text."},
        )
        ev2 = rec.wait_for_event(
            lambda e: e.get("type") == "form.created" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        form_id2 = ev2["data"]["form"]["id"]
        rec.request(
            "POST",
            f"/api/session/{sid}/form/{form_id2}/reply",
            body={"answer": {"q0": "My custom typed note"}},
        )
        _wait_idle(rec, sid, idx)

        # Part A3: question tool cancelled WITHOUT message.
        rec.note("phase", {"case": "question_tool_cancel_no_message"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:question-cancel] Ask then cancel."},
        )
        ev3 = rec.wait_for_event(
            lambda e: e.get("type") == "form.created" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        form_id3 = ev3["data"]["form"]["id"]
        rec.request("DELETE", f"/api/session/{sid}/form/{form_id3}")
        _wait_idle(rec, sid, idx)
        rec.request("GET", f"/api/session/{sid}/form/{form_id3}")

        # Part A4: question tool cancelled WITH message.
        rec.note("phase", {"case": "question_tool_cancel_with_message"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:question-cancel-msg] Ask then cancel with message."},
        )
        ev4 = rec.wait_for_event(
            lambda e: e.get("type") == "form.created" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        form_id4 = ev4["data"]["form"]["id"]
        rec.request("DELETE", f"/api/session/{sid}/form/{form_id4}?message=Skipped+by+user")
        _wait_idle(rec, sid, idx)

        # Part B: Direct typed form via POST /api/session/{id}/form covering
        # one choice, several choices, pure free text, and boolean yes/no!
        rec.note("phase", {"case": "direct_typed_form_reply"})
        st_f, res_f = rec.request(
            "POST",
            f"/api/session/{sid}/form",
            body={
                "title": "Typed Form",
                "fields": [
                    {
                        "key": "one",
                        "title": "One Choice",
                        "type": "string",
                        "required": True,
                        "custom": False,
                        "options": [
                            {"value": "opt_a", "label": "Option A"},
                            {"value": "opt_b", "label": "Option B"},
                        ],
                    },
                    {
                        "key": "many",
                        "title": "Several Choices",
                        "type": "multiselect",
                        "options": [
                            {"value": "m1", "label": "Item 1"},
                            {"value": "m2", "label": "Item 2"},
                            {"value": "m3", "label": "Item 3"},
                        ],
                    },
                    {
                        "key": "free",
                        "title": "Free Text",
                        "type": "string",
                        "placeholder": "Type here",
                    },
                    {
                        "key": "yesno",
                        "title": "Yes or No",
                        "type": "boolean",
                        "default": False,
                    },
                ],
            },
        )
        if st_f == 200 and isinstance(res_f, dict) and isinstance(res_f.get("data"), dict):
            tf_id = res_f["data"]["id"]
            rec.request("GET", f"/api/session/{sid}/form")
            rec.request("GET", f"/api/session/{sid}/form/{tf_id}")
            rec.request(
                "POST",
                f"/api/session/{sid}/form/{tf_id}/reply",
                body={"answer": {"one": "opt_a", "many": ["m1", "m3"], "free": "Hello text", "yesno": True}},
            )
            rec.request("GET", f"/api/session/{sid}/form/{tf_id}")
            # Duplicate reply to settled form -> expect 409.
            rec.request(
                "POST",
                f"/api/session/{sid}/form/{tf_id}/reply",
                body={"answer": {"one": "opt_b", "many": [], "free": "x", "yesno": False}},
            )

        rec.note("phase", {"case": "direct_typed_form_cancel"})
        st_f2, res_f2 = rec.request(
            "POST",
            f"/api/session/{sid}/form",
            body={
                "title": "Confirm Cancel",
                "fields": [{"key": "ok", "title": "Confirm?", "type": "boolean"}],
            },
        )
        if st_f2 == 200 and isinstance(res_f2, dict) and isinstance(res_f2.get("data"), dict):
            tf_id2 = res_f2["data"]["id"]
            rec.request("DELETE", f"/api/session/{sid}/form/{tf_id2}?message=User+cancelled")
            rec.request("GET", f"/api/session/{sid}/form/{tf_id2}")

        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_06_model_and_agent(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    loc_q = _loc_query(isolated.workspace)
    _, agents_res = rec.request("GET", f"/api/agent?{loc_q}")
    agents = (agents_res or {}).get("data") or []
    selectable = [a["id"] for a in agents if a.get("mode") != "subagent" and not a.get("hidden")]

    rec.open_sse()
    try:
        _, _, sid = _create_session(rec, isolated.workspace, session_id=_new_ses_id())
        rec.request("GET", f"/api/session/{sid}")

        # Switch model to stub/stub-beta.
        rec.request(
            "POST",
            f"/api/session/{sid}/model",
            body={"model": {"providerID": "stub", "id": "stub-beta"}},
        )
        rec.request("GET", f"/api/session/{sid}")
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:plain] Confirm model stub-beta."},
        )
        _wait_idle(rec, sid, idx)

        # Switch agent to another selectable primary/all agent (e.g. "plan").
        target_agent = next((a for a in selectable if a != "build"), selectable[0] if selectable else "plan")
        rec.request("POST", f"/api/session/{sid}/agent", body={"agent": target_agent})
        rec.request("GET", f"/api/session/{sid}")
        idx2 = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:plain] Confirm switched agent."},
        )
        _wait_idle(rec, sid, idx2)
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_07_stop_interrupt(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "*", "resource": "*", "effect": "allow"}],
        )

        # Part A: Stop during a streamed answer.
        rec.note("phase", {"case": "stop_during_answer"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:slow-answer] Stream slowly for stop test."},
        )
        rec.wait_for_event(
            lambda e: e.get("type") == "session.text.delta" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        rec.request("GET", "/api/session/active")
        rec.request("POST", f"/api/session/{sid}/interrupt?resume=false")
        _wait_idle(rec, sid, idx)
        rec.request("GET", "/api/session/active")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")

        # Part B: Stop during a running tool.
        rec.note("phase", {"case": "stop_during_tool"})
        idx2 = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:slow-tool] Run a long shell command."},
        )
        rec.wait_for_event(
            lambda e: e.get("type") == "session.tool.called" and _ev_session_id(e) == sid,
            start_index=idx2,
        )
        time.sleep(0.4)
        rec.request("POST", f"/api/session/{sid}/interrupt?resume=false")
        _wait_idle(rec, sid, idx2)
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_08_inbox_steer_and_queue(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        _, _, sid = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[{"action": "*", "resource": "*", "effect": "allow"}],
        )

        # Prompt 1: starts a 1.8s tool call in step 1, then step 2 will answer.
        idx = rec.sse_count()
        m1 = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": m1, "text": "[SCENARIO:slow-tool-then-answer] Prompt 1 starts a tool."},
        )
        rec.wait_for_event(
            lambda e: e.get("type") == "session.tool.called" and _ev_session_id(e) == sid,
            start_index=idx,
        )

        # While step 1's tool is running, send Prompt 2 (default delivery = steer) and Prompt 3 (delivery = queue).
        m2 = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": m2, "text": "[SCENARIO:steer-prompt] Prompt 2 default delivery."},
        )
        m3 = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": m3, "text": "[SCENARIO:queue-prompt] Prompt 3 queued delivery.", "delivery": "queue"},
        )
        rec.request("GET", f"/api/session/{sid}/inbox")
        rec.request("GET", "/api/session/active")

        # Wait until Prompt 3 is delivered and the session finishes going idle after it!
        rec.wait_for_event(
            lambda e: e.get("type") == "session.inbox.delivered"
            and _ev_session_id(e) == sid
            and (e.get("data") or {}).get("inboxID") == m3,
            start_index=idx,
            timeout_s=25.0,
        )
        idx_after_m3 = rec.sse_count()
        _wait_idle(rec, sid, idx_after_m3, timeout_s=20.0)
        rec.request("GET", f"/api/session/{sid}/inbox")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_09_same_message_id_retry(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    rec.open_sse()
    try:
        _, _, sid_a = _create_session(rec, isolated.workspace, session_id=_new_ses_id())
        _, _, sid_b = _create_session(rec, isolated.workspace, session_id=_new_ses_id())

        # Case A: Same ID sent again while waiting in inbox.
        rec.note("phase", {"case": "while_waiting_in_inbox"})
        msg_a = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={
                "id": msg_a,
                "text": "[SCENARIO:plain] Prompt A waiting in inbox.",
                "delivery": "queue",
                "resume": False,
            },
        )
        rec.request("GET", f"/api/session/{sid_a}/inbox")
        # Resend same ID while waiting, still resume: false.
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={
                "id": msg_a,
                "text": "[SCENARIO:plain] Prompt A waiting in inbox.",
                "delivery": "queue",
                "resume": False,
            },
        )
        rec.request("GET", f"/api/session/{sid_a}/inbox")

        # Resend same ID while waiting, now with default resume (should wake execution!).
        rec.note("phase", {"case": "same_id_while_waiting_wakes_execution"})
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={"id": msg_a, "text": "[SCENARIO:plain] Prompt A waiting in inbox.", "delivery": "queue"},
        )
        _wait_idle(rec, sid_a, idx)

        # Case B: Same ID sent again after delivery.
        rec.note("phase", {"case": "after_delivery"})
        rec.request("GET", f"/api/session/{sid_a}/message/{msg_a}")
        rec.request("GET", f"/api/session/{sid_a}/inbox")
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={"id": msg_a, "text": "[SCENARIO:plain] Prompt A waiting in inbox."},
        )
        time.sleep(0.5)
        rec.request("GET", f"/api/session/{sid_a}/inbox")
        rec.request("GET", "/api/session/active")

        # Case C: Same ID sent again after it was cancelled from the inbox.
        rec.note("phase", {"case": "after_cancelled_from_inbox"})
        msg_b = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={
                "id": msg_b,
                "text": "[SCENARIO:plain] Prompt B to cancel.",
                "delivery": "queue",
                "resume": False,
            },
        )
        rec.request("DELETE", f"/api/session/{sid_a}/inbox/{msg_b}")
        rec.request("GET", f"/api/session/{sid_a}/inbox")
        rec.request("GET", f"/api/experimental/session/{sid_a}/log?follow=false")
        # Resend the cancelled ID (with resume: false so we clearly see resurrection in inbox!).
        rec.request(
            "POST",
            f"/api/session/{sid_a}/prompt",
            body={
                "id": msg_b,
                "text": "[SCENARIO:plain] Prompt B to cancel.",
                "delivery": "queue",
                "resume": False,
            },
        )
        rec.request("GET", f"/api/session/{sid_a}/inbox")

        # Case D: Reusing msg_a in another session -> 409 Conflict.
        rec.note("phase", {"case": "cross_session_conflict"})
        rec.request(
            "POST",
            f"/api/session/{sid_b}/prompt",
            body={"id": msg_a, "text": "[SCENARIO:plain] Reused in session B."},
        )
        rec.request("GET", f"/api/session/{sid_a}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_10_sse_reconnect_and_midstream_snapshot(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    stream1 = rec.open_sse(stream_id=1)
    try:
        _, _, sid = _create_session(rec, isolated.workspace, session_id=_new_ses_id())
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": _new_msg_id(), "text": "[SCENARIO:slow-answer-medium] Stream 12 chunks."},
        )

        # Wait until 3 text deltas arrive on stream 1.
        deltas_seen = 0
        cursor = idx
        while deltas_seen < 3:
            rec.wait_for_event(
                lambda e: e.get("type") == "session.text.delta" and _ev_session_id(e) == sid,
                start_index=cursor,
            )
            deltas_seen += 1
            cursor = rec.sse_count()

        # Cut stream 1 mid-answer!
        rec.note("sse_cut", {"stream": 1, "deltas_seen": deltas_seen})
        stream1.close()

        # Take mid-stream snapshot while answer is still streaming!
        rec.note("midstream_snapshot")
        rec.request("GET", "/api/session/active")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")

        # Reopen stream 2 and collect remaining events until idle.
        rec.note("sse_reopen", {"stream": 2})
        idx2 = rec.sse_count()
        rec.open_sse(stream_id=2)
        _wait_idle(rec, sid, idx2, timeout_s=20.0)

        # Final snapshot.
        rec.note("final_snapshot")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()


def scenario_11_crash_and_restart(
    binary: Path,
    stub_base_url: str,
    extra_flags: str | None = None,
) -> tuple[ScenarioRecorder, IsolatedRoot, list[int]]:
    """Runs on its own isolated root/DB so hard-killing the server never affects other scenarios."""
    isolated = IsolatedRoot.create(stub_base_url)
    pids: list[int] = []
    srv1 = IsolatedServer(binary=binary, isolated=isolated, extra_flags=extra_flags)
    proof1 = srv1.start()
    pids.append(proof1.child_pid)

    rec = ScenarioRecorder(srv1.base_url, isolated.password)
    srv2: IsolatedServer | None = None
    try:
        stream1 = rec.open_sse(stream_id=1)
        _, _, sid = _create_session(rec, isolated.workspace, session_id=_new_ses_id())
        idx = rec.sse_count()
        m1 = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": m1, "text": "[SCENARIO:slow-answer] Long answer to be killed mid-turn."},
        )
        rec.wait_for_event(
            lambda e: e.get("type") == "session.text.delta" and _ev_session_id(e) == sid,
            start_index=idx,
        )
        # Enqueue a waiting queued prompt while the turn runs.
        m2 = _new_msg_id()
        rec.request(
            "POST",
            f"/api/session/{sid}/prompt",
            body={"id": m2, "text": "[SCENARIO:queue-prompt] Queued before crash.", "delivery": "queue"},
        )
        rec.request("GET", "/api/session/active")
        rec.request("GET", f"/api/session/{sid}/inbox")

        # Hard-kill ONLY our child server process!
        rec.note("server_hard_kill", {"pid": proof1.child_pid})
        stream1.close()
        srv1.kill_hard()
        rec.close_all_sse()

        # Restart a fresh server on the exact same OPENCODE_DB and temp root.
        srv2 = IsolatedServer(binary=binary, isolated=isolated, extra_flags=extra_flags)
        proof2 = srv2.start()
        pids.append(proof2.child_pid)
        rec.update_endpoint(srv2.base_url)
        rec.note("server_restarted", {"pid": proof2.child_pid})

        rec.open_sse(stream_id=2)
        rec.request("GET", "/api/info")
        rec.request("GET", "/api/session/active")
        rec.request("GET", f"/api/session/{sid}")
        rec.request("GET", f"/api/session/{sid}/inbox")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
        rec.request("GET", f"/api/experimental/session/{sid}/log?follow=false")

        # Observe for 3 seconds whether the turn or waiting prompt resumes on its own.
        rec.note("wait_for_auto_resume", {"seconds": 3})
        time.sleep(3.0)
        rec.request("GET", "/api/session/active")
        rec.request("GET", f"/api/session/{sid}/inbox")
        rec.request("GET", f"/api/session/{sid}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()
        srv1.stop()
        if srv2 is not None:
            srv2.stop()
    return rec, isolated, pids


def scenario_12_subagent(rec: ScenarioRecorder, isolated: IsolatedRoot) -> None:
    loc_q = _loc_query(isolated.workspace)
    _, agents_res = rec.request("GET", f"/api/agent?{loc_q}")
    agents = (agents_res or {}).get("data") or []
    subagents = [a["id"] for a in agents if a.get("mode") != "primary" and not a.get("hidden")]
    chosen_sub = "general" if "general" in subagents else (subagents[0] if subagents else "general")

    rec.open_sse()
    try:
        _, _, parent_id = _create_session(
            rec,
            isolated.workspace,
            session_id=_new_ses_id(),
            permissions=[
                {"action": "subagent", "resource": "*", "effect": "allow"},
                {"action": "shell", "resource": "*", "effect": "ask"},
            ],
        )
        idx = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{parent_id}/prompt",
            body={"id": _new_msg_id(), "text": f"[SCENARIO:subagent:{chosen_sub}] Spawn a subagent."},
        )

        # Wait for child session creation.
        child_created = rec.wait_for_event(
            lambda e: e.get("type") == "session.created"
            and isinstance(e.get("data"), dict)
            and e["data"].get("parentID") == parent_id,
            start_index=idx,
            timeout_s=25.0,
        )
        child_id = child_created["data"]["sessionID"]

        # Wait for child permission request.
        child_perm = rec.wait_for_event(
            lambda e: e.get("type") == "permission.asked" and _ev_session_id(e) == child_id,
            start_index=idx,
            timeout_s=25.0,
        )
        child_req_id = child_perm["data"]["id"]

        rec.request("GET", f"/api/session?parentID={parent_id}")
        rec.request("GET", f"/api/session/{child_id}/permission")
        rec.request("GET", f"/api/permission/request?{loc_q}")

        # Approve child permission once.
        idx_reply = rec.sse_count()
        rec.request(
            "POST",
            f"/api/session/{child_id}/permission/{child_req_id}/reply",
            body={"decision": "once"},
        )

        # Wait for child to finish AND parent to finish processing the background-result!
        _wait_idle(rec, child_id, idx_reply, timeout_s=25.0)
        # Wait for parent to receive the subagent background result and finish its turn.
        # Note: the parent's followup step may start immediately when the child finishes (even before _wait_idle returns),
        # so search from idx_reply for the parent's terminal event after a new parent step.
        try:
            rec.wait_for_event(
                lambda e: e.get("type") == "session.inbox.enqueued"
                and _ev_session_id(e) == parent_id
                and (e.get("data") or {}).get("item", {}).get("type") == "synthetic",
                start_index=idx_reply,
                timeout_s=10.0,
            )
            _wait_idle(rec, parent_id, idx_reply, timeout_s=20.0)
        except TimeoutError:
            rec.note("parent_followup_timeout")

        rec.request("GET", f"/api/session/{parent_id}/message?order=desc&limit=100")
        rec.request("GET", f"/api/session/{child_id}/message?order=desc&limit=100")
    finally:
        rec.close_all_sse()
