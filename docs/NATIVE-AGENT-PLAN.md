> **History: the plan of the first milestone (2026-12-19). All of it is merged (N0 to N9, #147 to #156); only the
> memory numbers of section 7 are missing, for the owner's PC.** Native tabs have since outgrown it: more tools than the
> six, Open mode instead of a card for every call, compaction and many providers. What they do today is in
> [NATIVE-AGENT.md](NATIVE-AGENT.md), what is left in [NATIVE-AGENT-ROADMAP.md](NATIVE-AGENT-ROADMAP.md).
> The outcomes of each item are in section 6. By Fable, for the owner's aim of replacing OpenCode inside
> Switch with a native Rust agent, mainly to cut memory. It covers the **first milestone** only.
> Read against Switch 0.1.29, Goose `d7dcf763` (oi-kit `0.1.0-alpha.17`) and Codex `84bae7cb`, both
> of 2026-12-18. The estimate and research behind the route are in the owner's project files
> (`rust-agent-estimate.md`). `B` = `bins/claude-switch/src`, `C` = `crates/core/src`.

# Plan: a native agent tab, first milestone

A third kind of chat tab: an agent that runs inside Switch's own process and talks to a model over
an OpenAI-compatible endpoint. No OpenCode server, no Claude Code process. It is drawn by the
existing OpenCode chat pane.

## 1. What the milestone is

1. The owner's own gateway, in **two wire formats** (owner, 2026-12-19): its OpenAI-compatible
   **Chat Completions** endpoint for GPT models and its **Anthropic Messages** endpoint for Claude
   models. Each has its own base URL, key and model list.
2. Six tools under Claude Code's names and input shapes: Read, Write, Edit, Bash (PowerShell on
   Windows), Grep, Glob.
3. Permission cards in the existing pane: ask before Write, Edit and Bash. Reads run unasked.
4. The session's history saved as JSONL.
5. **No new compaction.** When the context fills, the tab is handed over with Switch's existing
   handover, like the other tabs.
6. A memory comparison against OpenCode on the same task.

It ends when the owner can do a real piece of work in a native tab on his PC, and the memory numbers
are on the table. Whether to go on and retire OpenCode is decided from those numbers.

## 2. Findings

**R** = read in source. **A** = assumption, to be checked in the item named.

### Switch

| | Where | Finding |
|---|---|---|
| R | `B/opencode_chat/types.rs` | The pane is drawn from `Update` (`Items`, `Status`, `PutBack`) and talks back through `Port` (`send(Command)`, `drain()`). `Status` derives `Default`; most of it is optional. |
| R | `B/opencode_chat/types.rs` (`Machine`, `Input`, `Effect`, `Request`) | `Effect::Call` carries OpenCode's HTTP requests and `Input::Event` its server events. The native agent cannot be a `Machine` in the OpenCode hub. It gets its own small hub and hands the pane a `Port`. |
| R | `B/opencode_chat_tab.rs:435` | A chat tab is opened with `hub::open(attach, machine, wake) -> Box<dyn Port>`. The window is woken through `Msg::OpenCode`. A native tab needs the same two things and nothing else from the hub. |
| R | `types.rs` `PermissionAsk` | `save` empty means the card has no Always button. `Decision` is `Once`, `Always`, `Reject`. So "ask every time" needs no pane change. |
| R | `C/transcript/chat.rs:547` `ToolCard::from_input` | `Write` (`file_path`, `content`) and `Edit` (`file_path`, `old_string`, `new_string`) draw a diff card. `Bash` and `PowerShell` (`command`) draw a shell card. Other names get no card and show as plain tool rows. |
| R | `C/compact.rs` `Handover::read`, `Handover::make` | The handover reads a transcript file in Claude Code's JSONL shape (`C/transcript/handover.rs`). The summary writer is a closure `FnMut(&str) -> Result<String, String>`. A third writer fits beside OpenCode's and Haiku's (`B/compact_runner.rs`). |
| R | `docs/OPENCODE-CHAT.md`, "handover ... use only Claude sessions" | OpenCode chat tabs are a handover **target** (`Command::Handover`), never a source. Handing a native tab over is new wiring, not a switch to flip. |
| R | `B/auto_handover.rs` | The context size is read from the transcript tail's last `usage`. The window comes from the model's name (`model_window`), which knows Claude models only. |
| R | `B/opencode_chat/fake_server.rs`, `crates/stream/src/fake.rs`, `tools/opencode-record/stub_llm.py` | The repo's fakes: an in-process scripted HTTP server on `std::net::TcpListener`, a `Link` without a process, and a scripted OpenAI-compatible stub in Python. The Rust one is the model for the fake provider. |
| R | `crates/stream/src/child.rs`, `B/cc_update/install.rs` | Job Objects on Windows and process groups on Unix are already used to end a whole process tree. |
| R | `Cargo.lock` | `ureq` 3.6 with `rustls` on `ring` (no default provider) is the only HTTP client. `tokio` is in the lock with no features. No `reqwest`, `hyper` or `rmcp`. No OS credential store is used yet for anything of Switch's own. |
| R | `tools/write-third-party-notices.ps1` | Apache-2.0 is in `$allowed`. A git source must be in `$reviewedGit` or the release stops. Nested licence files of a crate must be listed or it stops ("Unaudited nested licence/notice"). |

### Goose's oi-kit (Apache-2.0)

