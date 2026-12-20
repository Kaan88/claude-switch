# Where this stands and what is next

Updated 2026-12-14. Read `DESIGN.md` first.

## State

- **Last release:** 0.1.26 (tag `v0.1.26`, 2026-12-17): OpenCode subagents, the compact timeline, attention for OpenCode tabs, smooth wheel scrolling and reading anchors (#99 to #102). Its release review was a broad review of v0.1.25..main by `gpt-6.3-astra` (high) and Gemini Neon, read-only; their likely findings were fixed in #102 and re-checked by both. 0.1.25 (tag `v0.1.25`, 2026-12-17): the OpenCode chat by default, its sessions and the
  Chat ⇄ Terminal switch, #85 to #98. Its release review was a broad review of v0.1.24..main by `gpt-6.3-astra`
  (high) and Gemini Neon, both read-only; Astra's two blockers were fixed in #96 and #97, each reviewed again.
  Published on the owner's word without trying the build first (owner, 2026-12-17). 0.1.24 (tag `v0.1.24`,
  2026-12-15; its review fixes #77 to #81 were not reviewed again). 0.1.23
  (2026-12-14; #49 and #57 merged after it). 0.1.22 (2026-12-13). 0.1.20 brought Linux (AppImage) and macOS builds and Import
  sessions; 0.1.21 Claude Code 2.1.340's screens, goals that end on MET, your own Claude Code version; 0.1.22 Codex
  app-server logs on the Workers tab. `CHANGELOG.md` has the rest. CI runs on Windows, Ubuntu and macOS.
- **Work from here:** the items under "Open", newest first. The owner picks the order; when none is named, take them
  top down. Items under "Owner's live checks", "Parked by the owner" and "Belongs elsewhere" are not work to start.
- **Compatibility check (2026-12-14):** 2.1.346 passed whole in a local run (`tools/cli-compat.ps1`, PowerShell 7,
  account idiot) and was published on v0.1.23 by hand (`tools/publish-claude-code-ok.ps1`); #40 and #42 are closed.
  **The CI token `CLAUDE_CODE_OAUTH_TOKEN` has expired** (owner), so the daily `cli-compat` run cannot check new
  versions until the owner makes a new one with `claude setup-token`; until then, check locally and publish by hand.
- **DeepSeek for the check was tried and dropped (2026-12-14, PR #58 closed, issue #59):** Claude Code runs on
  DeepSeek's Anthropic-compatible API and all nine JSON-mode scenarios passed, but 34 of 37 terminal scripts differ
  (model and billing footer, picker, first-party settings), so it cannot stand in for the real screens. The secret
  `DEEPSEEK_API_KEY` stays in the repository, unused.
- **In a cloud session (Linux container, no Windows desktop):** `cargo build`, `cargo test --workspace`, clippy and
  fmt run there (the Linux port is in `main`); the Windows and macOS halves are checked by CI's other jobs, so push a
  branch, open a PR and let CI pass before merging. Not available there: the running app on the owner's PC, the
  owner's sessions, accounts and `%APPDATA%\claude-switch`, the workers MCP server, and Claude Code's real screens
  except through CI's `cli-compat` workflow and its recordings (artifacts `cli-compat-<version>`, readable with
  `gh run download`). Screens are checked with the offscreen screenshot tests (`--demo`, the `shots` tests), never by
  driving a desktop. Items that need the owner's machine (the housekeeping page's real folders, session records of
  ended processes) are built against fixtures and listed as not seen in the running app.
- **How the owner wants it done:** one Open item per branch; merge it once CI is green on all three systems, close
  the item (move it to "Completed follow-ups" with what was checked and what was not) and go on to the next without
  asking. Commit messages short and plain: a one-line summary and a paragraph on why. A release only after the owner
  says yes, and before it the Fable review and the open-PR check of the standing rule below. A bug found on the way
  that is not the item at hand goes into the TODO, not into the branch.
- **Toolkit:** gaps found here are rows CS21-CS25 in markdown-shared-rs PR #316 (merged
  2026-12-08); the app-pin table PR #314 is merged.
- **Standing rule (owner, 2026-12-06):** before every release tag, a Fable review of everything since the
  previous tag. The owner calls it a must. Also before every release tag: deal with every open pull
  request (merge, fix or close with a reason; owner, 2026-12-06).
- The toolkit (`markdown-shared-rs`) is a git dependency pinned to a revision of its `main`; raise the
  revision in `bins/claude-switch/Cargo.toml` to take a newer toolkit. A new pin must also be audited
  and added to `$reviewedGit` in `tools/write-third-party-notices.ps1` (licence still MIT, no new
  embedded files in the crates Switch ships), or the release run stops at "Unaudited git source". The
  script needs PowerShell 7 (`pwsh`). Then send the toolkit a PR for its app-pin table.

- Build: `cargo build -p claude-switch`.
- Hidden flags for trying things: `--demo`, `--theme light|dark`, `--shell <program>`, `--type <text>`,
  `--sessions-tab`.
- A new Claude Code version is checked with `tools/cli-compat.ps1` (by hand) or the `cli-compat`
  workflow (needs the `CLAUDE_CODE_OAUTH_TOKEN` secret, or `ANTHROPIC_API_KEY` as the fallback).

## Open

