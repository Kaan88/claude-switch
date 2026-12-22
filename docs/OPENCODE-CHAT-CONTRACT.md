# OpenCode HTTP/SSE Contract (Stage 0 Recordings)

Recorded against two isolated OpenCode server binaries using the harness and local OpenAI-compatible
stub in `tools/opencode-record/`:

- **`2.5.1`**: `crates/opencode/tests/fixtures/2.5.1/*.jsonl`
- **`0.0.0-dev-1441`**: `crates/opencode/tests/fixtures/0.0.0-dev-1441/*.jsonl`

Later recordings lie beside them and are not described here: `2.5.1/paste.jsonl`, `2.5.1/pictures.jsonl` and
`2.6.3/child-effort.jsonl` (a child session's model and effort).

Every statement below comes directly from the recordings of those two builds, unless it says otherwise. Paths, ports, PIDs,
hostnames, passwords, and dynamic IDs (`ses_`, `msg_`, `per_`, `psv_`, `frm_`, `call_`, `evt_`,
`cm_`, `sh_`, `uuid_`, `hash_`) are consistently normalized within each file.

---

## Per-scenario observations

### 1. Info, location, agents, models, auth (`01-info-and-auth.jsonl`)
- `GET /api/info` without credentials or with a wrong password returns `401` with
  `{"_tag":"UnauthorizedError","message":"Authentication required"}`.
- `GET /api/info` with Basic auth (`opencode:<password>`) returns `200` top-level JSON (no `data`
  envelope): `version`, `pid`, `hostname`, `urls`, `paths.tmp`, `capabilities: {"persistentPty": true}`.
- `GET /api/location?location[directory]=<WORKSPACE>` returns `200` top-level
  `{directory, project: {id, directory, canonical}}` (no `data` envelope).
- `GET /api/agent?location[directory]=…` returns `{location, data: […]}` with 7 built-in agents:
  selectable primary `build`, `plan`; subagents `general`, `explore`; hidden primary `compaction`,
  `title`, `summary`.
- `GET /api/model?location[directory]=…` returns `{location, data: […]}` containing our two stub
  models (`stub/stub-alpha`, `stub/stub-beta` with `variants: ["low","medium","high"]`);
  `GET /api/model/default` returns `{location, data: <model>}`.
- `GET /api/session/active` returns `{"data": {}}` when idle.
- `GET /api/experimental/flag?location[directory]=…` returns UI flag booleans (`full_codemode: false`
  on `2.5.1`; `full_codemode: true` on `0.0.0-dev-1441`).

### 2. Session creation, streamed reasoning + text, error (`02-session-stream-and-error.jsonl`)
- `POST /api/session` with a client-made `id` (`ses_001`) returns `200 {data: Session.Info}` and
  emits `session.created` (`durable.seq: 0`). Repeating `POST /api/session` with the same `id`
  returns `200` with the unchanged session and emits no second `session.created`.
- `POST /api/session/{id}/prompt` with a client-made `msg_001` returns `200 {data: {id, sessionID,
  time, type: "user", payload, delivery: "steer"}}`.
- Live SSE sequence for a reasoning + text turn:
  `session.inbox.enqueued` → `session.execution.started` → `session.instructions.updated` →
  `session.inbox.delivered` → `session.step.started` (`assistantMessageID: "msg_002"`) →
  `session.step.first-token` → `session.reasoning.started` (`ordinal: 0`, `native.reasoningField`) →
  `session.reasoning.delta` (×2) → `session.text.started` (`ordinal: 0`) → `session.text.delta` (×3) →
  `session.usage.updated` → `session.renamed` → `session.reasoning.ended` (full text) →
  `session.text.ended` (full text) → `session.step.streamed` → `session.step.ended` (`finish: "stop"`) →
  `session.usage.updated` → `session.execution.succeeded`.
- No `session.idle` event is emitted on `/api/event`. Instead, `GET /api/session/{id}/message?order=desc&limit=100`
  contains a trailing message record `{"id": "msg_003", "type": "idle", "outcome": "succeeded"}`,
  followed in descending order by the `assistant` message (with `content: [{type:"reasoning",…}, {type:"text",…}]`)
  and the `user` message (`id: "msg_001"`).
- On a non-retryable provider HTTP 400 (`[SCENARIO:error]`): SSE emits `session.step.started` →
  `session.step.failed` (`error.type: "provider.invalid-request"`, `status: 400`) →
  `session.execution.failed`; the snapshot adds an assistant message (`finish: "error"`, `content: []`,
  `error`) and an `idle` message (`outcome: "failed"`, `error`).

### 3. Direct tools and Code Mode `execute` (`03a-tools-direct.jsonl`, `03b-tools-codemode.jsonl`)
- **Direct tools** (`03a-tools-direct.jsonl`; default on `2.5.1`, `OPENCODE_FLAGS=-full_codemode` on `0.0.0-dev-1441`):
  - Each tool call emits `session.tool.input.started` (`id`, `name`) → `session.tool.input.ended` (`text`) →
    `session.tool.called` (`input`, `executed: false`) → `session.step.streamed`. Neither build emitted
    `session.tool.input.delta` even with chunked tool arguments.
  - `shell` additionally emits `shell.created` (`info.id: "sh_001"`), `session.tool.progress`
    (`metadata: {"shellID": "sh_001"}`), `shell.exited` (`exit: 0`), `session.tool.success`
    (`metadata: {status: "completed", truncated: false, exit: 0}`), and `experimental.job.updated`.
  - `read` emits `session.tool.success` with line-numbered text and `metadata: {truncated: false}`.
  - `edit` emits `session.tool.success` with `metadata.files[]` (`file`, `patch`, `status: "modified"`,
    `additions`, `deletions`).
- **Code Mode `execute`** (`03b-tools-codemode.jsonl`; `OPENCODE_FLAGS=full_codemode` on `2.5.1`, default on `0.0.0-dev-1441`):
  - After `session.tool.called` (`name: "execute"`, `input: {code}`), the server emits:
    1. `session.tool.progress` with `data.metadata: {"background": true}` (no `toolCalls` yet).
    2. `session.tool.durable` with `data.data: {"runID": "cm_001"}`.
    3. Subsequent `session.tool.progress` frames with replacement arrays at **`data.metadata.toolCalls[]`**
       (plus `"background": true`), showing each inner call transitioning `running` → `completed`
       (`[{tool: "read", status: "running", input}, …]`, then `[{tool: "read", status: "completed", …}, {tool: "shell", status: "running", …}]`, etc.).
    4. Inner shell execution still emits top-level `shell.created` / `shell.exited` / `experimental.job.updated`
       whose `metadata.callID` points to the outer `execute` `call_001`.
    5. `session.tool.success` carries the final **`data.metadata.toolCalls[]`** (all three inner calls
       `read`, `shell`, `edit` with `status: "completed"`, `input`, optional per-call `metadata`) plus
       `data.metadata.files[]` for the inner edit patch, and `content: [{type: "text", text: "<JSON return>"}]`.
    6. In `GET /api/session/{id}/message`, the tool part has `state.status: "completed"` and the same
       **`state.metadata.toolCalls[]`** and `state.metadata.files[]`.

### 4. Permissions: `once`, `always`, `reject` (`04-permissions.jsonl`)
- With session rule `{"action": "shell", "resource": "*", "effect": "ask"}`:
  - `permission.asked` carries `{id: "per_001", sessionID, action: "shell", resources: ["echo perm-once"], save: ["echo *"], source: {type: "tool", messageID, id: "call_001"}}`.
  - `GET /api/session/{id}/permission` and `GET /api/session/{id}/permission/{reqID}` return the same request shape under `data`.
  - `POST /api/session/{id}/permission/{reqID}/reply` returns `204` and emits `permission.replied` (`{sessionID, requestID, reply}`).
- **`once`**: runs the single tool call (`call_001`).
- **`always`**: runs `call_002` AND saves project rule `action: "shell", resource: "echo *"` (visible in
  `GET /api/permission/saved` with `id: "psv_001"`); the immediate second `echo perm-always` (`call_003`)
  runs without asking again. `DELETE /api/permission/saved/psv_001` returns `204`.
- **`reject` (with vs without `message`) — build-dependent when `full_codemode` differs**:
  - On **`2.5.1`** (direct `shell`):
    - `{"decision": "reject", "message": "Denied by user"}` → `session.tool.failed` (`error: {type: "permission.rejected", message: "Denied by user"}`), model continues and ends with `session.execution.succeeded`.
    - `{"decision": "reject"}` (no message) → `session.tool.failed` (`error: {type: "aborted", message: "The user declined this tool call"}`), `session.step.failed` (`aborted`), and turn halts with `session.execution.interrupted` (`reason: "user"`).
  - On **`0.0.0-dev-1441`** (`full_codemode: true`, `shell` inside `execute`):
    - **Both** `reject` with message and `reject` without message settle the outer `execute` tool via
      `session.tool.success` with `metadata.error: true`, `metadata.toolCalls: [{tool: "shell", status: "error", input}]`,
      and the error string (`Error: Denied by user` or `Error: Permission.DeclinedError`) in `content[0].text`.
      The turn continues to `session.execution.succeeded` in both cases.

### 5. Questions and typed forms (`05-forms-and-questions.jsonl`)
- **Via `question` tool (Part A, identical on both builds)**:
  - Calling `question` emits `form.created` with `data.form`: `{id: "frm_001", sessionID, title: "Questions", metadata: {kind: "question", tool: {messageID, id}}, fields: […]}`.
  - Single-choice questions become `type: "string"` with `options[]` and `custom: true`; multi-choice
    questions become `type: "multiselect"` with `options[]` and `custom: true`; keys are `"q0"`, `"q1"`, …
  - `GET /api/session/{id}/form` lists pending forms (`data[]`); `GET /api/session/{id}/form/{formID}`
    returns `data` with `state: {status: "pending" | "answered" | "cancelled", …}`.
  - `POST /api/session/{id}/form/{formID}/reply` with `{"answer": {"q0": "Blue", "q1": ["Logs", "Trace"]}}`
    or a custom free-text string (`{"answer": {"q0": "My custom typed note"}}`) returns `204`, emits
    `form.replied`, and completes the `question` tool (`session.tool.success`).
  - `DELETE /api/session/{id}/form/{formID}` (no `message`) returns `204`, emits `form.cancelled`,
    fails the tool with `error: {type: "aborted", message: "The user dismissed this question"}`, and
    halts the turn with `session.execution.interrupted` (`reason: "user"`).
  - `DELETE /api/session/{id}/form/{formID}?message=Skipped+by+user` returns `204`, emits `form.cancelled`,
    fails the tool with `error: {type: "tool.execution", message: "Skipped by user"}`, and lets the
    model continue to `session.execution.succeeded`.
- **Direct typed forms via `POST /api/session/{id}/form` (Part B, identical on both builds)**:
  - Accepted a 4-field form containing `string` with `options` (`custom: false`), `multiselect`,
    optionless `string` (free text), and `boolean` (yes/no).
  - Replied with typed JSON `{"one": "opt_a", "many": ["m1", "m3"], "free": "Hello text", "yesno": true}`
    → `204`, `form.replied`; detail endpoint reports `state.status: "answered"`.
  - Replying again to the settled form returns `409` (`{"_tag":"FormAlreadySettledError","id":"frm_005",…}`).
  - Cancelling a `boolean` form via `DELETE …?message=User+cancelled` returns `204`, emits
    `form.cancelled`, and detail reports `state: {"status": "cancelled", "message": "User cancelled"}`.

### 6. Model and agent change (`06-model-and-agent.jsonl`)
- `POST /api/session/{id}/model` with `{"model": {"providerID": "stub", "id": "stub-beta"}}` returns
  `204` and emits `session.model.selected` (`{sessionID, model, previous}`); `GET /api/session/{id}`
  shows `model.id: "stub-beta"` (`variant: "default"`), and the next `session.step.started` uses `stub/stub-beta`.
- `POST /api/session/{id}/agent` with `{"agent": "plan"}` returns `204` and emits
  `session.agent.selected` (`{sessionID, agent: "plan"}`); `GET /api/session/{id}` shows `agent: "plan"`,
  and the next `session.step.started` uses `agent: "plan"`.

### 7. Stop / interrupt (`07-stop-interrupt.jsonl`)
- **During a streamed answer**: while `GET /api/session/active` shows `{ses_001: {type: "running"}}`,
  `POST /api/session/{id}/interrupt?resume=false` returns `200 {"interrupted": true}` (top-level, no
  `data` envelope), emits `session.text.ended` (preserving partial `"chunk-01 "`), `session.step.failed`
  (`error: {type: "aborted", message: "Step interrupted"}`), and `session.execution.interrupted`
  (`reason: "user"`). Subsequent `GET /api/session/active` is `{}`; message snapshot holds the partial
  text on the failed assistant message and an `idle` message (`outcome: "interrupted"`).
- **During a running tool**: `POST /api/session/{id}/interrupt?resume=false` returns `200 {"interrupted": true}`
  and ends with `session.step.failed` (`aborted`) + `session.execution.interrupted` (`reason: "user"`).
  - On `2.5.1` (direct `shell`), `session.tool.failed` has `error.type: "tool.execution"` with partial output + `"Command interrupted…"`.
  - On `0.0.0-dev-1441` (Code Mode `execute`), `session.tool.failed` has `error.type: "aborted"`,
    `error.message: "Tool execution interrupted"`, and `metadata.toolCalls: [{tool: "shell", status: "interrupted", …}]`.

- **With messages waiting in the inbox** (checked live on `2.5.1`, 2026-12-17, `live_04` and `live_27`;
  not recorded as a fixture): after `interrupt?resume=false` the run ends and the waiting messages stay
  in `GET /inbox`, not delivered, for as long as was watched (10 s), until the next prompt, which goes
  in after them. `interrupt?resume=true` ends the step the same way (`session.execution.interrupted`)
  and then starts a new run (`session.execution.started`) that delivers every waiting message once, in
  order, about 250 ms after the call; `GET /inbox` is then `[]` and each message is in the history once.
  On an idle session `interrupt?resume=true` answers `200 {"interrupted": false}` and, when messages
  wait, starts a run that delivers each once, in order (about 40 ms); with an empty inbox it starts
  nothing (no new run, no new history row). When a step fails at the provider (the stub's
  `slow-error`, HTTP 400 after 2 s) with a message waiting, OpenCode delivers it and goes on by
  itself; nothing is left in the inbox.

### 8. Second and third prompts while a turn runs (`08-inbox-steer-and-queue.jsonl`)
- While Prompt 1 (`msg_001`) is running a ~1.8s tool in step 1 (`msg_002`):
  - Prompt 2 (`msg_003`, omitted `delivery`) is accepted as `delivery: "steer"` (`session.inbox.enqueued`).
  - Prompt 3 (`msg_004`, `delivery: "queue"`) is accepted as `delivery: "queue"` (`session.inbox.enqueued`).
  - `GET /api/session/{id}/inbox` returns both in arrival order: `[msg_003 (steer), msg_004 (queue)]`.
- Delivery order and timing:
  1. As soon as step 1's tool finishes (`session.tool.success`), **`msg_003` (`steer`) is delivered
     immediately** (`session.inbox.delivered`) *before* step 2 (`msg_005`) starts — steering the
     running execution without waiting for it to finish.
  2. Only after step 2 finishes (`finish: "stop"`) is **`msg_004` (`queue`) delivered**
     (`session.inbox.delivered`), triggering step 3 (`msg_006`), followed by a single
     `session.execution.succeeded` for the whole run and empty `GET /inbox` (`[]`).

### 9. Same message ID sent again (`09-same-message-id-retry.jsonl`)
- **While waiting in inbox** (`msg_001`, `delivery: "queue"`, `resume: false`):
  - Resending `msg_001` with `resume: false` returns `200` with the original inbox item (same `time.created`),
    no duplicate inbox row, and no new `session.inbox.enqueued`.
  - Resending `msg_001` with default `resume` (omitted) returns `200` with the original item AND wakes
    execution (`session.execution.started` → `session.inbox.delivered` → `session.execution.succeeded`).
- **After delivery** (`msg_001` in `GET /message/msg_001`, not in `GET /inbox`):
  - Resending `msg_001` with default `resume` returns `200` (notably with `delivery: "steer"` even
    though it was originally `"queue"`), adds no duplicate message, **but still emits a no-op
    `session.execution.started` → `session.execution.succeeded` cycle**.
- **After cancelled from inbox** (`msg_003` enqueued with `resume: false`, then `DELETE /inbox/msg_003` → `204` + `session.inbox.cancelled`):
  - `GET /api/experimental/session/{id}/log?follow=false` returns `200` with ONLY
    `{"type": "log.synced", "aggregateID": "ses_001", "seq": 17}` (no historical `inbox.cancelled` event).
  - Resending `msg_003` returns `200`, emits a **new** `session.inbox.enqueued` (new `time.created`),
    and **resurrects `msg_003` in `GET /inbox`**.
- **Across sessions**: sending `msg_001` to a second session `ses_002` returns `409`
  `{"_tag": "ConflictError", "message": "Prompt message ID conflicts with an existing durable record: msg_001", "resource": "msg_001"}`.

### 10. SSE cut, mid-stream snapshot, and reopen (`10-sse-reconnect-and-midstream-snapshot.jsonl`)
- Stream 1 receives `session.text.started` and deltas `"part-01 "`, `"part-02 "`, `"part-03 "`, then
  is closed mid-answer.
- Mid-stream `GET /api/session/active` returns `{ses_001: {type: "running"}}` and
  `GET /api/session/{id}/message?order=desc&limit=100` **does hold the live partial text**
  (`"part-01 part-02 part-03 part-04 "`) on open assistant message `msg_002` (`time: {created, firstToken}`,
  no `streamed`, `completed`, or `finish` yet).
- Stream 2 opens (`server.connected` with new `stream` UUID) and receives subsequent offset-free
  deltas (`"part-05 "` … `"part-12 "` on `0.0.0-dev-1441`; `"part-06 "` … `"part-12 "` on `2.5.1`,
  demonstrating a real missed-delta gap during reconnect!), followed by `session.text.ended`
  carrying the **complete** accumulated text (`"part-01 … part-12 "`) and `session.execution.succeeded`.

### 11. Server killed mid-turn and restarted on same DB (`11-crash-and-restart.jsonl`)
- Before kill: `msg_002` had streamed `"chunk-01 "`, `msg_003` (`delivery: "queue"`) was in `GET /inbox`,
  and `GET /api/session/active` showed `{ses_001: {type: "running"}}`.
- After hard-killing the server process and starting a new server (`pid: 10002`) on the same `OPENCODE_DB`:
  - `GET /api/session/active` returns `{}` (idle in this process).
  - `GET /api/session/{id}` still retains a **stale `time.busy` timestamp** from before the crash.
  - `GET /api/session/{id}/message` shows the interrupted open assistant message `msg_002` (`time: {created, firstToken}`,
    no `completed`/`finish`, no `idle` message) with **empty `content: [{"type": "text", "text": ""}]`**
    (the streamed `"chunk-01 "` was volatile in memory and lost on crash).
  - `GET /api/session/{id}/inbox` still holds waiting prompt `msg_003` (`delivery: "queue"`).
  - `GET /api/experimental/session/{id}/log?follow=false` returns only `{"type": "log.synced", "aggregateID": "ses_001", "seq": 8}`.
  - Over 3 seconds after restart, **zero SSE events arrive and nothing resumes on its own**: `/active`
    stays `{}`, `msg_002` stays open/empty, and `msg_003` remains stuck in the inbox.

### 12. Subagent parent/child events and child permission (`12-subagent.jsonl`)
- Parent (`ses_001`) calls `subagent` (`agent: "general"`). The server emits `session.created` for
  child `ses_002` with `parentID: "ses_001"`, `session.tool.progress` (`{sessionID: "ses_002", status: "running"}`),
  and completes the parent's `subagent` tool immediately (`status: "running"`). Parent finishes its
  launch turn (`session.execution.succeeded`).
- Child (`ses_002`) inherits parent's `shell: ask` rule and emits `permission.asked` with
  `sessionID: "ses_002"`, `action: "shell"`, `resources: ["printf from-child"]`, `save: ["printf *"]`.
- `GET /api/session?parentID=ses_001` lists child `ses_002`; both `GET /api/session/ses_002/permission`
  and `GET /api/permission/request?location[directory]=…` list `per_001` with `sessionID: "ses_002"`.
- Replying `POST /api/session/ses_002/permission/per_001/reply` (`{"decision": "once"}`) returns `204`,
  emits `permission.replied` (`sessionID: "ses_002"`), and lets the child finish (`session.execution.succeeded`).
- On child completion, the server automatically enqueues a **`type: "synthetic"`** inbox item (`msg_007`)
  on parent `ses_001` containing `<background-result kind="subagent" sessionID="ses_002" state="completed" …>`
  (with `metadata: {source: "subagent", childID: "ses_002", agent: "General", state: "completed"}`),
  wakes `ses_001`, and completes the parent's follow-up turn. Child messages stay strictly in
  `GET /api/session/ses_002/message`.

---

## Differences between `2.5.1` and `0.0.0-dev-1441`

| Area | `2.5.1` | `0.0.0-dev-1441` | Fixture(s) |
|---|---|---|---|
| `/api/info` `version` | `"2.5.1"` | `"0.0.0-dev-1441"` (includes build suffix, not bare `"0.0.0-dev"`) | `01-info-and-auth.jsonl` |
| Default UI flags (`/api/experimental/flag`) | `full_codemode: false`, `mcp_apps: false`, `env_secrets: false` | `full_codemode: true`, `mcp_apps: true`, `env_secrets: false`, `sidebar_multi_select: true` | `01-info-and-auth.jsonl` |
| Default shell/read/edit execution | Direct tools (`shell`, `read`, `edit`) | Wrapped in Code Mode `execute` (`tools.shell`, `tools.read`, `tools.edit`), emitting `session.tool.durable` (`cm_001`) | `03a`/`03b`, `04`, `07`, `08`, `12` |
| Initial `session.instructions.updated` keys | 4 keys (`codemode`, `date`, `environment`, `skill-guidance`) | 6 keys (adds `core/codemode-agents`, `core/reference-guidance`) | `02-session-stream-and-error.jsonl` |
| Permission `reject` (with & without `message`) under default flags | Direct `shell` emits `session.tool.failed` (`permission.rejected` with message; `aborted` + `session.execution.interrupted` without message) | Inside `execute`, **both** cases emit `session.tool.success` with `metadata.error: true`, `metadata.toolCalls[0].status: "error"`, and turn continues to `session.execution.succeeded` | `04-permissions.jsonl` |
| Interrupt during a running tool under default flags | Direct `shell`: `session.tool.failed` with `error.type: "tool.execution"` and partial output message | Code Mode `execute`: `session.tool.failed` with `error.type: "aborted"`, `"Tool execution interrupted"`, and `metadata.toolCalls: [{tool: "shell", status: "interrupted", …}]` | `07-stop-interrupt.jsonl` |
| `explore` & `general` agent prompts/permissions | Shorter `explore` description; older permission list | Expanded `explore` description/system text and updated default permission rules | `01-info-and-auth.jsonl` |

All HTTP paths, status codes, auth errors, SSE frame envelopes, inbox steer/queue semantics, same-ID
retry/resurrection behavior, mid-stream snapshot overlay, crash/restart state, form APIs, and
subagent parent/child wiring behaved identically across both builds.

---

## Where the plan or source reading was wrong

1. **No `session.idle` SSE event** (`02`, `03a`, `03b`, `04`, `07`, `08`, `12`):
   `OPENCODE-CHAT-PLAN.md` §1 listed `session.idle` in the live SSE event table. Neither build ever
   emits `session.idle` on `/api/event`; turns end on SSE with `session.execution.succeeded`,
   `.failed`, or `.interrupted`, while `type: "idle"` exists only as a projected message in
   `GET /api/session/{id}/message`.
2. **`/api/experimental/session/{id}/log?follow=false` cannot recover cancelled prompts** (`09`, `11`):
   `OPENCODE-CHAT-PLAN.md` §1 and §4 planned to inspect historical events from the durable log to
   distinguish cancelled prompts from never-received prompts. On both real builds (default server
   `persist = false`), `GET /api/experimental/session/{id}/log?follow=false` returns **only**
   `{"type": "log.synced", "aggregateID": "…", "seq": N}` and zero historical event frames.
   `after=-1` is rejected with `400`. Clients must rely on `GET /message/{id}` and `GET /inbox`
   only, matching Decision 5 in `OPENCODE-CHAT.md`.
3. **Resending a delivered ID still wakes execution and reports `delivery: "steer"`** (`09`):
   Even when the original prompt had `delivery: "queue"`, resending the same `msg_` ID after
   delivery (without `resume: false`) returned `200` with `delivery: "steer"` and emitted a full
   empty `session.execution.started` → `session.execution.succeeded` cycle.
4. **Hard crash/restart does NOT auto-resume and leaves stale `time.busy`** (`11`):
   `OPENCODE-CHAT-PLAN.md` §4 treated post-restart recovery as potentially auto-resuming. After a
   hard kill and restart on the same DB, neither build resumed the interrupted turn or the queued
   inbox item, `GET /api/session/active` stayed `{}`, `GET /api/session/{id}` retained a stale
   `time.busy` (so `time.busy` MUST NOT be used to decide if a session is running — use
   `/api/session/active`), and the open assistant message persisted with empty text `""`.
5. **Code Mode swallows permission declines into `session.tool.success`** (`04` on `0.0.0-dev-1441`):
   Under `full_codemode: true`, even a hard `reject` (no message) inside `execute` produced
   `session.tool.success` with `metadata.error: true` rather than `session.tool.failed` /
   `session.execution.interrupted`. Tool cards for `execute` must inspect `metadata.error` and
   `metadata.toolCalls[].status`, not only `state.status == "error"`.
6. **Code Mode progress starts without `toolCalls`** (`03b`):
   The first `session.tool.progress` for `execute` carries only `{"background": true}`, followed by
   `session.tool.durable` (`{"runID": "cm_001"}`), before later `session.tool.progress` events carry
   `metadata.toolCalls[]`. Tool reducers must tolerate `metadata` without `toolCalls` and must not
   overwrite prior `toolCalls` with an empty list if a progress update omits `toolCalls`.
7. **`/api/info` version on dev build and extra fields** (`01`):
   The plan (§3) assumed dev builds report bare `"0.0.0-dev"`; `0.0.0-dev-1441` includes the build
   number. `/api/info` also returns top-level `hostname` and `capabilities.persistentPty`.
8. **Cold `/api/model` startup race** (observed during harness bring-up before `01-info-and-auth.jsonl`):
   Immediately after `opencode serve` prints its listening URL, `GET /api/model` can briefly return
   `data: []` and `GET /api/model/default` `data: null` until async location plugins finish loading
   configured providers (~100–500 ms later). Clients should refresh models on `provider.updated` /
   `model.updated` or retry briefly after a cold server start.

---

## What could not be caused (plainly)

- **Boolean (`yes/no`) and optionless free-text forms triggered by a model tool**: No built-in tool
  available to our stub emits `type: "boolean"` or an optionless `type: "string"` field (`question`
  always emits `string` or `multiselect` with `options` and `custom: true`). Those field types were
  therefore recorded via `POST /api/session/{id}/form` in `05-forms-and-questions.jsonl` (Part B)
  rather than via a tool call.
- **Graceful server handoff / `CodeMode` resume across restart**: Scenario 11 tested abrupt process
  kill (`TerminateProcess`), not a graceful shutdown/handoff. Whether a graceful handoff resumes a
  suspended `execute` run on restart is unrecorded.
- **Retryable provider errors (`session.retry.scheduled`)**: Scenario 02 used a non-retryable HTTP
  400 to record `session.step.failed` / `session.execution.failed` without multi-second backoff
  loops; `session.retry.scheduled` was not recorded.
- **Inbox delivery-mode mutation (`PATCH /api/session/{id}/inbox/{inboxID}`)**: `session.inbox.delivery.changed`
  was not exercised.
- **Tool input deltas (`session.tool.input.delta`)**: Even when the stub split tool-call JSON
  arguments across two SSE chunks, neither build emitted `session.tool.input.delta`.
- **Interactive terminal attachment (`--session`)**: Not tested, per Stage 0 isolation rule
  forbidding any `opencode` subcommand other than `serve`.