| | Where | Finding |
|---|---|---|
| R | `crates/oi-kit-agent/README.md`, `src/machine.rs` | Not a fixed loop: a `StateMachine` over an ordered list of steps (`Operation`), re-derived from the saved conversation on every pass. The host implements `SessionLoader` and `EffectHandler` (load a session, persist effects). That is where JSONL goes. |
| R | same, "Compaction" | Compaction is one optional step (`CompactionOperation`). Leave it out of the list and there is none. Limit 5 costs nothing. |
| R | same, "Tool approval", `src/tool_approval.rs` | `ToolApprovalOperation` with a `ToolApproval` policy: `Allow`, `Deny`, `Ask` per call. It pauses the turn until every ask is answered. The answer is a saved message (`confirmation_response_message`). |
| R | `src/tool.rs` | Own tools are `SyncTool` / `AsyncTool` registered on a `ToolOperation`, described as `rmcp::model::Tool`. `rmcp` is therefore a dependency even with no MCP client in use. |
| R | `src/events.rs` | `AgentEvent`: `Message`, `Usage`, `MessageUsage`, `McpNotification`, `HistoryReplaced`. Text arrives in pieces; a tool call arrives once, whole (`oi-kit-provider-types/README.md`). |
| R | `crates/oi-kit-providers` | `openai_compatible.rs` (588 lines) on `api_client.rs` and `oi-kit-provider-types/src/formats/openai.rs`. The crate has no feature per provider: Anthropic, Google, Databricks, Snowflake and about 60 JSON definitions come along. Chat Completions is its default path; it also holds a Responses path. |
| R | `oi-kit-provider-types/build.rs` | Embeds a model catalogue (6.8 MB of JSON, zstd-compressed at build). `zstd` is a C library built from source. |
| R | workspace `Cargo.toml`, `oi-kit-agent/Cargo.toml` | `rust-version` 1.95. `oi-kit-agent`'s default features turn on `rustls-tls`, and the workspace's `rustls` uses `aws_lc_rs` with post-quantum on. Switch uses `ring`. `reqwest` 0.13, `rmcp` 3.9, `tokio` 1.48+. `oi-kit-agent` pulls `oi-kit-context-management` in always (with `minijinja`), used or not. |
| R | `request_log.rs` | Request logging exists only if the host installs a logger. Nothing is written by default. |
| R | crates.io index | Published, but the newest there was `0.1.0-alpha.16` when read; the repository is at `alpha.17`. |

### Two wire formats (added 2026-12-19)

- **R** oi-kit covers both against a custom base URL: `oi-kit-providers/src/openai.rs` (Chat
  Completions, and Responses for models it marks so, custom headers) and `anthropic.rs` (base URL
  from config, `x-api-key` auth). `oi-kit-provider-types/src/formats/anthropic.rs` puts
  `cache_control` on the system prompt, the last tool and recent messages, so prompt caching works
  through the Anthropic format.
- **R** Claude goes through the Anthropic format, not through an OpenAI-compatible one: Anthropic's
  own OpenAI compatibility layer has no prompt caching, ignores `strict` on tools, returns no
  thinking and is "not considered a long-term or production-ready solution"
  (platform.claude.com, OpenAI SDK compatibility). For an agent that resends a long history every
  step, caching is most of the cost.
- **R** What the gateway passes through is in the next section.

### The owner's gateway (read 2026-12-19, Kaan88/claude-workers `9d99ea7`, `gateway/docs/gateway.md`)

- **R** It serves `/v1/chat/completions`, `/v1/messages` and `/v1/responses`, streamed or whole,
  with tools, images and `usage`, plus `/v1/models` (ids, display names, effort levels; no context
  window). Either `Authorization: Bearer` or `x-api-key` works on every route.
- **R** Each request runs a CLI on the gateway's machine: `claude -p` for Claude models,
  `codex exec` for the GPT models it lists. The client's system prompt replaces the CLI's own;
  the CLI still appends an Environment section about the *gateway's* machine, so our prompt must
  name the client's system, shell and folder (N5).
- **R** Tool calls: the run waits, held open, while the client runs the tools; a follow-up with the
  results continues the same process. A follow-up that changes the tool list, or carries user text
  beside the results, ends that run and starts a fresh one with the whole conversation fenced into
  one prompt. Text that is nothing but `<system-reminder>` blocks beside the results goes in
  without ending the run (the route for steering, roadmap M2). `tool_choice` naming a tool or
  `required` is asked for in words, not enforced. A follow-up naming calls of another run is a 409.
- **R** Caching: `cache_control` is ignored; the CLI caches on its own, and the Messages route
  reports `cache_creation_input_tokens` and `cache_read_input_tokens`. So the reason to prefer the
  Anthropic format for Claude through this gateway is the usage and thinking fields, not caching.