- **An automatic handover never lands in a chat that keeps being woken** (owner, 2026-12-20: "handover failed on this chat
  overnight. context is at 774k"). Claude tab, session `9c43a701`, point 400K. `handover-starts.log` has automatic starts at
  04:44 (370K) and 04:54 (396K), then none until 11:56, though the agent ended nearly every turn with `ROLLOVER: READY`. Worker
  reports started a new turn every few minutes. At 12:02 a summary was finished and saved (180 KB), but the chat did not
  continue from it. Probable cause, not proven (the log gives no reason): a turn that starts while the summary is written makes
  it count as out of date, and after two tries Switch stops trying. To do:
  - Log why a start was dropped, and say it in the tab: today nothing shows that the handover gave up.
  - Keep trying after a drop, with growing pauses, for as long as the chat is past its point.
  - Let it land: hold back reports of background jobs while the summary is written and deliver them to the continued session,
    or add what came in since to the finished summary instead of throwing it away.
  - At the hard limit, hand over with the last finished summary plus the newest turns rather than letting the chat grow.
  - The summary repeats every rollover note of the last turns (126 KB of 180 KB here): keep only the newest note.

- **Claude tabs' handovers: recent messages word for word, summaries in the background** (owner, 2026-12-20: "yes"). Right after
  the native tabs release, together with the entry above. The shared parts come with #174: keep the newest part of the chat, tool
  results included, as it was (growing with the model's window), and write the summary ahead of time, so that a handover is quick
  and a retry does not start over.

- **Spending limits well: six changes** (owner, 2026-12-20: "put all after release"). Not before the native tabs release. From a
  study of the owner's own jobs; full plans with risks and tests are in `SWITCH-IDEAS.md` and `METHOD.md`, kept on the owner's PC
  in `Desktop\temp_claude\usage-guide-2026-12-20`. In this order:
  1. **What a job, a session and a branch really used.** A worker's final counter covers its whole session, so a reused session
     shows many times the job's own use. Show this job, session and branch apart, with fresh input, cached input, output, model
     and effort, and say when the data are incomplete. `bridge.rs` (`Job::parse`, `scan_all`), `bridge/log/codex.rs`
     (`Pending::observe`), `worker_calls.rs::fill`, `workers_tab.rs` (`detail_facts`, `draw_details`). Count each response once
     and only turns this job started. 3 to 5 days.
  2. **One current note per handover.** Part of the first two entries above: one complete note plus what changed since, no new
     full note at every wake. `auto_handover.rs`, `rollover.rs` (`marker`, `note`, `compose`), `compact/focus.rs`. 2 to 4 days.
  3. **Reviews and fixes as one list.** Per change: the findings, their evidence, what the reviewer said to each fix, the reviewed
     commit; two ready briefs (full review, check of the fixes), and "Resolve disagreement" after two failed passes. A clean
     reply alone never allows a merge. Needs 1. 2 to 4 days.
  4. **Suggest a plan and effort before a job starts,** from the usage readings Switch already has; never switch by itself.
     `workers.rs` (`bills`, `job_effort`), `workers_page.rs`, `usage.rs`, `usage_warnings.rs`. 2 to 3 days.
  5. **Workers' routine reports in one digest** (about every five minutes); failures, questions and blockers at once. Needs the
     worker bridge: hiding rows in the app does not stop a turn. No report may get lost, a handover included. 4 to 7 days.
  6. **"Continue" or "Fresh with a brief"** before a large session goes on, from the last request's size, not the lifetime count.
     A hint only, and a small fix usually belongs in the same session. Needs 1. 2 to 3 days.

- **A save that ends can undo another window's endpoint change** (found 2026-12-20 in the review of #166; older than it).
  `crates/core/src/config.rs`, `carry_edits`, from `config_applied` in `bins/claude-switch/src/state/recovery.rs`: a save that did
  not touch `nativeAgent` brings another window's endpoint change into its result; an endpoint edited here meanwhile is carried by
  putting this window's whole `nativeAgent` on top, which brings back a removed endpoint or undoes that change, and the follow-up
  save writes it. The carried group needs the field-by-field merge `save_changes` already does.

- **Native tabs: everything that is left, for the next release** (owner, 2026-12-20: "do all items related to native tabs
  now"). The list by branch is in `docs/NATIVE-AGENT-ROADMAP.md`, M6. First of them: a long turn that fills the model's
  window fails, and nothing goes on by itself (`native_chat_tab.rs` `check_native_points` compacts only an idle tab).

- **Opening a session in another account should just work, without the question about copying the chat** (owner,
  2026-12-20: "the new prompt about copying the chat still pops up instead of automatically being handled"). Choosing the
  account is already the yes. Two questions exist; find out which one the owner sees, and end both:
  - Switch's own "Open as …? Copy and continue" (`actions/account.rs`, `actions.rs` `ask_waiting_resume`), asked on purpose so
    far. Where the user picked the account, start the `--fork-session` copy at once and say so in a small note with Undo.
  - Claude Code's "This session belongs to another account. Send a message to see your options." (since 2.1.339), in a tab that
    resumed the original instead of a copy (waiting tabs, restored tabs, the folder's default account, a login changed from a
    shell). Start such a tab as a copy from the beginning.
  Keep: the copy takes name and pin, and the original goes to the Recycle Bin only once the copy is verified
  (`account_copy.rs`; the branch `fix/transcript-record-types` repairs that check). Still ask where the account was not the
  user's choice, since the chat's text then goes to another account without their saying so. The copy starts with a cold cache.

- **Claude Code 2.1.332 to 2.1.353 against Switch** (read 2026-12-20: changelog, docs, strings in the installed program, our
  code; nothing was seen in the running app, though 2.1.353 passed the compatibility check). Most urgent first:
  1. Done (2026-12-20, see "Completed follow-ups"): transcript record types Switch did not know counted as "the
     conversation changed".
  2. **"Blocked by auto mode: Run anyway?" has no card in Chat** (since 2.1.347; since 2.1.353 only when auto mode gives a
     reason). `question/screens.rs:80` and `screen_permission_prompt` in `attention.rs` know only "Do you want to…" and
     "Would you like to…", so the "needs you" mark may be missing too. Record a block with a reason first. Offer once,
     this session, always. Medium.
  3. **Code Mode** ran in the owner's three newest sessions though it is documented as off by default: a `REPL` tool, the
     real calls as rows marked `isVirtual`, and `Poll`. Check Chat for doubled cards, false "may be waiting" and missing
     edits; show the real calls with the code folded away; add a compat script. Medium.
     **Resume too:** a Code Mode session resumes only with `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`, else Claude Code refuses
     (docs). Switch does not know the variable, so resume, account copies and same-session handovers of such a session fail.
     Read the `repl-mode` record and set the variable for that launch, or say why it cannot be resumed. Never a default: our
     own study (`research/plan-usage/study-2026-12-14.md`) found about 70% less on bulk MCP work and up to 36% more on small file
     tasks. The owner's three sessions were started outside Switch, in `C:\Users\kaank` and `Desktop\temp_claude`.
  4. "Claude Code's own point" assumes 95% of 1M (`auto_handover.rs:48`, `:1262`, text in `dialogs/settings.rs:193`); the default
     window is becoming 400K (since 2.1.334, compacting near 367K). `alias_key` maps `sonnet` to 4.6 and `haiku` to 4.5; both
     are 5.5 now. Small; the owner's own settings are not affected.
  5. Further accounts no longer read `~/.claude` instructions by themselves (2.1.347). Switch links `CLAUDE.md`, so it works;
     add `rules` to `share.rs:15` and warn when the link is broken. Small.
  6. `/changelog` (2.1.345) is missing from Chat's command list (`commands.rs:72`, `builtins.txt:77`). Small.
  7. Worth using, best first:
     - `claude agents --json --all`: working, blocked or done, and what a session waits for; backs up the screen reading. Medium.
     - The `Interrupt` hook (2.1.335): whether a person, another session or the system stopped the turn; for goals and tab
       marks. Small.
     - Hooks get the model and the context window size (2.1.345): better handover points. Small.
     - Resume failed or stopped workflows with `p` in `/workflows` (2.1.345): offer it on the workflow card. Small to medium.
     - `showNotificationPreviews` (2.1.348): sync and show it; no double notifications with Switch's own. Small.
     - `earlier_results` in `claude -p` JSON output (2.1.353): check whether the workers' reader loses answers without it. Small.
  Nothing of ours can be dropped: accounts, goals, usage, side questions, worktrees and handovers have no full replacement.

- **Signing in to another account from a plain shell replaces the main account's login** (owner, 2026-12-20: "changing
  sign in of claude from windows shell breaks main account login"). Seen on the owner's PC: after `/login` in a shell the
  main account and a second one held the same login. Cause: the first account is `~/.claude` and `~/.claude.json`
  (`accounts.rs` `claude_json`, `primary_cli_dir`), which is also what `claude` uses in any shell without
  `CLAUDE_CONFIG_DIR`; the other accounts have folders of their own and are not affected. To decide with the owner:
  - (a) give the main account a folder of its own like the others, so shells and Switch never share a login. The clean
    fix; it needs a careful move (login, `.claude.json`, trust, MCP servers, running tabs, the macOS Keychain item,
    sessions and settings that are shared with `~/.claude`).
  - (b) notice that the main login changed outside Switch, say so, and offer "Sign in again as …" or "Keep the new one".
    Small. Today only the note about two accounts on one login can show it, and only when the new login is already
    another account in Switch.

- **Side panel: running subagents, workers and shells belong at the top** (owner, 2026-12-20, seen in OpenCode chats:
  "in a random order within the list, not visible unless I scroll down instead of being pinned to the top"). It affects
  native tabs too, which use the same panel (`view/opencode/panel.rs` `build_cards`). Read in the code, not reproduced:
  - Agents: all subagents come first, finished ones included, and worker jobs after them, so a running worker sits below
    every finished subagent. Sort both as one list: active first, newest first, then the ended ones.
  - Shells: the panel draws the list as it comes. OpenCode's is sorted with active ones first (`reducer.rs:383`); a native
    tab's is not (`native_chat.rs` `shells`), oldest first, so a running shell is at the bottom. Sort in the panel, for both.
  - To check: whether the panel keeps its scroll position when something new starts above it, and entries whose start
    time is unknown (0 or none).

- **Reminder: Fable research on OpenCode and our optimizations** (owner, 2026-12-20): what else to borrow from OpenCode
  and where Switch can be made lighter and faster. Before the stable work on native tabs, not now: first comes an
  almost feature-complete test build. Start from `docs/OPENCODE-BORROW.md`, which holds all of the first research.
- **Native tabs: the memory round, for the stable version** (owner, 2026-12-20: "leave optimizations for stable"). The
  seven places, the code to borrow and how to measure against OpenCode 2.6 are in `docs/OPENCODE-BORROW.md`. After the
  Fable research.

- **Reminder: go over Settings as a whole with the owner** (owner, 2026-12-20): "it probably needs
  reorganization and redesign." Not to be started alone, and after the first usable version of native
  tabs. Bring an inventory of every page and setting, and a proposal with pictures. To look at: what
  applies to Claude tabs, OpenCode tabs or native tabs is hard to tell (Handovers' "continue in" was
  taken by native tabs by mistake), and Settings › Native agent grows long (endpoints and all
  providers, search, rules, MCP servers, instructions, skills, waits).

- **Native agent: what the Fable review left** (2026-12-19; `docs/NATIVE-AGENT-HANDOFF.md`, "Left, with
  the reason"): subagents' edits not undone; no lock between two writers of one session file; the Linux
  sandbox does not limit chmod or chown outside the folder; and the lows listed there.

- **Native agent: end of turn told before the session settled** (found 2026-12-19 while building M5). A
  session queued its Idle event before it marked itself not running, so a reader woken by Idle could still see it
  running and wait for a wake that never came: a subagent's driver then hung, which is likely why
  `subagents_show_in_the_agents_panel...` failed in full runs. Fixed on its own branch `native/fix-idle-order`
  (Idle queued once the state is settled, the wake after the lock is let go); it merges after N9.
- **Native agent tab, first milestone** (owner, 2026-12-19; `docs/NATIVE-AGENT-PLAN.md`, roadmap in
  `docs/NATIVE-AGENT-ROADMAP.md`). One branch per step N0 to N9, merged when CI is green on all three systems; N9 (the
  memory comparison) needs the owner's PC. Done: N0 (oi-kit pinned, licences, size +6.5 MB on Windows), N1 (model
  client and loop; the owner still records the two fixtures with `examples/record.rs`), N2 (history), N3 (Read, Grep,
  Glob), N4 (Write, Edit, Bash, asking first), N5 (system prompt), N6 (settings and keys), N7 (the native tab), N8
  (handover in place), N9 (the sampler; the numbers are the owner's). The memory comparison is the owner's to run on
  his PC (steps in the plan, section 7).
- **Native agent M2, a tab to leave working** (owner said go on without the memory numbers, 2026-12-19, E0;
  roadmap M2). Each item on its own branch, stacked on the first milestone's, merged in order. Done: P6 (TodoWrite and
  the Tasks panel), P3 (a reason with No is the call's result), P4 (steering after a step's results, Take back), P5
  (questions as a form), P10 (waiting marks kept over a restart; a closed tab's questions ask again), P2 (Codex's
  command checks, tree-sitter), P1 (Always and saved rules per folder, the tab's switch for edits, Settings list;
  E3 as the owner chose), P8 (pictures), P7 (model picker and effort), P9 (tokens and the estimated cost, E9), and
  the `--native-agent` flag is off (the tab is in the menu, marked experimental). M2 is built; it merges after the
  first milestone, in order.
- **Native agent M3, sessions and undo** (owner chose M3 next, 2026-12-19, E12; roadmap M3). Each item on its own
  branch, stacked on M2's. Done: S1 (native sessions in the Sessions list and Ctrl+K, titles), S2's `/sessions`
  picker and slash menu, S6 (earlier pages), S5 (background shells), S3 (undo and redo; E1: copies of edited files), S4 (the
  turn's diff), S2's custom commands (E4: Claude Code's folders). M3 is built; it merges after M2, in order.
- **Native agent M4, subagents, MCP, workers, browser** (roadmap M4). Done: A1 (subagents, Task, `/subagents N`,
  the Agents panel; E10 as the owner chose). Added A6 (Chrome and Firefox through OpenCode Browse as an MCP
  server, after A3; the owner chose this over a stopgap, 2026-12-19). Added A7 to A9 (ChatGPT sign-in, owner 2026-12-19:
  check OpenAI's docs first, then the Responses format and the sign-in). A2 (agent files from Claude Code's folders). A3 (MCP client, E5 as the owner chose: Settings' own list,
  copied once from OpenCode's local servers when the first native tab opens; a project's `.mcp.json` server shows as
  "not allowed yet" until `/mcp allow NAME`, kept per folder while its entry stays the same; MCP tools always ask).
  Left out of A3: HTTP servers (stdio only), and stopping a stuck server from the panel. A4 (Settings › Native agent lists the MCP servers with a switch and
  Remove, adds one from a command line, copies OpenCode's again, and lists the allowed project servers with
  Remove; a change reaches a tab with its next session). A6 (Chrome and Firefox through OpenCode Browse, MIT, used as
  it is: Settings › Native agent has a switch once `browse` is on the path or in `~/.local/bin`; Switch never installs
  it. The entry runs `browse mcp --tools plain`, so each browser action is its own tool; reading tools (snapshot,
  screenshot, tabs, status, wait_for, console, network) run unasked, the rest ask. OpenCode's newer `mcp.servers`
  shape is read too, and an imported Browse gets `--tools plain` unless it chose. A server's own instructions go at
  the end of its first tool's description). Not checked here, needs his PC: Browse with Chrome and Firefox on
  Windows, screenshots reaching the model, and `handoff` within the 10-minute call limit; Browse's relay belongs in
  the N9 memory numbers. A5 (workers: a `run` call of an MCP server whose answer says "started job_…" shows as a job
  card in the Agents panel, gone with an undone turn; the bridge's state folders include the native MCP list's
  `WORKERS_STATE_DIR`; the update check reads the native list's bridge like OpenCode's). Left out of A5: state folders
  set by a project's `.mcp.json` server allowed with `/mcp allow`. A7 (checked: OpenAI's docs open plan usage to
  open-source apps that run locally, no waitlist; details in docs/NATIVE-CHATGPT-SIGNIN.md). A8 (an endpoint's format can be "OpenAI Responses":
  `/v1/responses`, the system prompt as `instructions`, `store` off, streamed, the effort as `reasoning`; checked
  against the test server only). A9 (Settings › Native agent has "Sign in with ChatGPT":
  it adds a ChatGPT endpoint in the Responses format, opens OpenAI's sign-in in the browser, registers Switch on the
  first sign-in, and keeps the tokens in the credential store in pieces, since Windows keeps at most 2560 bytes in one
  credential; the access token is refreshed two minutes before it ends, one refresh at a time; Sign out ends it at
  OpenAI too; "Open" shows ChatGPT's usage page). Checked against a test sign-in server only: the first real sign-in
  needs his PC, and the loopback path `/auth/callback` is a guess OpenAI's docs did not name. Not done: the ID token's
  signature is not checked (only its nonce; the token came straight from OpenAI over TLS). M4 is built.
- **Native agent M5, long sessions, in and out, retirement** (roadmap M5). Done: L1 (compaction, as E2 chose:
  `/compact` and "Compact this conversation" in the tab's menu, and the automatic point of Settings › Handovers, always
  a compaction in the same session and a quiet one; the summary is written by the handover writer in Settings, with the tab's own model only
  when no other can, and the session goes on from it in the same file; at the Settings point it lands at once, and on a
  tab whose cache lasts between turns an automatic one may land from half the point once the tab has been idle for the
  wait of its endpoint in Settings › Native agent, each endpoint's own: 55, 28 or 30 minutes by format). L9 (WebSearch, as E8 chose: a list of
  search providers in Settings › Native agent, SearXNG, Brave Search, Tavily or Exa, one used at a time, keys in the
  credential store; SearXNG answers only once its `settings.yml` lists `json` under `search.formats`; it asks before
  each search). L7 (docs: `docs/NATIVE-AGENT.md` and the README; OpenCode stays the default and is not
  removed until the owner says native tabs work as well or better, E7; the wiki is a separate repository and was not
  updated). L4 (no feature, E6: `crates/agent/examples/convert_opencode` converts the owner's OpenCode
  history once, through OpenCode's server, dry run by default and `--write` to write; tested on sample rows only, not
  yet on a real server). Still to do: L8 (his PC). Also done:
  L5 (WebFetch: one page as text, HTML as Markdown, cut at 100000 characters; it asks first like a command). L6 (skills from Claude Code's
  folders, `~/.claude/skills/<name>/SKILL.md` and the project's, as E4 chose: the Skill tool lists them and loads one
  without asking; a project's hides a user's of the same name). L2 (the handover preview's "Open in…" offers "In native agent" once an
  endpoint has a model: a new native tab in the session's folder sends the handover as its first message; the
  original session is kept). L3 (each native endpoint's models are writers in the handover dialog, after a consent of their
  own per endpoint; the remembered OpenCode model that automatic handovers use is left as it was. A native endpoint's
  model can also be the search-by-meaning model, in Settings › Sessions, under the same ask before anything is
  sent).
- **Flaky agent test** (found 2026-12-19 while building M4 A2). `a_message_sent_the_moment_the_asks_arrive_starts_
  the_next_turn` (crates/agent/tests/write_tools.rs) failed once in seven full runs of the agent's tests on Linux,
  under load, and not in 25 runs of its own file. The failure text was not kept. Look for a race between `send`
  closing the asks and `settle` reading the end of the turn.
- **Flaky subagent tab test** (found 2026-12-19 while building M4 A4). `native_chat::tests::subagents_show_in_the_
  agents_panel_ask_through_the_tab_and_open_on_their_own` passed alone every time and failed in 2 of 3 full runs of the
  app's tests on the cloud machine, at its 20-second wait. Not looked into yet: find what it waits on under load.
- **Native agent: the gateway session header** (owner, 2026-12-19, from the Magic Context research). Done on its
  own branch, after M3's: every native session sends `model-gateway-session` with its id. Not measured yet: compare
  cache writes and reads on a second turn in the Context panel. A follow-up the research suggests and the owner has
  not asked for: hand a Claude tab over only when its cache is cold or near 160K, about 1 to 2 days.
- **Automatic handover when the tab's account is out of usage** (owner, 2026-12-18). The stale warning's in-place
  handover has the summary written only by the account the tab runs as (and the one it opens as, if different:
  `helpers::writer_accounts`). When that account has hit its weekly or session limit, the Haiku summary fails
  ("Claude did not write the summary on <account>: ... You've hit your weekly limit"), the card says "Handover
  stopped" and Switch falls back to the dialog. Continuing in place could not work anyway, since the tab itself runs
  on that account. Instead: when the tab's account is known to be out of usage (the limit reader or the failure's
  text), skip the in-place try and open the handover dialog with "Hand over to <another account>" preselected, and
  let that account (or OpenCode, when chosen) write the summary. No failed run, no error card. The dialog's existing
  account and consent rules stay as they are.
- **Flaky `blocked` compat recording on 2.1.351** (2026-12-17). Run 50101399223 passed 5/5 only on its second
  recording; the first read both idle states (`refused`, `closed`) as `unknown` (no input, no send, no mode) while
  the list and marks read fine. The artifact keeps only the second recording, so the cause is unknown: if it recurs,
  keep the failed try's recordings and see what the idle screen showed. Seen twice (2026-12-18): run 50078219754
  (`--only blocked` too) read both idle states the same way on its first try and fine on its second. Both times it was
  the run's first Claude Code start on a fresh runner; in full runs, where `blocked` is fifth, `refused` read fine.
  `mode` came back `-` as well, and `mode` reads only the four rows under the cursor, so the cursor was most likely not
  on the input row (or something stood between it and the footer) for the whole session, not a screen read half
  drawn: `refused` is snapped after 1.5 s of quiet, and the dialogs in between read fine. A failed try's recordings
  are now kept beside the final ones (`<script>.try1` in the artifact): on the next occurrence look at its
  `refused.txt` and `log.txt` (the cursor of each snap).
- **Windows test that once failed in a full run** (2026-12-17): `run::tests::an_unseen_run_reports_what_a_failing_program_said_and_nothing_for_a_good_one`
  did not report success for `cmd.exe /d /c echo fine`; the message was not kept, so the cause was never confirmed.
  The test no longer depends on the 30 s handoff limit and now prints the error: the next failure's message tells
  whether it was the exit code, a lost exit (after two minutes) or a ConPTY spawn failure.

## Logged review findings (not blocking)

Fable review of feature/gate-opencode-workers-bridge at d71ed161, 2026-12-18: the update gate matches OpenCode's
config per file rather than as OpenCode's merged config, and a hand-edited non-absolute bridge path holds the update
(with a reason) rather than being resolved; both left as they are.

Fable review of feature/stop-opencode-server-on-exit at fc68151b, 2026-12-18 (stopping the server Switch started; paths
relative to `bins/claude-switch/src/`):

- **Unlikely (low)** — `opencode_chat/link/exit.rs` `stop_started`. Between the identity and work checks and
  `opencode service stop` there is a gap: the CLI stops whatever `service.json` names when it runs.
- **Unlikely (low)** — `opencode_chat/link/service.rs` `start_opencode_service`. When the "before" read fails for
  another reason than "not found", a server another app starts at the same moment can be noted as ours. Note nothing
  unless the before read failed with "not found".
- **Unlikely (low)** — `resume_tabs_side.rs` `others_running`. A Switch running on another data folder is not seen.
- **Likely (low)** — `opencode_chat/link/exit.rs` `STARTED`. Kept in memory only: after an update restart the server
  is orphaned (the new process never stops it), as it is when a second window started it and closes last.
- **Unlikely (low)** — `opencode_chat/link/exit.rs`. A start still running at the quit is not noted.
- **Unlikely (low)** — `opencode_chat/hub.rs:571`. It joins the start thread, which can sit up to 60 s in
  `opencode service start`; check whether that join is on the quit path.
- **Unlikely (low)** — `opencode_chat/link/exit.rs` `stop_started`. Only running jobs are asked for, and a 404 or 405
  job list counts as no jobs.
- **Unknown (low)** — `opencode_chat/link/exit.rs` `stop_started`. Live check: does a session waiting on a permission
  prompt or a question show as not idle in `/api/session/active`? If not, the server is stopped under it.
- **Likely (low)** — `main.rs:294`. The stop's outcome is dropped; add a debug log.
- **Likely (low)** — `app/events.rs` `finish_exit`. No unit test covers the arm gating (restart, second window,
  another window running).

Fable re-check of feature/opencode-worker-jobs at a76d310c, 2026-12-18 (bridge state folders and worker jobs; paths
relative to the repository):

- **Unlikely (low)** — `crates/core/src/bridge/folders.rs` `local_dir`. A junction or symlink on a local drive that
  points to a network share passes the check. Canonicalize each folder in the scan job and run `local_dir` on the
  result.
- **Likely (low)** — `crates/core/src/bridge/folders.rs` `in_project`. Approvals may be under-detected: the owner's
  `.claude.json` has no non-empty `enabledMcpjsonServers` in 98 projects, and newer Claude Code may keep the choice in
  `.claude/settings.local.json`. Check with a real approved server.
- **Unlikely (low)** — `crates/core/src/bridge/folders.rs:281,294`. One `.mcp.json` open under two accounts
  overwrites itself, because `Folders.read` is keyed by path alone.
- **Unlikely (low)** — `crates/core/src/bridge/folders.rs:267–271`. Each open project parses the account's whole
  `.claude.json` again on every change of it.
- **Unlikely (low)** — `bins/claude-switch/src/bridge_folders.rs:84`. The `looking` flag stays set if `refresh`
  panics, and the configs are never looked at again; clear it with a guard.

Fable review of v0.1.24..a6bdac95, 2026-12-17 (paths relative to `bins/claude-switch/src/`; it did not read
`opencode_chat/session.rs`, `hub.rs`, `reducer.rs`, `view/chat/submission.rs` or `question/blocked.rs` in full):

- **Unlikely (low)** — `resume_tabs_pictures.rs:142–160`, `resume_tabs_disk.rs:65`. One saved picture file removed or
  changed from outside (antivirus, a cleaner, a partial backup) makes the whole tab snapshot unreadable at start: no
  tab is offered, text-only ones included. Nothing is deleted. Load the rows and mark only that prompt unavailable.
- **Unlikely (low)** — `opencode_chat/session/send.rs:880–922`. Take Back on an `UncertainConfirmed` message (a lost
  POST, absent from inbox and messages) returns the text without asking the server again; if OpenCode registered it
  late, sending it again (new id) delivers it twice.
- **Unlikely (low)** — `view/opencode/mod.rs:3008–3018`. An armed handover has no deadline while OpenCode connects:
  if the server comes up minutes later, the approved prompt is sent then. Add a deadline or a visible "will send when
  connected" state.

Same-session compaction review, 2026-12-18 (paths relative to `bins/claude-switch/src/`):

- **Unlikely (low)** — `handover_in_place.rs` `in_place_compacted`, `view/chat/in_place.rs` Prompt arm. The moved floor can give a false skip ("another message is already in progress") if Claude Code's own command record for `/compact` is read one poll after the boundary; check against a real transcript.
- **Unlikely (low)** — `view/chat/in_place.rs` `late_compact_tick`. It sets `auto.ask = false` even when the ask came from an AskUser decision, not the timeout; it is set again on the next decision.
- **Unlikely (low)** — `auto_handover.rs` `late_compact`. It stays set after a `/compact` error or Esc until the next compaction, session change or relaunch, and keeps the tab polled meanwhile.
- **Unlikely (low)** — `view/chat/in_place.rs` compact Prompt arm. A minimized window holds the continue message until it is restored, possibly hours later; consider skipping it after a long hold.
- **Owner's choice** — `handover_in_place.rs` `in_place_compacted`. The accepted idle offer also sends "Continue where you left off" though the agent had finished its turn; worth a look in use.

### v0.1.27 release review, 2026-12-17

- `account_copy.rs:306,378–390,463–493`, `delete.rs:515–522` — A write to the running copy during adoption can fail the final stamp check. Switch warns and keeps the original as a duplicate without retrying deletion.
- `actions.rs:1109–1139`, `delete.rs:886–897,932–945` — The pre-existing “Open a copy, then delete the original…” flow can delete the original without checking that the copy contains the full conversation.
- `view/chat/clipboard.rs:186–188`, `opencode_chat/types.rs:135–153`, `opencode_chat/link/sse.rs:19–20,106–107`, `opencode_chat/hub.rs:1564–1569` — Six pictures of about 17 MiB each pass both size checks, but their base64 echo exceeds the 128 MiB SSE frame limit and disconnects the shared OpenCode connection.
- `opencode_chat/session/reducer.rs:255–264,1367–1397`, `crates/core/src/transcript.rs:121–159` — Loading many pictures can accumulate spill files without a combined limit on disk space or open handles.
- `view/opencode/composer/pictures.rs:199–202,295–300` — If the preview queue fills between clipboard decoding and PNG
  preparation, the accepted picture fails for good and must be pasted again (the restored-thumbnail retry does not cover it).
- `view/opencode/composer.rs:1615`, `view/opencode/mod.rs:1829–1831`, `opencode_chat/session.rs:2336–2339` — Sending a paste
  card of only whitespace clears it from the box, and the worker acknowledges it without sending or returning it.
- `opencode_chat/session/ancestry.rs:45,67–73,79–80,117–118` — Leaving a child conversation before its nested child's lookup
  completes, then reopening it, can keep an unverified cached edge and bring back a blank "Subagent" row.
Tab activity marks review, 2026-12-17 (paths relative to `bins/claude-switch/src/`):

- **Unlikely (low)** — `app/events.rs:176–178`, `dialogs/settings/peek.rs:58–60`, `dialogs/settings/pages.rs:298–299`.
  Holding Space in Settings (Peek) with a working tab under the pill: once the fade settles Peek counts as uncovered,
  and mark-only draws paint over the pill (y 50–82 vs marks 55–71). Include the pill's bounds in overlay coverage.
- **Unlikely (low)** — `app/events.rs:165–171`, `termapp/paint.rs:52–62`. A mark-only frame delivered just after a
  cursor blink deadline composes inside the mark clip, so that blink does not reach the cursor pixels. Re-request the
  retained animation regions when it happens.

OpenCode panel review, 2026-12-17 (paths relative to `bins/claude-switch/src/`):

- **Unlikely (low)** — `view/opencode/panel.rs:647–662`. In a window short enough for the whole panel to scroll,
  scroll until the tabs are visible. If Magic Context disappears, the tabs can jump out of view and leave you
  partway down the card list.

OpenCode paste card review, 2026-12-17 (paths relative to `bins/claude-switch/src/`):

- **Unlikely** — `resume_tabs.rs:654`. A deliberately malformed local tab save can list as many revealed
  paste spans as the draft has bytes, so restoring it allocates more than needed.
- **Unlikely** — `opencode_chat_tab.rs:984`. The optional HTML clipboard read can still retry for up to 100 ms if
  the clipboard becomes busy right after the plain-text read succeeded.
"Open as…" review, 2026-12-17 (paths relative to `crates/core/src/`):

- **Unlikely (safe)** — `duplicates.rs:494–512`. The copy check's message digest includes metadata such as
  `requestSessionId`; an older background-fork recording shows that field changing. If Claude Code's CLI
  `--fork-session` does the same, "Copy and continue" always keeps the original (with its warning) instead
  of recycling it. Normalise more fields only after a real recording confirms what a fork changes.

v0.1.26 release re-check, 2026-12-17 (paths relative to `bins/claude-switch/src/`):

- **Unlikely (high)** — `view/opencode/mod.rs:2194–2209,369–385,2527–2532`, `view/opencode/revert.rs:558–570`. Open Undo in the
  root conversation, then open a subagent from the Agents panel: the panel's press now runs before Undo's outside-click
  dismissal, so the confirmation stays up, and after its delay pressing `1` can still restore the parent's files from the
  child view. The confirmation stays visible; the sequence is uncommon. (Astra and Neon.)
- **Unlikely (medium)** — `view/chat/input.rs:701–719,986–1023`, `view/chat/question.rs:3068–3102`. In a mixed Claude question
  form, focus an editable answer field, then select text in another question's preview: the preview press keeps the
  field's focus, which takes Ctrl+C before the preview copy. (Astra.)
- **Unlikely (medium)** — `opencode_chat/session.rs:763–778,3161–3169`, `session/reducer.rs:311–325`. A shell left "running" in
  interrupted history shows as stopped while the session is broken, but starting another turn removes that override and
  the stale shell can show as running again until the server corrects its record. (Astra.)

Second re-check, 2026-12-17. Line numbers refer to the reviewed revision.

- **Fixed** — `opencode_chat/session/reducer.rs:848–859,1052–1064,1354–1363`. A replacement
  snapshot could assign a different server message to the same local offset. The reducer
  resets the rows and ID map together when offsets change owners, even for identical text.
- **Fixed** — `resume_tabs.rs:580–586,2345–2362,2627`. Choosing Terminal at startup for a
  saved native chat lost request acknowledgements on the return to Chat. The terminal
  now keeps the saved session and acknowledgements through lookup and launch.

Re-check, 2026-12-17. Line numbers refer to the reviewed revision.

- **Fixed** — `attention.rs:101–124,192–199`. Viewing a marked tab during a disconnected sync
  cleared the mark while leaving the request unseen. Clearing a visible mark now acknowledges
  the known requests even while the server temporarily hides the cards.
- **Fixed** — `attention.rs:591–595`, `resume_tabs.rs:616–624`. Switching to Terminal and back,
  then leaving before pending requests reloaded, could repeat a toast. The tab and its saved
  terminal row now retain request acknowledgements for the same session.

Astra review, 2026-12-17. All three fixed in this branch. Line numbers refer to the reviewed revision.

- **Fixed** — `attention.rs:74,93–100`. Starting a parent turn cleared the mark for an unseen
  child request. Its unchanged ID prevented a second notice. The mark now stays until seen or settled.
- **Fixed** — `view/opencode/mod.rs:659–660`, `opencode_chat_tab.rs:1061–1067,1104–1111`.
  A paint timer due just before a hub wake could drain the status before attention saw it.
  The timer leaves queued updates for the hub wake.
- **Fixed** — `opencode_chat/session.rs:1953–1956,3044–3058`. A run starting and finishing
  during one buffered sync replay left the turn number unchanged. Each transition to running
  now advances it, including those inside replay.

Paths are relative to `bins/claude-switch/src/`.

- **Unlikely (medium)** — `opencode_chat/session/asks.rs:333,366`, `view/opencode/asks.rs:645–679,711–722`.
  A child request arrives after its list read started and the user starts typing an answer before the
  older, empty list reply lands: the worker keeps the request but publishes the stale absence, so the view
  settles the draft as closed and recreates an empty field. The answer stays in Review unfinished work, but
  editing is interrupted. Needs a slow list reply.
- **Unlikely** — `opencode_chat/session/ancestry.rs`. Open a task outside the
  listed child pages and lose its session lookup. If the transcript link
  stays unchanged, the row can show Unknown until another listing confirms
  it or the next sync retries it. Failed lookups are shared for one sync.
- **Unlikely** — `opencode_chat/session/ancestry.rs:94–96`. One sync allows at
  most 8,192 ancestry lookups; past that, further unverified task links wait
  for another listing or the next sync and show Unknown meanwhile.
- **Unlikely** — `opencode_chat/session/child_reads.rs`. Open a tree with more
  than 512 settled children while every root history request fails. Trimming
  waits for sync to finish so buffered events and unseen task links stay safe.
  The tab can keep extra history until a successful sync.
- **Unlikely** — `opencode_chat/session/child_reads.rs`. Disconnect repeatedly
  before the next root page arrives. Each sync starts with the first page,
  so later branches may never be discovered on a persistently unstable link.
- **Unlikely** — `opencode_chat/session/children.rs`. If a previously empty child
  gains a grandchild while disconnected without a change in `time.updated`,
  reconnect can reuse the old empty lookup and miss the new descendant.

- **High, unlikely** — `opencode_chat/session.rs` and `opencode_chat/session/asks.rs`.
  Keep a child transcript open and reconnect to a replacement database that reuses
  both the root and child IDs but changes their parent relationship. The reader
  can request history using the previous connection's confirmed ancestry. The same
  retained membership can route a new permission or question to the old tab. Reconfirm
  the chain before resuming the reader or routing requests on a replacement server.
- **Medium** — `view/ui/rows/compact.rs` and `opencode_chat/session/reducer.rs`.
  Open history with a synthetic subagent result on the newest page and its launch
  on an older page. Compact suppresses the result even though the agent row is
  missing. Preserve the child ID through projection to suppress only matched results.

- **High** — `view/chat/question/stream_card.rs:276–297`, `view/chat/question.rs:1078–1089`.
  A JSON question first drawn from the request remaps selections when the transcript arrives,
  but keyboard focus keeps its numeric index. Enter can choose a different option only if the
  sources order the options differently and an option already has focus.
  (found 2026-12-16 in the PR #85 review)
- **High** — `fieldmouse.rs:398–418`, `view/chat/input.rs:843–849`. Open the edit menu on
  question A, then choose Paste after Claude withdraws A and shows B. The menu remembers only
  the field index, so it edits B even during cooldown. This requires replacement while the menu
  is open.
  (found 2026-12-16 in the PR #85 review)
- **High** — `view/chat/question/stream_card.rs:427–439, 525–531`. Only a successful submit
  clears the shared field. The next JSON request can inherit text if Claude cancels the previous
  request while the user is editing a single answer or denial. Predates #85.
  (found 2026-12-16 in the PR #85 review)
- **Medium** — `view/chat/question/screens.rs:1142–1147`, `view/chat/question.rs:1444–1447`.
  A custom answer can stall on a screen-only Claude Code 2.1.340 single-choice page ending in
  “Type something else”, as in `ask340_form_page2.ansi`. The notes vector lacks that row's
  index, so echo verification fails and Enter never follows. Predates #85.
  (found 2026-12-16 in the PR #85 review)
- **Medium** — `view/chat/question.rs:3102–3104, 3121–3124`, `view/chat/input.rs:686–688`.
  Enter on the keyboard-focused “Open terminal” button moves focus to the drawer. A repeat can
  answer the highlighted choice if the user holds Enter through the repeat delay.
  (found 2026-12-16 in the PR #85 review)
- **Medium** — `fieldmouse.rs:377`, `app.rs:421, 624`, `termfind.rs:544`. With Chat search
  focused, right-click a card field and choose Paste: later typing still edits the search query
  and Enter moves between matches. Needs search to stay focused and a right-click before any
  left-click on the field. Predates the card focus fix.
  (found 2026-12-16 in the card focus re-check)
- **Medium** — `view/chat/drawer_panes.rs:65–78`, `view/chat/input.rs:694, 794, 967`. If Claude
  takes over a focused split-shell drawer and the user right-clicks a card field first, the
  shell's keyboard hold stays on, and typing and Enter are swallowed until a left-click. Needs
  that takeover followed at once by the context menu. Predates the card focus fix.
  (found 2026-12-16 in the card focus re-check)
- **Medium** — `view/ui.rs:819–821`, `app/events.rs:105–114`, `opencode_chat_tab.rs:1053–1055`.
  If a hidden OpenCode tab changes title while the displayed chat glides, a tab-strip-only repaint
  advances the scroll offset and rebuilds hit targets without redrawing the transcript. A click
  in the brief interval before the next full repaint can hit another row.
  (found 2026-12-16 in the chat-motion review)
- **Medium** — `view/ui/motion.rs:281–286`, `view/preview.rs:1463–1474, 1487–1495`. With the
  reader scrolled far up, each appended chunk still requests selection geometry. For very large,
  fast answers this can trigger extra exact Markdown layout and evict visible entries from the
  renderer cache.
  (found 2026-12-16 in the chat-motion review)
- **Medium** — `view/ui/paint/opencode_trial_tests.rs:867–875`. The 2,000-item frame test now
  compares against 200 items (3× limit, 2 s backstop) instead of a fixed 100 ms ceiling, so CI
  speed no longer fails it. It still catches full-history painting and lost text reuse, but not
  a cheap extra scan of every item, nor a slowdown that hits both sizes equally.
  (found 2026-12-16 in the CI timing tests review)
- **Medium** — `view/ui/select.rs:197–216`, `view/opencode/mod.rs:1978–1991`. A right-click near
  the edge of a sent message during its 130 ms entrance uses the settled geometry, so its menu can
  act on the neighbouring message. Needs a right-click within the six-pixel rise in that window.
  (found 2026-12-16 in the chat-motion re-check)
- **High, theoretical** — `resume_tabs.rs:2581–2589`, `opencode_tab.rs:41–46, 89–97`. A legacy
  folder-only OpenCode tab restored against a server with no matching session starts fresh with
  `Start::Fresh`, which skips the server-replacement confirm. A real replacement also needs a
  version mismatch with the installed CLI.
  (found 2026-12-16 in the v0.1.25 release review)
- **High, theoretical** — `opencode_chat/session.rs:743–751`, `opencode_chat/session/tools.rs:956–965`,
  `view/opencode/mod.rs:945–951`. Retry notices show the provider's error text word for word, so a
  credential would show if a provider or gateway ever put one in an error message.
  (found 2026-12-16 in the v0.1.25 release review)
- **Medium** — `opencode_chat_tab.rs:565–571`, `app.rs:421–445`, `termfind.rs:448–457, 537–558`.
  With terminal Find focused, switching the tab to Chat leaves Find taking the typing and Enter
  while hidden. Needs a switch to Chat without closing Find first.
  (found 2026-12-16 in the v0.1.25 release review)
- **Medium** — `app.rs:890–894`, `termapp.rs:331–346`, `view/mod.rs:936–939, 1024–1028`. Ctrl+Tab
  while dragging the terminal/transcript divider skips the release, so the shared divider stays
  grabbed and later pointer movement resizes it. Needs a tab switch mid-drag.
  (found 2026-12-16 in the mouse-release review)
- **Medium** — `app.rs:895–899`, `fieldmouse.rs:296–311`, `view/chat/input.rs:837–849`. Selecting a
  card's answer text, switching tabs by keyboard and releasing over a matching card field in
  another Claude tab carries the drag into that field. Needs two such cards and a mid-press switch.
  (found 2026-12-16 in the mouse-release review)
- **Medium** — `term.rs:124, 345–359`, `termapp.rs:798, 863–874`. Terminal mouse reporting tracks
  one held button: pressing a second button before releasing the first can make a TUI miss a
  release. Predates v0.1.25.
  (found 2026-12-16 in the mouse-release review)
- **Medium** — `opencode_chat/hub.rs:630–641, 1259–1276`. Reads from tabs closed while loading
  share the connection's cancel handle, so on a slow server they can keep using workers. The queue
  stays bounded.
  (found 2026-12-16 in the history-retry review)
- **Medium** — `opencode_chat/session.rs:517–542, 572–580`, `view/opencode/mod.rs:1066–1085`. After
  a disconnect during a turn, a reconnect whose history keeps failing leaves the old Working state
  (and its pulse) on, as the end event waits for the sync.
  (found 2026-12-16 in the history-retry review)
- **Medium** — `opencode_chat/session.rs:1095–1110`. Any HTTP 404 on an established session is
  taken as "deleted", even without OpenCode's error tag; Retry recovers. Switch talks to a verified
  loopback server with proxies off, so a stray 404 is unlikely.
  (found 2026-12-16 in the history-retry re-check)
- **Medium** — `tabcontrols.rs:104–105`, `opencode_chat_tab.rs:837–845, 875–885`. Open in terminal
  from a background tab whose session was deleted starts a fresh terminal without showing the
  explanation, which sits in the unseen chat.
  (found 2026-12-16 in the history-retry re-check)
- **Medium, theoretical** — `opencode_chat/session.rs:1308–1315`, `opencode_chat/session/reducer.rs:788–813`.
  The first sync checks that history has readable messages; later refreshes do not, so a
  malformed non-empty reply could clear the shown history.
  (found 2026-12-16 in the history-retry re-check)
- **High, theoretical** — `crates/opencode/src/lib.rs:57–64` (repository root),
  `opencode_chat/link/service.rs:443–451`, `opencode_chat/link/http.rs:848–865`,
  `view/opencode/composer.rs:1617–1626`. A failed server start shows the start of its stderr in
  the banner, cleaned of control characters but not of credentials. No sign that OpenCode prints
  any there.
  (found 2026-12-16 in the v0.1.25 broad review, Astra)
- **Medium** — `opencode_chat/session.rs:690–695, 1095–1110`, `opencode_chat_tab.rs:599–602`,
  `view/opencode/composer.rs:1660–1666`. A session deleted by another client while shown: the
  live delete event sets Idle and a notice but not `session_missing`, so sending and Terminal stay
  available on the deleted id until a 404 arrives.
  (found 2026-12-16 in the v0.1.25 broad review, Astra)
- **Medium** — `opencode_chat/hub.rs:612–622, 649–656, 712–729, 783`, `view/opencode/composer.rs:1617–1645`.
  A server stopped for good after a connection leaves every chat reconnecting as `Lost`, with no
  Start OpenCode button; new chats inherit it. Closing the chats or starting the server elsewhere
  recovers.
  (found 2026-12-16 in the v0.1.25 broad review, Astra)
- **Medium** — `view/opencode/composer.rs:1646–1657`, `opencode_chat_tab.rs:823–836, 1197`. "Open
  in terminal" on an unsupported server does nothing in a fresh chat that has no session id yet.
  (found 2026-12-16 in the v0.1.25 broad review, Astra)
- **Medium** — `view/attach.rs:156–192`, `opencode_chat_tab.rs:569–578, 673–695`. A file dropped
  on an OpenCode tab just switched to Chat, while it is still picking or attaching, is pasted into
  the hidden OpenCode terminal or split shell. Only in that short in-between state.
  (found 2026-12-16 in the v0.1.25 broad review, Neon)
- **Medium** — `panes.rs:327–329, 432–468, 559–564`, `actions.rs:1904–1907`,
  `opencode_chat_tab.rs:569–578, 688–695`. A split OpenCode terminal tab switched to Chat still
  offers Next pane and Close pane until attaching ends: Next pane focuses hidden panes, Close pane
  can close a hidden idle shell. Needs a split OpenCode tab and a pane command in that window.
  (found 2026-12-16 in the v0.1.25 broad review, Neon)
- **Medium** — `view/opencode/mod.rs:2573–2596`, `view/opencode/composer.rs:1496–1527`,
  `view/opencode/slash.rs:121–153`. A handover into OpenCode chat whose text starts with a known
  `/command` is left unsent in the box with no notice. Handover texts start with prose.
  (found 2026-12-16 in the v0.1.25 broad review, Neon)
- **Medium** — `resume_tabs.rs:591, 2563–2574`. Two restore rows for the same OpenCode session, one
  lookup failing first, and the restored terminal switching to another session before the retry:
  duplicate detection can then focus that terminal. Predates #96.
  (found 2026-12-16 in the session-pick review)
- **Medium** — `view/opencode/asks/draw.rs:217–220`. A subagent title too long for the 900-point
  column keeps both approvals disabled, even after widening; Reject still works. Needs an unusually
  long title or a narrow pane.
  (found 2026-12-16 in the queued-message review)
- **Medium** — `tools/opencode-record/compat.py:167–173, 195–205`. A force-killed compatibility run
  leaves its scratch folder and `.running` marker, which later pruning never removes. Normal exits
  and exceptions clean up.
  (found 2026-12-16 in the OpenCode compatibility check review)

## Owner's live checks (released in 0.1.17, not yet seen)

Each was built and tested offline (tests, recorded screens, pictures) but never seen in the running
app against a real Claude Code. One line each: what to look at. `recorder compat` marks a recording.

- **Antigravity job output on the Workers tab** (#57, merged after 0.1.23, so not in it; owner, 2026-12-14: 0.1.23
  still shows "No readable output." for a running `agy-carbon-edit` job): in the next release, open a running and a
  finished Antigravity job and look for messages, tool calls, command output and the final answer.
New since 0.1.16 (today's builders and the old "Owed before the next release"):
- Jump lines: tooltip with the first line, hover, click scrolls, the dotted top mark loading earlier pages until a message shows.
- Model chip right after `/clear` in a terminal tab shows the model again (banner re-read).
- `recorder compat`: one run confirming `record::end_tree` leaves no stray processes; the BLOCKED reminder release (a message queued into a reminder's turn that ends BLOCKED is not released before the screen settles, no extra reminder).
- A real waiting agent holds a goal reminder, and holds a new-tab automatic handover until it ends.
- A workflow run killed mid-way turns Unknown; a long agent step (no journal change for minutes, still alive) stays Running.
- Sending while a turn runs, after the gate's decision is reused within a tick: goes in mid-turn, once, where the transcript has it.
- Two tabs on one session: a manual and an automatic handover each; the progress card moves to the target tab.
- An update restart with two windows open: the slow exit case and "reopen Never"; ended tabs reopen, then change "Restart to update" to "End the Claude Code sessions in your tabs (they reopen after the update)".
- A JSON tab lists and publishes with the claude-artifacts tools; note whether its first turn feels slower.
- The new screens: Workers page, helper questions and Settings rows, Chat search, the MCP list, the search-summary strip.
- A real run of each helper test call (OpenCode, `workers.mjs list` and `test`) and a Haiku-written handover.
- A live handover and an account switch under the new delete rules (originals to the Recycle Bin only once verified and covered).
- `/mcp` from Chat and a multi-line `/compact`.
- `/switch-compact` and the Handover chip: the original is deleted afterwards.
- A handover across accounts from the CLI.
- The Codex and ChatGPT buttons for real: the ChatGPT app takes `codex://new` `prompt` and `path`; a Codex installed only through npm.
- Two real updater processes racing (only the in-process lock test exists).
- A window older than its file: the refusal notice for a handover request of another protocol version (B7).

Chat (redesign and questions):
- Redesign: the banner on the empty state, real edit patch line numbers, "Run in background" on the working line, queued messages and Send now, a card scrolled under its pinned foot; start with the subagent permission card in a short window, two identical queued drafts, Stop held while a turn ends.
- A form built from the transcript (tabs, Submit) and the rewind choices card.
- Question previews (`preview`, `preview-form` recorded several times: does the transcript hold the call while the question waits) and the card's previews in the app, both ways.
- A short finding then a four-question form in one turn: while the transcript lags, the finding and all tabs in Chat, answer through the review, the finding shown once when the transcript catches up.
- Incoming session messages, Monitor events and task notifications as expandable lines.
- Pictures: paste and remove large screenshots, close a tab during handoff, restore after an Office copy; `recorder compat` the two-picture `queued` script.
- Alt+V image attach and pasted paths in a real CLI session.
- Send during a turn (`queued` script) goes in mid-turn and shows where the transcript has it.
- White selection bar: selection colour in a real session, Shift+drag when Claude Code reports the mouse.

Goals and handovers:
- Goal kept by Switch end to end (the list in DESIGN.md "A goal kept by Switch"): reminder as one message, "Goal · 2 of 5", MET and BLOCKED as Claude really writes them, the limit, own message, Stop, terminal typing, Resume, open cards, background agents and shells, hidden tab, handovers in place, new tab, automatic and `/switch-compact`, restart paused; `recorder compat` `/btw` and task notifications.
- `recorder compat long-paste` at 50,000 and 100,000 units (sets `IN_PLACE_INLINE`, now 100,000, and the echo wait); a message ending in `\`.
- A long handover in the same tab, manual and automatic: manual No before repaint, the Read pending, an Ink-wrapped path in a narrow terminal.
- Handover rename cases (`screen-1795900378252`, `screen-1795902032054`), hidden tab, both layouts, the warning dot clearing.
- Automatic handover with the `agent` trigger: a real run end to end, whether an interactive tab asks to trust `--settings` hooks, how Chat shows the hook line and the stop; `recorder compat` F64 (hooks in exec form by version), F66 (one of two parallel calls stopped), F20 (interrupt before any answer), W2-N2 (`/exit` over the suggestion list), hooks inside a subagent; whether Claude Code keeps a background shell across `/resume`.
- A 500K configured window on a model whose transcript omits `[1m]` trips at the configured threshold; with `CLAUDE_CODE_DISABLE_1M_CONTEXT=true` it trips at 190K, or waits for 475K past 200K.
- Further account: Resume in the desktop app with its window closed and open; memory saves in a new, resumed and restored tab with no prompt; `recorder compat` `memory-write` and `symlink-write`.

Agents, workflows, panes:
- Subagent states: background running, finished and stopped from the list (`stoppedByUser` or no mark), foreground finished and Esc'd, a closed session reopened.
- A named agent's placeholder gives its name, not its type (`recorder compat`).
- Waiting state and Ultracode workflow rows during a live run.
- Workers tab: first scan of a full folder, live output, Cancel on a real job.
- Branch button, tab and mark.
- Find in the terminal; panes reopened with tabs; panes in Chat's drawer with a real shell and Claude Code.
- `/permissions` › Recently blocked: `recorder compat` at about 40 and 26 columns and 5 rows, marked and not, mid-turn, an unapprovable call and the dialog-only states listed in DESIGN.md; then decide whether the card reads hidden calls.

Memory, CPU, sessions, first checks:
- Switch's CPU and memory against the desktop app in the same states (idle, streaming, minimised).
- Task Manager before and after an idle trim; a sleeping tab shown again with a draft; `/exit` readable in the slash menu.
- Name suggestions against live Claude (an explicitly authorised smoke test).
- Items 7, 10, 11 (empty prompt and slash echo, picture send), 2 (desktop launch through the package alias), 17 (Stop via the shell manager), 21 (`--name`), 19 (installer PATH task), and the 0.1.0 guesses (comment field after Tab, permission phrases, Edit paths, /model picker, menu footers, Ctrl+B hint, paste echo within 2 s, two windows and the pipe).
- JSON tabs in real use (docs/JSON-MODE.md, "Left after this build", holds the rest).

- Pieces list (batch 4): `claude mcp list`'s output format against real Claude Code (Settings › Claude Code › Status › Check); one real Remove, Add to every account and `alwaysLoad` change on a test server, then Claude Code still lists it; the pieces rows on this PC (desktop version from its folder, node and codex `--version`); Copy output on the Workers tab and the account colour dots; the installer repair step on the next release runner; the publish script's `gh api -i rate_limit` in CI.
- MCP parts not built without a live run: turning a server off per folder, and the per-tab "Artifacts tools" switch (one logged run to pick `--disallowedTools` or the connector setting).

- MCP "Load its tools" change on a test server (Claude Code takes the temporary `<name>-switch-change` entry and the re-add), and Restore after a deliberately interrupted change.
- The four connector states' wording in a JSON tab with a real connector that needs sign-in.
- Restart to update with an idle Claude tab running a background shell (it waits and names the reason).

## Parked by the owner (2026-12-07)

- A Claude Code version chip (owner, 2026-12-13: deferred): in the status bar, "Claude Code 2.1.340 ✓" when up to date and checked, "2.1.340 · 2.1.346 waiting ⚠" when a newer version failed the daily check (tooltip names what Chat cannot read and the issue; a click opens it), "2.1.346 (not checked) ⚠" when installed outside Switch; small and grey when all is well.
- Drop Chat over the terminal: not now; revisit once JSON mode is the default and runs the CLI's MCP tasks as well as the terminal.
- Settings as in-window pages, then the toolkit's theme cards: deferred past this release (every page inline first, then `settings::Form::inline` with `show_as_theme_cards`).
- The `fixed | agent` automatic handover setting: kept (owner, 2026-12-14), with "Chosen by the agent" as the default.
- Memory idea 3, restart a long-lived idle tab by size (RAM, not tokens): parked for later (owner, 2026-12-14: still parked).
- 32. Font choices (interface, conversation, terminal and code fonts with sizes): deferred past this release; needs toolkit work first (rows CS16 and CS17 of markdown-shared-rs's roadmap).
- 62. Dark outline on dim glyphs in a translucent terminal: stays parked (app side done); needs the toolkit's uniform default background under `BackgroundOpacity` (row CS26 of markdown-shared-rs's roadmap).

## Belongs elsewhere

- claude-workers items (2026-12-14): closing lost jobs and cancelling a queued job are done there; the concurrency limit, a shared MCP bridge, same-account jobs as subagents (on hold for anthropics/claude-code#97074) and `codexCommand`'s labels are tracked in claude-workers' own `docs/TODO.md` (4b8a170). A queued job can be cancelled by writing `<WORKERS_STATE_DIR>/<job id>.cancel`.

## Completed follow-ups

- **Claude Code's newer transcript records** (2026-12-20, `crates/core/src/records.rs`, item 1 of "Claude Code 2.1.332 to
  2.1.353 against Switch"). One list instead of four says what each record type is. `api-request-route`, `repl-mode`,
  `denial-counts` and `history-suppression` are bookkeeping; `call-started` and `file-history-delta` announce a running
  call, so they are ignored only once the call's own message (for a skill's tail: its result) is there; `continued-in`
  and any type nobody has classified keep the session. A successor counts as started only by a real turn. The
  compatibility check fails on an unclassified type, and `recorder records <folder>` looks for them in real sessions.
  Checked with invented transcripts and by type names over this PC's sessions; not seen in the running app, and no
  compatibility run was made with it.
- **Settings › Native agent refreshes its endpoints after a save** (#166). The open page rebuilds
  when a save brings in another window's endpoint changes, and its controls follow each endpoint.

- **Native agent N9: the memory sampler** (2026-12-19, `tools/agent-mem.ps1`). The steps for the owner's PC are in
  the plan, section 7; the numbers are still to be taken.
- **Native agent N8: handover in place** (2026-12-19, `native_chat_tab.rs`). Written by the tab's own model, at the
  Handovers point or from the tab's menu, continued in a new session in the same tab.
- **Native agent N7: the native tab** (2026-12-19, `native_chat.rs`, `native_chat_tab.rs`). The OpenCode chat pane
  over the agent, its own saved row kind, reopening from its history file; behind `--native-agent`.
- **Native agent N6: endpoint settings and the keys** (2026-12-19, Settings › Native agent behind `--native-agent`).
  Keys in the system's credential store, models read from the gateway, a Test button.
- **Native agent N5: the system prompt and project instructions** (2026-12-19, `crates/agent/src/prompt.rs`).
  `AGENTS.md` or `CLAUDE.md` per folder, nearest first, capped; the same text on every request of a session.
- **Native agent N4: Write, Edit, Bash and asking first** (2026-12-19, `crates/agent/src/tools/`). Edits checked
  against the file as read, Bash in its own process tree with a timeout, and the three asking before they run.
- **Native agent N3: Read, Grep and Glob** (2026-12-19, `crates/agent/src/tools/`). On ripgrep's crates, in
  Claude Code's names and inputs, with their caps.
- **Native agent N2: the session's history as JSONL** (2026-12-19, `crates/agent/src/history.rs`). Append-only,
  in Claude Code's record shape with a sidecar for what that shape cannot hold; Switch's transcript reader and the
  handover read it unchanged.
- **Native agent N1: model client and loop** (2026-12-19, `crates/agent`). One `Session` per tab over oi-kit's
  step machine, both wire formats against the gateway's address, a scripted gateway for tests (`fake.rs`), and
  `examples/record.rs` for the owner to record real streams. Not linked into the app yet.
- **Native agent N0: dependencies build and are accounted for** (2026-12-19, `crates/agent`). oi-kit
  `=0.1.0-alpha.16` with ring as the one TLS provider; the notices script knows the new licence texts; sizes,
  build times and the telemetry grep are in `docs/NATIVE-AGENT-PLAN.md`, N0. Checked on CI with the agent linked
  into the app (since taken out): tests, Clippy and the notices on Windows, Linux and macOS. Not linked into the
  app yet; nothing runs it.
- **Stop the OpenCode server when Switch closes** (owner, 2026-12-18; `opencode_chat/link/exit.rs`,
  `start_opencode_service`, `finish_exit`, `resume_tabs_side::others_running`). The server registered after **Start
  server** is noted by pid and instance (only when it differs from what was registered before the start); the last
  window's quit, not an update restart, stops it after the window has gone with `opencode service stop`, within five
  seconds, unless it is another server by then or reports a running or retrying session or a background job.
  OPENCODE-CHAT.md decision 8. Checked by unit tests against the fake server with a fake stop; never run against the
  real service.

- **Worker jobs in the OpenCode chat and every bridge state folder in Workers** (owner, 2026-12-18;
  `bridge::folders`, `bridge_folders.rs`, `opencode_chat/session/worker_runs.rs`, `view/opencode/workers.rs`,
  `effort_label.rs`). The Workers tab reads the default folder and each `WORKERS_STATE_DIR` that OpenCode's config,
  the accounts' `.claude.json` and open folders' `.mcp.json` set, merged by folder and id, Cancel in the job's own
  folder. The OpenCode chat takes job ids from `cliworkers.run` answers (in a script or direct), shows each job in the
  Agents tab with the bridge's state, worker, label and effort, counts running ones in the working line and opens one
  in Workers. Checked by unit tests (config discovery with no config and no cliworkers entry, merging, a run in a
  script from the real "idm port work" part, a direct run, effort, the job ending) and offscreen frames; not yet seen
  in the running app.
- **Claude's tab mark turns while background work runs** (owner, 2026-12-18; `Tab::busy`, DESIGN.md "Terminal
  tabs"). After a turn the star keeps turning, at half the pace with half the pulse, while the session has
  background work the running Claude Code can still report (`goal::mark_background`: shells, monitors, subagents,
  MCP tasks, unreported launches; a JSON tab's own count); an OpenCode chat's ball stays lit, dimmer, while its side
  panel lists a running shell or script. A hidden Claude terminal tab whose mark turns reads its records every 3 s.
  Checked by unit tests and offscreen frames.
- **Orphaned picture files from a crashed secondary window** (2026-12-17, done 2026-12-18). A first window's start
  now also removes the picture and overflow parts of a second window that died before its first tabs file, with or
  without its lock file, while it holds that window's lock and the tabs file is still missing
  (`resume_tabs_side.rs` `sweep_parts`). Checked by a unit test: a dead window's parts go, a running and a starting
  window's stay, a live process id in the name does not keep them, other names, folders and files outside the folder
  stay, a second sweep changes nothing. Not tried by killing a real window.
- **Quote reply from selected text** (owner, 2026-12-17). The conversation menu's "Quote reply" adds the selection,
  as Copy gives it, to the end of the message box as a `> ` quote, in Claude tabs' Chat and the OpenCode chat.
- **"Unread since" line when switching to a tab** (owner, 2026-12-17; `view/ui/unread.rs`, DESIGN.md "Unread
  since"). A Claude tab's Chat and the OpenCode chat draw "Unread since 20:41" above the first entry that arrived
  while another tab showed, open at it if the tab followed the end, keep the owner's place if not, and drop it on
  leaving. No line for the user's own messages, a tab never left since it opened, or a conversation read afresh;
  a line whose row is gone goes. Checked by unit tests per chat (in-memory and a real transcript file), the
  switch routing and an offscreen frame of the line; not yet seen in the running app.
- **A subagent waiting on the model shows "Unknown"** (owner, 2026-12-16). An agent whose model
  call is in flight (an `api-request` record with no later answer, sent since the tab's Claude Code
  started) now reads Running while that process runs, however long the model thinks; with no
  process known the two-minute rule stays. Session view (Chat off) now reads the terminal's agent
  list as Chat does: before, an agent the list showed running read "Unknown" there once its
  transcript went quiet.
- **OpenCode chat: working, but not what it's doing** (owner, 2026-12-17). The working row now names the newest
  running command, script or tool with its own time ("and N more", or Thinking), and the Shells tab follows
  OpenCode's `shell.*`/`experimental.job.updated` events, so shells left running after their call come first. Causes:
  rows took a script's stale inner "running" over its end, late progress and older history reads reopened ended calls,
  and those events were ignored; a call left open at a step's or turn's end is now read again from the history.

- **A sent "3." showed a cut-off "3"** (owner, 2026-12-17; filed as a wrong glyph for a typed "3"). Not a font or
  glyph fault: a sent message of only a list number ("3.", "3)"), a bullet, "#" or ">" (or a list with an empty item)
  was rendered as Markdown, which draws the mark but measures the bubble by its text, so the bubble was as wide as the
  column and too short for the line (the "3" lost its foot, the dot vanished). Such a message is now shown as typed
  (`view/preview.rs`, `validate_structure`); test `a_message_of_bare_markdown_marks_is_shown_whole_as_typed`. The
  renderer itself now gives an empty item its marker's line (the toolkit's `mdshared-md-render` since
  markdown-shared-rs #410, which Switch uses in place of the markdown-viewer-rs fork it pinned before), so an
  answer ending in "2." while it streams keeps its number whole too. Not seen in the running app.
- **Hide Magic Context's `§N§` tags in the OpenCode chat** (owner, 2026-12-17). The chat's Markdown renderer
  hides them in the text it draws, per run of text each block holds (table cells too), never in code, HTML or link
  destinations. While a reply streams, an unfinished tag at its end (`[dro`, `§12`) waits for the rest; so does half
  a tag left where a reply was cut at 2 MiB, but only when the reply as written can still end in one. Which tags are
  hidden is decided once per reply text and stream state, in the renderer's own reading of the reply (walking the
  source past code marks, emphasis, links and escapes), and kept with the reply, apart from the layout; the drawing,
  Copy and selections all come from that one decision, and a copy reads as Markdown the way the drawing does (a tag
  glued to `~~~` leaves no fence behind). What is stored and sent is unchanged.

- **Send now in the OpenCode chat** (owner, 2026-12-17). A queued row has **Stop and send now**
  beside Take back: `interrupt?resume=true` cuts off the step as Stop does, and OpenCode starts the
  next turn with every waiting message. Checked first on a live OpenCode 2.5.1 with the stub model:
  after Stop (`resume=false`) a waiting message stays in the inbox, undelivered for the 10 s watched,
  until the next prompt (then once, ahead of it); with `resume=true` each waiting message went in once,
  in order, about 250 ms after the call, during a running tool and during streamed text. So the
  messages stay in OpenCode's inbox throughout: nothing is taken back and sent again, nothing is
  held by Switch, and Take back keeps working. Greyed out unless a step runs; Tab and Enter reach it;
  a tooltip says it cuts off the step as Stop does. Tests: `session/tests/send_now.rs` (accepted,
  not sent, refused, no answer then lost, connection lost, turn ending by itself, no next turn,
  Take back during it with pictures and paste cards, Take back losing the race, not running),
  `view/opencode/tests/send_now.rs`, `live_27`. A turn that OpenCode does not resume is reported
  after 5 s and the message stays queued; that case was only seen in unit tests.
  Found on the way and fixed in the same branch: a message queued before a plain Stop (or a crash)
  never went in by itself while its row said "goes in after the current step". Such a message is
  now held: its row says "Not sent: stopped before it went in. Your next message sends it first."
  and offers **Send now** while idle (the same `interrupt?resume=true`, which on an idle 2.5.1
  session answers `interrupted: false` and starts a turn that delivers each waiting message once, in
  order; on an idle session with an empty inbox it starts nothing). Nothing sends it unasked: the
  user pressed Stop. A new message typed after Stop goes in after the held ones, as OpenCode
  orders it, and the rows show them in that order. Tests: the held cases in the same files and
  `live_27` (Send now after Stop, Take back after Stop, a new message after Stop), `live_04`.
  Review of bdedec35, fixed with a test each that failed before: Send now waits while a permission
  or question is open and while a Take back is unsettled (both layers, the tooltip says why); a
  lost or unconfirmed interrupt, or a reconnect, no longer leaves the chat Stopping; the hub
  orders a prompt after Send now's interrupt (`hub/tests.rs`), and an idle Send now waits for a
  message on its way; held is derived from the waiting messages and whether the session stands
  still (a message accepted after the interrupted event, and a refused Take back, stay held); a
  late answer settles only its own Send now (ticket); the 5 s warning goes when the message goes
  in after all; rows carry their Send now state from measurement into drawing. A failed step is
  not held: checked live with a new stub scenario `slow-error` (OpenCode sends the waiting message
  on), now part of `live_27`, whose waits are scoped to the current turn.
  Re-check of ce87ce2e, fixed the same way: a Send now waiting in the hub is checked again right
  before it goes (no question, no open Take back, its messages still waiting, the same run) and
  dropped with a notice otherwise; any answer to its interrupt settles Stopping, even after the
  Send now is gone; held comes back when a run-starting call is known not to have started a run
  (a lost send found absent, a refused slash command); a run-state read older than a run start or
  end is not applied; asking again clears the earlier warning; an idle Send now says it is
  sending, not stopping; buttons move into the frame's hit lists instead of being copied.
- **OpenCode child lookups in long chats.** Permission, question and descendant
  reads now drain in batches, including children beyond the first 64. Active
  children and unanswered requests stay visible when older history drops out.
  Switch checks missing task links beyond the ninth page by following their
  parents. Up to 12 links share each ancestry lookup in a batch. Later
  batches reuse the same parent records for the rest of the sync.
  Switch finishes discovery before dropping inactive rows, even without
  an end time. The total includes older costs and Switch can deduplicate the
  most recent 4,096 evictions. Rediscovering an older child can count it again.
  An earlier result no longer ends a reused child's current run.

- **OpenCode subagents shown as Unknown.** Switch now matches confirmed children
  beyond the first 64 and checks the full active snapshot, even when the child
  list arrives later. Tested with 13 parallel subagents on OpenCode 2.5.1.

- **OpenCode Back from a child** restores the root message and offset within it
  using the same session and message anchor as Chat ⇄ Terminal. An offscreen test
  covers prepended history, reassigned local offsets and a width change.

- **Medium, OpenCode delayed child confirmation** — a child finishing after the
  active snapshot but before the parent lookup could appear Running again. The
  session reducer now retains the intervening execution outcome or synthetic
  result until confirmation. Covered by `child_finish_before_lookup_supersedes_active_snapshot`.

- **Astra review fixes, five branches** (merged 2026-12-15, PRs #77 to #81; from the two `gpt-6.3-astra` high
  reviews of 2026-12-14, the batch #61 to #76 and the broad one). #81 delete safety, by the owner's rule of
  2026-12-15: unattended deletes only recycle and keep an item they cannot recycle with a notice, a manual Delete asks
  "Delete permanently?" (Cancel default), messages say what happened; plus saved handover coverage
  (`handedOverCoverage`), protected waiting tabs and restores, no cleanup on a damaged config or partial scan,
  rechecks under the delete lock, exact-file confirmation, account-root containment, a complete copy before
  "Open a copy, then delete". #77 hidden duplicates: private locked staging, `IFileOperation` recycle-only with no
  permanent fallback, 200-unit limit back. #78 handover flow: unopened mark kept until delivery, growth guard carried
  to successors, fresh idle timing, no stale ChatGPT offer. #79 checked copy: one selection per launch (new-terminal
  handovers work again), Unix pinning on every launch path, handover preparation off the window thread, seeding,
  cross-window withdrawals. #80 security: settings sync never follows links or spreads credentials, folder trust on
  resolved paths, 0600 files on Unix, login backups never overwrite, Workers cancel bound to the confirmed process,
  bounded bridge reads. Checked: `cargo test --workspace` on Windows per branch and after each merge of `main`, CI on
  Windows and Linux, CodeQL. Not checked: the Unix code on Linux and macOS hosts beyond CI's Linux run, the real
  Recycle Bin, live handovers against real Claude Code.
- **Saved tabs and the checked Claude Code copy** (merged 2026-12-15, PR #74): #49's reservation holds for deferred
  JSON tabs (regression test for the expired-reservation race); a broken active copy falls back offline to a verified,
  non-withdrawn previous release; copy selection and metadata reads run on a worker; `SpawnGuard` pins the checked
  executable through spawn (Windows: file and release folders locked; Linux: ELF via `/proc/self/fd`; macOS: held
  descriptor). Checked: `cargo test --workspace` (3,309 passed), CI on Windows and Linux, CodeQL. Not checked: Linux
  and macOS pinning live, a hung redirected folder, a real offline start.
- **Shell calls off the window thread** (owner, 2026-12-13; merged 2026-12-14, PR #68): file and link opens, Recycle
  Bin deletes (at most 4 at once, the session kept listed until success), every `Shell_NotifyIconW` call (one ordered
  worker) and pre-launch settings sync (only when a stamp changed, launches deduplicated) run off the window thread.
  Checked: `cargo test --workspace` (3,296 passed after merging #62), CI on Windows and Linux, CodeQL. Not checked: a
  real stuck Explorer.
- **A notification opens a second Claude Desktop** (owner, 2026-12-14; closed 2026-12-14, PR #71, docs only): a further
  account's Desktop runs with `--user-data-dir`; Claude Desktop always sets the AppUserModelID
  `Claude_pzs8sxrjxfjjc!Claude` and its toasts carry no profile, so a click starts the package in the default profile
  and opens a second window. Switch cannot change that without merging accounts; the fix belongs in Claude Desktop
  (DESIGN.md). Owner may check: was it a further account, and does it happen with only `main` running.
- **Handover point per tab** (owner, 2026-12-14; merged 2026-12-14, PR #73): Hand over at… in the tab menu, the
  palette and on the Context chip overrides the setting for that tab (both triggers), shown on the chip, carried to
  the successor and kept across sleep, wake and restore. Checked: `cargo test --workspace` (0 failed), CI on Windows
  and Linux, CodeQL. Not checked: the live window and a live handover at an overridden point.
- **Two accounts on one login, and naming a session's missing owner** (owner, 2026-12-14; merged 2026-12-14, PR #62):
  the account selector and the Accounts dialog name both accounts and offer the right sign-in; Open names the login
  that started a session no account has, with sign back in, open as another account, or Open as…. Reads only the
  login's name, email and id, never tokens. Checked: `cargo test --workspace` (3,234 passed), CI on Windows and Linux,
  CodeQL (one false positive renamed away). Not checked: the live window.
- **Remove hidden duplicates for good** (merged 2026-12-14, PR #70): selected hidden duplicates go to the Recycle Bin
  after an explicit confirm (Windows only: identity and SHA-256 checked by handle, staged, the record cleared only
  once that exact file left; Linux and macOS refuse and keep the file); recovery by provenance without link traversal;
  offline entries retried; exact Windows spelling. A single file may now be recycled up to 259 characters (was 200):
  the review checks that. Checked: `cargo test --workspace` (0 failed), CI on Windows and Linux, CodeQL. Not checked:
  a real Recycle Bin call.
- **Cards for pastes in sent messages** (merged 2026-12-14, PR #67): restored on top of #45's fixes, with the sent-side
  review findings fixed (pairing by UUID and send order, retention after merge under the lock, the background writer,
  CR-only numbering, LF-keeping Copy). Checked: `cargo test --workspace` (0 failed), CI on Windows and Linux, CodeQL.
  Not checked: the live window against real Claude Code.
- **Safe removal in Housekeeping** (merged 2026-12-14, PR #69): no kind could be proved safe to remove (build
  folders, worktrees, former worktrees, handover notes, orphaned marks: path-based Recycle Bin and Trash, no git
  commands that can write, unmarked pre-delivery notes, forgotten import sources), so nothing is removed; each
  group's hint now says why it is list-only, and DESIGN.md records the blockers per kind. Checked: `cargo test
  --workspace` (3,254 passed), CI on Windows and Linux, CodeQL. Not checked: the page on real data. Removal needs
  handle-based recycling first; reopen only with that.
- **A refused ChatGPT handover is offered again after a restart** (merged 2026-12-14, PR #66): the submitted text is
  saved unopened before the shell call and settled only when the shell accepts the link; the active mark holds a
  flat `covers:` list of earlier revisions (only plain kept handovers of the same session). Checked: `cargo test
  --workspace` (0 failed), CI on Windows and Linux, CodeQL, the handover tests after merging #63. Not checked: a
  live refusal and accept against the ChatGPT app's `codex://` handler.
- **Housekeeping groups findings by kind, largest first** (owner, 2026-12-14; merged 2026-12-14, PR #61): a summary
  line with total size and the biggest groups, collapsible groups (small ones start collapsed), items sorted by size,
  a "likely safe" hint only where the scan knows the facts; still list-only. Checked: `cargo test --workspace`
  (3,232 passed), CI on Windows and Linux, CodeQL. Not checked: the page on the owner's real data.
- **A handed-over session is removed once its successor is done** (owner, 2026-12-14; merged 2026-12-14, PR #64):
  once the successor's tab has ended or it has handed over again, the old session goes to the Recycle Bin with Delete
  session's checks; pinned or changed sessions and ones whose successor never started stay; one notice for the
  removals; a setting in Settings › Handovers (on by default). Automatic handovers now keep the original at handover
  time. Checked: `cargo test --workspace` (3,241 passed), CI on Windows and Linux, CodeQL, and after merging #63
  the settings and handover tests. Not checked: a live handover pair being removed in the running app.
- **Windows session-naming test waits for its startup file** (merged 2026-12-14, PR #65): `run()` runs in a scoped
  thread and the test waits up to 30 s for `started.txt` before cancelling. Checked: the naming tests 5 times in a
  row, the full suite, CI on Windows and Linux, CodeQL.
- **Handover offer after a long idle** (owner, 2026-12-14; merged 2026-12-14, PR #63): a tab of at least 80K
  tokens used again after its cache TTL shows Hand over or Continue here; the handover comes from the transcript or
  an existing note and never asks the cold session. Checked: `cargo test --workspace` (3,232 passed), CI on Windows
  and Linux, CodeQL. Not checked: a live tab idled past an hour against real Claude Code.
- **"Chosen by the agent" is the default automatic handover moment** (owner, 2026-12-14; merged 2026-12-14, PR #60):
  a saved "fixed" is kept. Checked: CI on Windows and Linux, CodeQL. Not checked: the local full suite (hung in
  `opencode-cli` that run).
- **Self-update on macOS and Linux** (owner, 2026-12-14: they work): checked by the owner on real machines.
- **Open resumes a session in the folder's account, not the one that owns it** (owner, 2026-12-11;
  done 2026-12-13 on `todo/open-owner-account`): the plain Open (double-click, Enter, the details
  pane's button, the palette) and Open a copy now take the account named by the transcript's last
  `session-owner` record when it matches one of Switch's accounts by `oauthAccount.accountUuid`
  (read during the background session scan in `sessions.rs` backwards in chunks with offset,
  pre-newline tail hash and owner-record anchor caching scanning down to the validated anchor on
  growth, updated on activity polls, and skipped by Import; live account ids reuse the background
  scan's `.claude.json` stamp via `accounts::live_account_uuid`, re-reading only
  `oauthAccount.accountUuid` up to 32 MiB when the stamp changed and asking before falling back if
  a changed file exceeds the cap, before starting and after confirm/folder/retry deferrals, and CLI
  resume, fork and saved-tab restore via `expectedOwner` also verify the live status's
  `accountUuid` matches the expected owner). The details pane's "Open in … as …" names that account
  from cached state with no disk I/O on the window thread. With no owner record or an unknown owner
  both Open and Open a copy fall back to the folder default. An automatic launch as the owner (CLI
  or Desktop handoff) keeps any existing folder account or leaves the account preference absent and
  stores only the app; Shift+double-click, Open as…, Open in CLI and Open in Desktop keep their
  previous behaviour (including remembering the account chosen in Open as…). Checked with fixture
  transcripts (>64 MiB deep backwards scan + append offset cache + in-place rewrite rescan + long
  final line `checked_end`, cut-in-uuid boundary, activity poll owner update, import skip, app-only
  folder default, Desktop handoff `by_owner`, deferred confirm/folder/retry re-resolution with both
  account names and cancelled-folder discard, stamp-cached >32 MiB `.claude.json` + changed-file
  fallback prompt, Open a copy folder-default fallback, Shift+double-click and Open as…
  remembering). Not seen in the running app against the owner's real sessions and accounts.
  - Original report. "mdapps" (`52f1cea5`, `markdown-editor-ai`) was started as kaankasim (every `session-owner` record names that account), but the folder's `openDefault` is `main` (kaankasim88), so the plain Open resumed it as kaankasim88 and Claude Code asked "This session belongs to another account". Open picks `folders[..].openDefault`, else the selected account (DESIGN.md "Folder launch defaults and local archive"), and never reads the owner. **Open a copy** (`launch::fork`, `--fork-session`) does the same (owner, 2026-12-11). The mdapps transcript itself was fixed by hand on 2026-12-11 (its 22 `session-owner` records rewritten to kaankasim88). Fix: when the transcript's last `session-owner.accountUuid` is one of Switch's accounts (match each account's `.claude.json` `oauthAccount.accountUuid`), Open and Open a copy use that account; the folder default stays for new sessions and for sessions with no owner record; **Open as…** still chooses on purpose (Claude Code then asks, and `account_copy.rs` handles the copy). `account_copy.rs` already reads the owner (`facts`, `head_owner`).
- **Long pastes as an attachment card, as ChatGPT does** (owner, 2026-12-13; done on
  `todo/paste-cards`): a paste Claude Code would show as its marker goes in at the caret as
  a pill in the box and a card in the attachment strip. The viewer opens the original text and
  Copy keeps its line endings. Show in text field and Remove are undoable. Both send paths keep
  each paste’s original bytes in place. Rich paste converts first, and commands, shell lines,
  and the subagent composer take plain text. Saved and queued-apart drafts expand cards in place.
  Sent messages show as ordinary prompts after Claude Code’s paste wrappers are decoded. The
  separate sent-card entry names the preserved branch. See DESIGN.md “Long pastes as cards.”

- **A housekeeping page** (owner, 2026-12-13; done 2026-12-13 on `todo/housekeeping`): Housekeeping… in the
  main menu, the command palette and Settings › Sessions opens one dialog that looks in the background
  (`core::housekeeping::scan`) and lists, with sizes: the git worktrees of the session folders' repositories, each
  with its branch, whether it is merged into the main worktree's branch, and its commits on
  no remote branch; folders under a repository's `.claude/worktrees` or beside its worktrees that still name it in
  their `.git` file but are no longer registered; saved handover notes with their unopened-marker status;
  `marks.json` entries whose session's transcript file is gone (none that waits for a pin or a handover
  launch); and cargo build output with drive free space. Every section is list-only. Build and note
  rows offer the exact path for manual review. The marks section lists the count and saved session
  names or IDs and notes that Switch already prunes them after 90 days of observed absence.
  Git 2.45.1 or later is required for the history and registration queries. Uncommitted work
  is marked “not checked,” with a copyable manual status command for existing checkouts.
  Build folders are configurable:
  a new setting, Settings › Sessions › Build folders (`buildFolders`, `D:\cargo-build; E:\cargo-target` as the
  example), names folders that hold cargo targets, and the page also finds each project's own `target`, a
  `build.target-dir` from ancestor or Cargo home configs (extensionless `config` wins), along with
  `CARGO_TARGET_DIR` and `CARGO_BUILD_TARGET_DIR`. Only folders with cargo's `CACHEDIR.TAG` count.
  Checked: core tests on temp git repositories (merged, unpushed and missing worktrees, former worktree folders,
  build roots and cargo configs, notes, marks, and repository contents and timestamps), an app test
  that lists saved orphaned marks and leaves files alone, and the demo's list rendered offscreen. Live checks on the
  owner's folders, drives and `%APPDATA%\claude-switch` remain open. `sessions/<pid>.json` records
  are left to the item "Session records of ended processes".
- **"Clean up duplicates…" in the session list** (owner, 2026-12-13; done 2026-12-13 on
  `todo/clean-duplicates`): the archive menu and the palette (command id 251) open a dialog that
  scans transcripts within a 64 MiB limit off the window's thread (`claude_switch_core::duplicates`,
  tagged with a scan generation number) and compares whole conversation-carrying records after
  ignoring copy-specific `sessionId` and `timestamp` fields and non-displayed bookkeeping types.
  It compares recorded project paths with case preserved and without filesystem access, and uses matched record UUIDs to
  verify parent, tool-result and rewind links. User titles, agent settings and last-prompt records
  count as content;
  malformed lines, unknown types, ambiguous ids across accounts (tracked before deduplication in
  `sessions::ScanCache`, with any metadata error marking partial), live tabs, undated original
  turns and candidates with unheld sibling-folder files are kept. Two kinds are listed with their
  holder: "all in" (strictly shorter ordered subsequence counting repeats; tickable) and "handed
  over" (report-only, disabled and never tickable, opening human message only counting
  image/attachment openers, recognising both `## Source session` / `ID:` and `"Read the handover
  file at …"`). Rows are keyed by account and path, none ticked by default, and update live when
  running state changes (sleeping tabs stay listed disabled). Conflicting holders ticked alongside
  their copies are unticked with a notice. Hide verifies transcript and folder coverage
  and writes a record in `<appdata>/claude-switch/hidden-duplicates.json` before renaming
  the transcript to `*.jsonl.switch-duplicate` in place on Windows. A changed digest after the
  rename triggers a no-overwrite rollback of the same verified file if the original name is free.
  Linux and macOS leave candidates visible and refuse Hide because Switch cannot exclude writers
  or rename by verified handle there. Existing hidden records still support Restore. The sibling
  folder, marks and summaries stay in place.
  The dialog's **Hidden duplicates** list refreshes from the records on a worker and
  restores the selected transcript without overwriting an original or following links.
  Unreachable records stay available for later scans. DESIGN.md “Clean up duplicates”.
  The running app has yet to be tried on the owner's eight copies found on 2026-12-10.
- **Sent messages rendered as Markdown in Chat** (owner, 2026-12-13; done 2026-12-13 on
  `todo/sent-markdown`): a sent bubble rendered only links and code, so pasted headings, lists,
  bold and tables showed as source. `Preview::sent` now renders every block kind the answers'
  renderer draws (headings, lists and task boxes, quotes and notes, rules, tables, emphasis and
  strikethrough) and keeps the whole message as typed only where rendering would lose characters:
  `preview::faithful` lets only Markdown's marks go (`preview::line_marks`), and a run of `*`, `_`
  or `~` beside a `/` or `\`, inside a word, or as the `__` of a name (`pkg/__init__.py`,
  `src/**/foo`, `2*3*4`, `__init__`) is not one; pictures, footnotes, HTML, math and indented code
  still stay as typed. The bubble now fits a quote's or table's box (no wrapped quote, no clipped
  last row) and starts at a first heading's text. Copy and Copy message give the source; the
  message box is unchanged. Checked: the unit cases in `preview.rs` (each block kind, the path and
  glob cases), `sent_tests::sent_markdown_renders_every_block_kind_and_keeps_paths_as_typed`
  (pictures in both themes looked at with `CS_SHOT_DIR`), fmt, clippy, the workspace tests. Not
  seen in the running app; a selection across rendered blocks copies the shown text, not the
  Markdown (as before).
  - Original report. pasted Markdown (headings, lists, bold, tables) shows as plain source in the sent bubble. Today, by design, a sent bubble renders only links and code (`Preview::sent`, `preview::faithful`; DESIGN.md "The user's own messages, rendered"), and any heading, list, emphasis, quote or table keeps the whole message as typed, so that `pkg/__init__.py` or `src/**/foo` is never shown wrong. Wanted: sent bubbles rendered with the answers' Markdown renderer for every block kind, keeping the plain fallback only where rendering would lose characters (underscores and stars inside paths and words); Copy gives the source as now. The message box stays plain text (owner, 2026-12-13: render in Chat, not in the input).

- **New Codex tab, like New OpenCode tab** (owner, 2026-12-09; done 2026-12-13 on
  `todo/new-codex-tab`): the palette's **New Codex tab…** opens the New session picker with the
  folder only (`NewSession::folder_only`, shared with New OpenCode tab) and starts
  `codex --cd <folder>` in a terminal tab of its own kind (`Tab::codex` with its folder in
  `Tab::folder`, the terminal glyph, no account, session or pane) with the plain shell's sanitized
  environment, with folder validation/creation, `Offers::detect` and Codex spawn all off the window
  thread (`codex_open.rs` `open_codex_tab`, `take_codex_openings`). **In Codex CLI** opens the same
  kind of tab and marks the handover opened only once the tab attaches (returning to review on
  failure). Saved Codex tabs do not reopen at startup because `codex resume --last` cannot tell
  apart two Codex tabs in the same folder; DESIGN.md "Codex tabs".
- **A checked Claude Code of Switch's own** (owner, 2026-12-09; done on `todo/checked-cc`):
  Settings › Claude Code › Updates › "Run the tabs on Switch's own copy" is off by default.
  Switch downloads Anthropic's exact passed release into staging, checks size, SHA-256 and
  `--version`, then atomically selects it and keeps the previous good copy. It saves the signed
  manifest with the release and checks it and the executable's SHA-256 on a worker before running
  `--version`. A changed file invalidates that result. A settings change
  cancels the pending update. If the private copy is missing or broken, Claude tabs show a
  reason and reinstall instructions. See DESIGN.md, "Switch's own checked copy", for the
  native installer's documented behavior and the private installation.

- **MCP tasks lose their worker, name and effort after a handover** (owner, 2026-12-13; done
  2026-12-13 on `todo/mcp-worker-handover`): a worker job started before a handover showed in the
  new session's panel without its worker, label and effort, which only the `run` call's input
  names. Now the left transcript's `run` call comes with the carried task (`CarriedMcp::worker_call`,
  the in-place handover and `/clear`), and every `run` call a pane reads is kept by session and job
  id in Switch's own `worker-calls.json` (newest 500, saved under `lock_beside` and reloaded when
  the file changes or a job is missing; `bridge::calls`, `worker_calls.rs`), so a task known only
  from a `result` call (the new-tab handover, or after the original went to the Recycle Bin) takes
  the call kept for its session or handover ancestors (`marks.json`), never an unrelated session's;
  a job never read anywhere takes the bridge state file's label, worker and folder (no effort there,
  so the worker's default shows). Checked: tests for the carry with the left transcript deleted, the
  store's file, lock refusal and retry, reload on file change or missing job, session/handover
  scoping, trimming, merge and bad entries, the bridge-file fallback, and the fill across two
  windows' stores. Not seen in the running app with a real workers job across a live handover in
  either mode.
- **Session records of ended processes** (owner, 2026-12-13; done 2026-12-13 on
  `todo/ended-records`): Claude Code leaves `sessions/<pid>.json` behind when its process ends
  without cleaning up. Every reader goes through `running::scan_folders` (the session list, the
  account checks `cc_config::refuse_if_running`, the Open refusals and archive check in
  `launch::history`, the tab identity checks, and `cc_update/versions.rs`, which now takes
  `"version"` straight from `Running::version` as read with the session id instead of re-reading or
  caching by pid); a readable record already counted only while its pid ran and started before the
  record was written, and whether the process exists is now checked before reading the record file
  or its metadata so a confirmed-dead pid's record removed during a scan never blocks Open (a live
  process's record that vanishes mid-read can still say "could not tell"). An unreadable record, or
  one naming no session, still leaves the scan incomplete when its process may be live. Waiting
  scans retry these records, and an unresolved record can block Open and account changes. On
  Windows, the background app refresh removes the records
  whose `"pidDomain"` matches this machine's (`win32:<lowercase DNS hostname>`) and whose process
  is confirmed gone (`running::remove_ended`, the item's first choice, as the housekeeping page
  does not list them) in configured accounts' own folders only without following any symbolic link
  or junction, one cleanup per folder at a time under a lock file in Switch's own state folder
  (`ended-locks/<hash>.lock`, putting nothing inside Claude Code's `sessions` folder), re-checking
  plain parent folders, opening the record with `DELETE` access and read-only sharing to confirm
  byte-for-byte unchanged content and a still-dead pid, and deleting through that handle via
  `SetFileInformationByHandle` with `FileDispositionInfoEx` and POSIX delete semantics (keeping
  the record if unsupported; no rename or restore). Off Windows (Linux, macOS and others) removal
  is skipped completely and ended records only count as not running. Records missing or
  mismatching `"pidDomain"`, records whose pid now belongs to another program (kept until that
  program ends), and any whose process may run or cannot be read are kept (a pid whose start time
  cannot be read still leaves the scan incomplete, as before). Tested with temp-folder fixtures on
  Windows.

- **Claude Code 2.1.341 and 2.1.346 fail the daily check** (issues #40 and #42, owner, 2026-12-13;
  done 2026-12-12 on `todo/cc-compat`): Claude Code 2.1.341 writes its footers' hints in lower case
  ("tab to amend · esc to cancel", "↑/↓ to navigate · enter to continue · esc to cancel", "tab to
  toggle"). Switch compared the permission prompt's footer (`attention::prompt_footer`) and the
  rewind list's footer as written, so every prompt read as `permission-unread` and the rewind list
  as a panel; the effort panel's Esc hint and the blocked list's "Esc will …" row are now compared
  in either case too. The new "Yes, and switch to auto mode" choice was already allowed (up to five
  choices). The recorder's `wait`, `need` and `gone` now match in any case, since the scripts that
  stopped early (question, form, preview, preview-form, review-named, idle, queued, blocked,
  effort-ultracode) waited for "Esc to cancel", "Enter to continue", "Enter to approve" and "Tab to
  toggle". `symlink-write`'s expectation lets the warning wrap anywhere. Checked: the CI artifacts
  could not be downloaded here (their storage host is not reachable), so Claude Code 2.1.346 was
  recorded on Linux with the recorder's own scripts against a local stand-in for the API (a dummy
  key; the model's replies scripted, the screens Claude Code's own): permission, two, agent,
  symlink-write, question, form, review-named, idle, effort-ultracode and rewind-send read 57 of 57
  states as expected (45 with `main`'s readers, failing as in the issues); nine of those screens
  are fixtures now (`cc346_*`, `RECORDED_346`), and the 2.1.336 ones still pass. Not checked: the
  list of blocked calls (the stand-in cannot make auto mode block), questions with previews
  (`preview`, `preview-form`: the tool takes no previews with an API key), `queued` (Windows
  clipboard), `rewind-task`'s task files, and every script against the real recordings; the
  installed version stays at 2.1.340 until a live `cli-compat` run of the newest version passes.
  The owner's go-ahead came on 2026-12-13: that run, against this branch, read 222 of 227 states
  and 35 of 37 scripts, all 96 JSON-mode names. `blocked` stopped at `wait Enter to approve` in
  both 2.1.341 and 2.1.346, but for different reasons: in 2.1.341 auto mode did block the call and
  `/permissions` opened on Recently blocked (its `aborted.ansi` is now fixture
  `cc341_blocked_list.ansi`, read as `list` by Switch), and only the old case-sensitive wait timed
  out against the lower-case `enter to approve`; in 2.1.346 (with case-insensitive waits) Haiku
  declined the call itself, quoting the auto-mode rule it saw, so nothing was blocked and
  `/permissions` opened on Allow. The prompt now says the refusal is what is checked,
  and the rule in `block-probe.json` says the call is expected. `agents-below/agents_later` read
  as working twice (it passed on a retry on 2026-12-11): Haiku ended the agents' two hundred
  numbers before the second snapshot, so they count to five hundred now. Not checked: either
  script change, and raising the checked Claude Code version past 2.1.340 still needs a live
  `cli-compat` run passing whole.
- **In-place handovers still fail often and leave an empty session** (owner, 2026-12-07, 0.1.19;
  done 2026-12-09 on `todo/in-place-handover`): the session's last records named a subfolder
  (`Documents\Sfera\1031774`), so its tab ran there while its transcript stayed in the project
  folder of `Documents\Sfera`. After `/clear`, Claude Code wrote the new session in the
  subfolder's project folder, and the pane refused to follow any session outside its
  transcript's own project folder (`view::model::Source::follow`). The tab became "could not be
  verified", the Follow stage timed out, and the `/clear`-only session was left behind. The pane
  now follows into the tab's folder's project and still finds sessions beside the transcript it
  followed from. The handover is linked to the file the pane follows. An automatic handover
  stopped after `/clear` is remembered by the window: that session asks from then on, in any tab,
  instead of starting again in each reopened tab. The notice says the original is unchanged and
  can be reopened from the list. Left: when the tab cannot follow at all (a third folder), the
  empty session is still listed and the original is not reopened by itself.
- **Agents that ended hours ago still show Waiting** (owner, 2026-12-09; done 2026-12-09 on
  `todo/agents-panel`). The owner's transcript was not available, so each plausible shape is now a
  fixture or test in `transcript/waiting_tests.rs`: an end notice behind Claude Code's
  "[SYSTEM NOTIFICATION - NOT USER INPUT]" banner, or queued as a `queued_command` with a
  task-notification origin (`incoming.rs`); an agent launched by another agent, whose end notice
  sits in the launching agent's file (`sidechain.rs` keeps each file's newest notice per task,
  `transcript.rs` `nested_ends`; fixtures `waiting-2.1.332/agent-nested-*.jsonl`); and a waiting
  notice written after the end it came before (`background.rs` `late_wait`). Conservative: the late
  wait is skipped only when its run is no longer than the end's and the agent wrote nothing after
  the end; the nested end only counts once the agent stopped.
- **Agent cards jump as their text changes** (owner, 2026-12-09; done 2026-12-09 on
  `todo/agents-panel`): an agent card's details take `AGENT_LINES` (facts two, last call two),
  each part cut with "…" (`TextLayout::clamp_lines`), whatever the card's state
  (`view/agent_card.rs`, `AgentCards` in `view/chat/side/paint.rs`). Tested on the row heights
  across widths and scales.
- **Release review minors left for after 0.1.20** (Fable review, 2026-12-09; done 2026-12-09 on
  `todo/minors`):
  - Linux start times move with a wall-clock step: a process found to fit once is remembered by
    pid and `start_ticks` (`procfs::Accepted`) and keeps fitting after NTP steps the clock, for a
    session's record (`running::record_pid_state`, keyed by the record's path) and for a lost
    terminal's Claude Code (`Processes::claude_alive`, keyed by the tab). Tests:
    `a_process_that_fit_once_keeps_fitting_after_a_clock_step`,
    `a_record_that_fit_its_process_keeps_fitting_after_a_clock_step`,
    `a_lost_terminals_claude_code_that_fit_once_keeps_fitting_after_a_clock_step`. The bridge's
    owner check (`bridge::process::owner_alive`) still compares start times as read.
  - Unix file modes: folders the app makes are 0700 (`util::private_dir`, and the handover
    folder), saved tabs, the window's file, handover marks and notes, and marks are written 0600
    (`write_private`, `write_recovery_file`, `write_new_private`), also over an older 0644 file;
    an app folder an earlier version made 0755 is made 0700 at start (`private_app_folder`).
    Exports keep the umask. Test: `the_apps_folder_and_private_files_are_the_owners_alone`.
  - A linked home folder: `Roots::from_home` resolves `$HOME` once when the folders are read
    from the environment, so writes under `~/.claude` go to the folder it leads to; links below
    the home are still refused. Test: `a_linked_home_folder_holds_claude_codes_and_the_apps_files`.
- **Rollover note: steering a running workers job** (claude-workers, 2026-12-07; done 2026-12-09 on
  `todo/minors`): the rollover note asks, for each workers job still running, to tell the next
  session next to its job ID that it can fetch its result with `result` and steer it with
  `message`, without describing the tool (`rollover::JOBS`).
- **LINUX-PORT.md's self-update row** (from "Self-update on macOS and Linux"; done 2026-12-09 on
  `todo/minors`): the table no longer says "updater off"; it names the AppImage's self-update
  through the toolkit.

- **Ctrl+Shift+F does nothing in Chat** (owner, 2026-12-07, in 0.1.19; done 2026-12-09 on `todo/chat-ui`): the message box took every key before the terminal's find. `chat_key` now opens the conversation's find bar first (`chat_find_key`, `termkeys::is_find`); with the terminal drawer shown, the terminal's own find keeps the key.
- **Windows paths in Chat are not clickable** (owner, 2026-12-07; done 2026-12-09 on `todo/chat-ui`): an existing file named by its whole local path outside the session folder, which the session did not write, is now a link that shows it selected in its folder (`NamedFile::reveal_only`): never opened, previewed or read, never through `..`, no network paths. Answers name such a path in prose as well as in code. An archive or program inside the session folder is shown in its folder too instead of doing nothing.
- **Session list scrollbar does not widen on hover** (owner, 2026-12-07; done 2026-12-09 on `todo/chat-ui`): the bar is fed pointer moves (`list_bar_hover`) and drawn wide while hovered or held, as the toolkit's other bars; the new-session folder list had the same gap and got the same fix.
- **Use your own Claude Code version** (owner, 2026-12-09; done 2026-12-09 on `todo/own-cc-version`: with the start-up update off, Settings › Claude Code › Updates, the installed version runs, an unchecked one is said once per version and never blocked, JSON mode included; DESIGN.md "With the start-up update off: the installed version"): let the owner keep or pick a Claude Code version of their own instead of only the versions the compatibility check passed: for example a setting that turns the start-up update off for a chosen version, or one that takes whatever `claude` is installed, saying that Switch's screens were not checked against it. Today updates go only to passed versions (DESIGN.md "Claude Code updates at the start"), and a newer Claude Code (2.1.337 to 2.1.339) waited days on a check that failed for reasons of its own.
- **Goals never end properly** (owner, 2026-12-08, 0.1.19; done 2026-12-09 on `todo/goal-ends`): the owner has never seen a goal complete. Seen: the answer ended with `GOAL STATUS: MET`, yet the chip showed "Goal paused" with "the turn's status could not be read, the screen did not settle: waiting for the latest transcript records". A MET line must end the goal even when the screen or the turn's status cannot be read; pausing on an unreadable screen must not swallow it. Seen again 2026-12-09, mid-work this time: "1 shell running · Goal paused", same note, in a long session; the owner says the goal "keeps breaking all the time". Where: `Goal::decide` (`crates/core/src/goal.rs`) pauses as `Unsettled` once the transcript has stayed unread (`f.unread`, from `current_sample` in `bins/claude-switch/src/view/chat/goal.rs`) for `RECORD_WAIT`. A slow read of a large transcript, or one that keeps growing while a background shell runs, should keep holding, not pause. Done: the wait on an unread transcript only holds now, and a stale timer can no longer pause a later look; a status whose screen never settles is taken after the minute's wait (MET ends the goal); a reminder with no turn end on record or out of the history kept goes again instead of pausing; a reminder taken back off a clear input goes again shortly; background nudges and timed WAITING checks count in neither limit, the limits never pause while work runs, and the six-check pause is gone (done 2026-12-09).
- **MCP servers: changes and connection state** (from "MCP servers in Settings"; done 2026-12-07 on
  `chore/pieces-and-small`): Settings › Claude Code › Status has, per user or local server, "Load
  its tools" (Claude Code's default, when needed, always: `alwaysLoad`, set by `claude mcp remove`
  then `add-json`, the old server put back if the add fails), "Add to every account" for a user
  server some accounts lack, and "Remove from <account>" or "from every account" after a confirm;
  "Check" runs `claude mcp list` per account and shows each server's state. Every change runs
  `claude mcp` with the account's `CLAUDE_CONFIG_DIR` (removed for the first account) on a worker
  thread; a server's JSON goes only on standard input and nothing of it or of the output beyond
  names and states is kept or shown (`crates/core/src/mcp_edit.rs`, `dialogs/settings/mcp.rs`).
  Project (`.mcp.json`) servers stay read-only.
- **Pieces list** (owner, 2026-12-06; done 2026-12-07 on `chore/pieces-and-small`): Settings ›
  Workers' "What Switch needs" lists every outside piece with found or not found and its version:
  Claude Code CLI (the version the start-up check read), the desktop app (from its folder name),
  OpenCode, claude-workers (its `package.json`), Node.js and the Codex CLI (`--version`, off the
  window's thread when the page opens), the Switch plugin (`installed_plugins.json`, and switched off
  in `enabledPlugins`) and the usage endpoint (the shown account's last reading). A missing piece's
  row says what is hidden or off without it; the features already hid themselves (Desktop greyed
  out, no Workers tab, no Codex button, the Handover chip's own dialog). DeepSeek and other models
  run through OpenCode, so OpenCode's row covers them (`crates/core/src/pieces.rs`,
  `bins/claude-switch/src/pieces.rs`).
- **Installer repair for a missing exe** (CS20; checked 2026-12-07 on `chore/pieces-and-small`):
  Setup's `[Files]` line for `claude-switch.exe` has only `ignoreversion`, so running Setup again
  always copies it, a missing one included; a `.old` left beside it is removed by the next clean-up
  once the target exists. The release runner's smoke test (`tools/test-release-installer.ps1`) now
  moves the installed exe to `.old`, runs Setup again and checks the exe is back and matches.
- **Publishing review nits** (2026-12-02; done 2026-12-07 on `chore/pieces-and-small`):
  `publish-claude-code-ok.ps1` deletes its own reservation in whatever state a failed upload left
  it, and measures another local publisher's reservation age on GitHub's clock (the `Date` header of
  `gh api -i rate_limit`; without it the reservation is kept); the withdrawals workflow says its
  main-only guard stops only an accidental dispatch and why that is enough (withdrawals are read from
  main, and the checkout can only add some). Tests in `tools/screen-recorder/src/compat.rs`.
- **Workers tab: copy a job's output** (from the Workers tab item; done 2026-12-07 on
  `chore/pieces-and-small`): "Copy output" beside the Output heading puts the shown entries on the
  clipboard as plain text, one paragraph each, with a note first when earlier output was cut
  (`workers_tab::output_text`).
- **Account drop-down colour dots** (owner, 2026-11-28; done 2026-12-07 on
  `chore/pieces-and-small`): each account in the selector's drop-down has its colour dot before its
  name, with the toolkit's `Dropdown::with_dots` at pin `010ac7e` (`AppState::rebuild_accounts`).
- **`command_body` cases** (owner, 2026-12-04; Switch's side done 2026-12-07 on
  `chore/pieces-and-small`): the Workers tab shows a wrapped command only when a shell's own command
  switch introduces it (`-Command`/`-c` and its prefixes for PowerShell, a short switch with `c` for
  sh/bash/zsh, `/c` or `/k` for cmd) and the rest is one quoted word; `pwsh -Command 'a' ; 'b'`,
  `bash -x script.sh` and `pwsh -File` show whole, doubled `''`/`""` in PowerShell and `\"` in bash
  double quotes are undone (`crates/core/src/bridge/log/codex.rs`, tests in `bridge/tests.rs`).
- **Jump lines for the user's own messages in Chat** (owner, 2026-12-02; done 2026-12-07 on
  `fix/chat-polish`): `view/ui/jump_lines.rs`, a mark per message sent in the right margin, the one in
  view in the accent, first line on hover, click scrolls; a dotted top mark loads earlier pages until
  one holds a message, then jumps; hidden when the conversation fits, for an agent's conversation and
  beside the docked panel. Unit tests for placement, the one in view and paging; `chat_shots` states
  `jump-lines` and `jump-lines-hover`. DESIGN says how.
- **Effort-queue review nits** (2026-12-02; done 2026-12-07): an unsent draft at the head of the queue
  waits while an effort runs and while history loads a page (`order::advance`); tests for both and for
  a typed command with only unsent drafts waiting (it goes at once).
- **Round 3 review nits** (2026-12-02; done 2026-12-07): the banner is keyed by transcript generation
  and the newest local `/clear`, and looked for once per screen change; the dropped-entry window ends
  at the first prompt no kept entry took (`queued::close_dropped`); the recorder ends Claude Code's
  whole process tree (`record::end_tree`) before a respawn, at the end of a run and when a step is
  stopped, so nothing writes after the scrub. The BLOCKED release stays open (needs a recording).

- **Fixed (2026-12-07, `fix/gates-and-tests`): the flaky lost-terminal test** (`resume_tabs_autosave_tests.rs`,
  `a_lost_terminal_is_identified_…`, about one run in four, `resume_id` still `None` once the record came).
  Not reproduced alone (16 of 16 passed); the likely cause, under a loaded machine, is a process snapshot
  that failed (`CreateToolhelp32Snapshot` fails while processes start and end under it), which read as
  "Claude Code is gone" and let the lost tab go. `Processes::current` now tries five times, and an
  empty list (a snapshot that failed) lets nothing go and identifies nothing (`Processes::read`). The
  test waits for the record by polling `identify_tabs` (10 s cap) instead of one look, and checks that
  a failed snapshot keeps the tab as it was.
- **Fixed (2026-12-07): `lock_dirs` says which folder failed and why** (the two `launch::desktop`
  tests that failed for a few minutes on 2026-12-02). `try_lock_dirs` names the folder and the OS error
  (or "not a folder", "a link or junction", "not a fixed local path"); `lock_dirs` keeps the latest
  reason per thread, and the two tests print it when they fail. Core has no log file, so nothing is
  written outside the tests.
- **Fixed (2026-12-07): a workflow run with no end no longer counts as running for ever.** A run with
  no end whose folder (journal and agents' transcripts) was not written for two minutes is `stalled`
  (`WorkflowRun::stalled`, `STALL_MS`, read from the files' modification times as of `workflows_at`),
  does not count as running for the gates or the badge, and its row says Unknown with why; a new write
  makes it live again. A run whose folder was never found is not stalled. Tested with a fixed clock.
- **Fixed (2026-12-07): the goal, handover and send gates count a waiting agent.** `Model::agent_holds`:
  running by explicit evidence, or Waiting while the Claude Code that holds its work can still report
  it (not after it exited or the session was resumed in a new process since). `goal::agents_running`
  (goal reminders, sleep, the rollover ask, the send's job wait) and `backgrounded_hold` use it. The
  automatic handover's background gate (`with_waiting_agents`) only turns a clear scan into "a
  background subagent is still running" for a new process's handover, never the other way and never
  for an in-place one, so it can only delay a handover; tested. The rest of the Waiting item (the
  duplicate-notice rule, the sidecar's early `finished`) is as built and decided. The item as it was:
  - **"Waiting" agent state** (owner, 2026-12-01; built on `feat/agent-waiting`; DESIGN.md "Subagent
    states"). An agent that stopped with background work of its own still running was shown Finished
    (its own transcript ends with `end_turn`). Now its "is waiting on its own background work" notice
    (matched by summary or by note, all three record shapes) is kept by task id and ordered by position
    in the file, never by time; the card says **Waiting** with a half-filled mark, sorts and counts with
    the running, can be messaged like one, and turns Unknown ("Claude Code exited while it waited on
    its own background work") once the tab's process is gone. Without a notice, open launches in the
    agent's own `agent-<id>.jsonl` after its final answer mean the same. Tested from fixtures cut out
    of recorded 2.1.332 transcripts (`transcript/fixtures/waiting-2.1.332`). Not seen in the running
    app. Left: the goal, handover and send gates do not count a waiting agent (watch.rs holds for the
    notice); a duplicate notice written after the real end reopens the agent by the
    position rule (the owner's decision), except after a TaskStop: a notice queued before a stop is
    written after its result in 2 recorded agents, and it reopens nothing unless a SendMessage to the
    agent lies between the stop and the notice. Claude Code 2.1.332 also writes the sidecar's
    `finished: true` when an agent starts waiting, so the own-file fallback only helps agents with no
    sidecar end.
- **No artifacts in JSON tabs** (owner, 2026-12-04; done 2026-12-07 on `fix/handover-safety`): the
  cause found in Claude Code 2.1.336's bundle: `-p` loads claude.ai connectors (only
  `--strict-mcp-config`, `--bare`, managed policy, `disableClaudeAiConnectors` or
  `ENABLE_CLAUDEAI_MCP_SERVERS=false` turn them off, and Switch sets none), but without
  `MCP_CONNECTION_NONBLOCKING=0` it does not wait for them, so a turn that starts first has none of
  their tools. A JSON tab now launches with `MCP_CONNECTION_NONBLOCKING=0` (Claude Code then waits at
  most `MCP_CONNECT_TIMEOUT_MS`, 5 s, before the first request) unless the launch or the user's
  environment sets it, and when a turn's `system/init` still lists a `claude.ai …` server that is not
  connected Chat says so once per tab, with Switch to the terminal, and takes the notice away once
  they connect. Tests: `a_json_tab_waits_for_claude_ai_connectors_unless_told_otherwise`,
  `claude_ai_connectors_that_are_not_connected_are_said_and_unsaid_once_each`,
  `a_json_tab_says_once_when_its_claude_ai_connectors_are_missing`. Live check owed: a JSON tab
  publishing an artifact.
- **Update restart pending marker** (app self-update review; done 2026-12-07 on `fix/handover-safety`):
  the restarting process writes `terminal-tabs.restart` beside the tabs file after its saves and before
  it starts the new one (no restart if it cannot). While it stands (at most 2 minutes) no other window
  takes the first window's place, neither at its start nor later (`claim_first_window`), so an old
  second window neither claims the channel nor carries or, with reopen Never, empties the rows; the
  restarted process that got the channel only after a slow exit still reopens them as after an update.
  The marker goes once the rows are reopened or there were none. Nothing is deleted on these paths.
  Tests: `update_restart_*` in `resume_tabs_autosave_tests.rs`. Live check owed: two windows and an
  update restart in the running app.
- **Two tabs on one session: the in-place target and the source's card** (review of the progress card,
  2026-12-04; done 2026-12-07 on `fix/handover-safety`): a handover continues in the tab it was asked
  from when that tab can take it (`in_place_target` with a source tab: the dialog's `source_tab`, and for a request
  through the pipe the tab holding the session's card, else the shown tab), and wherever it continues
  the card with its checks and percent moves there, with no hidden copy left in the other tab
  (`begin_in_place`). Deletes unchanged: the original still goes only after the tab follows the new
  session. Test: `two_tabs_on_one_session_continue_from_the_source_and_move_its_card`.
- **Workers page and plain names** (owner, 2026-12-06; done 2026-12-07 on `feat/workers-page`):
  `opencode_workers.rs` is `opencode_status.rs` (`OpenCodeState`: OpenCode's own status, not workers),
  no "OpenCode worker" left in UI or code; Settings › Workers lists each worker of `workers.json` with
  engine, bill, model, effort (its own or the engine's default by name) and a Test (`node workers.mjs
  test <name>`), the network warning for GPT workers, directions to claude-workers, and a short "How
  Switch works" at its end (a page of its own did not fit the rail; rail rows now close up a little in
  a short window). Core `workers.rs`, app `workers_page.rs`. The pieces list stays open as its own item.
- **Effort levels: Claude workers show none; agent effort test** (owner, 2026-12-01/05; done 2026-12-07):
  the cause was the whole of it: `cc-fable` and the other Claude workers name no effort and the call named
  none, so `claude -p` ran at Claude Code's `effortLevel` (or its default) and nothing was recorded. A
  worker job now shows the call's effort, else the worker's, else the engine's default by name (Agents
  card and details). Tests: `workers::tests`, `workers_page::tests`, the agent card, and
  `an_agents_effort_comes_from_its_records_and_the_head_is_read_once`. Not looked at in the running app.
- **Simple Codex and ChatGPT desktop support** (owner, 2026-12-05; done 2026-12-07): the handover
  preview offers "In Codex CLI" and "In ChatGPT app" under an "Open in… ▾" button beside Copy and
  Save as… (the card widens to 880 px; all fold into More when narrow), each only when installed
  (`codex.exe` on PATH, or the native binary of an npm install; the `codex:` URL scheme registered).
  Codex opens in a tab beside the source as `codex --cd <folder> -- <note>` (`codex --help`); the
  ChatGPT app gets the documented deep link `codex://new?prompt=…&path=<folder>`
  (learn.chatgpt.com, "Commands"), which fills the message box without sending it, so no
  clipboard is needed. A long note becomes a request to read the saved file, and the toast says so.
  The original is never deleted on these paths, as with In OpenCode (`codex_open.rs`).
- **Chat refuses a slash command followed by a multi-line message** (owner, 2026-12-06; done
  2026-12-07): in a terminal tab a command followed by more lines goes as one paste, line breaks
  kept, only into an idle input and without attachments; a real control
  character is refused by name ("U+000C"). JSON tabs already sent it as typed; tests for both.
- **Run terminal-only slash commands from Chat** (owner, 2026-12-06; done 2026-12-07): in a terminal
  tab a command that opens a panel (`/mcp`, `/config`, `/agents`, `/hooks`, `/permissions`, ...)
  opens the CLI drawer with the keyboard and is typed there through the command gate. In a JSON tab
  `/mcp` opens that list (Settings › Claude Code › Status), `/config` and `/settings` the Claude Code page,
  `/model` and `/effort` alone their chip's menu; `/resume`, `/theme`, `/rewind` as before; the rest
  keeps the refusal with the CLI button, and the tab never switches by itself.
- **MCP servers in Settings** (owner, 2026-12-04; done 2026-12-07, read-only first as agreed):
  Settings › Claude Code › Status lists every account's MCP servers (no page of its own: the rail
  has no room for one more at the smallest window) (user and local scope from each
  `.claude.json`, project scope from the shown tab's `.mcp.json`) with scope, accounts, transport and
  the command's file name or the address's host; no argument, env value, header, token or address
  path is read (`crates/core/src/mcp_servers.rs`). Not built: connection state, remove/add/turn off,
  `alwaysLoad`, the per-tab "Artifacts tools" switch.
- **Chat stopped on a misread screen** (screen report 2026-12-04 16:15; done 2026-12-07): the screen
  showed the `/skills` panel, so no input line could be read, and Send anyway said the input was not
  empty. No input line found is now its own case (`NO_INPUT_LINE`): nothing is typed, the draft waits
  and goes once the empty input is back; text on a found input line still refuses as before.
- **Automatic handover trigger** (owner, 2026-12-01 to 2026-12-05; done 2026-12-07, `fix/handover-dups`):
  the owner's 25 % was outside the accepted 40 to 95 % and was dropped, so Claude Code's point (380K of
  the 400K `autoCompactWindow`) decided; the early starts were the soft point (20 % of 1M, "quiet" =
  nothing typed or written, while subagents ran), seen in handover-starts.log from 200K; the repeats
  were the dropped-summary retries and the ask re-armed at once. Now "Hand over at" is tokens (default
  250K) or a percentage (25 to 95) or Claude Code's point (`compact::HardPoint`), the soft point is
  gone, a re-armed session waits for its context to grow (`auto_hold_until_grown`), and the log names
  the deciding setting. Agent mode still rolls from 90 % of the point when the agent writes its marker.
- **Handovers leave duplicate sessions** (owner, 2026-12-05/06; done 2026-12-07): the delete check compared
  the old transcript's size and time, and Claude Code appends `cost-state` to it at `/clear`, so in-place
  originals were always kept. The check now ignores bookkeeping (`original_unchanged`), the original goes
  to the Recycle Bin by default once the tab follows the new session (in place) or its transcript is
  linked (new tab, also automatic), and the dialog's box is on by default. No "Clean up duplicates"
  action: the duplicates are stopped; older ones still need deleting by hand.
- **Switching a session to another account leaves a duplicate** (owner, 2026-12-06; done 2026-12-07,
  `account_copy.rs`): a tab that goes on in another session owned by another account (`session-owner`),
  not begun by `/clear`, `/compact`, `/fork` or a branch, and holding the original's last turn, is that
  session's copy: it takes the name and pin, is linked, and the unchanged original goes to the Recycle
  Bin. "Open a copy" with delete carries name and pin too. The prompt comes from Claude Code's
  `session-owner` records (account uuid per transcript); Switch does not answer it for the user.
- **Summarize for search by meaning in the background** (owner, 2026-12-04; done 2026-12-07): a line in
  the strip above the session list with progress, elapsed time and Cancel; the outcome is said when it
  ends; the question dialog's text is shortened so it is not cut.

- **Fable review of `ae42cab3..main`** (owner, 2026-12-04; done 2026-12-06): no serious finding; its 10 findings and the follow-up review's were fixed on `fix/review-1206` and merged (0ba389ee).
- **Switch works with only the Claude Code CLI; OpenCode and workers are opt-in** (owner, 2026-12-06;
  done 2026-12-07, `crates/core/src/helpers.rs`, `bins/claude-switch/src/helpers_offer.rs`): Claude
  (Haiku, on the account that owns the session) writes handovers and search summaries unless the
  user said yes to OpenCode, asked once from the welcome screen or Settings (an existing approved
  OpenCode model or search engine counts as yes); a test call before relying on OpenCode or
  claude-workers, a failure keeps Claude and says why; a failed OpenCode handover offers "Do it with
  Claude instead" on its card; automatic handovers try the chosen writer, then Claude. The Workers
  page shows only after a yes and says what is missing (Node.js, Codex hides GPT workers, OpenCode
  fails only OpenCode jobs, Claude accounts alone suffice) with directions to claude-workers
  (Windows: the installer from its latest release, since v0.3.2; elsewhere setup.sh then
  `node workers.mjs add`; docs/configuration.md), and that GPT workers with network can push and
  post in read-only jobs.
- **Raise Switch's toolkit pin** (2026-12-06, `feat/toolkit-adopt`): pinned to `010ac7e`;
  `$reviewedGit` and THIRD-PARTY-NOTICES updated; `updater::Guarded` adopted and the `.lck` added
  to the uninstall list. The rows taken are in `docs/toolkit-suggestions-2026-12.md`.
  Raised again to `6aef65e` (2026-12-08): the window host's Linux shadow and rounded corners
  (`host-shadow`, `client-margin`, the winit and softbuffer forks under `[patch.crates-io]`, both
  added to `$reviewedGit`). Nothing deprecated since `010ac7e`; the new opt-ins (settings
  `category_pages` and footer actions, native context menus over web views, `glyph::SPEAKER`)
  are not needed by Switch.
  Raised again to `4d70dab` (2026-12-09, toolkit #332 and #334): the tray and the notifier are
  made with `new_background`, so neither waits for the bus on the UI thread; the toolkit registers
  the icon again when the panel's watcher comes back (W10 part 2), `enabled` reads `presence`, and
  a notice is not sent once `availability` says there is no server. The notices of the screen
  recorder's pin moved with it.

- **A switch for Claude Code's background-shell reaping** (owner, 2026-12-05; done on
  `feat/bg-shell-reap`): Settings > Claude Code > "Keep background commands running", on by default
  (`keepBackgroundShells`). While on, every session Switch starts (new, resume, copy, branch, the
  terminal and JSON tabs, handovers, external terminals) has `CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP=1`
  in its environment (`launch::session_launch`); a running tab keeps what it started with. Nothing is
  written to an account's `settings.json`.
- **Side panel misses background tasks** (owner, 2026-12-04; done on `fix/background-work`): the
  jobs of a session opened by an in-place handover were started in the session left, and the new
  transcript held only `result` calls and notifications, so `mcp_tasks` (built from starts alone)
  was empty. The handover watcher now carries each open MCP task's job, name and start
  (`MonitorCarry`), and `Reader::mcp_tasks_with` shows them until a notification names their task or
  job; a worker job only a `mcp__workers__result` call names is shown too, running while its answer
  says "still running". The end rule: a task without its own start closes as reported 4 hours
  (`UNSEEN_TASK_MS`) after its last sign of life. Not done: a cross-check against the CLI's own
  "N background tasks" line (it is on the screen only, not in the transcript).
- **Goal ignores agents' answers and pauses** (owner, 2026-12-04; done on `fix/background-work`): a
  report already woke a WAITING goal (a delivery that starts a turn); what paused it was the count in
  all: every background nudge answered WAITING gave back the count in a row but not the count in
  all, so long worker runs reached "15 in all" (seen: 10 such nudges in one night's session). Such a
  nudge, while the work it named still runs, now gives back both, up to `HELD_NUDGES` (24), after
  which the count in all goes on and the goal still pauses. WAITING while work runs no longer ends
  in "still waiting after 6 reminders". The nudge names only running tasks, and the tasks without a
  start in the transcript (above) close by the end rule, so they cannot hold it for ever.

- **Search in Chat** (owner, 2026-12-06; done on `feat/chat-find-copy`): Ctrl+Shift+F finds in the
  conversation's rows (`view/ui/find.rs`) with the terminal's own bar (`termfind.rs`: field, toggles,
  count, previous and next round), the matches marked and the current one scrolled into view. The
  key goes to the conversation's bar when the conversation has the keyboard and to the drawer
  terminal's bar when the drawer has it. Row text is copied once for each layout; a search runs at
  once in a conversation up to 200,000 characters, otherwise 150 ms after the last key, and at most
  every 400 ms while it grows. Command output and open tool details are searched too; collapsed
  tool lines are not (they have no text on screen).
- **Copy buttons gone, and copying rich text gives plain text** (owner's screenshot, 2026-12-04; done
  on `feat/chat-find-copy`): only the last answer of a turn had buttons, so an answer that went on
  into tool calls had no Copy (and, before the pointer was over it, a Copy that shows on hover
  only for the older ones); every answer has Copy now. A selection across several blocks (a list, a
  heading and its paragraph) copies the Markdown lines of its source (`Preview::markdown_of`); inside
  one block it copies the words. Not done: HTML beside the plain text on the clipboard (the clipboard
  call is the toolkit's and takes text only).
- **Welcome screen on first start** (owner, 2026-12-06; done on `ux/accounts`): `welcome.rs`, shown
  by itself once (`welcomeSeen`; a config from before counts as seen), again from About and the "⋯"
  menu. Step 1: Claude Code's CLI found or the install line to copy, the accounts and whether each is
  signed in, Add account. Step 2: OpenCode, claude-workers, the handover plugin and the desktop app,
  found or not, one line each and an Install or How-to link. Skip on both steps.
- **Adding an account shared everything silently** (review, 2026-12-06; done on `ux/accounts`): Add
  account now asks "Share with Main?" before anything is linked or synced, listing the linked
  folders and files, the copied settings and preferences, that the first account's settings win and
  where backups go. "Keep separate" (`settingsShare.separate`) makes no links and no sync, and Accounts
  switches it either way. Accounts set up before keep sharing.

- **"Not opened: Could not verify that the session is closed in every account"** (done 2026-12-06 on
  `ux/opening`): a refusal names the account and the record or process that failed; an open refused so is tried
  again once after the check settles for about a second off the window's thread and without the lock
  (`running::settle`), then shows "Check again", which runs the same opening from the start. The
  safeguard is unchanged: an incomplete check still refuses.
- **Handover stopped: "Claude Code did not take /clear"** (owner, 2026-12-06; done on `ux/handover`):
  the composer's "The command did not appear on the CLI input line" says the gate's 5-second wait
  for `/clear` to show on the input ran out, so its Enter was never written; a busy screen (a running
  subagent, a goal's line) is the likely reason, not proven, as no recording of that screen exists.
  The handover now types `/clear` again, up to 3 times in all, once the gate is done with that line
  and the input has stayed quiet and empty for 3 seconds (`WITHHELD_NOT_SHOWN`,
  `in_place::clear_not_shown`); never after an Enter, never while the take-back runs, and a late echo
  stops it. A stopped card offers Open handover, Show terminal and (when no `/clear` ran)
  Try again.
- **Live checks** (done 2026-12-04 on `live-checks`, Claude Code 2.1.335, haiku): `rename_session` sent
  during a turn is answered at once (5 ms; fixture `2.1.335/rename-turn`), so `REPLY_TIME` stands; a
  session at the share root `\\localhost\C$` writes the cwd `\\localhost\C$\` and the folder
  `--localhost-C--`, as Switch's slug gives (test added); the limit notice forms and Claude Code's
  continue text were checked from the binary (`limit::TEXT` now its wording), and its own continue is
  armed only by the interactive screen, never in a `-p` run.
- **Continue after a limit** (done 2026-12-04 on `s-limit`, behind Settings › Chat › "Continue
  after the usage limit", off by default): a terminal or JSON tab stopped on the usage limit
  continues by itself two minutes after the reset when Claude Code's own continue is off and the
  stop was seen before its reset (a stop first read later offers Continue); a running goal's
  reminders wait and then are the continue; Cancel, and no second continue when the limit hits
  again with nothing done, both kept per session in marks. DESIGN.md, "Continue after a usage
  limit". Not checked against a recorded limit notice.
- **"Open in JSON mode" on the handover dialog** (done 2026-12-04 on `s-handover`): New session's
  one-off box on the Compact and open review (Alt+J), shown only on the terminal engine, off each
  time, quiet with in place, ignored by In OpenCode; a new tab's handover then opens as a one-off
  JSON tab (`start_json_once`). The Review handover window is the same dialog. Not seen opening a
  real JSON tab (needs a Claude Code session).
- **A manual handover keeps the session's agent** (done 2026-12-04 on `s-handover`): nothing knew
  which agent a session ran as, so a new tab started with the Settings default or plain Claude.
  Claude Code records it as an `agent-setting` transcript record (`sessions::agent_setting`); the
  Compact and open dialog and `compact --open` (so `/switch-compact`) now preselect it before the
  Settings default, checked against the target account and folder, and say when it is dropped. The
  dialog's note says In OpenCode starts without it and in place keeps it. JSON tabs pass `--agent`.
- **An in-place handover keeps the Details panel open** (done 2026-12-04 on `s-handover`): the
  panel opens by itself while the session has something to list, and the tab following `/clear`'s
  new, empty session closed it. Following another session now holds an open panel open on the same
  tab (`Chat::keep_side`), and the sections the user folded stay folded across the new transcript.
- **A stopped automatic handover no longer also opens the handover dialog** (done 2026-12-04 on
  `s-handover`): a JSON tab's in-place handover stopped because Claude Code was not at rest set the
  tab to ask with the dialog, which opened at the next poll over the card. It now keeps the saved
  summary and waits for rest, in front as behind (`rest_blocker`), then rolls over with it.
- **The row menu follows Shift for JSON mode** (done 2026-12-04 on `s-menu`): with Shift held, the row
  menu's "Open in CLI" and "Open as…" read "Open in JSON mode" and "Open in JSON mode as…" and open in
  JSON mode (they follow Shift live while the menu is open, through `ModifiersChanged`); "Open in
  Desktop" goes quiet meanwhile; the separate "Open in JSON mode as…" entry is gone. Shift+double-click
  unchanged. Test over the menu items; not seen in the running app.
- **Folder paths in Chat are links** (done 2026-12-04 on `s-chat`): a folder written quoted, with a
  trailing separator, as `\\?\` or with forward slashes links when it exists on a local fixed volume
  (anywhere when absolute; in the session folder when relative and ending in a separator), in
  messages, answers and tool rows (summary, command, result); a click opens it in Explorer,
  Ctrl+click shows it in its parent. Decided: opening a folder starts nothing, so it is not held to
  the session folder as files are. A command's text now also links web addresses. Not seen on screen.
- **A question card shows whole descriptions and keeps its size** (done 2026-12-04 on `s-chat`):
  a choice's description is wrapped under it at its list's width (beside a preview or not, in JSON
  and terminal tabs; a short window still drops descriptions first), and a question's card keeps
  the tallest height it had until it is answered, its foot at the bottom. Not seen on screen.
- **A sent message no longer stays queued** (done 2026-12-04 on `s-chat`): Claude Code records a
  pasted picture as "[Image #3]text", with no space after the marker, so a message with a picture
  never matched its bubble (nor its entry); the markers are now taken off first. Send now writes
  only Claude Code's own key, so it sends nothing again. Not tried in a live session.
- **The model chip follows `/model`** (done 2026-12-04 on `s-chat`): the reply's backticked
  forms ("`Opus 5.5` for this session only", "… and saved as your default", "`sonnet (claude-sonnet-5-5)`")
  were not read as a model; a JSON tab now takes the reply from its stream (replayed record or local
  command), before the first message too. Not tried in a live session.
- **Handover progress card review follow-ups, part** (done 2026-12-04 on `fu-handover`): a harmless
  sample again shows no stopped card (only giving up leaves one), Open on a handover's source sets
  the details scroll only when the details show, DESIGN.md notes the `launchPercent` an older
  Switch leaves; tests for the note's check and time on the card, the RetryAuto card, Dismiss
  (`dismiss_handover_card`) and Open when the source is gone. The two-tab card and two tests stay.
- **Rollover-with-running-work review follow-ups** (done 2026-12-04 on `fu-handover`): one
  `rollover_in_place` for the hook's line and ask, the composer's ask and its card; a "Checking for
  background work" phase while scanning and the work named when paused; a new process's ask waiting
  for jobs shows the background card; a running turn no longer restarts the wait and its pause
  clock; while work is open only a marked hook answer is the note; a kept note is dropped once a
  user prompt starts a later turn; rebuilds for job reports back off (30 s doubling to 16 min); a
  JSON-tab goal reminder test under `held`'s stream gate. DESIGN.md, Rollover, says so. Two test
  gaps stay in their section.
- **Panel running-highlight review follow-ups** (done 2026-12-04 on `fu-handover`): an in-progress
  task from a rewound turn does not count as running while its parent runs (decided, DESIGN.md,
  rewind); tests for that and for the Agents badge dropping when the last MCP task or workflow
  ends (`view/model.rs`).
- **Monitors review follow-ups** (done 2026-12-04 on `fu-handover`): carried monitor rows sort
  running first; running monitors counted from the root reader while a subagent is selected
  (`Update::root_shells`, `RunningCounts::root_monitors`); an error event ends `awaiting_monitors`;
  the line shows the two-hour time while carried monitors are read and the background line when a
  shell also holds; a /resume'd transcript is reread only over a 4 MB tail window; the text
  fallback reads "1h30m"; the "History" heading is in DESIGN.md.
- **Waiting-goal nudge review follow-ups** (done 2026-12-04 on `fu-handover`): due time and
  "It is now" from the real wall clock (`Waiting::due`/`prepare` take it; `goal::wall_now`), a
  weekday or date when the time is not today, "nudge due, held: <hold>" for a due nudge the gate
  holds, Settings takes 0 as Off and shows the saved value after a refused one, durations read
  "40-minute", "30+ min", "1h30m", "an hour" and single-letter units in lower case only; the
  delivery test runs with nudges off. DESIGN.md, Goal, says so.
- **Quiet handover rename review follow-ups** (done 2026-12-04 on `fu-handover`): the reply wait
  takes the tick's time (`AwaitReply::new(.., now)`), a rename restored without a completed
  handover finishes with no status once confirmed, a tab rename no longer clears the handover's
  wait, `/rename` is compared trimmed, the safe misses are in DESIGN.md (Handover, rename), and
  core tests cover `rename_reply`, `rename_started`/`rename_confirmed`, the `local_command` record,
  ANSI and two-block replies and `Marks::handover_rename` with missing or mistyped fields.
- **Fresh compatibility recordings** (done 2026-12-04 on `compat-336`, CI run 47306198892 with
  Claude Code 2.1.336 and `plan` by hand with 2.1.335). The six empty-input queue states keep the
  dim hint (now fixtures, `recorded::QUEUED_EMPTY`), with Stop and Send now read on each; three
  dim it word by word with plain spaces, which `shows_lines` took for a typed draft, so
  `dim_input` now lets plain blanks through. `/context` writes the coloured grid under the styled
  launch (`context.expect` asks for colours only; the grid is a fixture, `grid/context_336.ansi`).
  `symlink-write` made the junction and caught the manual-mode prompt, its clipped and regrown
  forms and the declined state (fixtures, checked against the expect file by
  `the_recorded_fixtures_read_as_their_scripts_expect`). The JSON scripts plain, sends,
  permission-allow, permission-deny, question, picture, clear, stop and rewind (2.1.336) and plan
  (2.1.335) are stream fixtures, all passing their expectations.
- **JSON review follow-ups** (done 2026-12-04 on `fu-json`): the Auto mode, terminal switch, tab
  fixes and handover rename reviews' items, three of the version gate and MCP cards review, and the
  updaters review's flood test. The mode chip skips Auto only when the settings turn it off (the
  `auto_mode_settings` error code, or `get_settings`' `disableAutoMode`), clears an earlier refusal's
  notice before the next change, and a `/clear` forgets it; JSON-MODE.md says so; `redact.py` gives
  `user_output_styles_dir` one spelling. Terminal switch: a move held by background work says so on
  the tab after `LEAVE_WAIT`; only backgrounded agents take Stop out of the dialog (no test: the pane
  model's agents come from subagent files); the dialog goes and the switch happens when nothing
  holds it any more (decided: the user asked for the switch and the dialog only said "not yet"); the
  wait looks every 5 s once the turn is over; a hidden tab's notice waits until shown; the shown tab
  does not switch within 3 s of a key; a final `task_updated` (`patch.status`) ends background work;
  an asleep JSON tab's chip says "Terminal" without a drawer. Tab fixes: absolute non-verbatim
  folders go through `std::path::absolute`; a volume GUID path keeps its prefix (checked: stripped,
  it would be relative); closed-request markers go with a deleted session, older than 30 days are
  pruned once per run, and none is filed after an identity loss. The expanded MCP card is muted
  again (decided: its lines are facts like the shell and workflow details, as before the change;
  no test for a colour); only `mcp__workers__run` gets a `WorkerCall`; a new process clears an
  earlier version refusal. Handover rename: waits only behind a job that may target its session;
  a rename for a session the process does not run finishes with a reason; `Drained` is
  `#[must_use]`. The flood test waits for the fake's end (it now exits with `exit`) and counts the
  end's two wakes.
- **Follow-ups of the panel, agents and worker-output reviews** (done on `fu-chat`). Panel: hiding
  the Session view, a click on the panel scrollbar (it closes the slash picker and popups) and a
  drag ended by a tab switch no longer leave a grab, an open picker or a stuck drag. Agents list:
  the MCP card's arrow expands within 28 px of its edge, expanded rows are looked up without
  cloning ids, `claude.ai` server names collapse and trim underscores like Claude Code's, and the
  stream crate carries its own small MCP-launch matcher (a test keeps it equal to the core's; core
  is now a dev-dependency only). Codex worker output: a read that fails again and again backs off
  (1, 2, 4 ... 30 polls), a log with more waiting is read on at once, a huge record across the
  window start is skipped when eight records follow it, and a preview cut does not begin with an
  orphaned combining mark. Terminal Chat's effort panel: a wheel report closes the panel with the
  checked Esc, the editor's menu and the chip's × follow `editor_locked()`, and a draft sent into
  the panel saves no screen report. A sent message with a link or code in it links every existing
  file of its row, not only Markdown.

- **Chat's effort choices apply to this session only** (owner, 2026-12-02; done 2026-12-02 on
  `ultracode`). Claude Code 2.1.333 saves a typed `/effort <level>` as the account's default
  ("saved as your default for new sessions", `effortLevel` in its `settings.json`); its `/effort`
  panel's `s` sets the level for the session ("Set effort level to high (this session only)",
  nothing written; recorded with session-only keys only, settings files compared before and
  after). Terminal tabs: the effort menu, and `/effort <level>` sent from Chat's box (its inline
  choices fill that), open the panel through the gate (`/effort`), move its marker one Left or
  Right at a time while reading it (`screens::effort_panel`), press `s` at the level, and wait for
  that reply; a panel that does not follow, offers no `s` (Ultracode toggled in it) or gets no
  reply is closed with Esc and says why (`submission/effort_step.rs`, tests over recorded panels).
  Typing in the terminal itself stays Claude Code's own. JSON tabs: print mode already answers a
  typed `/effort low` "(this session only)" (fixture `commands`; Claude Code builds that wording
  from the same flag that decides whether to save), so the text stays, and the chip reads the
  applied level back from `get_settings` (`applied.effort`); `apply_flag_settings` with
  `effortLevel` also works for the session (recorded) but turns Ultracode off unless sent with it,
  so it is not used. Compat: the new `effort-session` script (panel, one Right, `s`) passed 3 of 3
  against 2.1.333 with no settings change; `commands` needs no change, its `/effort low` being
  session-only in print mode (the note here that it saved "low" was wrong). Second review
  (2026-12-02): an effort chosen while the prompt settled (or right after a model) was parked by
  the gate, refused by the step's own lock and ended "no panel"; the step now types `/effort`
  itself once the gate lets a command go. A panel Chat cannot read is closed only when it looks
  like one, else the box says to press Esc; Esc waits for a window that takes writes; arrows are
  encoded for the screen's modes; `/effort` matches in any case and spacing, and Send anyway or
  Send now never paste a level line. The former in-place handover off command and its retry
  were removed by the owner's 2026-12-03 decision (DESIGN.md, "Ultracode"). `effort-ultracode`
  records it while already off (13 of 13, `effort-session` 3 of 3, no settings change). Third
  review: the queued step counted in the gate's lock, so a command the gate had parked (a model
  chosen right after a turn) was refused and its refusal cleared by the effort's success. A queued
  step now holds neither box nor gate and waits behind parked commands, the queue, other sends,
  a reply being read and a running turn; it clears only its own line, never another's notice; a
  level with attachments is refused as Send refuses it, a shell line is left a shell line,
  `/effort auto` and other words that would save the default are refused, and an Esc the screen
  refuses says to press it in the terminal. Not seen in the running app.
- The `kweb` Haiku effort the first round's probe saved was carried by Switch's settings sync to
  the other three accounts at 10:10:21 on 2026-12-02; the owner's restore of `kweb` was carried to
  `idiot` and `kaankasim` at 11:29:30. At 11:32:30 the first account's `settings.json` also got
  `modelSettings/claude-opus-5-5/effortLevel` medium → high, not from these probes (which used
  `kweb` and Haiku only): likely a typed `/effort high` or a Chat effort choice before this fix.

- **Chat's Ultracode drives Claude Code's own Ultracode** (owner, 2026-12-02; done 2026-12-02 on
  `ultracode`). Recorded first with 2.1.333 and Haiku in a scratch folder (`tools/screen-recorder`,
  the `kweb` account): in the `/effort` panel Tab toggles "Ultracode  on/off" (the panel then adds
  "Ultracode: dynamic workflows on every task" and its footer says "Enter to use this session
  only"), `s` applies it for the session; `/effort ultracode`, `/effort ultracode on` and
  `/effort ultracode off` do the same as text. The reply is "Ultracode on (this session only):
  dynamic workflows on every task. Effort stays <level>." or "Ultracode off. Effort stays
  <level>.", in the terminal and in the transcript's `<local-command-stdout>` (the note here that
  it is written nowhere was wrong for the reply; the state itself is in neither settings file).
  Afterwards the screen says it in two places: the effort indicator at the right end of the row
  under the input (`◐ medium · ultracode · /effort`, `● high · /effort` when off; a usage notice
  can stand in its place) and, in a session without a name, the input's top rule
  (`──── ultracode ─`, plain when off; a named session shows its name there either way). The
  logo gets a purple wand. A level set while it is on keeps it on; a resumed session starts
  without it although its transcript's last reply says on; JSON mode answers the same text and
  reports the state in `get_settings` (JSON-MODE.md, "Ultracode"). Done: the effort menu's
  Ultracode entry sends `/effort ultracode` or `/effort ultracode off` through the send gate and
  expects one of those replies; its check mark and the chip follow the screen (indicator, rule,
  reply), nothing is appended to messages (the keyword line, its queue matching and the wake
  carry-over are gone), and the effort chip's label and dots turn purple while it is on (`look::ultra`,
  Claude Code's own `effortUltra`, #af87ff dark and #8700ff light, raised to 4.5:1 on the chip's
  ground; tested for both themes and the hover fill). JSON tabs: the same text, the state and
  availability from `get_settings` (asked at start and after each turn; JSON-MODE.md, "Ultracode";
  new stream script and fixture `ultracode-effort`, a session test, an app test over the fake
  process, `recorder stream-check` and `recorder names` passed). Claude Code keeps Ultracode
  over `/clear` (recorded in terminal and JSON). Since the owner's 2026-12-03 decision, an
  in-place handover carries that setting through to its first message. A new-tab handover starts
  a new process without it. New compat script `effort-ultracode` (panel and
  both commands, 9 states) passed against the installed 2.1.333; seven redacted screens are
  fixtures with reader tests. Not seen in the running app: the menu entry, the chip's purple and
  the round trip were tested over recorded screens and a fake JSON process only.
- **The toolkit tab compacted by Claude Code** (owner's question, 2026-12-01; answered 2026-12-02
  on `ultracode`). By design, not a bug: the tab's process was resumed at 22:58 (the transcript's
  `deferred_tools_record` right after "resume") and ran on, never restarted, past the evening's
  first automatic handover at 23:06 (`handover-starts.log` starts there, with `cf76be13` at 40%);
  its Claude Code compacted at its own default point for the 400K window (367,490 tokens,
  `trigger: auto`, `precomputed: true`), which a process with `DISABLE_AUTO_COMPACT=1` does not do.
  So it was started before automatic handover was on and never had the variable; Switch watches
  only tabs it started with it (Claude Code reads it once, at start). Now such a tab says so once
  in its composer while the setting is on, with Dismiss (`auto_handover::unwatched`, tested). The
  same session is watched today (a line at 10:07 on 2026-12-02), in a process started since.
  Read only: the transcript and Switch's own log; nothing in the account was changed.

- **Ctrl+Shift+V pastes plain text in Chat** (owner, 2026-12-02; done on `round3`). In the message
  box Ctrl+Shift+V now pastes the clipboard's plain text, unconverted (as the context menu's
  "Paste as plain text"); a picture is Ctrl+V's when the clipboard holds only a picture, or
  Attach… → Paste picture. Decided: plain paste is text only, so with only a picture on the
  clipboard it attaches nothing and the box says where pictures are pasted from (the context
  menu's entry used to fall through to the picture); the context menu now shows Ctrl+V and
  Ctrl+Shift+V. Tests: the text as copied, a picture-only clipboard, Ctrl+V's picture. Not seen in
  the running app; the key route itself (Ctrl+Shift+V reaching the plain paste) is not under test
  (it reads the real clipboard).

- **A new session's model chip read "Model ▾"** (owner's screenshot, 2026-12-02: the header over
  the new chat read "Opus 5.5 with medium effort"; done on `round3`). The chip now names, in this
  order: a `/model` reported since, the transcript's model, the model Claude Code's banner names
  (the header itself; read once from the screen after the frame while nothing else names one, never
  on a key), then the launch's model (`effort::starting_model`: `--model`, the account's
  `ANTHROPIC_MODEL`, `model` in the local, project and account settings; for a JSON tab, which has
  no banner). Decided: the banner before the launch's model, since it is exactly what the header
  shows (an alias such as `opus` would otherwise read "Opus" without its version); "Model ▾" only
  when none of them says anything. Composer change is one line (`Chat::chip_model`). Tests: the
  order of the four, the starting model's sources. Not seen in the running app.
  Review fix (2026-12-02): the banner's model is kept with the transcript generation it was read
  in and read again in a new one, and the launch's model is not used once a model was reported
  or named (after `/model`, a turn and `/clear` the chip showed the old banner's model). Test.

- **A goal set while a turn runs never reached the agent** (owner, 2026-12-02, screenshot: chip
  "Goal · 0 of 5", "waiting for background tasks to report"; done on `round3`). The goal's first
  message (`Goal::first_due`, ended by `Goal::sent`) now goes once at the first turn end after it
  was set, even while shells, agents, MCP tasks, workflows or the watcher's process check hold:
  in the goal's rules, in `goal_send` and in the echo stage (`GoalPaste::first`; a shell that
  starts between paste and echo still interrupts it). Everything else still holds it (a turn on
  the screen, a card, a draft, a send on its way, terminal keys, a subagent's view, the first
  reading of a long transcript). Decided: a goal read back after a restart, or carried by a
  handover whose document named it, counts as told; an edit keeps what the goal before it had;
  Resume does not make a first message due again. Tests: core (the first message through
  shells, agents and tasks, the gate still holding it, once only, the next one waiting and
  pausing; who has been told), the window over recorded screens (paste, echo and Enter with a
  shell running; the owner's case of a goal set during a turn with an MCP task), and a JSON tab
  (one message at the turn's end, never into the turn, never twice). Not seen in the running app.

- **A message from the user no longer pauses the goal** (owner, 2026-12-02: "don't pause goal when I
  write something"; done on `round3`). `Paused::User` is now Stop and Pause only. A message of the
  user's (`Goal::heard`, each counted once) leaves a running or waiting goal running with its
  count in a row at nought; a message recorded after a BLOCKED turn ended is the answer and takes
  the goal up again as Resume does; any other pause still needs Resume. Found while building it:
  without the pause, a message typed into the reminder's turn (or a second copy of its words)
  would have let that turn's MET count; a user's prompt at or after the reminder now takes the
  turn's status away. Send in Chat no longer pauses; Stop in a JSON tab now pauses too (it did
  not). Decided: a blocked goal is read only while its tab is polled for other reasons (the tab
  shown), not kept awake for an answer; a goal carried through a handover while blocked still
  needs Resume. Tests: core (running, waiting, blocked, other pauses, the status taken away), the
  window over recorded screens (a message, Stop, Resume, a blocked goal answered), Stop in a JSON
  tab. Not seen in the running app.
  Review fixes (2026-12-02): the look that takes a blocked goal up again sends nothing (its facts
  were read for a goal that sends nothing), and the send asks the whole hold again (`goal_hold`:
  window, drawer focus, handover or compact job, rollover, full context); a message Chat queued
  into the BLOCKED turn and Claude Code released after it is not the answer (`queued::Entered`,
  terminal and JSON tabs); a message after the reminder's turn ended no longer takes its status
  away; a `!` prompt is no message; a reminder in a rewritten transcript forgets what was heard.
  Tests for each. Second review: each entered message pairs with exactly one prompt (the same
  words typed again at rest after BLOCKED are the answer), and unpaired entries are kept until
  paired instead of the last eight. Tests for both. Third review: entries are keyed by session
  and generation and forgotten when the tab follows another session (`/clear`, a handover's
  `/clear`, a JSON reset), nothing is paired while a subagent's view is open, a put-back text
  with attachment paths still finds its entry, pairing is incremental and compares last words
  first, and the unpaired bound is 32 with the dropped one's prompt read as queued. Tests for
  each.

- **The compatibility check on the owner's subscription** (owner, 2026-12-02, done on `round3`).
  The `ANTHROPIC_API_KEY` secret's account had only promotional credit, which Claude Code cannot
  spend; the repository now also has `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token`). Done:
  `recorder compat --oauth-token-env NAME` uses the token when that variable holds one and falls
  back to `--api-key-env` otherwise; the token goes to `claude` as `CLAUDE_CODE_OAUTH_TOKEN` in a
  scratch config folder with `hasCompletedOnboarding` (no login or first-run screen) and without
  any `ANTHROPIC_*` variable; the workflow gives both recording steps (screens and JSON mode) the
  token, and the key only when there is no token; cargo and the check never see either; `REC_ENV`
  no longer reaches `claude`; the recorder scrubs any copy of the secret from what it writes
  (`[secret]`). The workflow says the token is tied to the owner's subscription. Tests: the choice
  and fallback, the scratch config, the removals, the scrub, the workflow's steps. Checked by hand
  with a dummy token on 2.1.333: Claude Code starts to the input box with no sign-in screen, and
  `claude auth status` says `oauth_token` with the token alone but `api_key` when a key is beside
  it. Never run in Actions with the real token (that needs a push to main and a run).
  Review fixes (2026-12-02): a workflow step "Take the secrets out of the recordings" runs
  `recorder scrub <out>` however the run ended (a time limit, a cancel, a crash), before the
  upload, which goes only when it worked; the scrub replaces every run of 12 or more characters
  of a secret, so a token wrapped over two rows or cut by an escape sequence is caught (at most
  11 characters stay per piece); no helper process (the `mklink` shell, `claude --version`,
  PowerShell) gets a secret variable or `REC_ENV`. Tests: the step's place and condition, runs
  across a wrap and an escape, the helpers' environment; `recorder scrub` run by hand on a
  scratch folder.
  Second review: the scrub counts what it could not list, read or write, and any link or
  junction, and `recorder scrub` exits 1 on any (no upload, no issue: the issue step waits for
  the scrub too); `taskkill` gets no secret. Tests: a file held without sharing, a junction, a
  missing folder; the binary run by hand on a junction (exit 1).

- **Update Claude Code only to versions the compatibility check passed, at Switch's start**
  (owner, 2026-12-02, with its agreed design; done 2026-12-02 on `startup-update`, docs/DESIGN.md
  "Claude Code updates at the start"). The check's job `publish` adds a version that passed whole
  (`ok`) to `claude-code-ok.txt`, an asset of the newest release (beside `hub.txt`, read without
  credentials at `.../releases/latest/download/`); the release workflow carries it on to each new
  release; a mismatch, error, skip or partial run publishes nothing. At the start the lookup (5 s,
  only the lookup; an answer from the last three hours and the installed version of an unchanged
  `claude.exe` are reused) runs while the sessions are read; until it ends the tabs, Reopen and New
  session wait (queued, carried out after, tabs first) under a bar with the seconds left; a newer
  passed version, while no `claude.exe` of the native install runs, is installed with `claude
  install <version>` in a progress window with "Skip this time", checked with `claude --version`;
  then the tabs open and a notice names the version. Never a downgrade; any failure opens the tabs
  on the installed version and says why once. Settings › Claude Code › Updates: the switch (on by
  default) and one base address for both files (https or a folder; saved by Save, read at the next
  start). Switch has no updater of its own, so its step is a seam (`switch_update_first`). Decided
  here: the file's place and grammar (`claude-code-ok: 1`, `ok:` lines, newest 20), https only
  (plain http refused by the toolkit's download; mirror to a folder instead), no lookup in a second
  window, "Skip" ends the installer process (a cut install is redone at the next start), a
  `claude.exe` whose file cannot be read counts as running. Tested: the step's script in PowerShell
  with a stand-in `gh` (recorder tests), the writer script in PowerShell 5.1 and 7, the lookup, the
  queue, the install, Skip, a failing installer, no network, a timeout, Claude Code running, never a
  downgrade, against a stand-in `claude.cmd` and a list in a folder or a stand-in transport. Not
  seen: a real run of the workflow (the API account has no credit; nothing is published until a run
  passes), the start-up in the running app against GitHub, a real `claude install` (never run while
  building, by the owner's rule), the progress window and the bar on screen. Left: whether
  `claude install` prints progress worth showing (the window shows its last line).
  After review (2026-12-02, same branch): a remembered list never installs by itself (the address
  is asked again first; failing that, nothing is installed); the installer runs in a job object
  (started suspended) and Skip ends the whole job, offered only until the program's file changes;
  the running check is made again right before the installer starts; output pipes are no longer
  waited for (a process left behind, or one started at the same moment, could hold them); the
  native install is told by file identity and canonical path, a `claude.exe` first on the PATH that
  is not it is never updated (said once). Second review (2026-12-02, coordinator's decision: no
  automatic repair): Switch never replaces `~/.local/bin/claude.exe` by itself; only a missing
  program gets a notice with "Put back Claude Code <v>" (a kept version the list read now names as
  passed, never a withdrawn one) and the reinstall command; a program that does not answer is only
  said once, nothing changed; `~/.local/bin` off the PATH is read directly; the lookup's 5 s cover
  only the lookup, and a given-up lookup writes nothing; the running check is off the window's
  thread; a version can be withdrawn. Third review (2026-12-02, coordinator: withdrawal must not
  depend on downloads): the withdrawals live in `tools/claude-code-withdrawn.txt` (a commit to it
  withdraws; `claude-code-withdrawn.yml` publishes again on its push), every publish reads it from
  the checkout through `tools/publish-claude-code-ok.ps1` and fails on a listed list it cannot
  download; a list in which nothing counts is valid; one grammar for Switch, the writer and the
  mirror, with shared vectors (`tools/claude-code-ok-grammar.txt`); a New session asked for during the check waits for the
  tabs and anything over the window; the update's notices queue instead of replacing one another;
  publishing joins the lists of the five releases before the newest (a release made meanwhile has
  none yet). Each with a test (the job kill with a stand-in that leaves a process of its own).
- **Claude Code updated itself although the owner had switched updates off** (2026-12-02; done
  2026-12-02 on `startup-update`). Each tab's tip names the Claude Code version its process runs
  (read once per process from `sessions/<pid>.json`'s `version`), Settings › Claude Code › Updates
  lists the versions the open tabs run, and a tab on a version newer than the newest checked one is
  said once per version. "Claude Code updates off" in the same page writes only `env.DISABLE_AUTOUPDATER`
  (`"1"`) to the master and to each account with settings of its own, under the settings sync's
  turn and lock, each replaced file backed up, a file that already says it left untouched (the
  owner's own `"1"` stays byte for byte); the sync after shares the master's file. Checked by tests:
  `autoUpdatesChannel` taken out of the files does not come back, whether taken out in one account
  that is not the master or in every file by hand (the master's file wins, which has none); Switch
  never writes that key. Not seen in the running app.

- **A new tab whose terminal is taken as ended while its process lives** (reported after 0.1.11,
  session `af386738`; done in part 2026-12-02 on `fixes-0112`). Not reproduced, and the cause was
  not found: the toolkit's pty reports an end only from its wait on the process handle, so a
  terminal "ended" with its process alive was not seen to happen here; another cause (no live
  record matched: account, folder or process differing) fits the evidence as well. Done:
  `identify_tabs` no longer skips a Claude tab whose terminal ended while its process is still a
  running Claude Code in the process list. Such a tab is identified from its live record
  (`Tab::lost`), so Chat shows its conversation and the saved tabs keep it. The window says once
  that the process still runs and what to do (close the tab and reopen the session; the old console
  cannot be attached again). A Claude tab with no session a minute after it started writes one line
  to `tab-identity.log` beside config.json with what was compared (the process's parent and image,
  account, folder, and each running record), so the next report shows why. Tests: the lost tab
  stays in the saves past the minute an ended tab is kept; the process check (a reused id of
  another program does not count); the log line's content. Not seen in the running app. Left: the
  cause, from the log once it happens again.
  Review fix (2026-12-02): a lost tab was tried once, so a record that came later never identified
  it while the notice said it was kept. Now it is identified at every poll until it is (the poll
  runs while such a tab is there, `Tab::lost_unsettled`), the notice says "kept" only when the
  session is known (else that it is not saved yet, and again once found), the log line is written
  at once for it, the process must have started within a minute of the tab (`win::started`), and
  `lost` is cleared when the process is gone. Test with a real `cmd.exe` pty whose terminal is
  marked ended: not known, then identified and kept when its record comes, said once, let go
  after it is killed.

- **A URL copied from Chrome's address bar pasted as a Markdown link with the page title** (owner,
  2026-12-02; done 2026-12-02 on `round4`). Chrome puts `<a href>title</a>` in the HTML and the
  bare address in the text, and the rich paste converted the HTML. Done: when the clipboard's plain
  text is one address alone (`scheme://…` or `mailto:…`, trimmed, one line), it is pasted as
  copied and the HTML is not read (`rich_paste::pasted`). Tests: Chrome-shaped CF_HTML (header,
  offsets, page around the fragment) for the address bar gives the address, also with a line end
  and a long query; a link inside more text is still converted; what counts as one address. Not
  seen in the running app (no paste from a real Chrome).

- **The user's own messages were not rendered as Markdown** (owner, 2026-12-02, "the look", with
  the item above; done 2026-12-02 on `round4` for web links, inline code and fenced code).
  A sent message with only those marks is drawn in Chat by the answers' renderer
  (`Preview::sent`) on the bubble's colour, its typed line ends kept, the bubble as wide as its
  widest line and ending at its last line. Only the drawing changed: the row's `raw` and every
  transcript item keep the sent text, so Copy, Branch, Rewind, recall, the queue's matching, the
  send's echo checks and goal reminders are untouched; nothing runs on a keystroke (rows are shaped
  when the conversation is laid out, and kept while their text and width do not change). Plain
  text, a message with an HTML-like `<T>`, Session view and messages over 64 KB are drawn as
  before. Tests: a pixel test in dark and light (the bubble's colour to its edges, the link in the
  accent colour, as tall as a plain one-line bubble, Copy gives the sent text, a fenced block's
  Copy has the code); width and height at scale 1 and 1.5; line ends kept outside fences only;
  which messages are rendered. Looked at by eye in the test's pictures (`CS_SHOT_DIR`). Not seen in
  the running app. Left: a path to a non-Markdown file (a `.png`, a `.pdf`) in a rendered message
  is not a link as it is in a plain bubble (the answers' renderer links only Markdown files and web
  addresses); headings, lists and quotes alone are left as typed on purpose.
  Review fixes (2026-12-02): rendering could lose or change what was typed (a link definition
  line vanished, an escape ate the backslash of `\.claude` or `\\server`, `&lt;` balanced a hidden
  `<T>`, `&amp;`, `&copy;` and `:smile:` were decoded, `2*3*4` showed `234`), and a selection
  copies what is shown. Now the shown text is compared, in order, with the typed text with only
  the renderer's marks taken out (`preview::faithful`); any other difference, a link to anything
  but an accepted web address, or unsupported Markdown draws the whole message as typed. The
  parsed blocks and spans are checked first so lists, rules and emphasis cannot hide path or glob
  characters. Tests cover these fallbacks, the supported links and code, and copying the sent text.
  A link in a message of the user's shows its address in a tooltip when the pointer rests on it
  (`Target::SentLink`); tested at the conversation (the address over the link, nothing over the
  rest or a message with no link); the tooltip itself not seen drawn. The queued bubble stays a
  one-line preview, not rendered (DESIGN, Queued messages: why).

- **The test `a_lost_terminal_is_identified_when_its_record_comes_and_let_go_when_its_process_ends`
  failed about one run in four** (done 2026-12-02 on `round4`). Not a race in the app: the test's
  stand-in process ended by itself. It started `%SystemRoot%\System32/cmd.exe`, and cmd.exe reads
  the `/` in its own path as a switch, prints "The syntax of the command is incorrect." and exits
  with code 1 within milliseconds (seen in its output, and its exit code read from the process).
  The test passed only when both polls ran before that exit; under load (parallel tests) the second
  poll came after it, the app rightly let the tab go, and the session id was never applied. With a
  pause of 300 ms between the polls it failed 32 of 32 runs. Fixed by joining the path part by
  part (and the same in `termapp`'s test stand-in for Claude Code, built the same way and meant
  to run `exit 0`). Checked: with a 1.5 s pause between the polls, 24 of 24 runs passed with 8 at
  once; without it, 32 of 32 with 8 at once (3 of 32 had failed before); 20 runs alone; three full
  workspace runs.

- **Handover thresholds: "make it simple", soft and hard points, a quiet spell** (reported after
  0.1.11, session `e3b10474`; done 2026-12-02 on `fixes-0112`). The percentage now counts from the
  model's whole context (`model_window`: 1M for Opus 5.5, 200K for older models), not from Claude
  Code's `autoCompactWindow`; with none set, Claude Code's own point as before. Settings ›
  Handovers: **Roll over at (of context)** (the hard point, the owner's existing `compact.auto.percent`, at the
  next turn end, with the tokens shown for Opus 5.5 and Sonnet 4.6), **Earlier, when quiet,
  from** (the soft point, new, off by default), **Quiet means** (the quiet spell, new, 3 minutes)
  and **Claude Code would compact** (read only, from the current account's settings). Quiet: the
  turn ended, no key typed in the window and nothing written to the transcript for the spell;
  the watcher reads the tail again each poll while it waits. The start log and the notices name
  the scale ("40% of Opus 5.5's 1M = 400K"). Background work still holds every automatic start.
  Decided: the owner's 40 and `fixed` are kept as they are; 40 is the hard point and now lands at
  400K on Opus 5.5 (was 160K) and 80K on a 200K model; a window started with it set is told once
  (an info bar, `compact.auto.scaleTold`); the soft point stays off until chosen, since the
  owner's proposed 60 % was on the old scale and above the hard point. Not done: raising an
  account's `autoCompactWindow` to 1M where Claude Code would compact first. Switch's watched tabs
  run with `DISABLE_AUTO_COMPACT=1`, so Claude Code cannot compact first in them. Writing the
  accounts' `settings.json` was also out of bounds for this work. The page says where Claude
  Code's point is and that it matters only in other tabs. Tests: the soft point in
  `rollover::decide` (quiet or not, running turn, past the hard point, agent mode); the
  preferences round trip with an old file (no soft point, 3 minutes, not told); the scale
  (`the_percentage_counts_from_the_models_whole_context`, the owner's 40 % due at 400K and not
  at 160K); the quiet check and the re-read; the one-time notice keeping 40 and `fixed`; the log
  line. Not seen in the running app; the page was not looked at (no demo flag opens it).
  Review fix (2026-12-02): the scale notice was shown to anyone with a percentage; a percentage
  chosen in Settings now marks it told, so only one an older version saved is explained (tested
  with a real config file).
  Review fix (2026-12-02): the whole window ignored a configured compaction window, so a `[1m]`
  session whose transcript omits the opt-in (Sonnet 4.6 with a 400K `autoCompactWindow`) counted
  from 200K (80K at 40 %). A configured window above 200K now counts as a long context, the same
  evidence `window()` takes (1M, 400K at 40 %); not with 1M context turned off. Tested. The
  toolkit-compaction question (session `eb8eeca8`) did not fall out of this and stays open.

- **The session list's account dot always shows** (reported after 0.1.11; done 2026-12-02 on
  `fixes-0112`). The dot is the tab's account, else the running record's, else the last verified
  launch or owner in `history.json` (`launch::last_accounts`, all sessions at once, read again
  only when the file's stamp changes, so no read per row), else the Desktop index; none, no dot.
  Decided: running is a ring in the dot's colour around it (the state line still says Running or
  Waiting for you); "the marks" named in the report hold no account, so they are not a source.
  Tests: `every_sessions_last_account_is_read_at_once_as_one_by_one` (core) and
  `a_stopped_sessions_dot_is_the_account_it_last_ran_as`. Review fix (2026-12-02): the history is
  read again when the accounts change too, and neither it nor the Desktop index names an account
  that is gone (tested). Looked at in the demo's list
  (release build: every row has its dot, the running and the waiting session a ring); not with the
  owner's sessions.

- **Chat's message time shows and hides with Copy and Branch** (reported after 0.1.11; done
  2026-12-02 on `fixes-0112`). `ui/paint.rs` draws the time under the same condition as the
  buttons (pointer over the message or its footer, or the newest answer); its room is kept while
  hidden, so nothing moves. Decided: a message with a time and no buttons follows the same rule.
  DESIGN updated. Test: `a_messages_time_shows_and_hides_with_its_buttons` (the pixels left of a
  prompt's Copy have ink while it is pointed at and none away from it; fails on the old drawing).
  Not seen in the running app.

- **Workflow rows sorted in with the agents** (reported after 0.1.11; done 2026-12-02 on
  `fixes-0112`). The Agents page and Chat's Details list the running and waiting agents' cards,
  then the running workflow runs, then the finished agents, then the other runs (Completed, Failed,
  Stopped, Unknown), each group in its old order; the "Workflows" heading is gone. Decided: a run
  whose state is Unknown (its Claude Code is gone) goes with the finished, as its agents show `?`.
  Test: `running_runs_sort_in_with_the_running_agents_and_ended_ones_with_the_ended` (the rows'
  places on a drawn page). Not seen in the running app; the README pictures (`12-workflows-*`)
  were not drawn again.

- **A handover stole focus** (reported after 0.1.11; done 2026-12-02 on `fixes-0112`). Both
  `Msg::Handover` and `Msg::HandoverNotice` came only from the handover channel, that is from
  another process (`/switch-compact`, `compact --open`, the automatic handover's agent), and both
  called `tray::show` (unminimize and `focus_window`). Decided: everything from the channel counts
  as a background handover, also `compact --open` typed in a terminal (the user is in that
  terminal, not in Switch). Now `external_handover_attention`: nothing more when the window is in
  front (the info bar shows it), else `tray::flash`, and a tray notice too when the window is hidden
  in the tray; never unminimized or focused. A handover started from Switch's own window (the
  dialog, the Handover chip, the automatic handover in a tab) never went through this path and is
  unchanged. Not unit-tested (window calls only); not seen in the running app.

- **A running workflow disappeared from the Agents page** (reported after 0.1.11, session
  `43f3e04a`, run s46; done 2026-12-02 on `fixes-0112`). Cause as reported: rows were built only
  from launch records in the loaded 256 KB tail. Decided: rather than rows from run folders alone
  (a folder has no task id, so its end notice could not be matched, nor whether it still runs),
  the reader streams the history before its tail once when it opens a transcript, for background
  work only (`Reader::scan_head`, at most the newest 64 MB, records that can hold a call, result
  or notice parsed): launches, end notices, stops and SendMessages of workflows, agents, shells and
  MCP tasks are then known however old. Tests: a run launched 400 KB before the end, read from a
  256 KB tail, keeps its row, running, with its folder read; its end notice that far back ends it;
  paging the history in gives the same single run; an ordinary agent's finished notice before the
  tail ends it (before, its own file read as waiting). Both fail without the scan. Checked
  read-only on the reported session (11 MB, still growing): s47 running and the three s46 runs
  listed (s46-class-points-round2 has finished since the report), open in 230 to 290 ms on the
  reader's thread instead of 165 ms; a 167 MB session opens in 270 to 285 ms (scan capped). Not
  seen in the running app. Left: a launch further back than 64 MB has no row.
  Review fix (2026-12-02): shells found by the scan that an earlier Claude Code started and never
  ended showed as running (count, rows, a redraw every poll). Verified: MCP tasks, workflow runs
  and agents already applied the parent-start rule (`mcp_running`, `workflow_running`,
  `agent_status`), shells did not. Now `Model::shell_running` applies it to the shell count, rows,
  Follow/Stop, tail reads and the goal's `live_shells`. The scan also runs after a reset, and the
  model's worker shows the tail first (`open_tail_first`) and sends the scan's result after it.
  Tests: the tail first, then the run; a replaced file scanned again; an old shell not counted, not
  stoppable and not followed.

- **The "sprawl" agent revived by SendMessage showed Finished** (second case of the report
  "A running workflow disappears from the Agents page", done 2026-12-02 on `fixes-0112`).
  `Background::agent_end` now drops a notification that a SendMessage to the agent (by id or
  launch name) follows, and `Background::agent_revived` makes the agent's sidecar `finished` and
  old final answer count no more once its own file has taken the message up; its next
  notification ends it again. Tests (`waiting_tests.rs`): a finished notice, a SendMessage, the
  agent's file growing after it (Running, sidecar still `finished`), the next notice (Finished);
  and a message sent before the notice changes nothing. Evidence and the replay are as reported
  (session `0967bd6a`, agent `ae99c9e29c1b3e4f1`); the fix was not replayed over those files (not
  in this worktree) nor seen in the running app. Review fix (2026-12-02): a message by name
  reached every agent ever launched with that name, so a failed agent whose name a later one took
  over was revived by the later one's messages; it now reaches the newest agent launched with the
  name before it (revivals and undone stops alike). Tested both ways.

- **Typing latency** (reported after 0.1.11, owner's top priority, done 2026-12-02 on
  `fixes-0112`). Measured first with a trace added for it (`CLAUDE_SWITCH_KEYTRACE=<file>`,
  `keytrace.rs`: each key's time from arrival to the end of its frame, its handler, the frame, and
  for a terminal key the frame of its echo) and `tools/keybench.ps1` (posts key messages to one
  Switch window, optionally with every core busy). What a key ran before its frame: the saved tabs'
  checkpoint (since 0.1.10, `431765c`: a key in the message box changed the draft, so every key
  encoded, wrote and flushed `terminal-tabs.json` twice and renamed it on the window thread; release,
  this PC: 7.3 ms median, 13.3 ms p90, 20.7 ms max idle, 70 ms max seen with all cores busy), the
  whole session tick (Chat's gate over the screen, 1.1 to 1.3 ms per Claude tab in release over
  recorded screens; more with cards), the attention and usage checks, then a frame of the whole
  window; terminal output that echoed a key ran the tick with a transcript poll before drawing its
  rows. Now (`typing.rs`): a key does its input work and draws, nothing else; the checkpoint only
  when the key opened, closed or moved a tab (text is saved by the timed check 1.5 s later, on its
  thread: a crash loses at most that much typing); the tick, attention and usage checks run at a
  wake right after the frame, at most every 100 ms while keys keep coming; a key sent to a terminal
  draws only the terminal's region; terminal output draws first and ticks after. Numbers (release,
  `--demo`, window 1600x1000, 200 keys at 50 ms twice, "load" = 28 busy processes on 28 logical
  cores, CPU at 100 %), before → after on the same binary:
  - Composer (demo Chat tab): handler 1.32 → 0.02 ms idle, 2.25 → 0.03 ms under load; key to frame
    median 4.3 → 3.1 ms idle, 7.1 → 4.9 ms under load; max under load 58 → 12 ms. The demo has no
    saved tabs, so its "before" leaves out the checkpoint above, which a real window paid on top.
  - Terminal (`--demo --shell cmd`, a real pty): key to echo frame median 5.1 → 3.6 ms idle,
    7.3 → 6.3 ms under load, p99 46 → 9 ms and max 91 → 15 ms under load; the key's own frame
    3.1 → 2.1 ms (the terminal's region only).
  Not measured: a real window with Claude tabs (the owner's case; a measuring run with the owner's
  data would have needed a second Switch on the owner's accounts). The frame was then the whole
  cost of a composer key (3 to 6 ms, the whole window repainted); done since (below, "Composer-only
  repaint"). Not seen in the running app with real tabs.
- **Composer-only repaint** (owner, 2026-12-02: "a key does only input work"; done 2026-12-02 on
  `ultracode`). A key that types, deletes or moves the caret or selection in Chat's message box
  asks for its text field only (`typing::KeyFrame::Field`), and the frame draws that field alone on
  the box's ground (`draw_chat_field`) when the window is as the last whole frame left it but for
  the text (no overlay, no other damage, the same rows, no command or file list, the same notice,
  Send look, shell mode and attachments); else the whole window, as before. Numbers (release,
  `--demo`, window 1600x1000, `tools/keybench.ps1` 200 letters and 200 Backspaces at 50 ms, twice
  each; "load" = 28 busy jobs on 28 logical cores), before → after, both binaries built from this
  branch: key to frame median 4.42/4.27 → 0.15/0.13 ms idle, p99 5.41/4.81 → 0.47/0.71 ms, max
  6.55/6.81 → 1.63/2.02 ms; under load median 4.98/4.93 → 0.27/0.28 ms, p99 7.18/6.04 →
  0.67/0.61 ms, max 9.45/7.55 → 5.56/2.81 ms; the frame itself median 4.32 → 0.08 ms idle and
  4.87 → 0.12 ms under load. The handler stays at 0.01 to 0.03 ms. The slow keys left are the
  ones that change more than the field (the first character arms Send, the last Backspace empties
  the box), drawn whole. Tested: a field-only frame drawn over a whole frame matches a fresh whole
  frame pixel for pixel in both themes, and an emptied box and a new row are drawn whole. Not seen
  in the running app with real Claude tabs (the demo's Chat tab only, through the bench).

- Toolkit adoption, second batch (2026-12-01, branch `toolkit/adopt-mid`): the details facts use `propgrid` and the composer notice uses `InfoBar` with `action_with` kinds (`docs/toolkit-suggestions-2026-12.md`). Left: selecting and copying values in the details grid (the grid is built each frame; its selection state would have to live in `AppState`), and the InfoBar's pressed look is not wired. Seen only in picture tests (`notice`, `notice-wake`, `notice-unsaved`, the details shot).

- The Sessions details show the conversation with the shared view, read-only, in a region that
  scrolls on its own (2026-11-28, branch `feature/workers-tab`; DESIGN.md, "Session organization").
  Seen in the picture test `sessions_details_shots` in both themes; not tried in the running app
  with a real, long transcript.
- Open a copy is in the palette and under "Open elsewhere"; the Desktop and cold-cache warnings
  share one confirmation. Both are documented in `DESIGN.md`.
- Shell and Desktop launches strip the CLI config, login and session variables. Confirm dialogs use
  Enter for the primary action and Escape to cancel.
- Ended tabs show their launch label with " (ended)"; terminal drag requests a redraw only when
  the selection changes. `app.rs` is under 600 lines again.
- New session asks for a folder and account. The running-session scan includes the last removed
  account's folder.
- The two CLI login records have the same account UUID. The Accounts dialog reads them separately
  and does not invoke `claude auth status`; no status-routing change was needed.

- **Update follow-ups** (done 2026-12-04 on `fu-updates`). JSON gate: the remembered list carries
  its address, is read again when the address is saved or reset and once before a version is
  refused; `real.rs` accepts any valid version; JSON-MODE.md says the list has no age limit with
  updates off and no longer calls `caps.rs` the only version-dependent code (test
  `json_reads_the_remembered_list_again_before_refusing…`). Installer: each held thread is
  confirmed stopped with `GetThreadContext` before the stamp is read, and a failed
  `AssignProcessToJobObject` drops the job (test `a_frozen_installer_is_in_its_job…`). List
  grammar: Switch, the writer and the mirror trim spaces and tabs only (vectors for NBSP, `\v` and
  tabs), CI runs the writer and mirror vectors, the mirror's loop reads CRLF vectors (tested).
  Self-update: an automatic app check's failure goes to the Settings row, a folder address is not
  checked automatically, the restart waits for a Compact dialog's job, `MajorVersion` and
  `MinorVersion` follow `DisplayVersion`, DESIGN.md says the release's notices asset counts and when
  the Claude Code lookup starts; tests: the queued New session opens after a failed start check,
  `switch_restart_allowed`, the split-tab test back on the normal restore with its own after-update
  test. `child.rs`'s flood test waits for the flood's end.
- (found fixed on 2026-12-06 cleanup; commit 665c6aa (Merge fix/review-scan, F34)) Done (review F34): a goal's first scan (4 ms slices on the window thread) no longer counts toward the ten-minute background wait; the slice size is unchanged.
- (found fixed on 2026-12-06 cleanup; commit c80ea25) Done (c80ea25): `goal_tick` ran per frame and `auto_handover_reached` read and parsed the
  account's `settings.json` on the UI thread. The goals are now looked at once a second (`goal_next`;
  on every tick only while a reminder or a cleared goal's notice is on its way, at once after a goal
  is set, cleared, paused or carried), and the account's settings are read again only when the
  file's write time or length changed or 2 s after the last read (`file_cache`). Reading the
  limits: 41 µs, cached 15 µs (debug).
- (found fixed on 2026-12-06 cleanup; commit c80ea25) Done (c80ea25): `sync_usage_setting` read the app's settings file every frame and event (and the
  tray's sync on every event). Same cache: 211 µs per read, 16 µs cached (debug).
- (found fixed on 2026-12-06 cleanup; commit e911309) Done (e911309): a title change (Claude Code's spinner) rebuilt the session list while it showed;
  now only a tab's end does (the list shows what runs, not titles), so no rate limit was needed.
  `pump_terms` no longer hashes the screen (120 µs per burst on 100 x 40, debug) nor scans it for a
  permission prompt when the output changed no row. Output that changes rows is still hashed.
- (found fixed on 2026-12-06 cleanup; commit 28d2bfc) Done (28d2bfc): the shown tab's transcript poll re-read every subagent's `.meta.json`; each is now
  read again only when its length or write time changed (always while written in the last 2 s).
  The folder listing and each agent's tail check stay.
- (found fixed on 2026-12-06 cleanup; merge 48d8815 (Copy as Markdown, list continuation)) **One Copy for a message, and it gives Markdown** — done. Selection Copy stays plain text.
- (found fixed on 2026-12-06 cleanup; merge 48d8815 (Copy as Markdown, list continuation)) **Shift+Enter continues a list in Chat's input** — done. Fenced code and year-like numbers are left alone.
- (found fixed on 2026-12-06 cleanup; every sub-item marked Done: 5ae4e1f, 149cbb2, 31d2ff0, 7451b25 (htmd paste), toolkit pin 4969c96) **From the owner's notes (2026-12-01; pictures in the owner's mdedit library,
  `apps/claude-switch-image-1..4.png`):**
  - Done (toolkit fix 829d66b, pin 4969c96; not seen on a real screen): Transparent terminal: text that Claude Code draws with its own background colour (the dim
    grey lines such as "Shell cwd was reset…" and "Allowed by auto mode", the submitted-prompt
    band) shows as a boxed, opaque block over the see-through background. Such backgrounds
    should blend with the transparency (or be drawn as the default background) instead.
    Cause (2026-12-01): the toolkit's `termview::backdrop::BackgroundOpacity::for_ink` raises a
    cell's opacity until its ink keeps 4.5:1 against any desktop; dim grey ink cannot at the
    requested opacity, so its cells go nearly opaque, one box per run of grey text. A toolkit
    change (then a new pin and its audit): raise the opacity of the whole screen evenly, or keep
    the requested opacity and lift the ink's lightness instead, so no single run stands out.
  - Done (5ae4e1f, one badge on the tab's colour dot; not seen on a real screen): The colour dots in the window's top left (beside the session name) sit badly: the green and
    orange dots overlap the title area and are not aligned with each other or the text.
  - Done (5ae4e1f): A message's time in Chat (e.g. "22:34" under a reply) does not fade like the rest of the
    secondary text; it should take the same dim treatment as the buttons beside it.
  - Done (5ae4e1f, first line, at most 140 characters): The Background panel's agent cards show too much text: the whole last shell command (heredocs,
    scripts, paths) fills the card. Show one or two lines, cut, with the full text on demand.
  - Done (149cbb2): Session view: give Chat the same tabs as the terminal side (Conversation, Tasks, Agents,
    Shells, Files, Outputs) with count badges. Where the two differ, keep the better one: the
    terminal's Files view is plainer than Chat's (which has diffs), so match both to the better
    design and implementation.
  - Done (5ae4e1f): Windows notifications: the app label and the title both say "Claude Switch", and only the
    third line names the session. Put the session's name in the title and what happened in the
    body; the app label alone says Claude Switch.
  - Done (31d2ff0, MCP tasks under Agents with an Output button that opens the Workers tab): Workers tab: show MCP-task agents (OpenCode jobs) together with normal agents. OpenCode agents
    already give message output like normal agents, so they can share one list and one card.
  - Done (this branch, `htmd`; not tried with a live Word or browser copy): Rich text paste in Chat's message box (owner, 2026-12-01): pasting from a browser, Word or
    another app with formatting should keep its structure (headings, lists, bold, links, code,
    tables) as Markdown instead of flattening it to plain text. Read the clipboard's HTML format
    (`CF_HTML`) when present, convert it to Markdown, and fall back to plain text.
- (found fixed on 2026-12-06 cleanup; commit 98a6dbd "Wrap long lines in Chat's edit diffs", merge 478d3a5) **Done (this branch, wrap; the sideways-scroll toggle was left out as the owner said): Wrap long lines in Chat's edit diffs** (owner, 2026-11-28, screenshot of a Markdown table row cut
  at the right edge). The patch view of an edit (line numbers, +/- and the changed text) cuts lines
  that are wider than the column. Wrap them instead: continuation rows keep the +/- background, are
  indented under the text (not under the number), and carry no line number; a long word or URL breaks
  anywhere. Selecting and Copy still give the original lines. Optionally a toggle to scroll sideways
  instead, for code where wrapping hurts.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 1 of "Reported after 0.1.0": **A newly added third account keeps saying "Not signed in" under usage** although its sign-in tab
   ended with "Login successful" and the account's header line says "Signed in to the CLI". The text
   comes from `usage_ui.rs` `state` (`Error::NoFile | Error::NotLoggedIn`, or no reading with
   `signed_in == Some(false)`). To find out: whether the usage attempt made before the sign-in is kept
   and never retried when the sign-in tab ends, whether Refresh is disabled in that state (it looks
   greyed in the owner's screenshot), and whether the new selective credential reader (W06) refuses
   what a fresh login writes.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 2 of "Reported after 0.1.0": **"Open Desktop as this account" answers "The Claude desktop app was not found on this computer"**
   (`Refusal::NoDesktopApp` from `core/launch.rs` `desktop_exe()`), on a PC where the desktop app is
   installed and the first account shows "Desktop app used". To find out: where the installed app
   really is (per-user installer, Store/MSIX package) against what `desktop_exe()` looks for, and
   whether the native-executable rule of the review rounds narrowed the search.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 3 of "Reported after 0.1.0": **Settings should be split into proper categories** (a category list with one page each) instead
   of one long scrolling list.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 4 of "Reported after 0.1.0": Seen in the same screenshot, not reported: the "This week by app" rows (Claude Code, Chats,
   Cowork, Other) show no figures; the Refresh buttons are cut off at the dialog's right edge; the
   first account shows no Session row while the second does.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 5 of "Reported after 0.1.0": **Hovering over an open context menu also highlights the list row underneath it** (owner,
   2026-11-26; seen with the session list's menu over the Recent list). The pointer position should
   not reach the list's hover state while a menu, dialog or palette is open above it. Also in that
   screenshot: "Archive session…" is greyed while "Archive folder…" is not; check that this is the
   pinned/running rule and not a mistake.
   Update to 1 (owner, same day): after restarting the app the third account shows as signed in.
   So the credentials were fine and the reader accepts them: the fault is that the usage state from
   before the sign-in is kept, and is not read again when the sign-in tab ends (or on Refresh).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 6 of "Reported after 0.1.0": **The Chat view's scrollbar cannot be clicked or dragged** (owner, 2026-11-26): the conversation
   scrolls by wheel only.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 7 of "Reported after 0.1.0": **The Chat view's "/model" button only opens the terminal drawer; nothing happens there** (owner,
   2026-11-26). It should type the command into the terminal so the CLI shows its model menu. To find
   out: whether the send is now refused by one of the review rounds' vetoes (unverified pane identity,
   no fresh completed turn, bracketed paste state) and fails silently, where a typed "/" from the
   composer goes through the same path. A refusal must at least say why.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 8 of "Reported after 0.1.0": **Compact and handover should offer the agent for the new chat** (owner, 2026-11-26). When a
   handover is opened in a new chat (CLI or Desktop, this account or another), show a choice of
   agent to start it with: the default (plain Claude) and the agents the target account has
   (`~/.claude/agents/*.md`, the project's `.claude/agents/`, plugin agents), passed as
   `claude --agent <name>` for the CLI. To find out: what the Desktop app accepts for this (it may take
   none, in which case the choice is CLI-only and says so), and whether the choice belongs in the
   handover editor before opening or in the "Open as…" menu. The default stays plain Claude.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 9 of "Reported after 0.1.0": **After a new terminal opens, the mouse pointer sometimes stays a text caret everywhere** (owner,
   2026-11-26), also outside the terminal. Not reproduced yet. To find out: whether the terminal
   widget sets the text cursor on hover and the reset on leave is skipped when the tab is created
   under the pointer (no enter/leave pair), and whether the app or the toolkit owns the cursor
   choice each frame. Possibly related to the toolkit's cursor-shape item already noted there.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 10 of "Reported after 0.1.0": **Quick access to common slash commands in the Chat view, and CLI menus answered from the chat**
    (owner, 2026-11-26). Mock-ups: https://claude.ai/artifact/CVdwHaufYDmg86uvapfgYN (private to the
    owner). A: the hint line under the message box becomes chips (Model, Effort, Context, Compact,
    Clear, "/ …"); a chip with choices applies the choice directly (`/model sonnet`) and updates when
    the CLI confirms. B: typing "/" opens a list of built-in commands, the account's skills and plugins
    and the user's own, with pinned ones first and argument choices inline. C: a selection menu or
    permission question the CLI draws in the terminal is shown as a card of buttons; a tap sends the
    option's keys, and nothing is sent if the screen changed meanwhile. D: Settings > Chat > Quick
    commands (which chips, order, own commands, the switch for C). Replaces the single "/model" button
    (item 7). To find out: which commands take their argument on the line (`/model <name>` does;
    `/effort` to check), and how reliably the menus can be read from the terminal screen.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 11 of "Reported after 0.1.0": **A clipboard picture can never be sent from the Chat view, and the reason disappears** (owner,
    2026-11-26, with screenshots). Cause found: the second review (`706be9a`) made `chat_send` refuse
    every draft holding a `Chip::Clipboard` ("Open the terminal to attach and preview…") and open the
    drawer, so the picture paste the Chat view was built for cannot work. The refusal is in
    `chat.error`, which every keystroke clears (`chat_key`, `chat_text`), so the message and "Send
    anyway" vanish as soon as the user types; Send looks disabled with no reason shown. Also against
    the usual chat conventions: the picture is a text chip above the box instead of a thumbnail inside
    it, and a draft sent during a running turn is refused instead of queued (the CLI queues it
    itself). Proposed: send the picture as Alt+V, wait until the CLI's input line shows the
    `[Image #n]` marker, then paste the text and Enter (never both at once, as DESIGN.md asks); keep a
    refusal on screen until its cause changes; a thumbnail inside the box; queue during a turn.
    Picked (owner, same day): A (chips) and B (the "/" list). C and D are not decided.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 13 of "Reported after 0.1.0": **The Session view (the narrow side panel beside a terminal) gets the same conversation design**
    (owner, 2026-11-26, screenshot). Today it is the same grey cards as the Chat view, with tool calls
    as cards of their own ("Read …", "Bash …", "2 tool calls"). Apply artboard E at panel width: the
    user's messages tinted and right-aligned, Claude's answers without a card, tool calls as compact
    mono rows grouped under the answer, Markdown files opening in the viewer. Share the drawing code
    with the Chat view rather than keeping two looks; the panel keeps its own width and font size.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 15 of "Reported after 0.1.0": **The Details panel's Files list (and its Tasks and Agents rows) cannot be clicked** (owner,
    2026-11-26, screenshot): the rows have a ▸ but nothing expands or opens. A file row should open
    the file (Markdown in the viewer panel of item 12, other files with the system's default app,
    only files the transcript names), ▸ should expand its edits, and Tasks and Agents rows should
    expand to their detail.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 16 of "Reported after 0.1.0": **Show the CLI's live working line in the Chat view** (owner, 2026-11-26, screenshot of
    "✻ Shimmying… (53m 37s · ↓ 27.1k tokens)"). Today the Chat view reads that line only to tell
    that a turn is running (`view/chat/submission.rs`, "esc to interrupt"); it never shows it. Show it
    live at the foot of the conversation while a turn runs: the CLI's word, the elapsed time and the
    token count as the CLI prints them, updated as the terminal screen changes, with Stop beside it;
    gone when the turn ends. Read only from the visible screen rows; if the line cannot be parsed,
    show "Working…" with the elapsed time the app measures itself.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 17 of "Reported after 0.1.0": **Background shells stay hidden at the foot of the terminal** (owner, 2026-11-26, screenshot of
    "3 shells still running · ↓ to manage"). Proposed in artboard F of the mock-ups: a "Shells" tab in
    the Details panel with a count, one row per shell Claude started in the background (command,
    running time, status), a running row expands to its last output lines with Full output, Follow and
    Stop…; finished shells below with their exit code; a "3 shells running" chip under the message box
    opens the tab; tool rows of background commands carry a "background" mark. Source: the
    transcript's background Bash calls and the output files their results name (read-only, only files
    the transcript names). Stop asks first and goes through the CLI's own shell manager (the "↓ to
    manage" menu); the app never kills processes itself. Not approved yet.
    Approved (owner, same day): build F as drawn.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 18 of "Reported after 0.1.0": **Artifacts and other outputs reachable from the chat or the Details panel** (owner, 2026-11-26).
    Things a session produced outside the working folder should be one click away: claude.ai
    artifact links published in the session (from tool results and Claude's text), pull requests and
    other http(s) links Claude gave, pictures and files it saved. Proposed: an "Outputs" tab in the
    Details panel (beside Files) listing them newest first with their kind, title and time, each
    opening in the browser or the viewer; the same items as link cards under the answer that made
    them. Links open only as http(s) in the default browser, files under the same rules as item 12.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 19 of "Reported after 0.1.0": **Choose the new session's agent from the plugin and the command line** (owner, 2026-11-26).
    The plugin goes straight from the command to the new session, so the handover dialog's agent
    choice (item 8) is never shown, and `claude-switch compact` has no agent option. Add
    `--agent <name>` to `claude-switch compact` (same name rules and `--` placement as item 8), let the
    plugin take `agent:<name>` as the first word of its arguments (the rest stays literal focus text),
    and add a default agent in Settings › Handover used when none is named (default: none, plain
    Claude). Also found: the plugin called `claude-switch` from PATH, which the installer never sets;
    the plugin now falls back to the installed exe (commit 915ef71 on `integrate`); decide whether the
    installer should also offer to add itself to PATH.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 20 of "Reported after 0.1.0": **Up in the Chat composer should step back through earlier prompts, as in the CLI and Desktop**
    (owner, 2026-11-26: it does not). Code exists (`view/chat/input.rs`, `recall`) but only when the box
    is empty and only over prompts loaded from the transcript; find why it does not work for the
    owner (key routed elsewhere, the box not empty, history empty). Expected: Up on the first line
    (any text) steps to the previous prompt and keeps the unsent draft; Down past the newest brings
    the draft back; Escape leaves recall with the draft; prompts typed in the terminal count too;
    no duplicates in a row.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 21 of "Reported after 0.1.0": **A chat opened from a handover is named "Claude Switch handover"** (owner, 2026-11-26), every one
    of them. It should carry a name related to the session it came from, e.g. the source session's
    name (or its first prompt's summary) with " · continued" or a running number, editable in the
    handover dialog before opening. To find out: where the name comes from (the handover text's first
    heading becoming the session title, or the CLI's own naming), and whether the CLI takes a name on
    launch or the app should set it afterwards through Claude Switch's own session names.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 22 of "Reported after 0.1.0": **Later: Settings › Chat › Quick commands** (owner, 2026-11-26: "note D"), artboard D of the
    mock-ups: which chips show under the message box and in what order, the user's own commands with
    arguments, back to the defaults, and the switch for answering the CLI's menus from the chat
    (artboard C, not picked). **Done (2026-11-27):** a Chat page in Settings (after Sessions) with
    seven chip slots (dropdowns: a picked chip swaps, None hides), three own command lines as chips
    after the others (shown when they fit whole; a click runs the line with the direct-slash checks),
    Restore defaults, and "Answer menus from the chat" (off: no menu, picker, plan or permission card;
    questions keep theirs). Stored under `chat`; older files load the defaults, unknown chip keys and
    `chat` fields from newer versions are kept through merged saves. The mock-ups (artboards C and D)
    are not in the repository, so the page follows the existing Settings conventions instead of the
    drawing. Checked: unit tests for reading, merging, slot swaps, validation, the page, the toolbar
    order and fit, and the switch's gate. Not checked: a running app, a live Claude Code session, the
    owner's mock-up.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 23 of "Reported after 0.1.0": **Fresh chats refuse every send: "The terminal is showing a full-screen view"** (owner,
    2026-11-26, after 0.1.1). Likely cause, not yet confirmed on the owner's machine: Claude Code now
    starts new sessions in its fullscreen renderer (the `tui` setting, research preview; default for
    first use since 2026-05-06 / v2.1.239, per https://code.claude.com/docs/en/fullscreen.md), which
    draws in the terminal's alternate screen. The Chat view treats any alternate screen as a
    foreign full-screen program and vetoes sending (`view/chat/submission.rs`, `ALTERNATE`). Check
    first: `/tui` in such a session names the renderer. Options, not decided: (a) accept the
    alternate screen when the CLI's own input box and prompt are recognised there (the box is fixed
    at the bottom; footer and prompt rows to be captured from a real fullscreen session), keeping
    the veto for other full-screen programs; (b) start CLI tabs with
    `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` (classic renderer) as a setting; (c) both, with (b) as
    a fallback. On Windows the docs also suggest `CLAUDE_CODE_ALT_SCREEN_FULL_REPAINT=1` against
    stale text under ConPTY. Not started (owner: record first).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 24 of "Reported after 0.1.0": **A fresh chat refuses its first message: "The current session could not be verified"** (owner,
    2026-11-26, after switching that session to the classic renderer). Cause found in code, not yet
    seen live: a new session's tab is verified by matching the CLI's live session record to its
    transcript file (`view/mod.rs` `update_identity` → `view/model.rs` `discover`), and `discover`
    needs `<session-id>.jsonl` to exist; Claude Code writes that file only with the first prompt. So
    the Chat view refuses exactly the message that would create it: the first message of every new
    chat must be typed in the terminal. In fullscreen mode item 23's veto hid this. Fix direction, not
    decided: treat "live record names this tab's process and a valid new session ID, no transcript
    yet" as verified-for-the-first-send (pin that ID, then require the file to appear with it), keeping
    the refusal for a mismatching or missing record.
    Items 23 and 24: fix after the required toolkit pull requests are merged (owner, 2026-11-26).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 25 of "Reported after 0.1.0": **Automatic handover instead of Claude Code's own compaction, in Claude Switch's tabs only**
    (owner, 2026-11-26; decided):
    - Only for CLI tabs Claude Switch starts; nothing outside the app changes (no plugin hook, no
      global setting). Those tabs start the CLI with `DISABLE_AUTO_COMPACT=1` (per process; manual
      `/compact` still works) while the feature is on.
    - Threshold: by default the point where Claude Code itself would have compacted, read from the
      session's auto-compact window and percentage (`/autocompact`, `--autocompact`,
      `autoCompactWindow`, `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, as far as they can be read); or a
      percentage the owner sets. Context size from the transcript, as "Context now" already does.
    - At the threshold, once the current turn has ended: make the handover with the configured
      summarizer and open the new chat in the SAME account only (Off / Ask first / Automatic).
    - The new chat must show as linked to the old one (a continuation in the session list and
      Threads, through the existing handover provenance), not as an unrelated session. A real
      `--fork-session` would carry the full context and defeat the purpose, so link, don't fork,
      unless a fork can start from the handover text alone. The old chat stays open, marked handed
      over.
    Docs checked 2026-11-26: env-vars, hooks (PreCompact can block but not replace), statusline.
    Changed (owner, 2026-11-27): the handover continues IN PLACE by default, in the same tab and CLI process: at an
    idle prompt, through the Chat view's gate, Switch sends `/clear`, waits for the CLI's new session id (item 36's
    following), then sends the handover text as the first message; the new transcript is linked to the old one as
    its continuation (thread), and the old one is marked handed over. The same applies to the manual handover
    (dialog, `/switch-compact`). Settings › Handover makes Switch's compaction configurable: where it continues
    (this tab / a new tab), the summarizer, the focus text default, the agent for a new tab, and the automatic
    trigger (Off / Ask first / Automatic, threshold). Option kept as an idea only, not to build: write Switch's
    summary into the transcript as a compaction record so the session id stays; undocumented format, may be
    rejected or misread by the CLI, and against the rule that the app never edits a transcript.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 26 of "Reported after 0.1.0": **The conversation cannot be copied: no right-click menu, Ctrl+C does nothing** (owner,
    2026-11-26), in the Chat view's conversation (and the Session view). Expected: select text with
    the mouse across messages, Ctrl+C copies, right-click gives Copy, Select all and, on a message,
    Copy message / Copy as Markdown; code blocks get a copy button. Partly depends on the toolkit
    text work (item 14's pull requests); do after those are merged.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 27 of "Reported after 0.1.0": **The message box is too small** (owner, 2026-11-26): make it the size Claude Desktop uses: about
    three lines tall when empty, growing with the text up to roughly 40% of the view, then
    scrolling; a drag handle to resize is optional.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 28 of "Reported after 0.1.0": **More dark and light themes** (owner, 2026-11-26), inspired by editors and IDEs: e.g. a few dark
    (neutral dark, deeper near-black, a warm dark, a cool blue-grey, high contrast) and light (paper
    white, warm light, cool light, high contrast) palettes, each with matching terminal colours,
    previewed as swatches in Settings › Appearance; the Claude accent stays available on every one.
    Check whether the toolkit already offers themes so other apps share them.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 29 of "Reported after 0.1.0": **Smooth, fast transitions in Settings when switching category pages** (owner, 2026-11-26),
    short (about 120-160 ms), respecting the system's reduced-motion setting and the app's own
    animation switch; ideally the toolkit's existing page animation.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 30 of "Reported after 0.1.0": **Settings › Handover › Default agent is a plain text box** (owner, 2026-11-26): make it a picker
    over the same agent list the handover dialog already shows ("Default (Claude)" first, then the
    account's, project's and plugins' agents), per account where the lists differ. Same work as item 37.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 31 of "Reported after 0.1.0": **The colour picker does not apply the chosen colour** (owner, 2026-11-26; same in another app,
    so probably the toolkit's picker): the selected colour's code is shown but not applied when
    clicking outside, and there is no confirm button. Expected: a clear Apply/OK and Cancel, Enter
    applies and Escape cancels, and clicking outside either applies (with the value visible) or is
    clearly a cancel; whichever, consistent with the toolkit's other popups. Report to the toolkit
    session; the app takes the fix through the pin.
    Toolkit status (toolkit session, 2026-11-26): TextField mouse selection and its menu are PR #55
    (`textfield::Pointer`, `FieldHit::cursor`, `TextField::context_menu`/`apply_context_action`,
    `selection_for_export`, `clicks::ClickCounter`); the colour picker fix (item 31) is in work on
    fix/colour-picker-confirm. Already on the toolkit's main at 137121c: `theme::Palette`, `tokens`
    (high contrast), `appearance` schemes (dark, light, warm, cool) for item 28, and
    `anim::PageTransition` plus `settings::pages::Form`'s `draw_animated` for item 29. No terminal
    colour schemes yet (toolkit roadmap T7). CS1's review fixes are fbfc5ee (safe to move the pin,
    page fades over the translucent terminal included).
- (found fixed on 2026-12-06 cleanup; closed by the owner 2026-11-26 ("Continue with email" works)) Item 33 of "Reported after 0.1.0": **"Open Desktop as <account>" shows the sign-in screen for the further accounts** (owner,
    2026-11-26); only the first account opens signed in. By design so far: a further account's
    Desktop runs as its own profile (`--user-data-dir=<desktop_dir>`, `launch.rs desktop_launch`),
    whose sign-in is separate from that account's CLI sign-in and is never copied. To find out: does
    a sign-in in that window complete and stay (then: say so in the app, "Sign in once in this
    window"), or does the browser's return to the desktop app land in the first account's running
    instance instead (then the profile can never be signed in while the first one runs, and Switch
    must say so or close and reopen in order)? Fonts (item 32): the toolkit queued FN1 (font list
    with monospace flag), FN2 (settable interface and mono font), FN3 (font picker row) with the
    owner's yes; build item 32 after they land.
    Tried by the owner (2026-11-26): the browser's return opens another desktop instance (the
    first profile), as suspected. With an email sign-in that instance shows a code, which can be
    pasted into the window Switch opened, and the further account then works. With Google sign-in
    the return signs in the other instance instead, so the further profile cannot be signed in that
    way. To do: in the further account's Desktop window, Switch says once: "Sign in with your email
    address (the same address as the Google account works), then paste the code shown in the other
    Claude window here". Check whether "Continue with email" for a Google-made account reaches the
    same account; and whether `claude://` can be routed to the right profile at all (likely not:
    the protocol handler always starts the default profile).
    Closed (owner, 2026-11-26): "Continue with email" with the Google account's address gives the
    code and reaches the same account; no further work needed.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 34 of "Reported after 0.1.0": **The Markdown side panel is too narrow** (owner, 2026-11-26): let it be wider: a draggable
    divider between conversation and panel (width remembered), and toolbar options for reading width
    as in the mdview app (narrow / medium / wide / full, or its exact set; reuse the toolkit's or
    mdview's control if it is shared). Also seen in the same screenshot: a bare `CHANGELOG.md` in an
    answer opened the session folder's file (kweb-mail's), while the answer meant another
    repository's; a relative name is resolved against the session's folder only. Consider showing
    the full path in the panel's title and, when the answer's recent tool calls name a file with that
    name elsewhere, preferring that one or offering both.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 35 of "Reported after 0.1.0": **Details panel: MCP tasks are missing, and every item should show its work** (owner,
    2026-11-26). The CLI's Background view lists MCP tasks (e.g. `workers/run`, working,
    job id, running time, last tool); the Details panel shows none. Add them (a tab of their own or
    under Tasks/Agents), live, with status, running time and the last step. For every item in the
    panel (tasks, agents, shells, MCP tasks, outputs) the owner wants to open its work: an agent's
    conversation and tool calls (its sidechain transcript), a shell's output, an MCP task's progress
    and final result. First find where the CLI records MCP tasks (transcript records, the task
    output files, or only in memory; for the OpenCode bridge `result` could be read only
    through the CLI) and read what is on disk; never call a tool to get it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 36 of "Reported after 0.1.0": **"Session changed in the terminal. Reopen the session to attach its transcript"** leaves the Chat
    view refusing to send ("could not be verified") until the session is reopened (owner's
    screenshot, 2026-11-26). When the change is the CLI's own (`/clear`, compaction, `/resume` in
    that tab), the live record names the new ID for the same process: follow it automatically and
    attach the new transcript (linked to the old one), and keep the refusal only for a change Switch
    cannot explain. Related to item 24.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 37 of "Reported after 0.1.0": **The default agent in Settings › Handover accepts any name** (owner, 2026-11-26). The owner set
    it to `deepseek-flash` meaning the model that writes the handover; the new chat then failed with
    `--agent 'deepseek-flash' not found. Available agents: claude, claude-code-guide, Explore, …`.
    Two settings read alike: the agent the new Claude Code chat starts as, and the OpenCode model
    that writes the summary (`model` in config, here `deepseek/deepseek-flash`). Make the default agent
    a list of the agents the target account really has (as the dialog's picker), with "None (plain
    Claude)" first; label the two rows plainly ("New chat starts as" / "Summary written by"); a saved
    name that no longer exists is shown as missing and not passed, with a notice, rather than failing
    the launch.
    Item 14 update (toolkit session, 2026-11-26): toolkit main `7fd559f` has it (PR #55, 906d7c7):
    `textfield::Pointer` (click, drag, Shift+click, double/triple click, edge scroll), `FieldHit::cursor`,
    `TextField::context_menu` / `apply_context_action`, `selection_for_export`, `MAX_PASTE_BYTES`
    (64 KiB), `clicks::ClickCounter` for the composer, and Windows clipboard writes through a real
    owner window (may explain clipboard failures here). Also PR #56 (54a7e84) glyph bounds. To finish
    item 14: move the pin from 137121c to 7fd559f and wire the search box, name dialogs, new session
    and settings fields to it. Waiting for the owner's go.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 38 of "Reported after 0.1.0": **Answer Claude's questions in the Chat view** (owner, 2026-11-26, screenshot: an AskUserQuestion
    menu "Who builds" with four options, "Type something" and "Chat about this", shown only in the
    terminal drawer). This is mock-up C, now wanted for questions. Today the drawer sometimes opens
    for a question and sometimes not, the conversation shows "Working… (3m 11s)" while Claude is
    waiting for the answer, and the composer says "Open the terminal to check". Wanted: the question
    as a card in the conversation, built from the transcript's AskUserQuestion tool call (header,
    question, options with descriptions, multi-select where set), not scraped from the screen; a
    click answers it by sending the option's keys only after the screen shows that same menu (fail
    closed, say why); "Type something" and "Chat about this" as a text field in the card; the working
    line says "Waiting for your answer" instead of Working; the drawer opens by itself only when the
    card cannot be answered from the chat. Permission questions stay terminal-only unless decided
    otherwise (DESIGN.md: no generated permission answers). Also in the screenshot: the conversation
    above was empty in a fresh handover session (check that the Chat view attaches to the new
    transcript).
    Forms done (2026-11-27): several questions and multi-select ones are answered from the card too
    (DESIGN.md, "Forms"): picks in the card, then one Submit that drives the CLI's form key by key
    and presses "Submit answers" only once the review matches. Checked: unit tests over screens
    recorded from Claude Code 2.1.332 (a two-question form with a multi-select first, its typed
    "Type something", the Next row, the second question and the review; one multi-select question
    with its Submit row and review; two single-choice questions and their review) and over a scripted
    terminal for the whole run and each way it stops. Not checked: the card has not been seen or
    clicked in the running app; a form has not been driven end to end by the app against a live CLI
    (the recorded screens were reached by hand-written key scripts); a typed answer on a
    single-choice question inside a form (its row with text is not recorded, so only that the text
    is on that row is checked); a multi-select as the last of several questions (its row is assumed
    to read "Submit", "Next" is accepted too); a typed answer long enough to wrap.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 39 of "Reported after 0.1.0": **A tab rename is a label only** (owner, 2026-11-26: renamed the toolkit session's tab to "toolkit"; search
    does not find it and other sessions cannot reach it by that name). "Rename tab…" (`tabcontrols.rs`, dialog in
    `dialogs.rs:549`) sets `Tab::rename` in memory only: it is not in `terminal-tabs.json` (lost on restart), not in
    the session marks (so the list and search do not know it), and Claude Code's live name for the session stays the
    derived one (`~/.claude/sessions/<pid>.json`: `"name":"anim-03","nameSource":"derived"`), which is what
    ListAgents and SendMessage use. Wanted: renaming a tab that runs a Claude session renames the session: the
    session mark (list and search), the saved tab, and Claude Code's own name through the CLI's `/rename <name>`,
    sent only through the Chat view's usual gate at an idle prompt (never into a running turn or a menu), so the
    transcript is still never edited by the app. Check first whether `/rename` updates the live name other sessions
    see (not verified); a plain terminal tab keeps a label-only rename.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 40 of "Reported after 0.1.0": **`/switch-handover:switch-compact` opened a new window when it finished** (owner, 2026-11-26). The skill runs
    `claude-switch compact --session <id> --open`; the new chat came up in a window of its own instead of a tab of the
    running Claude Switch. Wanted: when Claude Switch is running, the new chat opens as a tab in that window (the same
    account and, if the source session runs in one of its tabs, beside it), as the app's own handover does
    (`compact_open.rs` `open_handover_tab`); a new window only when Switch is not running, and then the Switch window,
    not a bare console. Find what `--open` launches today (`compact_cli.rs`, `compact_runner.rs`, `run.rs`
    `CREATE_NEW_CONSOLE`) and how a second process can hand the request to the running one.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 41 of "Reported after 0.1.0": **"Could not save session marks: marks.json changed on disk. Restart before saving marks."** (owner, 2026-11-27,
    screenshot). Cause seen: two Claude Switch processes ran at once, the owner's window and the one
    `compact --open` started (`--compact-open-window`, item 40); each holds its own copy of the marks and the second
    save is refused (`crates/core/src/marks.rs` `save`). Item 40 removes the usual cause; also make the save hold
    with two writers: under the existing lock, re-read the file and apply only this process's own changes (per
    session and field) onto it, refusing only a true conflict (both changed the same field) with a plain message; never
    ask for a restart. Same check for settings (`config.rs`: "Settings changed on disk").
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 42 of "Reported after 0.1.0": **Answer permission prompts in the Chat view** (owner, 2026-11-27, decided: "give that up, otherwise all I see is
    that chat has stopped. convenience trumps"). This replaces DESIGN.md's rule that permission prompts are answered
    only in the terminal. Wanted: when the CLI asks to allow a tool (edit, bash, MCP, web fetch, plan approval and
    the like), the Chat view shows a card with the tool call from the transcript (command, file and diff, MCP tool
    and arguments) and the exact choices the CLI offers (Yes / Yes and don't ask again for ... / No, with the text
    field for telling Claude what to do instead), and the working line says "Waiting for your approval" instead of
    Working. Safety kept where it costs nothing: the card's choices come from the screen's own menu; a click sends
    keys only while the screen shows that same prompt for that same tool call (fail closed and say why, never a
    blind keystroke); the app never answers by itself, and nothing is pre-selected. Built on item 38's question
    card. Update DESIGN.md's rule with the owner's reason.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 43 of "Reported after 0.1.0": **The composer's Context and Effort chips are stale or empty** (owner, 2026-11-27, screenshot: "Effort —",
    "Context 275k" after a /compact, with "could not be verified" beside them, item 36).
    - Context: the figure comes from the last assistant turn's usage, so after a compaction it keeps the
      pre-compaction size until the next answer. On the transcript's compaction record (`compact_boundary`, with
      `compactMetadata.preTokens`; check the real shape in a transcript, read-only) show the size as unknown
      ("Context — after compact") or an estimate from the summary, and take the real figure from the next turn.
      Same in the Session view and wherever "Context now" shows. Also check that /compact in a tab does not change
      the session id (if it does, item 36 covers following it).
    - Effort: the chip only learns the level from an `/effort` reply in this session (`submission/report.rs`
      `reported_effort`), so a fresh session shows "—". Show the level the session started with, from the same
      sources the CLI uses, in its order (the `--effort` flag the tab was started with, `CLAUDE_CODE_EFFORT_LEVEL`
      or the like in the tab's environment, `effortLevel` in the account's and project's settings, else the model's
      default, marked as default); check the names in Claude Code's docs. Read-only, never written.
    - Seen 2026-11-27: `/effort` typed in the terminal ("Set effort level to medium (saved as your default for new
      sessions)") left the chip at "—". Cause in code: `observe_cli` reads reports only from the screen and only
      while `tracking`, which `CliReport::begin` turns on just for a command the Chat view itself sent; a command
      typed in the terminal is never read. The transcript holds the reply as a `<local-command-stdout>` record: read
      the newest "Set effort level to …" and "Set model to …" from the transcript, whoever typed the command, and
      keep the screen reading only for the chip's own confirmation.

Audit 2026-11-27 (read-only, cc-opus): what still sends the user to the terminal. Owner's rule for all of these: the Chat view must cover everything the CLI does; convenience over the old terminal-only rules (item 42). Each keeps the one safeguard: keys are sent only while the screen shows the matching prompt or menu, the choice is picked by its row text, and anything unexpected fails closed with a reason and an Open terminal button.

Additions to item 42 from the audit: fail closed for two pending tools at once, a background-subagent prompt, or rows
    that differ from the pending `tool_use` input; keep the dangerous-`rm` 2-minute countdown visible; the Tab comment
    field; find out whether number keys or arrows+Enter select. `attention.rs` already recognises the prompt layout.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 44 of "Reported after 0.1.0": **Plan approval card**: the ExitPlanMode plan from the transcript as Markdown with the CLI's options as buttons,
    under item 42's gate; an option is offered only when the screen shows it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 45 of "Reported after 0.1.0": **Permission mode chip**: show the mode (footer `⏸ plan mode on`, `⏵⏵ accept edits on`, or a transcript field if
    one exists); a click sends one Shift+Tab (`CSI Z`) at a verified idle empty prompt, the next only after the
    indicator changed; unreadable indicator stops.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 46 of "Reported after 0.1.0": **Keep line breaks in messages**: today the send turns line feeds and tabs into spaces. Paste with line feeds in
    the bracketed paste and press Enter only after the input row shows the text or its `[Pasted text #n +N lines]`
    marker, as the picture send does.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 47 of "Reported after 0.1.0": **Command results and shell mode in the conversation**: `<local-command-stdout>` and `<bash-input>`/`<bash-stdout>`
    records as mono cards under their command (filtered out today, `prompt_clean.rs`); interactive panels get a
    card; a `!` toggle in the composer once shell mode by paste is verified.
    **Done.** The `!` toggle (2026-11-28, `feature/redesign-fixes`): `!` in the empty box, Enter only once
    the input shows `! command`; to record with `recorder compat` script `shell-paste` before it is trusted.
    Before that (2026-11-27, branch `fix/items-47-tools`). The records were already read into
    finished rows (`transcript/local.rs`); this pass gave them item 71's quiet look. One-line replies (at most 140
    characters, which covers the shapes found read-only in this machine's transcripts: "Set model to …", "Goal
    set: …", "Settings dialog dismissed", "Reconnected to …") sit on their command's row. Longer output
    (`/context`) and shell output are muted mono cards under the row. They now get their real height (before,
    an always-open output or plan card kept a one-line height and was drawn over the rows below) and fold on a
    click. A shell output's first-line indent is kept (`git status --short`). An empty `<local-command-stdout>`
    no longer leaves its command's name to label the next output. Real transcripts also hold shell mode as
    one record with two text blocks (`<bash-input>` then `<bash-stdout>`). The reader stopped at the first
    block and lost the output; it now reads every block. Checked: parser, reader and row unit tests (the
    shapes copied from real records), plus a bitmap test with `/model`, `/context` and two shell commands
    (one failing) in light and dark, whose pictures were looked at. The `!` toggle was not built then. Shell mode
    by paste was not checked against a real Claude Code: that needs an interactive CLI session driven
    through a terminal, which this pass did not start. Nothing was seen in the running app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 48 of "Reported after 0.1.0": **CLI menus and dialogs as cards**: any menu, picker or startup dialog the CLI shows (the native /model and
    /effort pickers, /config, /permissions, /mcp, folder trust, the fullscreen offer, settings errors, MCP sign-in
    and elicitation, the rate-limit menu) is copied from the screen into a card with its rows as buttons, answered
    under item 42's gate; a menu Switch cannot read shows its rows read-only with Open terminal. Replaces the
    DESIGN.md rule that menus stay in the drawer.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 49 of "Reported after 0.1.0": **Rewind from a prompt bubble**: "Rewind to here…" on user bubbles; Esc Esc at a verified empty prompt, Up until
    the highlighted row equals the chosen prompt, the action chosen by its row text, every step re-verified; build
    after 42 and 48 have proven the gate.
    Built (2026-11-27) before 42 and 48 were proven live: both are built and unit-tested, but neither card has been
    driven against a live CLI by the app, so this one uses the same verified-gate rules without that proof. "Rewind
    to here…" is in the conversation's right-click menu over a typed prompt (DESIGN.md, "Rewind"). Checked: unit
    tests over screens recorded from Claude Code 2.1.332 in a scratch folder (Haiku, 100 x 40): the idle prompt, the
    list opening on "(current)", each Up, the choices without and with code changes (and the highlight moved down),
    the input holding the prompt after "Restore conversation", Esc from the choices back to the list and from the
    list back to the prompt, a prompt of several lines and a long one as the list cuts them; Up at the top changes
    nothing (recorded). Not checked: the menu item and the card have not been seen or clicked in the running app; a
    list long enough to scroll (the one-row scroll rule is untested); what "Summarize from here", "Summarize up to
    here" and "Never mind" lead to (each is done once the rewind screens are gone); prompts with pictures or pasted
    text markers in the list. Done (2026-11-28): the reader shows the active branch only, the chain from
    the newest record back through `parentUuid` (DESIGN.md, "Rewind"), so the rewound turns go once the next
    prompt is written (the CLI appends nothing on the rewind itself, so they show until then). Checked by unit
    tests over made-up transcripts: a rewind, a rewind to the first prompt, a fork's copy, tool results recorded
    against their own call, progress and hook records off the chain, sidechains and a subagent's transcript, a
    compaction boundary, the bounded slice and history paged in, records without links. Not checked: against a
    live rewind in the app.
    Done (2026-11-28): the Tasks, Agents, Shells and Files pages follow the active branch too (DESIGN.md,
    "Rewind"); an agent, shell or MCP task from a replaced turn stays while it is known to run. Checked by
    unit tests: a rewind (plan, ended and running shells, finished and running agents, a new plan after
    it), a fork's copy, a compaction (and a rewind after it), the bounded slice with history paged in, and
    the panel's sections through the worker (the written file, the plan and the ended shell go).
    Review (2026-11-28): whether Claude Code's own task list also drops a replaced turn's tasks on a
    rewind is not recorded; Chat drops them, as the conversation drops the turn, and DESIGN.md says
    so. `recorder compat` script `rewind-task` (not run yet) creates a task with TaskCreate in the
    turn it then rewinds and copies Claude Code's task files (`taskfiles`) before, right after and
    after the next prompt; its expectations are that assumption.
    First recording (2026-11-28, 2.1.332, Haiku), 6 of 9: no task was made, as Claude Code offers
    TaskCreate in an interactive session only to some models or with `CLAUDE_CODE_ENABLE_TODO_TOOLS`
    (the model searched for it and got "No such tool available"); and the restored prompt wrapped onto
    two input rows, Ctrl+U cleared only the row under the cursor, and the rest went out with the next
    prompt. The script now sets that variable (a new `#: env` header of `recorder compat`), uses a
    prompt that fits on one row, and checks the input read back after the restore and empty before
    the next prompt. To be recorded again.
    Second recording (2026-11-28, 8 of 10): the task was made, and Claude Code keeps it in its own task
    files right after the rewind and after the next prompt, so Chat's assumption was wrong. The Tasks
    page now keeps a replaced turn's native tasks, marked "from a rewound turn" while their state comes
    from there; a TodoWrite plan likewise (that recording made no todo list, so Claude Code's is not
    known). Expectations updated to the recording; 10 of 10 on it offline.
    Review (2026-11-28): a file written or edited in a replaced turn now stays in the Files list, marked
    "from a rewound turn" (its edit rows are text, with nothing to go to), since a conversation-only
    rewind leaves the change on disk and the transcript does not say whether the code was restored.
    Review fixes (2026-11-28): a prompt counts as replaced only when the chain's own next record at
    its parent is a typed prompt too, so a recap or notice written after a new prompt but linked to
    the previous turn no longer hides that prompt with its turn; the branch change rebuilds the shown
    items without a new reader generation (history pages, pictures and prompt recall go on); each
    line is parsed once. `recorder compat` script `rewind-send` (not run yet) rewinds to the second
    of two prompts, sends a third and checks that the reader shows the first and third only.
    Review fixes (2026-11-27): every key on the choices needs them to quote the chosen prompt (the CLI could have
    been moved to another prompt whose choices read the same), and Enter on the list needs the rows under the chosen
    prompt to be the later prompts one for one (slash commands, which the list does not show, left out), so a list
    that leaves a prompt out stops instead of taking an earlier prompt worded alike.
    A key held back (a dialog over the window) no longer waits forever: the step's deadline still holds, and a second
    Esc that cannot go within about 0.75 s of the first stops the rewind rather than going late.
    "Rewind to here…" is offered only on prompts the list shows (not on slash commands such as `/context`, which
    Claude Code 2.1.332 leaves out of it). A rewind that stops with its list on screen closes it with one checked Esc
    and says so, or says the rewind screen is still open (its choices are on screen, or no key could go). A question,
    permission prompt or CLI menu takes the card from a stopped rewind, whose notice comes back afterwards.
    Re-review (2026-11-27): a rewind that stopped with its screen still open keeps its card (why it stopped, and
    that the screen is open) over the generic panel card while that screen shows, and goes once it is gone.
    A Cancel that times out with the list still on screen sends no closing Esc on top of its own; it says the
    screen is still open.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 50 of "Reported after 0.1.0": **Thinking, hook and memory notices**: thinking blocks collapsed as "Thought" where readable; hook errors,
    blocked prompts, stop-hook feedback, memory notices and session recaps as small notice rows from their system
    records (catalogue the subtypes the current CLI writes first).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 51 of "Reported after 0.1.0": **TaskCreate/TaskUpdate in the Tasks tab** beside TodoWrite, reusing `handover/native_tasks.rs`.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 52 of "Reported after 0.1.0": **Composer conveniences**: `@` file autocomplete over the session folder; Ctrl+R search over earlier prompts; the
    CLI's grey next-prompt suggestion as a chip that fills the composer (never sends Tab).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 53 of "Reported after 0.1.0": **Background controls**: "Run in background" on a running Bash row (Ctrl+B, only while the CLI shows its hint and
    that tool alone is pending); "Stop agent" through the CLI's agent panel under the same rules.
    Done (2026-11-27): Run in background now needs the CLI's "(ctrl+b to run in background)" row under that call's own
    `Bash(command)` row and ends on "Running in the background" or the call's end; Stop agent is a card row per
    running background agent, driven ↓, ↓ to the agent, `x`, Esc (DESIGN.md, "Background controls"). Checked: unit
    tests over screens recorded from Claude Code 2.1.332 in a scratch folder (Haiku, 100 x 40): the Ctrl+B hint and the
    backgrounded row; two background agents in one run through idle, list open, each highlight, stopped and closed;
    the list mid-turn beside a running shell command; Esc in the list does not interrupt a running turn (recorded,
    not a test). Not checked: the card has not been seen or clicked in the running app; PowerShell's row (assumed
    `PowerShell(command)`); an agent whose description the list cuts with "…" (not offered); how a finished agent's
    row reads (not offered); offering a second stop while the hint row reads "↓ to resume subagent" (not offered);
    the sidecar `.meta.json` of 2.1.332 has no `finished` field (it has `stoppedByUser`), so the transcript never
    knows an agent finished and the screen decides.
    Review fix (2026-11-27): terminal input, Cancel, or switching the tab to the terminal stops any card key sequence
    in flight (an answer, a form, Ctrl+B, Stop agent, a rewind) before its next key, with a notice, instead of letting
    it resume later from a screen it no longer knows.
    Re-review (2026-11-27): only an answer stopped before its Enter marks its prompt as one for the terminal; an
    interrupted Ctrl+B or Stop agent leaves a notice only (it goes when the card shows something else, so a later
    permission prompt is still answered from the card), an answer whose Enter went ends quietly, and an interrupted
    rewind keeps its notice on its own card. Mouse moves without a button no longer count as terminal input (they stopped a
    rewind or form when the pointer crossed the drawer with mouse tracking on), and wheel reports no longer stop card
    key sequences; clicks still do, since they can pick a row in the CLI.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 54 of "Reported after 0.1.0": **Esc for more than Stop**: Stop's once-per-turn Esc rule is kept for Stop; Esc for leaving a menu or declining a
    prompt goes through item 42/48's gate.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 55 of "Reported after 0.1.0": **The working line jumps sideways as its spinner animates** (owner, 2026-11-27, screenshot "✢ Billowing… (13s ·
    ↓ 1.1k tokens)"). The CLI's spinner glyphs (· ✢ ✳ ✶ ✻ ✽) have different widths in the interface font, so the
    word after them moves with each frame; the counters (seconds, tokens) shift the rest too. Draw the glyph in a
    fixed-width slot (the widest glyph of the set, centred) and start the text at a fixed x; use tabular figures, or a
    fixed slot per counter, so changing digits do not move what follows (`view/working.rs`, and the Session view's
    copy of the line).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 56 of "Reported after 0.1.0": **Done (branch `fix/items-56-59`): search and group sessions by meaning.** Settings › Sessions › Search by
    meaning (off by default): the model is Claude Haiku via the CLI on the workers' account (Suggest names' isolated
    run) or an OpenCode model (the handover summarizer's isolated run, its own tool-less agent); List models fills
    the choice. Palette: "Summarize sessions for search by meaning…" (confirmed; sends Suggest names' payload for up
    to 100 visible, not hidden, stale sessions in requests of 20; keeps summary, keywords and subject per session
    in `meaning.json`, re-sent only when the prompts change) and "Ask about past sessions…" (confirmed; sends the
    question and the kept summaries only; the answer is kept and repeated without a request). With it on, the
    list's search also matches summaries locally, Details shows "About", and Topics gets a "By meaning" grouping
    by subject across projects. Everything runs on a worker job with Cancel; DESIGN.md, Session organization.
    Checked: core tests with a fake model (payload identical to Suggest names', batching, unchanged sessions not
    re-sent, partial results kept on failure and cancel, answer parsing and cache, local matching of "where we
    fixed push"), window tests on the demo source (off by default, confirmation text names model and data, index
    → search → Topics by subject, question → kept answer without a second request, Cancel), the OpenCode search
    agent's config, fmt, clippy and the workspace tests. Not checked: any real Claude or OpenCode request (none was
    made during development), answer quality of a real model, the dialogs and the Settings rows by eye in the
    running app, and timing with a large `meaning.json`.
    Review fixes (`fix/review-meaning`): the subjects sent with a Summarize request now come only from visible, not
    hidden sessions (they came from every kept summary); sessions with no readable prompt or no answer get a
    marker, so they are no longer re-sent and offered on every run and "Nothing to summarize" is reached.
    Second review fix: a request whose answer parses to nothing (prose, a refusal, cut-off output) now fails the
    run and marks none of its sessions, and a "not answered" marker is retried when another model is chosen.
    Original request: **Later: search and group sessions by meaning** (owner, 2026-11-27: "agent selectable like compact in settings.
    later item. not now."). Today search is literal text and Related is word overlap (DESIGN.md, Session
    organization). Wanted: a search that finds a session by what it was about ("where we fixed push"), questions
    about past sessions, and grouping by meaning across projects. Done by a model the owner picks in Settings, the
    same way as the handover's summarizer (an OpenCode worker/model or the Claude CLI), opt-in, sending only the
    excerpts "Suggest names" already sends, with a confirmation before a run that sends anything. An on-device
    embedding model was the alternative offered; not chosen.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 57 of "Reported after 0.1.0": **Better handovers: a fitting focus chosen by itself, and a sharper fixed format** (owner, 2026-11-27, from a
    cc-fable review of six real handovers: sections cut mid-word at 800 characters, "Standing instructions" turned
    into a to-do list, a permission guessed ("presumably approved"), job and session ids missing, space spent on
    finished history, the focus echoed back, rarely who decided).
    - Focus chosen by itself, not presets (owner): Switch picks the focus that fits the session from the transcript,
      locally and without a model: a coordination session (most tool calls hand work to workers or agents, few
      edits of its own), non-code work (no edits of code files; e.g. subtitle or CAD tools and files), else the
      default. The dialog shows which kind was picked and the text, editable; the user's own focus text replaces it;
      Settings › Handover lets each of the three texts be edited and reset. The three texts, verbatim:
      - Default: "The reader continues this work unattended and remembers nothing. Put the newest first, so anything cut off is the oldest; leave out finished history. stands: each background job, worker or review still running or unread, with its job/session id, worktree, branch and last commit; uncommitted or unpushed work; where a merge stopped. decisions: who decided (user or assistant) and why; mark them settled. instructions: only rules still in force, in their latest form; no next steps; never assume a permission was given. open: promised follow-ups with their trigger; recorded requests not yet done, by number. Do not restate this focus."
      - Coordination: "This session coordinates workers and writes no code itself. stands: one line per worker or job: id, model, worktree, branch, brief file, state (running, finished unread, reviewed, merged) and what was promised when it reports; the merge order and where it stopped. instructions: which model does which kind of work, as last set, and other rules still in force. Leave out what the workers changed in the code. Newest first. Do not restate this focus."
      - Non-code: "No code here. stands: the file or job in hand, how far it got (episode, line, part), what was applied and what was only proposed. decisions: terminology, style and guideline choices with their reason, so they stay consistent. instructions: rules still in force, such as what may be edited and what is read-only. open: checks and corrections still owed. Newest first. Do not restate this focus."
    - Fixed prompt and sections (`crates/core/src/compact.rs`): a seventh field "In flight and promised" (jobs,
      workers, reviews with id, worktree, branch, state; "when X reports, do Y"); "instructions" defined as rules
      only; the cut at about 1,500 characters on a line boundary with a visible `[cut]` (still asking for 800); tell
      the summarizer it sees assistant text only and the user's prompts are appended, and never to infer that a
      permission was given or a rule lifted; when partial summaries conflict the later wins and items a later part
      shows done are dropped; Files leaves out temp and scratchpad paths and keeps about the 30 most recent; the
      task list is marked as possibly stale.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 58 of "Reported after 0.1.0": **Pictures in the conversation as thumbnails, as in Claude Desktop** (owner, 2026-11-27, screenshot: a tool
    result's picture shows only as a bar "Picture · Tool result picture 1"). Show every picture in the conversation
    (the user's pasted pictures, pictures in tool results such as screenshots and Read of an image) as an inline
    thumbnail at a bounded size (about 240 px on the long side, aspect kept), decoded off the window thread and
    cached, with the label as its caption; a click opens it enlarged (the existing viewer). Same in the Session
    view. Keep a placeholder with the reason when a picture cannot be decoded or is over the size limit.
    Other embeds (owner: "make it clear what other embeds are"): every non-text item in the conversation says what
    it is at a glance, with an icon and a plain kind label instead of a generic bar: PDF or document (name, pages
    if known, Open), file attachment (name, size, Open / Show in folder), link or artifact (title and host, Open),
    pull request (repo and number), saved output file, Markdown file (opens the side panel), audio or other binary
    (kind and size). Where a cheap preview exists (a picture, the first page of a PDF if the toolkit can render it),
    show it as the thumbnail; otherwise the icon. The Details panel's Outputs uses the same labels.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 59 of "Reported after 0.1.0": **Done (branch `fix/items-56-59`, owner: "full 59"): OpenCode as a tab type and as a handover target.** Palette
    "New OpenCode tab…" (folder-only picker) starts the owner's normal OpenCode (own config, plugins, Magic Context;
    Claude Code variables stripped) as a terminal tab with its own label and glyph and no account, transcript, live
    record, send gate or Chat view. The handover preview's "In OpenCode" opens one in the source folder beside the
    source tab with the handover as `--prompt` (checked: `opencode --help`, v2.4.1, `opencode [flags] [<directory>]`,
    `--prompt`, `--continue`); long or option-like text becomes a request to read the saved handover file. Restore:
    running OpenCode tabs are saved by folder and reopen with `--continue` (the folder's last OpenCode session; the
    first prompt is never repeated). DESIGN.md, Terminal tabs. Checked: unit tests for the launch (args order, no
    OpenCode overrides, Claude variables and PWD removed), first-prompt rules, the folder-only dialog opening a
    non-Claude tab, placement beside the source tab with no marks written, and save/decode/restore of OpenCode
    rows beside Claude rows; fmt, clippy, workspace tests. Not checked: starting the real OpenCode TUI in a tab
    (only `--help` was run, in a scratch folder), whether `--prompt` submits at once or waits for Enter, how
    `--continue` behaves in a folder with no OpenCode session, the button and dialog by eye, and the `compact
    --open` CLI and auto-handover, which still continue only in Claude.
    Review fix (`fix/review-meaning`): two OpenCode tabs of one folder both reopened `--continue` onto the same
    session; now only the first per folder does, the others start fresh (OpenCode's session id could not be learned
    without a model request; see DESIGN.md). A never-used tab that is first in its folder still reopens the
    folder's last session.
    Original idea: **Maybe, idea only: OpenCode as a tab type, and as a handover target** (owner, 2026-11-27: "opencode makes more
    sense as a tab ... leave this as a maybe idea"). A "New OpenCode tab" entry with the folder picker, running the
    owner's normal OpenCode (Magic Context enabled, unlike the bridge's jobs), and "Continue in OpenCode" sending the
    handover text as its first prompt, e.g. when a Claude account hits its limit. Codex CLI support was considered
    and not chosen: every layer of the app is Claude Code specific (accounts, transcripts, live records, the send
    gate's screen rules). Decided 2026-11-27: build it all.
    **Design proposal (2026-11-27; built as above, except restore, which reopens with `--continue`).**
    - *New OpenCode tab*: a palette and New-menu entry that opens the existing New session folder picker without
      the account choice, then starts a tab like "New shell tab" does: `launch::shell`'s sanitized environment
      (Claude Code variables stripped) with `opencode_cli::find_program()` as the program and the folder as cwd.
      No `OPENCODE_CONFIG_CONTENT`, `OPENCODE_DISABLE_CLAUDE_CODE` or project-config override, so the owner's normal
      config, plugins and Magic Context apply; label "OpenCode · <folder>"; ended tabs show "(ended)" as shells do.
    - *What a non-Claude tab must skip* (most of it already does for shell tabs, which have no session id):
      accounts (no account picker, colour, usage or "Open as"; OpenCode has its own providers); transcripts and
      the session index (OpenCode keeps sessions in its own store, so the tab is never a row in Recent, Threads,
      Related or search, and cannot be resumed, copied or archived); live records and `running.rs` (no
      already-running safeguard; closing the tab is the only stop); the send gate and the Chat view (both read
      Claude Code's screen and transcript; the tab is terminal-only, the Chat/Session view toggle disabled);
      handover, auto-handover and the Details panel's Tasks/Files/Agents. Tab restore would reopen only "OpenCode in
      <folder>" (a fresh start, not the conversation) or nothing; the latter is simpler. The work is one tab-kind
      flag checked where tabs with a session id are assumed today, not a new abstraction layer.
    - *Continue in OpenCode*: a third choice beside This tab / A new tab in the handover preview. It needs the TUI's
      first-prompt flag (`opencode <folder> --prompt <text>`, to be confirmed with `opencode --help` on this
      computer before building), the same long-text rule as Claude (above ~15,000 UTF-16 units pass a short prompt
      that names the saved handover file), and optionally `--model` from a picker. No provenance in `marks.json`
      (there is no Claude session to link), and the Claude source session is left as is.
    - *Effort*: the tab about a day (launch, menu entry, guarding Chat view/Details/restore against the new kind,
      tests); Continue in OpenCode another half day once the prompt flag is verified. Risk is low because shell
      tabs already prove the non-Claude path; the main cost is auditing every `session`-assuming code path.
    - *Recommendation*: build the plain OpenCode tab first, terminal-only, no restore, as the owner's fallback when a
      Claude account hits its limit; add Continue in OpenCode only after the prompt flag is confirmed, and do not
      try to index or chat-view OpenCode sessions (that would be the Codex-sized rewrite already rejected).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 60 of "Reported after 0.1.0": **Clearer names for the two archives** (owner, 2026-11-27: yes). Settings › Sessions "Show archived sessions"
    becomes "Show sessions archived in the desktop app" (help: "Claude Desktop's own archive. Switch's Archive is
    separate."); the Archived chip becomes "Archived here"; the details row "Archived: yes, in the desktop app"
    becomes "Desktop archive: yes", so "Archived" alone always means Switch's archive. Update README, DESIGN and
    the wiki's Sessions and Settings pages.
- (found fixed on 2026-12-06 cleanup; Done on fix/item-61 (`compact --open --background`)) Item 61 of "Reported after 0.1.0": **`/switch-compact` blocks the chat, and its report sets the agent going again** (owner, 2026-11-27). Compact and
    open should run in the background: the skill starts `compact --open` and ends its turn at once, and the result
    (the new tab, or the failure) is shown by Switch, not reported back into the old chat as a tool result the agent
    then acts on. The old session must not resume its tasks because a handover finished. Seen with it: "claude-switch
    compact: Could not read the transcript." on a 112 MB transcript. Cause: the `claude-switch` on PATH was built
    before `a6d6b84` (64 MiB limit, now 2 GiB); current `main` reads that transcript. The CLI and the automatic
    handover now say why a read failed instead of dropping the reason.
    **Done** (2026-11-27, branch `fix/item-61`): `compact --open --background`, which the skill now runs, does the
    quick checks (consent, OpenCode, session, account), reads the focus file, writes an app-named job file to the
    temp folder and starts `compact --background-job <name>` through the window's fixed ShellExecute bootstrap (no
    console, no inherited handles), then prints one line and exits. The detached process revalidates the job with
    the same parser and runs `compact --open`; the result is the tab or the continuation in place, a failure is a
    notice in the running window (a new pipe request kind that only shows text) or a message box when no window
    takes it. The window now also shows a handover request it could not load. The skill tells the agent to report
    the one line and end its turn, not wait, poll, retry or resume. Owner's decisions (2026-11-27), built: a
    dropped Settings default agent is an info notice in the window (same pipe request kind, a note version); no
    fallback to the blocking call; each window start removes job files over a day old (job name pattern, plain
    files only). Checked: format, lint, tests (job and notice encoding and revalidation, both notice kinds, job
    file read once and removed, cleanup keeps other names, folders and new files, option rules). Not checked: a real `/switch-compact`
    run; that the detached process survives the end of Claude Code's Bash call on Windows (the same bootstrap
    already starts the window from the skill); the message box; the window's notices on screen; the cleanup on a real temp folder. Left: an old
    `claude-switch` on `PATH` refuses `--background` (no fallback, by decision).
    Review fixes (2026-11-27): the window answers `shown:` only for errors it put on screen and `failed:` for the
    rest (its own wait ran out, closing, unreadable answer), which the background process then reports; a queued
    request carries a ticket, so after the 30-second wait it is cancelled when the window has not taken it (the
    answer says it was not opened) and otherwise the answer says the outcome is unknown and the tab may still
    open; a launcher that runs out of time keeps the job and says the handover may have started; a job over
    256 KiB is refused before starting. Tested: reply kinds, ticket, the wait's four outcomes, launcher result,
    job size.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 63 of "Reported after 0.1.0": **Settings › Appearance: flexible, customizable colours and theming, and one kind of control per choice**
    (owner, 2026-11-27, screenshot of Appearance; "more flexible, customizable color and theming"). Today the dark
    palette is chosen with swatches and a dropdown ("Neutral") side by side, the light palette with swatches and a
    segmented row (Paper, Warm, Cool, High contrast), other rows use segmented rows or switches. Pick one control per
    kind of choice across all Settings pages and menus (swatches with a name under them for palettes, segmented rows
    for two to four plain options, switches for on/off) and make toggles and selections look the same in menus.
    Customizing: own themes the user can make, name, save and switch between, with the colours that matter editable
    (window background, surfaces, text, dim text, accent, selection, and the terminal's 16 ANSI colours and its
    background and foreground), starting from any built-in palette or generated from a base colour and an accent;
    contrast checked as the user edits; import and export of a theme as a file.
    **Done.** Named palette swatches on Appearance and Terminal, a draft editor for both colour
    modes, generation from background and accent, contrast feedback, save/rename/copy, and
    versioned theme files. Short plain choices use segments; boolean menu marks for pinned/hidden
    use the Settings switch. Tests cover draft isolation, window and ANSI colours, bitmap rendering,
    pointer and keyboard selection, file round trips and migration with stale writers and unknown
    settings. Native file picker interaction and the owner's live desktop were not checked.
    **Known mixed-version limit:** If two Switch versions share a settings file, a version from
    before named themes replaces the whole `appearance` object when it saves appearance changes.
    This drops `appearance.themes`. A `darkTheme` such as `user-1` survives, but without its
    palette definition Switch falls back to a built-in.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 64 of "Reported after 0.1.0": **A scrollbar that fades, and page width options** (owner, 2026-11-27). Scrollbars show while scrolling or
    under the pointer and fade out after a moment (Windows 11 style). A page width setting for the Chat view and
    the Markdown panel: full width, or a readable column (e.g. narrow, medium, wide). **Done:** the Chat
    conversation has its own width in Settings → Sessions; the Markdown viewer keeps its existing width
    control. Both scrollbars show on movement or hover and fade, or snap away with reduced motion.
    Rendering and timing tests cover the layouts; visual inspection in a running app has not been checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 65 of "Reported after 0.1.0": **Done: Windows Terminal mouse gestures for terminal tabs and the Chat drawer.** Arrow pointer, drag to
    select, and right-click to copy and clear the selection or paste safely. A blank selection clears without
    reading or writing the clipboard (covered by a test). Unmodified clicks and drags go to
    a program that asks for mouse reports; Shift keeps the gestures local. Checked against Windows Terminal 1.25
    source and with tests for pointer choice, selection, reporting and paste safety. Native clipboard gestures
    and Claude Code's own fullscreen auto-copy were not checked interactively. Switch does not handle clipboard
    writes via OSC 52. If application-driven OSC 52 copy is wanted, the toolkit needs a bounded parser event
    for validated, decoded clipboard writes (no clipboard reads); the owner should decide when Switch may honor it.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 66 of "Reported after 0.1.0": **A better design for the composer's chips** (owner, 2026-11-27): Model, Effort, Context, Compact, Clear, the
    slash menu, Attach, Terminal and Details look like the same flat button and their labels are cut ("Effort
    mediu…"). Group them by kind (state the session is in: model, effort, context; actions: compact, clear;
    panels: terminal, details), show a value as a value (an effort level as a small meter or dots, context as a
    filling bar), never cut a label, and keep the row from jumping when a value changes. Item 43 covers the values
    being stale; this is the look. **Done:** distinct state, action and panel surfaces, fixed-width values,
    effort dots and two-row layout at narrow widths. Context remains a token count: no verified limit is
    reported, so a filling bar would mislead. Owner question: should a trustworthy limit become available
    from Claude Code, should it be used for a context bar? Unknown model names that do not fit show
    "Model" rather than a cut label. Composer rendering and layout tests, workspace Clippy and tests
    passed; visual inspection in a running app has not been checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 67 of "Reported after 0.1.0": **Done: Shift+Enter starts a line in the Claude Code terminal without sending.** Switch sends `CSI 13;2u`
    for Shift+Enter alone in a tab launched as Claude Code. Shells and other programs retain classic Return
    (covered by tests). A scratch ConPTY run with Claude Code 2.1.332 showed two prompt rows with this
    sequence even without kitty negotiation. The same run showed line breaks from the Chat composer's bracketed
    paste encoding (item 46); the composer test checks that Enter waits for the echo. No prompt was submitted.
    The desktop key path, other CLI versions and other programs were not checked interactively.
    Review fix (2026-11-27): the tab's launch name alone sent `CSI 13;2u` to any program in it, such as an editor
    Claude Code opened. Now it goes on the main screen (the classic view) and on the alternate screen only while the
    cursor is in Claude Code's input box. Checked by recording Claude Code 2.1.332 with its full-screen view turned on
    for that session only (`--settings '{"tui":"fullscreen"}'`): it draws on the alternate screen, with the same
    input box, and `CSI 13;2u` started a second input line there. Not checked: a terminal editor opened with Ctrl+G
    (Claude Code offers Notepad on this computer, a window of its own, so none was opened); a program that draws such a box on the alternate screen would get
    Claude Code's Shift+Enter.
    Re-review (2026-11-27): a draft holding a rule line, the cursor on one, or a draft taller than the screen turned
    Shift+Enter into a plain Return that would submit the draft. The box's top is now the nearest rule with a `❯` row
    under it, and a draft whose top scrolled away is known by the mode line under the box ("shift+tab to cycle",
    "? for shortcuts" or "esc to interrupt"; only the first was seen in a recording).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 68 of "Reported after 0.1.0": **The `/usage` card loses the terminal's bars, and its spinner line jumps** (owner, 2026-11-27, screenshot of the
    read-only menu card for /usage). The card copies the panel's rows as plain text, so the usage bars the terminal
    draws (coloured cells or block characters) are missing; copy each cell's colours and draw the rows as the
    terminal does (or recognise the bar rows and draw a real bar with the percentage). The "* Scanning local
    sessions…" row animates in the card and jumps sideways: use item 55's fixed-width spinner slot there too, and in
    every other place that shows a copied CLI row. The card says "Choose in the terminal's menu" and "Answer this in
    the terminal" for a panel that only shows information; say "Claude Code panel" and offer Close (Esc) only. With
    the card up, the composer's notice "No quiet, empty Claude Code prompt is visible" is noise: the card already
    says what is on screen.
    Done (2026-11-27): a usage row (block characters, none at 0%, then "N% used") is drawn as a real bar in the
    theme's colours with its percentage; rows starting with a spinner glyph (in the panel card, the permission
    card's copied rows and a menu's title) keep the glyph in item 55's fixed slot; a menu without choices is a
    "Claude Code panel" card with Close (Esc), or Open terminal when its footer offers no Esc; while a menu or panel
    card is up, the composer's prompt notices are replaced by "Close Claude Code's panel above to send." (or the
    menu's own notice). Checked: unit tests over the recorded /usage rows and a scripted panel. Not checked: the
    card has not been seen in the running app; the "Scanning local sessions…" row is not recorded (its glyph is
    assumed to be one of the working line's). The card reads a panel from its own top (see DESIGN.md), so the bars
    at the top of a tall /usage panel are in it; the selected settings tab as the card's title is tested only on a
    scripted screen, since the recorded screens keep no styles.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 69 of "Reported after 0.1.0": **Syntax highlighting, wrapping and line numbers in the code viewer** (owner, 2026-11-27).
    **Done:** literal code files use extension-based `mdshared-highlight` colours adjusted for palette
    contrast, source line numbers, and boundary-aware wrapping with hanging indentation. Unknown
    languages and files above 256 KiB stay plain; a token wider than the panel splits at a character.
    Markdown stays rendered, with the existing fenced-code highlighting. Rendering, wrapping,
    contrast and language tests cover the viewer; visual inspection in a running app was not checked.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 71 of "Reported after 0.1.0": **Tool use pulls the eye away from Claude's text** (owner, 2026-11-27, screenshot of bordered "✓ done Read
    C:\…  53 ms" rows and "5 tool calls" boxes). **Done.** Tool rows and groups lost their box: one low line
    (22 px, 1 px apart) in the theme's muted text with the tool name no longer in the accent colour and in the UI
    face rather than mono, a faint "✓" and duration (set right after the target), a leading chevron, and a little
    air before the next answer. A failure keeps "✗ failed" in the warning colour on a soft wash of the theme's
    warning ground; a running call keeps its accent pulse. Hover, open and jump fills come from palette tokens.
    A bitmap test draws a synthetic conversation in the light and dark palettes, every built-in theme and two
    user-made themes (through the app's own theme code) and checks: no accent, no border, quieter than the answer
    text yet readable, a failure in the warning colour on its wash, and that opened rows and groups stay
    clickable. The pictures were looked at for light, dark and both user themes; nothing was seen in the
    running app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 72 of "Reported after 0.1.0": **Delete a session from its menu, and optionally the original after a copy or a handover** (owner,
    2026-11-27: "can a delete be added next to archive on context menu for sessions, and for copy and compact as an
    option?"). **Done.** **Delete session…** after Archive session… moves the transcript and its own
    `<session id>/` folder to the Recycle Bin (shell API with undo), removes the session's own marks and kept summary,
    and leaves the desktop app's records alone (the confirmation says when the desktop app may still list it).
    Disabled with the reason while running, open in a tab or pinned, and checked again when Delete is pressed
    (running scan of every account under the launch lock, the saved pin). A partial move is reported. The handover
    dialog's review step has "Delete the original session afterwards" (off each time); the copy case is a separate
    row item, **Open a copy, then delete the original…**, rather than a checkbox, because Open a copy has no dialog
    to hold one and a new dialog would slow every copy. The copy's original goes once the copy's transcript is
    written. `/switch-compact` and automatic handover have no option. Checked: core tests over temporary folders
    (what moves, the shared-junction case, linked folders, guards, partial failure, nothing else touched) with a
    folder stand-in for the Recycle Bin; window tests for the menu items, disabled states, wording, demo,
    re-checks, mark and summary cleanup, copy and in-place deletion. Not checked: the real Recycle Bin call
    (`SHFileOperationW`) has not been run by a test or by hand, and the copy-written condition assumes Claude Code
    writes the copied conversation into the new transcript with its first message (not verified on a live fork).
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 73 of "Reported after 0.1.0": **Compact and open… still blocks the app while the model writes** (owner, 2026-11-27: "It still blocks the
    usage of the app. Was it not done?"; then "put it behind like I asked and have it pop up the same window when
    it finishes"). Item 61 covered `/switch-compact` and automatic handover, not the dialog. **Done.** Make
    handover closes the dialog and the worker runs behind; the same Review handover window opens by itself when
    it is written, after any modal thing closes, one at a time, ignoring keys and acting clicks for 300 ms; the
    taskbar flashes when the window is not in front. A strip between the Sessions filter chips and the list
    shows ones being written (elapsed time, spinner, Cancel), failures (reason, Retry) and reviews closed without
    acting (Review, ✕), folding above two; the details pane has the same entry, and a failure with a terminal
    shown also gets the error bar with Retry. Closing the window asks first and says a running one is canceled
    and an unopened written one is lost (previewing never saved a handover, so none is kept across a restart).
    Consent, in-place rules, the delete box (off each time the review opens) and the name are unchanged.
    Checked: tests for start, finish and auto-open, waiting for a dialog and a menu, two at once opening in turn,
    keys in flight, Cancel/Esc parking and Review, Dismiss, Cancel stopping the worker, failure and Retry through
    consent, a second ask for the same session, the close confirmation and exit cancelling, the strip's folding;
    the Sessions column drawn with the strip in each state (light and dark) and looked at. Not checked: the
    real OpenCode run, the taskbar flash and tray notice, and the timing of a real keystroke against the 300 ms
    guard, since nothing was run in the live app.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 74 of "Reported after 0.1.0": **The Review handover dialog's footer buttons overflow** (owner, 2026-11-27, screenshot: Copy sticks
    out past the dialog's left edge). **Done.** The review card is up to 760 px wide (660 before), with
    Copy and Save as… in their own group on the left and Back, Cancel, In OpenCode and Open in CLI (or
    Continue here) on the right; when a card has no room for both groups, the left group folds into
    **More ▾**, a menu with Copy and Save as…. Every dialog footer now narrows its buttons toward their
    labels' width instead of running past the card's left edge (no other dialog has more than three
    buttons, which already fit). A test draws the review at 620 (narrower than the window can be),
    760, 900 and 1400 px wide at 100, 125, 150 and 200 % and checks every button is inside the card's
    padding and none overlap; another checks the narrowing. Looked at the 620, 760 and 1400 px pictures.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 75 of "Reported after 0.1.0": **The handover text editor wraps in the middle of words** (owner, 2026-11-27: "plu s", "back t o").
    **Done.** Rows break after the spaces before a word that does not fit (the spaces hang past the edge)
    and inside a word only when the word alone is longer than a row, as the Chat composer wraps. End,
    Up/Down and a click past a row's end stay on that row (before the space it broke at); Home, Right
    and selection cross soft breaks as before. Tests cover wrapping, long words, multi-byte characters,
    caret movement, selection across a soft break and reflow while typing.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 76 of "Reported after 0.1.0": **Permission prompts Chat could not match to the one pending call** (owner, 2026-11-27: a card that
    shows the prompt exactly as Claude Code draws it, so the user sees what they approve; never approve
    something the card did not show). **Done.** A subagent's prompt, the prompts of several calls of one
    message, and a prompt that does not name the pending call show as a card read from the screen alone
    (DESIGN.md, "A prompt the pending call does not cover"; `view/chat/question/prompt.rs`): every row
    from the prompt's top rule to its question, the question, the choices, Esc. Keys go only while the
    screen shows exactly those rows, question and choices; a choice needs every row to have been in view
    (a long prompt scrolls) and the card to have shown that prompt for half a second. The gate treats it
    like the pending call's own card (no drawer, "Answer Claude's request above", "Waiting for your
    approval"). Checked: recordings of Claude Code 2.1.332 (a subagent's Bash and Write prompts, the
    highlight on each kind of choice, Esc, two parallel Bash calls) as fixtures; reader tests; state
    tests on a tab gated like a real one, with the card painted (a click before the card showed the
    prompt, rows that change between the click and the key, the next prompt taking the first one's
    place, Esc, the setting off, a prompt longer than the card with the wheel and the "more" button);
    the card's picture looked at in two window sizes. Not checked: nothing was tried in the running
    app; a prompt with a diff (Edit) was not recorded, only Bash and Write; a prompt taller than the
    terminal was built by hand, not recorded. Still the terminal's: a prompt whose top is above the
    terminal's screen, a row wider than the card, and a decline with text (the comment field's drawing
    is not recorded). Fixed afterwards: the second of two prompts was not recognised when Claude Code
    left its hidden cursor on the first call's output row (found by the update check's recording, now
    the `perm_two_after` fixture); a prompt is now known by its footer being the last text on the
    screen, not by the cursor.
- (found fixed on 2026-12-06 cleanup; built and merged into main per the section's status notes (items 1-13, 15-31, 34-60 built 2026-11-26/27) and the item's own Done note) Item 77 of "Reported after 0.1.0": **A warning about denied permissions, with a way to approve** (owner, 2026-11-27: when a permission
    was denied by auto mode, by a rule or by the user's own No, show it prominently, say what and why,
    and offer what Claude Code offers). **Done.** The transcript reader carries the denial on the tool
    item (`crates/core/src/transcript/denial.rs`: kind, before-run flag, reason, the rule's source);
    tool rows say who refused; a card counts and lists the current turn's denials
    (`view/chat/question/denials.rs`); `/permissions` › Recently blocked is driven as a card of its own
    (`question/blocked.rs`); DESIGN.md, "Denied permissions", has the recorded facts and the rules.
    Checked: recordings of Claude Code 2.1.332 in scratch folders (a classifier block made with one
    added `autoMode.soft_deny` rule passed by `--settings`; the dialog with one and two blocked calls,
    Enter, Enter again, `r`, `r` again, Esc after an approval and after a retry; the transcript records
    of all three kinds); core tests on those records; reader tests on the fixtures; state tests with the
    cards painted (approve, choose another call, retry, a list that changed since it was painted, a
    mark that never shows, the setting off, Review through the slash-command path, Ask Claude to
    retry); the cards' pictures looked at. Not checked: nothing was tried in the running app; a block
    with a reason from the classifier (the recorded one gave none; the "Reason: " reading is from the
    record's fixed wording); Enter on a call marked to retry and `r` on an approved one (not offered);
    a list longer than the terminal, a call's row that wraps, and marks of two kinds at once (the
    footer's words are shown as they are); `ruleSource` values other than `flagSettings` (the names
    of the other settings files are Claude Code's documented ones); a No given with text; a denial
    inside a subagent (not counted: it is in the subagent's transcript, and only the CLI's passing
    notice under the input says so). The count stays on a line over another card that has the card's
    place (2026-11-28, `feature/redesign-fixes`). Open: a rule can only be changed in the terminal.
- (found fixed on 2026-12-06 cleanup; Chat follows `continued-in` (DESIGN.md "Tab identity and interaction checks"); recorded fork shape breaks nothing) Item 80 of "Reported after 0.1.0": **Later: `/fork` breaks Chat's continuation** (owner, 2026-11-27: "fork broke chat continuation, I
    think. not a big deal right now. note it."; screenshot). After `/fork` typed in a Claude tab,
    Claude Code goes on in the forked session (Chat shows the `/fork` row, "session waiting for a
    prompt · <title> · continued · <id>"), while Chat keeps showing the old conversation and does not
    pick up the new turns the terminal shows. Chat follows a tab to a new session after `/clear`,
    compaction and `/resume`; `/fork` probably needs the same (find the forked session's transcript
    and switch the tab to it, as for `/resume`).
    Looked into (2026-11-28). Recorded with `recorder compat`'s `fork` script (2.1.332, Haiku): the
    live record keeps the tab's session id before and after `/fork` and after the next turn; the
    tab's transcript gets the command's records, Claude Code's note about the fork (`isMeta`) and
    then the next turn; the fork is a background session (own process, `kind: bg`) whose copy names
    the tab's session in `derived-from`. Over those files (trimmed into
    `crates/core/src/transcript/fixtures/fork-2.1.332`) the reader shows the `/fork` row and the
    next turn, read in one go or as the file grew, takes the note for no prompt and no turn, shows
    the copy's task notification as no prompt, and the tab keeps its session with the copy newer
    beside it; the screen after `/fork` reads as an idle input with Send offered. So this shape
    breaks nothing in Chat. The owner's report (2026-11-27) matches another shape found in a
    transcript of that day, also 2.1.332, the same "<title> · continued · <id>" line: about 14 s
    after `/fork` (Claude Code's first request after it) the session moved to a new id, the old
    transcript ending with a `continued-in` record naming it, and the new transcript was written
    only with the next message, 13 minutes later. Chat showing the `/fork` row means it stayed on
    the old transcript, so the live record most likely did not move then; what makes Claude Code
    move (and whether its record moves) is not known. Chat now follows `continued-in` (DESIGN.md,
    "Tab identity and interaction checks"); for the recorded shape it is never written, so it
    changes nothing there. Not checked: the moving shape live, and in the app.
    `recorder compat` `fork` checks: the record stays (`session = same`), no `continued-in`, one
    background fork with the first prompt only, the next turn in the tab's transcript, an idle
    input after `/fork`. It starts a background session that has to be ended by hand
    (`claude agents`).
    Review fix (2026-11-28): once the live record names anything but the session a `continued-in`
    left (the new one, as the record catches up, or a third), the record naming the old session is
    no longer taken for the new one, so a later `/resume` of it is followed and the running-session
    guard sees it. While the record has never moved, such a return cannot be told apart.
- (found fixed on 2026-12-06 cleanup; Done note; Settings › Claude Code pages in `crates/core/src/cc_config.rs`) Item 81 of "Reported after 0.1.0": **Claude Code's /config in Settings** (owner, 2026-11-28: "expose Claude Code's advanced
    configuration like /config, in a separate page, and maybe Status, Usage, Stats"). Done on
    `feature/cc-advanced`: the entries, keys and defaults of 2.1.332 (DESIGN.md, "Claude Code's
    /config"), Settings › Claude Code › Advanced. Tested: core writes against temporary folders
    (master and sharing, nested keys and their neighbours, reset, a value changed meanwhile, a
    running Claude Code of the account, Claude Code's lock folder, a broken file), the page in the
    demo (search, change, Reset) and on a temporary folder (refused when changed meanwhile, then
    saved; read-only while the test's own process poses as a running session), and every label and
    help line fitting at 760 px, with values set and read-only, in both themes; the pictures were
    looked at. Not tried: the running app against a real account, and the recording of `/config`
    (`tools/screen-recorder/scripts/config-list.txt`, to be run by the owner with a scratch,
    signed-in config folder). Open: read-only rows are a single selected segment (the toolkit has
    no read-only or label/value row, "For the toolkit", item 4); entries Claude Code hides behind
    flags are offered all the same (the files cannot tell which flags an account has); the newer
    user-settings storage behind `storageV5` is not covered.
    Settings › Claude Code › Status is done too (DESIGN.md, the same section): tested in core on
    temporary folders (sign-in, MCP servers, memory, version folders, history counts, local days,
    models from bounded transcript tails) and in the demo (rows, the link to Usage), pictures looked
    at. Left out, as only a running Claude Code knows them (`/status` and `/stats` in a session):
    the session's model and permission mode, MCP connection status, cost and context use, and
    token totals per day or model (whole transcripts would have to be read; the design allows only
    bounded slices). Usage was not repeated: the page links to Settings › Usage.
    `tools/cli-compat.ps1` checks every key and label of the table in the installed `claude.exe`
    (`-KeysOnly`, also a warning step in the daily GitHub Actions run); tried here on 2.1.332 (all
    88 found) and on a copy of the table with a renamed key and label (both reported, exit 1).
    The owner's `config-list` recording (2026-11-28, an ordinary terminal) found 34 of 43 labels.
    The nine missing were all hidden by their show condition, none renamed: eight stay on the
    page with a help line saying when they apply (`cc_config::WHEN`), and their expectation now
    accepts "No settings match"; Auto-install IDE extension (only inside an IDE's own terminal) was
    dropped. Re-checked on that recording without recording again: 43 of 43 as expected.
    Review fixes (2026-11-28): the running check by the folder a record is in (a desktop session
    of another account), an incomplete scan and the window's own tabs refuse, a missing
    `.claude.json` is never made, a backup and a byte compare right before the rename, a lock left
    behind is taken over after a minute, a sync failure is told apart from a failed save, saves
    and reads in the background, key order kept (`preserve_order`; the usage shape probe sorts its
    members itself so its output is as before), and the `config-list` script needs the empty search
    box before each search (`need`, which ends the script in any run). Tested in core on temporary
    folders; the tab check is not (a test cannot start a tab's program) and the background save
    is tested through the page with a wait. Not re-recorded.
- (found fixed on 2026-12-06 cleanup; `scrub_old_backups`, crates/core/src/cc_config.rs:679) Review F38 (2026-12-01): `.claude.json` backups written before the scrub are scrubbed at start and
  before the next backup (`cc_config::scrub_old_backups`); tested with fake secrets. Done.
- (closed 2026-12-06) Reported after 0.1.0, item 70: popups no longer turn the terminal's transparency off. Done; not checked on the owner's live desktop.
- (closed 2026-12-06) A further account asked at every memory write (owner, 2026-11-29): done on `fix/account-dirs-019`; a further account's session starts with `CLAUDE_CODE_REMOTE_MEMORY_DIR` naming the first account's CLI folder (DESIGN, "Memory without asking"); an entry the earlier step added to `permissions.additionalDirectories` is the owner's to take out.
- (closed 2026-12-06) Review F42 (2026-12-01): while the keyboard is in a shell shown in Chat's drawer, Chat's own writes to Claude's terminal wait until the user clicks outside the drawer. The owner decided to leave it as it is.
- (closed 2026-12-06) Mirror the update files to the owner's Forgejo (owner, 2026-12-02): set up (`kaan/claude-switch-updates` on git.kweb.ovh, workflow `tools/forgejo-mirror/mirror.yml`; Switch's address `https://git.kweb.ovh/kaan/claude-switch-updates/raw/branch/main/`, first run passed and mirrored `hub.txt`). Only `claude-code-ok.txt` is missing there; it appears once the check has passed a version (no API credit yet).
- (closed 2026-12-07) Automatic handover in daily use, the empty window and the Read prompt (owner, 2026-12-01): handovers continue in place without a Read question or an empty session (5ae4e1fb, 5ed09949); `IN_PLACE_INLINE` is 100,000 (`compact_open.rs:118`). The F21/F22 recordings are in the owner's live checks.
- (closed 2026-12-07) Chat shows incoming session messages, Monitor events and task notifications: built; the live look is in the owner's live checks.
- (closed 2026-12-07) Chat takes only one pasted picture: built with clipboard preservation and draft limits; live checks are in the owner's list.
- (closed 2026-12-07) Render emphasis and lists in sent messages: decided against, only web links and code are rendered (30d83f08).
- (closed 2026-12-07) Recent sessions: implemented (Recent/Folders, prompt search, quick switcher, names, pins, hiding, filters, name suggestions); Waiting is a documented heuristic (DESIGN.md). The live name-suggestion test is in the owner's checks.
- (closed 2026-12-07) 12. Chat view text and reading: bubbles, the Markdown side panel (`view/ui/markdown.rs`, `links.rs`), file chips, word wrap, the Queue label built.
- (closed 2026-12-07) 14. Text selection and menus in input boxes: the toolkit's `FieldInput` with undo in fields (177e36ef).
- (closed 2026-12-07) B7 of the updaters review: a newer exe running an older window's hooks is by design (DESIGN.md "A window older than its file"); the refusal notice is in the owner's checks.
- (closed 2026-12-07) Chat over Claude Code's JSON mode for the next release: built behind the setting on `json-mode` (stages 0-3, stage 4 in part, CI check); the rest lives in docs/JSON-MODE.md, the live use in the owner's checks.
- (closed 2026-12-07) The worker-account setting (`claudeAccounts`, `claudeWorkersUse`): committed in the bridge (3.2.0, `5cc9ca9`), installed, written by Settings.
- (closed 2026-12-07) Status notes of items 1-60 (2026-11-26/27): built; the live checks of items 7, 10, 11, 2, 17, 21, 19 and the 0.1.0 guesses are in the owner's checks.

### Decided, not doing (owner, 2026-12-07)

The owner accepted every recommendation of the TODO plan on 2026-12-07.
- Chat redesign decisions confirmed as built: typing under a docked card goes nowhere (said once), Stop as a small square beside Send, 28/12 px side padding, code blocks 40 px lower, the Session view's strip and tabs, the cut command well's line count.
- Cards' parts built each frame (the costly measure is cached) and the code-header patch over the renderer's label: accepted.
- CPU: no screen-text cache by change counter, no damage-only drawing, no incremental stats counting, no change to `attention_tick`, the tray sync per event and `poll_running`'s clones: dropped (not shown to be slow).
- Switch's own memory options (less scrollback, one shared picture cache, dropping hidden tabs' models): dropped. Bridge idea 7 (lighter flags, job memory limit): not worth it.
- Automatic handover with the agent trigger: no per-part summary cache and no headroom order across tabs (dropped).
- Memory idea 4, MCP servers shared between tabs over HTTP: dropped (the bridge-side variant is in "Belongs elsewhere").
- A real hand-over out of the Desktop app: closed, no supported way.
- A sideways drag-select past the edge of Chat's pane drawer does not scroll: dropped.
- A handover made mid-turn misses the rest of that turn, and a draft between `/clear` and the handover send makes it wait and stop with the saved file: accepted as known limits (5ed09949 covers the second).
- Offline starts wait about 10 s: the order of the app check and the Claude Code lookup stays (review B3).
- The 2026-11-26 "never tried" list (modifier shortcuts, copy and paste, wheel scrollback, Open a copy, second account, Windows Terminal): closed as covered by daily use.
