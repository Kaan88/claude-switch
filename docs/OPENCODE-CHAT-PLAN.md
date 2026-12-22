> **Reference, kept on purpose (owner, 2026-12-16).** The full plan by GPT-6.3 Astra (high), against OpenCode `aca7662` and the API of 2.5.1. What is built is the trimmed version in [OPENCODE-CHAT.md](OPENCODE-CHAT.md); come back here when something cut there turns out to be needed. The chat is built and the setting is on by default today; where this plan and OPENCODE-CHAT.md differ, that file is right. `B` = `bins/claude-switch/src`, `C` = `crates/core/src`.

# Implementation plan — Native OpenCode chat in Claude Switch

**Branch:** `feature/opencode-native-chat`  
**Setting:** Settings → OpenCode → **Use native chat for new OpenCode tabs**, off by default (today **Use Switch's own chat for new OpenCode tabs**, on by default).

Build a separate native OpenCode chat pane backed by a small Rust HTTP client. Reuse Switch's transcript types, Markdown renderer, theme and shared toolkit. Keep the existing OpenCode terminal implementation available throughout development.

The difficult part is reliable session synchronization. Rendering a conversation is relatively straightforward. Recovering an interrupted stream, distinguishing queued messages from delivered ones, and handling another client changing the same session require explicit state machines.

## 1. Findings

References are relative to this repository. `B` means `bins/claude-switch/src`, `C` means `crates/core/src`. OpenCode references (`OC`) are relative to `packages/` at `aca7662`. The supplied `oc.json` describes the owner's 2.5.1 server.

**R** = read in source/spec. **A** = assumption, must be recorded against a running server before relying on it.

### Switch integration points

| Status | File and line | Finding |
|---|---|---|
| R | `docs/DESIGN.md:676–700,4744–4761` | OpenCode currently has terminal-only tabs, folder-based restoration and separate CLI service controls. |
| R | `B/newsession.rs:55–58,605–610`, `B/opencode_tab.rs:20–50,78–110` | The picker calls `open_opencode_tab(Fresh)`. Preserve `Prompt` for existing handovers and `Continue` for legacy restoration. Launch sanitizes the environment and removes `PWD`. |
| R | `B/tabs.rs:32–96,337–394,611`, `B/term.rs:148–164,192–218` | `Tab.opencode` stores the folder. `Term::empty` provides a tab without a process. `Term::spawn_launch` supports worker-side terminal creation. |
| R | `B/resume_tabs.rs:57–66,392–415,436–448,507–548,585–694,1885–1913` | OpenCode rows lack IDs and drafts. Only one tab per folder resumes with `--continue`. |
| R | `B/resume_tabs_offer.rs:59–67,113–134`, `B/resume_tabs_autosave.rs:222–242,519–545,698–737` | Cross-window merging also identifies OpenCode tabs by folder. Changing serialization alone is insufficient. |
| R | `B/view/model.rs:33,345–364,414–470,539,1050`, `B/view/mod.rs:87–122,612,679` | `Model` combines transcript items with Claude file discovery, a `Reader` worker, monitoring and agent state. `Pane` additionally owns Claude session identity and chat state. |
| R | `B/view/ui/rows.rs:333,934,1014,1086`, `B/view/ui/paint.rs:54`, `B/view/preview.rs:1300,1604` | Existing conversation layout and painting depend on `Model`. `Preview` is independently reusable for Markdown. |
| R | `C/transcript.rs:56–59,74–159`, `C/transcript/chat.rs:332–362,438–451` | Reuse `ItemId`, `Item`, `ItemKind`, `ToolState`, `ToolCard`. Claude's `Question` cannot represent the full OpenCode form schema. |
| R | `docs/JSON-MODE.md:1028–1085,1423`, `B/stream_tab.rs:242,647–670`, `B/view/chat/stream.rs:165,557,667`, `B/view/chat/question/stream_card.rs:192,400–406` | Useful patterns for worker wakes, sends, Stop and stale-card protection. Claude's protocol and process lifecycle are specific to Claude. |
| R | `C/bridge/log.rs:128–153,505–570,630` | Existing `run --format json` parser handles `text`, `reasoning`, `tool_use` and errors. Its `part.state` format differs from the server API. |
| R | `crates/opencode/src/lib.rs:14,57,78–112,141–152`, `B/opencode_status.rs:85–151` | Synchronous CLI helpers. Some probes can start a service. Keep them outside the chat transport. |
| R | `bins/claude-switch/Cargo.toml:11–18,25–35`, `B/usage_fetch/unix.rs:132–172`, `B/cc_update/own.rs:1001–1025` | Already using `ureq` 3.6, `serde_json`, `base64`, `getrandom`. Existing HTTP code demonstrates proxy disabling, redirects, deadlines and bounded reads. |

### HTTP contract

All paths below start with `/api`. `S` stands for `/session/{sessionID}`. JSON responses generally use a `data` envelope, with exceptions shown explicitly.

| Status | Operation | Fields and behavior |
|---|---|---|
| R | `GET /info` | Top-level `version`, `pid`, `urls`, `paths.tmp`, optional `capabilities`. |
| R | `GET /location?location[directory]=…` | Absolute directory, project `id`, `directory`, `canonical`. Encode the deep-object query correctly. |
| R | `POST /session` | `{id?,location:{directory},agent?,model?}` → `{data:Session.Info}`. A supplied existing ID returns the existing session unchanged. |
| R | `GET S` | `data.id`, `parentID?`, `projectID`, `location.directory`, `agent?`, `model?`, `time`, `outcome?`, `revert?`. |
| R | `GET S/message?order=desc&limit=100` | `{data:[…],cursor:{next?,previous?}}`. Follow opaque `cursor` without `order`. `GET S/message/{messageID}` returns one message. Inbox entries are excluded. |
| R | `POST S/prompt` | `{id:"msg_…",text,delivery?,resume?}` → `200 {data:{id,sessionID,type:"user",payload:{text,…},delivery,time}}`. Defaults to `steer` and waking execution. |
| R | `GET S/inbox` | `data[]` with `id`, `sessionID`, `type`, `payload`, `delivery` (`steer` or `queue`). |
| R | `GET /session/active` | `data` is a map keyed by session ID, values `{type:"running"}`. Describes this server process. |
| R | `POST S/interrupt?resume=false` | Top-level `{interrupted:boolean}`. Does not delete queued prompts. |
| R | `GET /agent`, `GET /model` | Same `location[directory]` query. Agents have `id,name,mode,hidden`; models have `id,modelID,providerID,name,enabled,type?,variants`. Default model list is chat models. |
| R | `POST S/agent`, `POST S/model` | `{agent:id}` or `{model:{providerID,id,variant?}}`; `204`. Effective from the next model call. |
| R | `GET S/permission`, `GET S/permission/{requestID}` | Request `id,sessionID,action,resources,save?,message?,metadata?,source?`. Tool source contains `messageID,id`. |
| R | `POST S/permission/{requestID}/reply` | `{decision:"once"|"always"|"reject",message?}` → `204`. |
| R | `GET S/form`, `GET S/form/{formID}` | Form `id,sessionID,title,metadata?,fields[]`; detail also has `state.status` (`pending`, `answered`, `cancelled`). |
| R | `POST S/form/{formID}/reply`, `DELETE S/form/{formID}` | `{answer:{fieldKey:typedValue,…}}` or cancel, optionally with `message` query. `204`; already settled can return `409`. |
| R | `GET /session?parentID=…` | Paginated children. Use only internally for pending-request recovery. |
| R | `GET /experimental/session/{sessionID}/log?follow=false` | Durable SSE history, optional exclusive `after` sequence, ending with `log.synced {aggregateID,seq?}`. Useful for ambiguous prompt recovery. |
| A | Both installed server builds | Verify readiness responses, exact selectable model IDs, pagination behavior, cancellation recovery, request validation and terminal attachment. |

Contract sources: supplied OpenAPI paths and component schemas, `OC/protocol/src/groups/session.ts:267,389,826–866`, `OC/server/src/handlers/session.ts:147–167,351–380,630–663,701–714`, `OC/core/src/session/session.ts:170–208`.

### Live events

**R:** `GET /api/event` returns `text/event-stream`. Frames are `data: <JSON>\n\n`, with a `server.connected` event carrying `data.stream` and 15-second comment heartbeats. Events contain `id,type,data`, usually `created`, optional `location`, and sometimes `durable:{aggregateID,seq,version}`. The stream is global and volatile.

| Status | Event types | Relevant `data` fields |
|---|---|---|
| R | `session.created`, `session.moved`, `session.deleted` | `sessionID`, creation `parentID?`, location and project where applicable |
| R | `session.agent.selected`, `session.model.selected` | `sessionID`, `agent` or `model` |
| R | `session.inbox.enqueued`, `.delivered`, `.cancelled`, `.delivery.changed` | `sessionID,inboxID`; enqueue also `item:{type,payload,delivery}`, change also `delivery` |
| R | `session.execution.started`, `.succeeded`, `.failed`, `.interrupted`, `session.idle` | `sessionID`, failure `error`, interruption `reason` |
| R | `session.step.started`, `.first-token`, `.streamed`, `.ended`, `.failed`, `session.retry.scheduled` | `sessionID,assistantMessageID`, start `agent,model,started`, end `finish`, failure `error`, retry `attempt,at,error` |
| R | `session.text.started`, `.delta`, `.ended`; corresponding `session.reasoning.*` | `sessionID,assistantMessageID,ordinal`, `delta` or final whole `text` |
| R | `session.tool.input.started`, `.delta`, `.ended` | `sessionID,assistantMessageID,id`, respectively `name`, `delta`, `text` |
| R | `session.tool.called`, `.durable`, `.progress`, `.success`, `.failed` | Same IDs; `input`, `data`, `metadata`, `content[]`, `error` as applicable |
| R | `permission.asked`, `permission.replied` | Request directly, or `sessionID,requestID,reply` |
| R | `form.created`, `form.replied`, `form.cancelled` | Creation nests the form under `form`; settlement has `sessionID,id`, reply also `answer` |
| A | Actual emission and ordering | Capture both builds. Do not depend on tool input deltas or on desktop compatibility events such as `session.prompted`, absent from the supplied event union. |

Sources: `OC/server/src/handlers/event.ts:12–30`, `event-feed.ts:43–45`, `OC/core/src/session/runner/publish-stream-event.ts:172–203,257–302`, supplied `V2Event`.

## 2. Architecture

**Choose a separate `OpenCodePane`.** Adding a second `Model::Source` would require disentangling Claude identity, transcript offsets, process state, file-derived links, monitors and actions throughout existing Chat. A small independent conversation layout costs some duplication but leaves Claude's tested behavior intact.

Add the following modules under `B`:

```text
opencode_chat/
  mod.rs          Hub, commands, updates, subscriptions
  service.rs      registration, authentication, compatibility
  http.rs         bounded ureq operations
  sse.rs          framing, heartbeat, reconnect
  wire.rs         minimal API DTOs
  session.rs      SessionState, reconciliation, reducer
  send.rs         Outbox, prompt lifecycle
  tools.rs        tool projection and Code Mode
  pending.rs      permissions and typed forms
view/opencode/
  mod.rs          OpenCodePane and input routing
  conversation.rs transcript layout and painting
  composer.rs     editor, Stop, model and agent
  requests.rs     permission and form controls
```

Keep these in the GUI package initially. `crates/opencode` remains the existing portable CLI library. No OpenCode or Rune dependencies. Implement the protocol independently. Preserve MIT notice and attribution for any copied source.

### Threading

- One lazily created `Hub` per application, shared across OpenCode chat tabs.
- One dedicated SSE reader per service generation. A coordinator owns per-session state. A small bounded HTTP worker pool performs snapshots and commands, reserving capacity for Stop and replies.
- Commands and updates carry `tab_id`, session ID, service generation and request generation. Discard obsolete results.
- Bounded queues. Coalesce adjacent deltas for the same block and replace superseded progress updates. Overflow forces resynchronization.
- Publish immutable row changes at most once per frame. Wake through the existing application proxy, using a dedicated `Msg::OpenCode`. Never wait for network, disk, process startup or thread joins on the window thread. Drain hidden tabs too.
- Maintain `BTreeMap<ItemId, Item>` plus a reverse index from OpenCode message/part identities. Allocate ordered local offsets with room for earlier history. Rebuild mappings on structural reconciliation, preserving scroll anchors by wire identity.

| OpenCode message | Switch representation |
|---|---|
| `user {id,text,time}` | `Prompt`, UUID field unused; retain wire ID separately |
| `assistant.content[]` text | `Assistant {markdown,thought:false}` |
| Reasoning | `Assistant {markdown,thought:true}`, visually subdued and collapsible |
| Tool | `Tool` with bounded summary and optional `Shell`, `Edit` or `Output` card |
| Idle, error, interruption, compaction | Appropriate `Notice`; avoid inventing assistant answers |
| Other recognized control records | Update state or show a short informational row |

Reuse `view::preview::Preview` with no file resolver, toolkit `feed::Feed` for scrolling/follow, `textarea::TextArea` for composition and `textfield::FieldInput` for individual form fields. Follow the pinned `4d70dab` catalogue and AGENTS.md for menus, IME, selection, deadlines, lost presses and localized labels. No toolkit pin change.

### Shared-function change list

Keep protocol behavior in new modules. The intended existing production changes are:

| File | Functions or definitions |
|---|---|
| `C/lib.rs:356`, `C/config.rs:265,535` | `Config`, `parse`, `config_value`; optional `openCodeChat` flag |
| `B/dialogs/settings.rs:605,647` | `opencode`, `settings_outcome` |
| `B/newsession.rs:55,605` | `FolderOnly::note`, picker `launch` |
| `B/opencode_tab.rs:20,36,78` | `Start`, `launch`, `open_opencode_tab`; add exact-session terminal launch |
| `B/tabs.rs:32,337` | `Tab`, `Tabs::open_with_focus`; optional boxed OpenCode state |
| `B/state.rs:66,224,434`, `B/main.rs:56`, `B/view/mod.rs:11` | `Msg`, `AppState`, `AppState::new`, module declarations |
| `B/app_draw.rs:11`, `B/app/events.rs:131,504` | `draw`, `handle_event`, `handle_message`; route pane before terminal content, preserve overlays and window shortcuts |
| `B/app.rs:53,322,737` | `timers`, `key`, `pointer_lost` |
| `B/termapp.rs:106,329,380,432` | `terminal_focused`, `report_switch`, `ask_close_tab`, `ask_quit` |
| `B/actions.rs:276,1846`, `B/panes.rs:372`, `B/tabcontrols.rs:92,137` | `command`, `open_palette`, `can_split`, `tab_menu`, `tab_menu_chosen`; suppress inappropriate terminal commands, handle Close others |
| `B/resume_tabs.rs:57,392,436,507,585,1885` | `Entry`, `Entry::opencode`, `decode`, `encode`, `rows`, `restore_opencode` |
| `B/resume_tabs_offer.rs:59`, `B/resume_tabs_autosave.rs:534` | `key`, `tabs_plan`; account for carried exact-session rows |

Reuse `Term::empty`, `Term::spawn_launch`, `open_started`, `checkpoint_input` and the existing autosave writer unchanged. Subscription handles unsubscribe on drop, including bulk closes. No changes to Claude's `Model`, `Pane`, `Reader`, `StreamTab`, conversation painter or send logic.

## 3. Connection and synchronization

### Service policy

**Recommend attaching to the existing shared service.** When absent, offer **Start OpenCode service** explicitly. Run `opencode service start` on a worker after rediscovering immediately before launch. Explain that starting can replace an incompatible incumbent. Never invoke CLI discovery probes, restart, stop or start automatically during reconnect.

A private `serve` avoids replacement by the other application, but sharing the real database between independent servers introduces competing execution and pending-request ownership. Isolating its database instead prevents ordinary terminal continuation. Reserve private servers for testing.

**R:** `OC/client/src/service-probe.ts:39–85`, `OC/desktop/crates/opencode-kit/src/local_service.rs:36–85`, `client.rs:209–245`, `OC/cli/src/commands/handlers/service/start.ts:8–13`.

Read the default registration under nonempty `XDG_STATE_HOME`, otherwise `<home>/.local/state`, then `opencode/service.json`. Parse `url,password,pid,version,id` where present. Authenticate with Basic `opencode:<password>`. Probe `/api/info` and compare PID and version with registration.

The OpenAPI `info.version` is `0.0.1`, **not the installed server version**. Gate mutations on tested `/api/info.version` values and required response shapes. `0.0.0-dev` needs capability/shape checks on every connection because the string alone identifies no particular build. Unknown versions get a clear compatibility notice, preserved draft, read-only history where safely decodable, and terminal fallback. Ignore additive fields. Unknown required semantics disable the affected action.

### Reconnection algorithm

1. On initial subscription, open SSE and wait for `server.connected`. Begin buffering relevant events before fetching session information, messages, inbox, active status, permissions and forms.
2. Read newest messages first, reverse into chronological order, paginate older history on demand. Never sort IDs or timestamps to reconstruct order.
3. Install snapshots only for the current generation. Fold buffered durable changes by identity, suppress duplicates by event ID and sequence where available. Refresh any collection changed while its snapshot was outstanding.
4. Treat open assistant steps overlapping a snapshot or connection gap as **gapped**. Ignore their subsequent append-only deltas until whole text arrives through `.ended` or a refreshed snapshot. Poll open gapped steps briefly. Fresh steps whose start was observed after synchronization stream normally.
5. Track text and reasoning ordinals independently. They each start at zero. Final text replaces accumulated text. A retried step may reuse its assistant ID.
6. On disconnect, `401`, registration change, heartbeat silence, overflow or parse corruption, invalidate the generation and rediscover with jittered backoff from 250 ms to 10 seconds. Recheck registration periodically even while connected. Preserve visible history and drafts.
7. Reconcile on wake, reconnect, execution end and suspicious missing events. Refresh pending requests independently of transcript completion.

This follows the essential recovery rule in `OC/desktop/crates/opencode-kit/src/model/transcript.rs:147–190`. Deltas have no offset. Blind replay over a snapshot can duplicate text. `OC/core/src/session/store.ts:217–222` overlays live text and tool metadata on reads.

## 4. Sending and Stop

Use a single outstanding Switch submission per session initially. Allow typing the next draft while a turn runs. Enable Send again when idle and reconciled. This avoids implementing a queue editor.

| State | Transition and invariant |
|---|---|
| Draft | Editable locally. Generate a cryptographically random `msg_…` once on Send. Freeze the exact payload and chosen session. |
| Sent | Persist a bounded recovery record through a worker before HTTP dispatch. Show “Sending”. Suppress repeat Enter and duplicate clicks. |
| Accepted | Matching successful response, `inbox.enqueued`, or inbox snapshot. Show “Queued” until delivered. Never resend purely because execution has not begun. |
| Delivered | Matching `inbox.delivered` and/or user message with the same ID. Merge optimistic and authoritative rows. Retire recovery text after durable confirmation. |
| Failed | Definite validation failure, conflict, cancellation or incompatible identity. Preserve text and explain the reason. |
| Uncertain | Response lost, timeout, disconnect or server swap. Keep the original ID and payload. Reconcile before attempting another POST. |

For uncertainty, query the message by ID and inbox, then use the durable log to distinguish cancellation, delivery and absence when necessary. Consume through `log.synced`, with strict limits. Retry the **same immutable ID and payload** only after verified absence on the same session/database lineage and no cancellation evidence. If the log is unavailable, truncated or inconclusive, retain the uncertain submission and offer recheck and recovery of its text. Never automatically generate a replacement ID.

**Important correction:** retry safety is narrower than the prompt description suggests. `OC/core/src/session/inbox.ts:116–151,179–191` reconciles existing inbox rows and promoted messages. Cancellation deletes the inbox row (`406–421`). Also, `session/session.ts:170–208` calls `execution.wake` even for an existing submission unless `resume:false`. A blind retry can wake other work or resurrect cancelled input. The durable log provides additional evidence (`core/src/bus.ts:856–896`).

Absolute exactly-once execution across database replacement, history deletion or an unavailable server cannot be guaranteed by this API. The achievable guarantee is no silent loss and no speculative duplicate submission.

**Stop:** send `interrupt?resume=false`, disable repeat clicks, reconcile active execution and inbox. Explain that Stop affects the session, including turns started elsewhere. Do not cancel queued messages implicitly. An interrupted response precedes full cleanup (`OC/core/src/session/execution.ts:222–238`).

A shutdown interruption is provisional. The server may resume work after restart. Wait for reconciliation before describing the turn as ended. Never recreate a delivered prompt to restart a turn.

Messages and model changes from other applications enter through the same reducer. Show their actual server order and refresh on delivery. Match exclusively by ID, never by equal message text.

## 5. Tools, permissions and forms

### Tool projection

**R:** `OC/core/src/session/message-updater.ts:307–404`, `OC/core/src/codemode/tool.ts:57–69,710–725,884–918,1142–1199`, `OC/desktop/crates/opencode-kit/src/model/tool/codemode.rs:14–86`.

| Wire state | Display |
|---|---|
| `streaming {input:string}` | Tool name and working indicator; bounded partial input if available |
| `running {input:object,metadata,data?}` | Parsed command/path and live progress. Treat durable `data` as opaque unless a recorded schema supports it. |
| `completed {input,metadata?,content[]}` | Settled card, bounded text output and file count |
| `error {input,error,metadata?,content?}` | Failed card with `error.message` and safe text output |

For `execute` and `codemode`, read **`state.metadata.toolCalls[]`** in snapshots and **`data.metadata.toolCalls[]`** in progress and terminal events.

Each entry has `tool`, `status` (`running`, `completed`, `error`, `interrupted`), optional `input`, optional `metadata`. There is no guaranteed inner call ID or result text. Progress publishes replacement arrays. Use parent call ID plus array position, rebuilding the affected group when necessary.

Show recognizable inner actions such as shell commands, reads, edits, searches and subagents. Normalize `Bun` using `input.method`, `fetch` to web fetch and `agent` to subagent. Preserve namespaced tools. Collapse consecutive equivalent calls with counts. Above ten distinct calls, show a compact summary with expandable details. Preserve errors and running actions visibly. Keep `input.code` and overall output in the parent disclosure. If metadata is missing, show **Script** with available details. Never execute or infer actions by evaluating the script.

### Pending requests

Maintain a map keyed by owning session, request kind and request ID. Show the oldest actionable request above the composer with a pending count. Check identity and generation again on click. Disable while replying and refresh on settlement, timeout, `404` or `409`. Never replay an approval automatically.

- **Permission:** show action, exact resources, message and relevant input. Offer Once, Always and Reject. Enable Always only with nonempty `save`; display those exact patterns and explain project scope. Always can settle additional requests. Reject can reject siblings from the same message (`OC/core/src/permission.ts:393–449`).
- **Forms:** implement string, option-valued string, boolean, integer, number and multiselect. Preserve typed values, option `value` versus `label`, defaults, custom answers, validation bounds and required fields. Evaluate `when` conditions in order, including array membership and missing values. Omit inactive answers. Submit one JSON object. Keep invalid answers for correction. Support cancellation.
- **Unsupported forms:** route external authentication, `metadata.kind == "env-secret"`, unsafe hidden requirements and unknown field types to the terminal. Never fabricate acknowledgements or collect secrets in ordinary editors. See `OC/core/src/form.ts:243–279`, `schema/src/form.ts:43–105`, desktop `model/pending.rs:124–186`.
- **Children:** track confirmed `parentID` relationships from creation events and bounded child lookups on reconnect. Surface pending requests with a subagent label, replying against the child's ID. List agents separately in the rail and Compact timeline. Open one read-only transcript on demand inside the tab and return to the parent with Back. If ancestry cannot be verified, do not answer.

Agent selection filters hidden and subagent-only entries. Model selection filters disabled and non-chat models. Apply changes serially while idle, refresh session state after each, and show the server-confirmed selection.

## 6. Tab lifecycle

Save a native row separately from legacy terminal rows:

```json
{
  "kind": "opencode",
  "mode": "chat",
  "folder": "C:\\work\\example",
  "sessionID": "ses_…",
  "projectID": "…",
  "active": true,
  "draft": "…"
}
```

Create the session lazily on first Send, using a client-generated `ses_…` and explicit location. Persist creation intent alongside the frozen first submission. Validate the returned location, project and ID before sending. A blank tab can remain sessionless.

Store outstanding requests in a separate, bounded, user-private atomic recovery journal keyed by session and message ID. This survives disabled tab restoration and interrupted autosaves. Remove confirmed records promptly. Recover unresolved entries as visible unsent/uncertain work, never unattended sends on application startup.

Restore exact IDs using `GET S`. Missing, moved or mismatched sessions stay visibly unavailable with their draft. Never fall back to the folder's latest conversation. Keep legacy rows and handover behavior unchanged. Use exact case-sensitive IDs in cross-window merge keys.

**Open in terminal** launches the existing sanitized PTY with `--session <id> <folder>` on a worker. Prefer a separate companion terminal tab, excluded from automatic folder-based restoration while its native parent exists. Keep chat subscribed. Validate existence first and warn before a potentially version-changing CLI launch.

`OC/cli/src/commands/handlers/default.ts:49–75,132–139` explicitly requests version replacement and treats an unknown session as a new session ID. This makes terminal fallback more consequential than opening another view. Never pass a password on the command line.

Closing a running chat confirms **“Close this tab? OpenCode will keep working.”** Detach without interrupting the service. Preserve uncertain submissions. Apply the same policy to Close others and quit. An explicit Stop remains available before closing.

## 7. Security and resource limits

- Accept only validated HTTP loopback IP literals with explicit valid ports. Reject userinfo, arbitrary hosts, redirects, proxies, query-bearing base URLs and external server URLs. Never follow addresses advertised in event data.
- Keep credentials in a redacted, non-serializable worker-owned type. Mark authorization headers sensitive. Never log bodies, registration contents, headers, passwords or raw transport errors. Clear old clients on generation changes.
- Suggested initial bounds: 64 KiB registration, 2 MiB SSE frame, 16 MiB response, 256 KiB displayed tool output, 1 MiB prompt, 32 MiB resident transcript per tab. Limit nesting, pages, pending requests and child traversal. Reduce page size on oversized history. Surface an explicit incomplete-history warning if still oversized.
- Render untrusted content as text or restricted Markdown. No ANSI execution, remote image fetching, automatic links, file reads, shell actions or embedded HTML. Make truncation visible. Never truncate permission scope or silently modify submitted text.
- The journal contains sensitive user prompts. Apply existing private-data storage conventions and restrictive permissions. Never store permission answers, form answers or provider configuration.

## 8. Mergeable stages

Every stage builds independently on the feature branch. Keep user-facing activation unavailable until all required controls work. Estimates include implementation and tests, excluding fixture bytes.

| Stage | Files and estimated lines | Acceptance tests |
|---|---|---|
| **0. Record the contract** | `docs/OPENCODE-CHAT.md`, ignored recording harness, sanitized `tests/fixtures/opencode/`; **350–550** | One disposable real session covering creation, model/agent change, streamed reasoning and answer, direct and Code Mode tools, permission choices, typed form, child request, Stop, disconnect, restart, same-ID retry, cancellation and terminal continuation. Record timing/order as well as payloads. |
| **1. Transport** | `opencode_chat/{service,http,sse,wire}.rs`, loopback fake server; **800–1,100** | Registration replacement, invalid origins, Basic authentication, `401`, `503`, redirects, fragmented and multiline SSE, heartbeats, oversized frames, EOF, unknown version, cancellation and bounded queues. |
| **2. Session reducer** | `session.rs`, `tools.rs`, `pending.rs`; **950–1,350** | Replay recorded fixtures. Compare final state against snapshots. Inject duplicate events, snapshot races, missing deltas, same-ID retries, tool progress replacement and unrelated sessions. |
| **3. Reliable commands** | `send.rs`, recovery journal, hub and fake-server scenarios; **750–1,100** | Drop the response before and after admission, delivery before HTTP response, cancellation during downtime, server swap, disk failure, crash recovery, conflicting IDs, external messages and Stop. Assert prompt counts server-side. |
| **4. Native pane and tabs** | `view/opencode/{mod,conversation,composer}.rs`, shared integration and restore files; **1,100–1,600** | Demo/fake chat, Markdown, reasoning, tool cards, scrolling, IME, selection, hidden tabs, two sessions in one folder, multi-window restoration, terminal launch arguments and close behavior. |
| **5. Requests and selectors** | `requests.rs`, `composer.rs`, pending routing, settings; **850–1,250** | Every typed field, conditions, invalid answers, permission scope, stale clicks, parallel requests, child routing, unsupported forms, disabled models, selector races and setting-off regression. |
| **6. Compatibility and release gate** | Integration tests, docs, recorded-version matrix; **300–500** | Repeat real isolated smoke tests for 2.5.1 and the available dev build. Stress streaming while typing, sleep/wake, process replacement and restoration. Verify existing Claude, terminal, handover and Workers flows. |

**Total estimate:** approximately 5,100–7,450 Rust and test lines. Most complexity is outside the conversation painter.

### Stage 0 isolation procedure

The builder should use a disposable directory, empty project and dedicated test provider credentials. Never record the owner's service.

1. Launch the installed executable directly as `opencode serve --hostname 127.0.0.1 --port 0`, without `--service`. Supply a fresh random `OPENCODE_PASSWORD` through the isolated child environment so the server does not print a generated password.
2. Set temporary `XDG_STATE_HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `OPENCODE_CONFIG_DIR`, and an absolute temporary `OPENCODE_DB`. Isolate home/profile and remove inherited OpenCode configuration overrides. Verify actual file locations before submitting a prompt.
3. Read only the reported loopback listening address. Capture redacted request/response bodies and SSE frames through the harness. Repeat with the same temporary database after restarting the private process.
4. For terminal verification, use the isolated environment and explicit `--server <private-url> --session <id>` with child-only authentication. Stop only the process the harness created.
5. Replace identifiers consistently, redact prompts and machine paths, remove credentials and provider payloads, and retain event relationships and relevant shapes.

**R:** `OC/cli/src/commands/commands.ts:634–649`, `commands/handlers/serve.ts:6–16`, `server-process.ts:68–98,112–116,228–229`, `database-path.ts:4–13`, `env.ts:10–11`, `services/server-connection.ts:30–53`. Foreground mode bypasses managed registration. Absolute database override is supported. **A:** exact XDG data/config behavior on both installed Windows builds requires verification because the global-roots implementation is outside the supplied partial checkout.

The fake server should be an in-process Rust `TcpListener` with scripted responses, controllable delivery barriers, two interchangeable endpoints, deterministic virtual time where practical, and request counters. CI must require neither an OpenCode installation nor model access.

Run repository checks after each stage:

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Follow `.github/workflows/ci.yml` for platform-specific test execution. Include Windows GUI acceptance and Linux/macOS builds.

## 9. Risks and owner decisions

| Decision | Recommendation |
|---|---|
| May Switch automatically start a missing shared service? | **Require an explicit Start action.** A version race can affect the owner's other application. |
| Should sending during execution steer the current turn? | **Disable additional submissions while busy** for the first version. Keep the next draft editable. |
| May Switch persist unresolved prompt text for crash recovery? | **Yes**, in a short-lived private journal. Without persistence, a crash can lose an uncertain send. |
| Should terminal fallback replace the native tab? | **Open a companion terminal.** Preserve the native session and its recovery state. |
| Should disabling native chat convert saved native sessions automatically? | **No.** Offer exact-session terminal reopening explicitly and preserve saved identity. |

One additional risk is OpenCode's own staged revert behavior. `OC/core/src/session/session.ts:185–193` commits a staged revert during new prompt admission. If another client has staged one, disable sending and direct the user to resolve it in OpenCode. Do not implement revert controls.

**Verification limits:** This plan is based on read-only inspection of Switch, the pinned toolkit catalogue, the supplied OpenCode source and the 2.5.1 OpenAPI description. I did not run OpenCode, contact a server, inspect the live registration, execute tests, modify files or access GitHub. Live sending, permission persistence, forms, cross-version recovery and terminal continuation remain Stage 0 evidence requirements.