- **R** Kept conversations (claude-workers #53, 2026-12-19): a request with the
  `model-gateway-session` header keeps one Claude process per conversation, so the history stays
  cached from one user turn to the next. Claude models at first; since claude-workers #57 (0.8.1)
  it resumes a Codex conversation sent with it for 30 minutes too, so a tab on an OpenAI-compatible
  endpoint also lands an early compaction, from 28 minutes.
  Any change to earlier history, the system prompt, the tool list or the options (model, effort,
  `max_tokens`) restarts the process and rewrites the cache, and so does a steer; an idle Claude
  process ends after 59 minutes (claude-workers #55, closed by #56; it was 30) and a Codex one after
  30. Every native session sends its id in it; the title request does not,
  since its one-message history would end the kept process.
- **R** Thinking and effort: a request that names no effort, and no `thinking`, runs with thinking
  off (`MAX_THINKING_TOKENS=0`) unless the gateway has `--effort`. We always send an effort.
- **R** `max_tokens` below 32000 cuts the visible answer at about four characters a token. We send
  none, or 32000 or more.
- **R** Streaming is coarser than the services': Claude text in pieces of about 30 characters, a
  tool call's arguments whole at the end of the turn. Codex models send one delta per whole
  message, and their `usage` is zero on tool-call responses and comes for the whole turn at its end.
- **R** `/v1/responses` keeps no state (no `previous_response_id`) and skips `reasoning` items, so
  through this gateway it gains nothing over Chat Completions (D10 stands).
- **R** Memory: every model call is a Claude Code or Codex process on the gateway's machine, alive
  for the whole turn while tool calls wait (8 runs at a time by default). The memory saving on the
  owner's PC holds when the gateway runs on another machine, as its Linux install and Claude
  Workers' "connect a gateway server" expect; on the same PC those processes come back. The owner's gateway
  runs on another machine (owner, 2026-12-19), so N9 measures his PC only.

### Codex (Apache-2.0, has a `NOTICE` file)

| | Where | Finding |
|---|---|---|
| R | `codex-rs/apply-patch/Cargo.toml`, `shell-command/Cargo.toml` | Both depend on other workspace crates (`codex-exec-server`, `codex-protocol`, `codex-utils-*`). A git dependency would pull a large part of Codex into the build. |
| R | `apply-patch/src` | Its tool takes a patch text (`*** Begin Patch`), not `old_string` / `new_string`. Useful to us are two small files: `seek_sequence.rs` (find lines exactly, then ignoring trailing, then all outer whitespace) and `text_file.rs` (keep each line's ending, CRLF included). |
| R | `shell-command/src` | `powershell.rs` (find `pwsh` or `powershell`, force UTF-8 output), `command_safety/*` (is a command dangerous; needs `tree-sitter`, `tree-sitter-bash`, `tree-sitter-powershell`, all C). Command safety matters once commands can run unasked. In this milestone every Bash call asks. |

## 3. Shape

```text
crates/agent/                  new library crate, no window code (like crates/stream)
  lib.rs      the blocking front: Agent, Session, Event, Config
  runtime.rs  the one tokio runtime
  provider.rs the OpenAI-compatible provider from oi-kit, built from Config
  machine.rs  the step list: approval, tools, unhandled calls, error stop, turn limit, inference
  store.rs    SessionLoader + EffectHandler over a JSONL file
  tools/      read.rs write.rs edit.rs bash.rs grep.rs glob.rs
  prompt.rs   system prompt, environment, AGENTS.md / CLAUDE.md
  fake.rs     scripted OpenAI-compatible server for tests (feature "fake")
B/native_chat/                 the tab's side
  mod.rs      open(attach, config, wake) -> Box<dyn Port>
  map.rs      Event -> Update (Items, Status, asks), Command -> Session calls
B/native_chat_tab.rs           tab kind, saved row, menu entry
```

- **The seam is `Port`, `Update`, `Status` and `Command`.** `native_chat` gives the pane a `Port`.
  The pane is not changed except where a control must hide (section 6, N7). Commands the native
  agent does not know (`Compact`, `RevertStage`, `Slash`, `Agent`, `ViewChild`, ...) are refused
  with a `Status::notice`, never dropped silently.
- **Tool items use Claude Code's names and inputs**, so `ToolCard::from_input` draws Write, Edit
  and Bash. Read, Grep and Glob show as tool rows by name (`StepKind::Tool`).
- **The crate's public face is blocking.** `Session::send(...)` queues; events come out of a
  `std::sync::mpsc` receiver; a wake callback is called when there are some. No tokio type, future
  or `rmcp` type crosses into the GUI package. This is also what a later headless binary uses.
- **Many sessions, one process.** Every native tab is a `Session` on the same runtime.

### Threads and tokio

Switch's threads are plain `std::thread`s that block. oi-kit is async on tokio. They meet in one
place:

- `crates/agent` owns **one** tokio runtime, made on the first native tab and kept for the life of
  the app: multi-thread flavour with 2 worker threads, named `agent-rt`. No runtime exists while no
  native tab was opened, so users who never open one pay only binary size.
- Each session is one task on it. The window thread never calls `block_on` and never waits.
- Tools that block (file reads, Grep, Glob) run under `spawn_blocking`, with the pool capped (8).
- Bash runs as a child process with its own Job Object or process group. Stop ends the tree, then
  cancels the machine's token.
- Updates are bounded and coalesced as in `hub::push_coalesced`; overflow asks for a resync
  (`reset: true`), as the OpenCode hub does.
- Shutdown: closing a tab drops its `Session`, which cancels its task and ends its shell. On exit
  the runtime is dropped with a short timeout (`shutdown_timeout`), so a hung request cannot keep
  the app open.

## 4. Dependencies

| Dependency | Why | Pin |
|---|---|---|
| `oi-kit-agent`, `oi-kit-providers`, `oi-kit-provider-types` | loop, approval, provider | Exact version from crates.io (`=0.1.0-alpha.N`), all three the same. See decision D1. `oi-kit-provider-types` and `oi-kit-providers` are copies in `vendor/` with small patches (`SWITCH-PATCH.md` in each). |
| `tokio`, `reqwest`, `rmcp`, `futures`, `async-trait` | oi-kit needs them; `crates/agent` names only what it uses itself | Caret versions, held by `Cargo.lock` (`--locked` on CI) |
| `ignore`, `globset`, `grep-regex` + `grep-searcher` | Grep and Glob in process, honouring `.gitignore` (MIT/Unlicense) | Caret versions |
| Codex `seek_sequence.rs`, `text_file.rs`, parts of `powershell.rs` | Edit matching, line endings, finding PowerShell | **Copied** into `crates/agent/src/tools/codex/` at commit `84bae7cb` |

- **Pinning oi-kit.** It is an alpha: any release may break the API. Use `=` versions so that
  `cargo update` cannot move it. Moving the pin is its own branch: read the three crates'
  `CHANGELOG.md` between the pins, run the recorded-stream tests, and say in the
  pull request what was read. If a needed fix is only on Goose's `main`, pin a git
  revision instead and add it to `$reviewedGit`; go back to a release when one has it.
- **Why copy from Codex and not depend on it.** The two crates are not published and drag in
  `codex-exec-server` and `codex-protocol`. What we want is about 400 lines in three files with no
  dependencies beyond `std`. Each copied file keeps a header: source path, commit, "Copyright 2025
  OpenAI, Apache-2.0", and what was changed. `command_safety` and `tree-sitter` are **not** taken in
  this milestone (they belong with saved permission rules).
- **Licence notices.** Apache-2.0 crates from crates.io pass the script as they are. Three things
  to add: (1) an asset entry for the copied Codex files, with Codex's `LICENSE` and `NOTICE` text
  under `tools/notice-assets/`, since copied source is not a crate the script can see; (2) entries
  for any nested licence file the new crates carry (`zstd`, and `aws-lc` if it comes in, have
  them, as `ring` does; the script stops on each until it is read and listed); (3) the bundled
  model catalogue and
  provider definitions inside oi-kit are data under the crate's own licence: confirm in N0 that no
  other notice travels with them. Run `tools/write-third-party-notices.ps1` on the N0 branch, not
  at release time.
- **TLS.** One TLS stack and one crypto library in the binary. Take oi-kit with
  `default-features = false` and no `rustls-tls`; give `reqwest` its rustls feature without a
  built-in provider from `crates/agent`, and install `ring` as the process provider at start, as
  the updaters already expect. **A**: that `reqwest` 0.13 offers this and that oi-kit's
  `api_client` builds its client without its own TLS feature; N0 checks both. Fallback: accept
  oi-kit's `rustls-tls` (aws-lc-rs: needs CMake and NASM on the Windows runner, and adds a second
  crypto library).
- **Proxy.** Model requests follow the system proxy (oi-kit's `reqwest` has `system-proxy` on).
  That is right for a remote endpoint and differs on purpose from Switch's loopback clients.
- **Binary size.** Unknown until built. Expect several MB: tokio, hyper, reqwest, rmcp with
  schemars, jsonschema, minijinja, the embedded catalogue, every oi-kit provider. N0 measures the
  release executable before and after on all three systems and writes the numbers into this file.
  Suggested limit: **+8 MB** on Windows. Past it, the first cut is to drop `oi-kit-providers` and
  write the two providers ourselves on `oi-kit-provider-types::formats::{openai, anthropic}`
  (decision D2).
- **Toolchain.** oi-kit needs Rust 1.95; CI installs `stable`, so nothing changes there.
- **Telemetry.** None may be added. oi-kit logs requests only through a logger the host installs;
  we install none. N0 greps the three crates for any other outbound call or file write.

## 5. Tools

Input shapes are Claude Code's. Paths are absolute or resolved against the tab's folder.

| Tool | Input | Asks | Notes |
|---|---|---|---|
| Read | `file_path`, `offset?`, `limit?` | no | Numbered lines, 2,000 lines and 256 KiB at most per call, says when cut. Refuses binary files. Records what was read, for Edit's check. |
| Glob | `pattern`, `path?` | no | `ignore` + `globset`, newest first, capped at 200 paths. |
| Grep | `pattern`, `path?`, `glob?`, `output_mode?`, `-i?`, `-n?`, `head_limit?` | no | In process (`grep-searcher`), no `rg` to install. Honours `.gitignore`. Output capped. |
| Write | `file_path`, `content` | yes | An existing file must have been read first in this session. Written through a temporary file and a rename. |
| Edit | `file_path`, `old_string`, `new_string`, `replace_all?` | yes | Exact match first; then Codex's whitespace-tolerant line match. Must be unique unless `replace_all`. Keeps the file's line endings and BOM. Refuses if the file changed since it was read. |
| Bash | `command`, `timeout?`, `description?` | yes | Windows: `pwsh` if found, else `powershell.exe`, `-NoProfile -NonInteractive`, UTF-8. Elsewhere: `bash -lc`, else `sh -c`. Folder is the tab's. 2-minute default timeout, 10 at most. Output capped at 30,000 characters, middle cut. Whole tree ended on Stop or timeout. |

- The tool is named `Bash` on every system (decision D5), with a description that says which shell
  it really is.
- The permission card shows `action` = the tool's name and `resources` = the path or the whole
  command, never shortened (`PermissionAsk::incomplete` if it had to be). `save` is empty: no Always.
- Reads outside the tab's folder are allowed in this milestone and said in the system prompt's
  environment block. Writes outside it still ask, like every write.
- Environment for Bash: the sanitized one OpenCode tabs start with (`B/opencode_tab.rs`, its
  launch), so no Claude Code session variables and **no API key** reach a command.

## 6. Work items

One branch each, in this order. Merge when CI is green on Windows, Linux and macOS. Nothing here is
released until the owner says so, after the Fable review of the range. Days are focused days with
agents coding and the owner reviewing: about 24 to 28 in all (N0 to N7, the usable tab, are
about 19 to 22; two wire formats add about 2 to 3 days).

### N0. Dependencies build and are accounted for (1 to 2 days)

- **Adds:** `crates/agent` with the pinned oi-kit crates and a test that builds the provider and an
  empty step list. Not linked into `claude-switch` yet.
- **Touches:** root `Cargo.toml` (member), `crates/agent/*`, `tools/write-third-party-notices.ps1`,
  `tools/notice-assets/`.
- **CI:** builds and clippy on the three systems; the notices script run in the branch; a throwaway
  commit that links the crate into the app to read the size difference, then reverted.
- **Outcome written into this file:** size per system, clean-build time, the TLS answer, the
  nested-licence list, the telemetry grep. **This item is the gate for D1 and D2.**
- **Outcome (2026-12-19, branch `native/n0-deps`).** D1 and D2 stand: (a) and (a).
  - **Pin:** `=0.1.0-alpha.16` for all three crates, the newest on crates.io (the repository is at
    alpha.17, not published).
  - **Size** of the release executable with the agent linked and reached (both providers, the
    catalogue, the machine with inference), measured on CI by a throwaway workflow:

    | System | Without | With | Difference |
    |---|---|---|---|
    | Windows | 34,787,840 | 41,252,864 | **+6.47 MB** |
    | Linux | 40,751,432 | 47,485,768 | +6.73 MB |
    | macOS (arm64) | 28,181,216 | 33,372,192 | +5.19 MB |

    Under the +8 MB limit on Windows, so `oi-kit-providers` stays (D2 (a)).
  - **Clean release build** of the agent crate and its dependencies: Windows 419 s, macOS 252 s,
    Linux 178 s (CI runners, no cache). The app's relink with it: 659, 464 and 315 s.
  - **TLS:** answered yes on both counts. oi-kit with `default-features = false` builds its client
    with no TLS feature of its own; `crates/agent` gives `reqwest` 0.13 `rustls-no-provider` and
    installs `ring` as the process provider (`runtime::install_crypto`). No `aws-lc` in the tree;
    an https request through the agent's stack was checked from a cloud session.
  - **Nested licences** the notices script now knows: `minijinja/src/vendor/self_cell/LICENSE`
    (Apache-2.0), `zstd-sys/zstd/LICENSE` (BSD-3-Clause) and `zstd-sys/zstd/COPYING` (GPL-2.0, the
    alternative not taken). Crates that ship no licence text get their repository's (Goose
    `d7dcf76` for the oi-kit crates and `goose-acp-types`, the two ACP crates, `include_dir`,
    `jsonschema-*`, `uuid-simd`, `vsimd`), and `MIT-0` (`borrow-or-share`) is allowed. Goose has
    no NOTICE file. The model catalogue in `oi-kit-provider-types` is built by Goose from
    OpenRouter's model list and carries no notice of its own. CI ran the script with the agent
    linked on Windows and in the macOS bundle: it passed.
  - **Telemetry grep:** the three oi-kit crates, `oi-kit-context-management` and
    `goose-acp-types` make no request but the provider's own. The one other address,
    `api.osv.dev`, is a malware check that runs only when an MCP extension is started; the agent
    starts none. Files are written only in their tests.
  - **rmcp** resolves to 3.16; `zstd-sys` (C) builds on all three runners.

### N1. Fake providers, model clients, the loop (4 days)

- **Adds:** `fake.rs`: a scripted server on `std::net::TcpListener` that speaks both Chat
  Completions and Anthropic Messages streams, shaped like
  `B/opencode_chat/fake_server.rs` (scripts, gates, cuts, delays, recorded requests). It also plays the gateway's own habits:
  text in ~30-character pieces, tool arguments whole at the end of a turn, one delta per message
  and `usage` only at the end of a turn for Codex models, a 409 for a follow-up naming another
  run's calls. `Config`
  (base URL, key, model, context window). `Agent`, `Session`, `Event`. Both formats behind one `Provider` choice. A turn of text with Stop,
  usage, cache hits read from `usage` in the Anthropic format, step limit (`MaxTurnsOperation`), error stop.
- **CI:** unit tests against the fake: streamed text in odd chunks, a cut connection, 401, 429 with
  and without `Retry-After`, 500, an endpoint that sends no `usage`, Stop in mid-stream leaving a
  well-formed history, the key never in an error text or log; the tool list kept byte-identical
  across a turn's rounds (a changed list makes the gateway start a fresh run); `max_tokens` sent
  as none or at least 32000. Recorded streams as fixtures
  (`crates/agent/fixtures/<provider>/<case>.sse`), played by the fake.
- **Owner's PC:** recording the fixtures needs real keys. A small `examples/record.rs` writes one
  with the key and any account id scrubbed; the owner runs it against his gateway, once per
  format (D7).
- **Outcome (2026-12-19).** `config.rs`, `provider.rs`, `session.rs`, `store.rs`, `event.rs`,
  `machine.rs` and `fake.rs`; 11 turn tests against the fake in both formats. Differences from the
  plan: no `Agent` type (a `Session` holds its `Config`); the Chat Completions path is set by hand
  (`chat/completions`) so that gpt-5 and gpt-6 names do not go to the Responses API; Anthropic's
  effort goes as a declared request parameter, because oi-kit sends its own only for models its
  catalogue knows. A login out of usage (429 with "Rate limit exceeded") is its own end,
  `Failure::Exhausted`. The 409 for another run's calls and the byte-identical tool list need
  tools, so their tests come with N3. `examples/record.rs` is in; no fixture is recorded yet, and the
  test that plays `fixtures/<format>/*.sse` passes with none. **Owner's PC:** run it once per
  format against the gateway and commit the two files.

### N2. JSONL history (2 days)

- **Adds:** `store.rs`: `SessionLoader` and `EffectHandler` over one append-only file per session,
  written in Claude Code's record shape (decision D3): `user`, `assistant` with `text`, `tool_use`
  and `tool_result` blocks, `usage` on assistant records, `cwd`, `timestamp`, `uuid`,
  `parentUuid`. Hidden records of the machine (approval answers) are a record type of our own that
  Switch's decoder skips. Loading a file rebuilds the conversation, so a tab reopens where it was.
- **Where:** `<data folder>/native/<folder key>/<session id>.jsonl`, outside every Claude account
  folder, so the session scan does not list it as a Claude session.
- **CI:** round trip (write, load, same conversation); a torn last line is dropped, not fatal; the
  file read by `C/transcript` decodes to the expected `Item`s and by `Handover::read` to the
  expected prompts, files and commands; append only (a test fails on any rewrite).
- **Outcome (2026-12-19).** `history.rs`: one append-only JSONL file per session in Claude Code's
  record shape, with a `native` sidecar on each record that holds what that shape cannot (the
  model's own block order and ids), so a reload gives back the same conversation. Hidden messages
  and changes (approval answers, replaced messages) are records of type `native-agent`, which
  Switch's reader skips. `usage` is written as Claude Code does (input without cache reads and
  writes), so the token counts read the same as a Claude session's. Six tests; `Reader` and
  `Handover::read` read the file unchanged. The file's place under the settings folder comes with
  the tab (N7).

### N3. Read, Grep, Glob (2 days)

- **Adds:** the three tools and their caps.
- **CI:** unit tests on a temporary tree per tool: caps, `.gitignore`, binary files, a path with
  spaces and non-ASCII, Windows separators and drive letters, a symlink out of the tree. One loop
  test with the fake: the model calls Read, gets the result, answers.
- **Outcome (2026-12-19).** `tools/read.rs`, `grep.rs`, `glob.rs` on ripgrep's own crates
  (`ignore`, `globset`, `grep-regex`, `grep-searcher`), in Claude Code's names and inputs; Read
  numbers lines as `cat -n` does and pages past 2000 lines or 256 KiB. Thirteen tests, including a
  call to a tool the agent lacks, the turn limit, and the tool list the same text on every request
  of a turn. A 409 from the gateway (a follow-up naming another run's calls) ends the turn with
  its words, but only after oi-kit's three tries: oi-kit 0.1.0-alpha.16 tries every 4xx answer
  but a refused key or a full context again and has no setting against it (about 7 s lost). Since
  2026-12-22 the vendored copies follow `x-should-retry: false`, so it ends at once.

### N4. Write, Edit, Bash and asking first (3 to 4 days)

- **Adds:** the three tools, the copied Codex files, the `ToolApproval` policy (Ask for these
  three, Allow for the reads), `Event::Ask` and `Session::answer(id, Once | Reject)`. A rejected
  call returns the declined text to the model and the turn goes on.
- **CI:** Edit: no match, two matches, `replace_all`, CRLF and BOM kept, changed-since-read.
  Write: read-first rule, atomic replace. Bash: exit code, timeout, output cap, a child that starts
  a grandchild and is stopped (nothing left running: checked through the Job Object or group), on
  `windows-latest` with real PowerShell and on Unix with `sh`. Approval: two calls in one reply ask
  in order; Stop while asking; an answer for an old ask is ignored.
- **Owner's PC:** PowerShell 5.1 versus 7 behaviour, an antivirus holding a just-written file, a
  long build's output. CI has only the runner's PowerShell.

- **Outcome (2026-12-19).** `tools/write.rs`, `edit.rs`, `bash.rs` and `approval.rs`. Write and
  Edit refuse a file not read in this session or changed since (size and time), write through a
  temporary file and a rename, keep line ends and a BOM; Edit matches exactly, then line by line
  ignoring trailing and then all edge spaces, written here rather than taken from Codex, so no
  Codex notice is needed. Bash runs PowerShell 7 (else Windows PowerShell) with UTF-8 output on
  Windows and `bash -c` (not `-lc`, so no login files run) else `sh` elsewhere, in its own Job
  Object or process group, so Stop and the timeout (120 s by default, 600 s at most) end the whole
  tree; output is cut in the middle past 30000 characters. Write, Edit and Bash ask first; an
  ask is answered once or rejected (no Always yet: E3), and Stop or a new message while asking
  leaves the call unrun. Eleven tests.
### N5. System prompt and project instructions (1 day, then tuning)

- **Adds:** `prompt.rs`: a short system prompt of our own (how to use the six tools, read before
  edit, ask nothing it can look up), an environment block (system, shell, folder, date, git
  branch; required, since the gateway's CLI describes its own machine otherwise), always an
  explicit effort (the gateway runs thinking off without one), and the folder's `AGENTS.md` or `CLAUDE.md` (nearest first, 32 KiB cap, said when cut).
- **CI:** snapshot tests of the assembled prompt; the prefix stays byte-identical across turns of a
  session (providers cache a stable prefix).
- **Owner's PC:** judging answers. This is where most later tuning goes.

- **Outcome (2026-12-19).** `prompt.rs`: a system prompt of Switch's own (no text taken from
  OpenCode or Codex), an environment block (system, shell, folder, date, branch read from
  `.git/HEAD`, worktrees too), and the project's instructions: in each folder from the tab's up to
  the root, `AGENTS.md`, else `CLAUDE.md`, nearest first, cut at 32 KiB with a note. Assembled once
  per session, so every request of a session sends the same text and the provider's cache holds.
  Since 2026-12-20 the date and branch follow the user's message in a note instead, so that a
  session opened again on another day or branch keeps its cache too.
### N6. Provider settings and the keys (2 to 3 days)

- **Adds:** Settings › Native agent: one row per endpoint of the gateway, each with its format
  (OpenAI-compatible or Anthropic), base URL, models (read from `/v1/models`), context window
  per model (the gateway's ids, such as `sonnet[1m]`, may be unknown to oi-kit's catalogue, so
  the override of D8 is the usual case here), API key (write-only field,
  "Saved" / "Not set", Remove), and **Test** (one tiny request off the window thread). Key storage
  per decision D4. The toolkit's settings form and `FieldInput` are used whole (`AGENTS.md`, rule 2).
- **Touches:** `B/dialogs/` settings pages, `C/config`, a new `C/secret.rs` or `B/` module.
- **CI:** config round trip; the key never in `config.json`, a saved tab row, a log or a
  screenshot test; offscreen shots of the page. Storage tested on each system as far as the runner
  allows (the Windows runner has Credential Manager).
- **Owner's PC:** a real key saved, read back after a restart, removed.

- **Outcome (2026-12-19).** `C/config/native_agent.rs` (endpoints under `nativeAgent`: name,
  format, address, key variable, models with their windows) and `C/secret.rs` (Credential Manager
  on Windows, the login Keychain through `/usr/bin/security` with the key on its standard input on
  macOS, a file only the user can read beside the settings on Linux). Settings › Native agent
  (`B/dialogs/settings/native_page.rs`) shows only with `--native-agent`: per endpoint its format,
  address, a write-only key field with Save and Remove, a key variable instead, Read models
  (`/v1/models`; a window the endpoint gives wins, then oi-kit's catalogue, then one typed here)
  and Test (one short request), both off the window thread. Tests: the key never in the settings
  file or the page's state once saved, the store round trip on Linux and Windows, the page's
  labels fitting at 760 and 1280 px in both themes.
### N7. The native tab (3 days)

- **Adds:** `B/native_chat` (the `Port`, the mapping) and `B/native_chat_tab.rs`: "New native agent
  tab…" in the ⋯ menu and the palette, the folder picker, a saved row
  `{"kind":"native","folder","session"}` in `terminal-tabs.json`, reopening from the JSONL file.
  Mapping: text and reasoning pieces to `Assistant` items with `Status::streaming`; a tool call to
  a tool item whose card comes from `ToolCard::from_input`; its result into the same item;
  `Event::Ask` to `Ask::Permission`; run state, `Activity` steps, model name, context use in
  `Status::panels`; queue-while-busy through the pane's existing outbox states.
- **Pane:** controls with nothing behind them are hidden for a native tab: agent picker, slash
  commands, revert, Agents and MCP panels, Chat ⇄ Terminal. Found by reading each control's
  condition, not by guessing from `Status::default()`.
- **CI:** hub-level tests with the fake provider (as `B/opencode_chat/hub/tests.rs`): a whole turn
  with an Edit that asks and is allowed; reject; Stop; overflow and resync; close while running.
  Offscreen shots: a turn with each card, the ask card, the empty tab, the "no key set" notice.
  `resume_tabs` identity and autosave tests for the new row kind, including an older Switch
  reading a file with a `native` row (it must skip it, not lose the others).
- **Owner's PC:** first real use. Attention and notifications for a native tab waiting on an ask.

- **Outcome (2026-12-19).** `B/native_chat.rs` (the `Port`: the session's events and conversation
  to `Update`s, rebuilt only when the conversation's version moves and sent as a diff; streamed
  text shown from the events until the stored message has it) and `B/native_chat_tab.rs` ("New
  native agent tab…" in the main menu with `--native-agent`, the folder picker, the first endpoint
  with a model, the history at `<settings folder>/native/<folder>-<hash>/<session>.jsonl`). Saved
  as `{"kind": "native", "folder", "active", "session", "endpoint", "model"}`, which has no `id`,
  so an older Switch skips it and keeps the rest. The pane (`set_native`) hides the agent chip,
  slash commands, /compact, Attach, Open in terminal and the undo button, and a reject with a
  reason leaves the call unrun and sends the reason. Found on the way and fixed in the agent: an
  answer given the moment an ask arrived could leave the session queued behind a turn that no
  longer ran. Not done: the palette entry; the side panel's MCP and Agents sections still show,
  empty. Tests: a whole turn, an edit that asks and is allowed, a reject with and without a
  reason, Stop with a queued message held, refusals putting their text back, the saved row and
  reopening from the file, pictures of the empty pane and an ask in both themes.
### N8. Handover out of a native tab (3 days)

- **Adds:** the tab's context size from the last record's `usage` and the window from Settings.
  At the hard point (the existing **Roll over at** setting) the tab offers or starts a handover by
  the existing **Hand over automatically** setting. `Handover::read` reads the tab's JSONL (it is
  in Claude Code's shape). The summary is written by the tab's own provider and model through a
  tool-less request (`Handover::make`'s closure), so no OpenCode and no Claude account is needed.
  **Continue here** starts a fresh session in the same tab with the handover as its first message
  (`Command::Handover`); the old file stays. **In a Claude tab** and **In OpenCode** use the
  existing paths. If the provider refuses a request as too long before the point was reached, the
  turn stops with "Context is full" and the handover card, never a retry loop.
- **Touches:** `B/auto_handover.rs` (a source that is not a Claude process),
  `B/handover_in_place.rs`, `B/compact_runner.rs` (third writer), the handover dialog's source rules, `docs/DESIGN.md`.
- **CI:** with the fake provider: reaching the point offers or starts by setting; the summary
  request holds only what the data boundary allows; in place makes a new session and file; too-long
  error path. The divider and `marks.json` completion mark for a native source.
- **Owner's PC:** a real long session handed over in place and into a Claude tab.

- **Outcome (2026-12-19).** "Hand over to a new session" in a native tab's menu: `Handover::read`
  reads the tab's file, the summary is written by the tab's own endpoint and model in tool-less
  requests (`probe::complete`, the same untrusted-data system text as OpenCode's summarizer), and
  the tab goes on in a new session with the handover sent as its first message; the old file
  stays. The point is Settings › Handovers' own: past it, Ask first says so once and Automatic
  starts it when the turn is idle; a conversation the model refuses as too long is said even with
  the setting off. Not done: "In a Claude tab" and "In OpenCode" from a native tab, the per-tab
  point override, the divider and `marks.json` mark, and `docs/DESIGN.md`.
### N9. The memory comparison (2 days, section 7)

- **Outcome (2026-12-19).** `tools/agent-mem.ps1` and `tools/agent-mem/task.md`, and the steps
  below in section 7. The comparison itself is the owner's to run. The CI guard is
  `crates/agent/tests/memory.rs` (Linux): three sessions of a 150-call turn each must add less
  than 60 MB of resident memory; a debug build added about 30 MB in a cloud session.
## 7. The memory comparison (item N9)

**Question:** on the owner's PC, how much memory does one more agent tab cost, native against
OpenCode, on the same work? Switch no longer opens OpenCode tabs (#232). Run OpenCode
separately and record the version and front end used.

- **Where:** Windows 11, the owner's PC, release build. Windows is where the complaint was made and
  where both are used. A Linux run on CI is a second, weaker data point (no real model).
- **What is counted.** OpenCode side: the OpenCode server process and every process under it
  (shells, language servers, MCP servers it starts), attributed to the tab. Native side: Switch's
  own process, as the **difference** to a baseline taken with the same window and no agent tab,
  plus the tab's shell children. The gateway runs on another machine (owner, 2026-12-19), so its
  CLI processes are not on the PC and not counted; OpenCode is pointed at the same gateway. Counted both ways so neither side hides memory in a child or in
  the host.
- **Measure:** private bytes (commit) and working set, sampled every 2 seconds, peak and median.
  Private bytes is the headline: working set drops when Windows trims, and Switch itself trims
  idle Claude tabs (`B/tab_memory.rs`).
- **Tool:** `tools/agent-mem.ps1` (new, PowerShell 7): given process ids or names, walks the trees,
  samples, writes a CSV and a summary. `B/tab_memory.rs` already reads working sets the same way.
- **The task:** one written prompt, kept in `tools/agent-mem/task.md`, run in a fresh clone of
  this repository at a fixed commit: read a named module, find three things with Grep, make a
  small edit in two files, run `cargo check`, report. The same provider and model on both sides
  (OpenCode pointed at the same endpoint). Three runs each, fresh start each time.
- **Points sampled:** (1) app open, no agent tab; (2) one tab open, idle, before the first
  message; (3) during the task, peak; (4) after it, idle for 5 minutes; (5) a second and a third
  tab opened and run, for the cost of each extra tab; (6) after a long session (about 150 tool
  calls, or the handover point), for growth.
- **CI part:** on `ubuntu-latest`, the fake provider plays a recorded 150-call session into three
  native sessions and the test asserts the process's resident memory grew by less than a set
  bound. It guards against regressions; it is not the comparison.
- **Success (decision D6, decided by the owner 2026-12-19):** the first native tab adds at most **60 MB** private bytes
  at peak and each further tab at most **25 MB**, shells aside; and one native tab costs at most
  **a third** of one OpenCode tab at points 3 and 6. Memory at point 4 is back within 10 MB of
  point 2 plus the history's size.
- **Result:** a table in this file, the CSVs attached to the pull request. If it fails, the first
  suspects are the embedded catalogue, per-pass copies of the conversation in the loader, and
  unbounded tool results kept in memory; each has a known cut.

### Steps on the owner's PC

Built: `tools/agent-mem.ps1` (samples a process and everything under it every 2 s into a CSV and
prints peak and median of private bytes and working set) and `tools/agent-mem/task.md` (the
task). Not yet run on Windows: written in a cloud session without PowerShell.

1. Build the release once: `cargo build --release --locked -p claude-switch`. Clone this
   repository at a fixed commit into a scratch folder for the task (the same commit every run).
2. In Settings › Native tabs › Models, add the gateway's Claude endpoint (Anthropic format),
   read the models and test it. Point OpenCode at the same gateway and model.
3. **Baseline:** start Switch with no agent tab and run
   `./tools/agent-mem.ps1 -Name claude-switch -Label baseline -Seconds 120`. Note the private
   bytes median: it is subtracted from every native figure.
4. **Native, three runs:** each from a fresh start of Switch. Start
   `./tools/agent-mem.ps1 -Name claude-switch -Label native-N -Seconds 900`, open one native tab
   on the scratch clone, wait 30 s (point 2), paste `task.md`, allow the edits and the
   `cargo check` when asked, then leave it idle 5 minutes (point 4). For point 5, open a second and
   a third native tab and give each the same task.
5. **OpenCode, three runs:** use the same clone and model in OpenCode. Sample the window or CLI,
   server and child processes by ID; see [OPENCODE-BORROW.md](OPENCODE-BORROW.md) for what to count.
6. **Long session (point 6):** in each app, keep giving follow-up tasks until about 150 tool calls
   or the handover point, sampling the whole time.
7. Attach the CSVs to the N9 pull request and fill the table below from the printed summaries:
   native figures minus the baseline, OpenCode's as they are.

| Point | Native private MB (peak / median) | OpenCode private MB (peak / median) |
|---|---|---|
| 2 one tab idle | | |
| 3 during the task | | |
| 4 idle after 5 min | | |
| 5 each extra tab | | |
| 6 after a long session | | |

The gate (D6): first tab at most 60 MB, each further tab at most 25 MB, at most a third of
OpenCode's at points 3 and 6, and point 4 within 10 MB of point 2 plus the history's size.

## 8. Decisions for the owner

All decisions are taken (owner, 2026-12-19): the suggested picks for D1 to D6, D8, D9 and D10,
and his gateway for D7.

| | Decision | Options | Pick |
|---|---|---|---|
| D1 | How oi-kit is pinned | (a) exact crates.io version; (b) git revision of Goose `main`; (c) vendor the three crates | Decided (owner, 2026-12-19): **(a)**, newest alpha at N0. (b) only for a fix not yet released. |
| D2 | `oi-kit-providers` or our own providers | (a) depend on it (60 providers come along, both formats covered); (b) write the two we use on `oi-kit-provider-types` (about 1,200 lines, adapted from `openai.rs` and `anthropic.rs`, Apache-2.0 headers kept) | Decided (owner, 2026-12-19): **(a) first.** Switch to (b) if N0 shows more than +8 MB or a TLS problem. With two formats, (b) costs about twice what it did. |
| D3 | History format | (a) Claude Code's record shape, in Switch's own folder; (b) oi-kit's `Message` JSON, with an adapter for handover and views | Decided (owner, 2026-12-19): **(a).** The handover, the decoder and later the Sessions list read it with no second parser. Cost: the shape is Claude Code's to change; we write a fixed subset and test it against `C/transcript`. |
| D4 | Where the API key lives | (a) OS store: Credential Manager, macOS Keychain through `/usr/bin/security` (as `C/keychain.rs`), Secret Service or a `0600` file on Linux; (b) a `0600` / user-only file everywhere; (c) the name of an environment variable | Decided (owner, 2026-12-19): **(a)**, with (c) also accepted. Never in `config.json`. |
| D5 | The shell tool's name on Windows | (a) `Bash` everywhere, description says PowerShell; (b) `PowerShell` on Windows (the card draws either) | Decided (owner, 2026-12-19): **(a).** One name keeps prompts and history the same on every system; models call `Bash` more reliably. |
| D6 | Memory targets | as in section 7, or the owner's own numbers | Decided (owner, 2026-12-19): **As in section 7.** |
| D7 | The provider to record and test against | — | Decided (owner, 2026-12-19): **his own gateway**, as an OpenAI-compatible endpoint for GPT and an Anthropic Messages endpoint for Claude. Fixtures recorded locally against it. |
| D8 | Model's context window | (a) a required number in Settings; (b) oi-kit's catalogue when it knows the model, the number as override | Decided (owner, 2026-12-19): **(b).** Handover cannot work without it, so "unknown" blocks the tab's start with a notice. |
| D9 | While the milestone is built | (a) hidden behind a flag until N8; (b) in the menu from N7, marked experimental | Decided (owner, 2026-12-19): **(a)**: `--native-agent` shows the menu entry and Settings page. Released builds carry the code but not the entry. |
| D10 | GPT through Chat Completions or Responses | (a) Chat Completions on the gateway's OpenAI endpoint; (b) Responses, if the gateway serves `/v1/responses` (keeps reasoning across turns for OpenAI reasoning models) | Decided (owner, 2026-12-19): **(a)** in this milestone; (b) is already in the roadmap (M6). Check in N1 whether the gateway serves Responses. |

## 9. Left out, on purpose

Comes after the milestone, roughly in this order if the memory numbers hold:

- **Saved permission rules** (Always, per command or path) and with them Codex's `command_safety`
  and `tree-sitter` parsers.
- **Sessions list, search and history import**: native sessions in Sessions, and reading old
  OpenCode history.
- **Revert and redo** of a turn's file changes; the Files panel's turn diff.
- **Subagents** (a Task tool, child sessions in the Agents panel) and per-agent models.
- **MCP client and the workers bridge** (`rmcp` is already in the build through oi-kit).
- **Compaction of our own**, if handover turns out not to be enough.
- **More tools**: TodoWrite and the Tasks panel (done in M2 P6), web fetch and search, question forms (done in M2 P5)
  (`AskUserQuestion`), background shells and the Shells panel, pictures in prompts.
- **Steering** a running turn (oi-kit has `steer.rs`); the milestone queues until the turn ends.
  Done in M2 P4: a queued message goes in after the step's tool results, wrapped in a
  `<system-reminder>` block so the gateway keeps its run, and shows unwrapped.
- **Responses API**, more than the two gateway endpoints, a model picker, reasoning effort.
- **Sandboxing** of commands (Codex's `windows-sandbox-rs` is a candidate).
- **A headless binary** so claude-workers can use the agent as an engine.
- **Retiring OpenCode** itself: nothing of OpenCode's is removed or changed in this milestone.

## 10. Not checked

- ~~Nothing was compiled.~~ N0 measured size, build time and TLS (section 6, N0).
- oi-kit's code was read at its README, manifests and public signatures, not line by line. How its
  loader copies the conversation per pass, and what `openai_compatible.rs` does with a provider's
  odd tool-call pieces, are for N1's tests to show.
- Which pane controls show with a mostly empty `Status` was not traced; N7 does it.
- ~~Whether crates.io has `alpha.17` yet.~~ It did not on 2026-12-19; alpha.16 is pinned.
- No model was called. How well a non-Claude model drives Claude Code-shaped tools is unknown
  until N7 on the owner's PC.
