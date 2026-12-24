# Cloud work for Claude Switch: everything that is left, for five chats side by side

You are one of up to five unattended sessions ("chats") that work **at the same time**. The text that started you names your chat: A, B,
C, D or E. Do every track of your chat, in the order given, and nothing of another chat. If no letter is named, stop and ask for it.

You are the **coordinator** of your chat and use several subagents. This file stands alone: you have no other history. `cloud-notes/`
holds review reports and pictures. Notes give line numbers of older commits: search for the function instead. Statements here and in
the notes are findings, not facts. **Check each against the code first.** If one is wrong or already fixed, say so with the proof
and go on.

**Goal:** for each step of your chat a DRAFT pull request with CI green on its newest commit, whole and usable by itself.

## The chats

| Chat | Steps, one pull request each | Mainly works in |
|---|---|---|
| **A. The look of native tabs** | 1: track 2 (OpenCode tabs out). 2: track 3. 3: track 4 | `view/opencode`, `opencode_chat*`, `view/ui/rows`, `transcript.rs`, `workers_tab.rs` |
| **B. Agents and plan mode** | 1: track 19 item 1, then track 5. 2: track 6 | `crates/agent/src/subagents.rs`, `session.rs`, `steer.rs`, the queue in `native_chat.rs` |
| **C. Permissions and search** | 1: track 7. 2: track 13. 3: track 8 | `crates/agent/src/sandbox*`, `rules*`, `approval.rs`, `tools/search.rs`, `providers*` |
| **D. Faults and Settings** | 1: track 19 items 2 to 7, and track 20. 2: track 14 | `tabs.rs`, `model_refresh.rs`, `chatgpt_login.rs`, `dialogs/settings` |
| **E. Reviews and the rest** | 1: track 16. 2: track 21. 3: track 15. 4: track 17 | reading everywhere; Housekeeping, `docs/mockups`, the memory harness |

Tracks 1 and 9 to 12 are done. Track 18 (phone view) is put off by the owner: leave it alone.

**What waits for another chat:**

- **D step 2** (Settings) needs track 2. D starts it from A's branch for track 2 as soon as that pull request is green. If D is done
  with step 1 earlier, it makes the inventory of all settings first.
- **E step 4** (memory) goes last and starts from the newest state of `main`. What needs track 4 waits for it: if it is not there, do the
  items that do not touch the transcript and leave the others out.
- **B** builds the engine side of messages and Stop and puts its buttons where the interface has them today. **A**, in track 4, moves
  them into the new Agents list. Neither waits for the other.
- Nothing else waits. If something you need is missing, do your next step first instead of standing still.

**How the chats stay out of each other's way:**

- At the start, and before each step, read the other chats' open pull requests: which files they change. Your title begins with your
  letter and step, for example "A1: Remove the OpenCode tabs".
- Outside the files of your row make the smallest change that works, and no renames, moves or reformatting.
- `native_chat.rs` and `native_chat_tab.rs` are touched by several chats. Put new code into new files beside them where you can.
- Never push to another chat's branch. A fault you find in its work goes as a sentence into your own pull request.
- Add your lines to `CHANGELOG.md` and `docs/TODO.md` in the last commit of a step only: those two collide most.

**Your steps**

- **Push early** and open the draft at once, so that the others see it.
- **Do not wait for a merge.** If your step before is not in `main`, and the next one needs it, start from its branch and make that
  branch the base of the new pull request. If the next step does not need it, start it separately. CI runs for any base. Say the order of
  merging at the top.
- If a track cannot be finished, finish what is whole, take the rest out, say what is missing and go on. One stuck point never stops
  the rest.
- **Keep the state in the pull request.** Its text has a list: done, running, next, with commits. If this session is cut off or
  summarised, or a new one takes over, read your letter's open pull requests first and go on from there.

## How to use subagents

- **Keep all places busy.** The owner expects up to four agents working at once in one chat; start as many as your session allows. While
  CI runs, the next step's reading, tests and independent parts go on.
- **You** split a step into parts that touch different files, hand them out, join the results, run CI and write the pull requests. Take a
  part yourself when a place is free. Two agents never change the same file at the same time.
- **Each building subagent has its own Git worktree and branch.** It gets a complete task: goal, start commit, files it may change,
  the track's text, the rules below, how to test. It commits there and never pushes. You merge its branch into the step's branch.
- `CHANGELOG.md`, `docs/TODO.md`, `docs/DESIGN.md` and `docs/NATIVE-AGENT.md` are changed **by you only**; subagents send you the text.
- **At most two builds at a time** on this machine, each worktree with its own target folder. Subagents run `fmt` and the tests of what
  they changed. The whole workspace is tested once per step, on the joined branch, by CI.
- **Review:** the one who wrote the code does not review it. When a step is joined, one fresh subagent reviews the whole diff of the
  step and returns all findings at once; the writer fixes them; the reviewer checks those fixes once. For tracks 5, 6, 7, 8 and
  21 a second reviewer looks only for lost data, anything run without the user's yes, and usage spent without asking. No endless loop.
- Check what a subagent reports before you rely on it: read the diff, see the test fail without the fix.
- Use high effort for engine, permission and review work, and a cheaper model for searching and lists where you can choose.
## How it works here

**Start.** This branch is `main` df4e874f with the pull requests #221, #222, #224 and #228 and their review fixes joined in, this
file and `cloud-notes/`. That joined state compiles on Windows; its **whole test suite has not run yet** on any system, and nobody has
reviewed its last commits (from f5a1c43f1 on). It is tested on the owner's PC at the same time and will reach `main` soon.

- Your branches start here. **The first commit of each new branch from here deletes `TASK.md` and `cloud-notes/`:** neither may reach
  `main` or a pull request's diff. Read them with `git show origin/cloud/next-work:TASK.md`.
- Merge `origin/main` in at the start of every step. If the joined state is in `main` by then, `main` counts where they differ. As long
  as it is not, your first pull request also shows those four: say so at its top.
- **Workflow mode** (`feat/workflows`, #231) is being finished by somebody else and will reach `main` too. Do not change
  `crates/agent/src/workflows*`, `crates/agent/tests/workflows.rs` or `docs/NATIVE-WORKFLOWS.md` before it is there. It also changes
  `subagents.rs`, `session.rs` and the Agents panel. Chat B and track 4 need it in their base: if it is not in `main` by then,
  merge `origin/feat/workflows` in and say so.
- Tracks that start from an older branch merge that in. All of them conflict with today's code. `CHANGELOG.md` conflicts always: keep
  the lines of both sides. After a merge check that nothing of either side was lost, not only that it compiles.
**Read** `AGENTS.md`, then `docs/DESIGN.md` for what you touch, `docs/NATIVE-AGENT.md` for native tabs, and the "Open" part of
`docs/TODO.md`.

**Layout.** `bins/claude-switch` is the app (Rust, its own drawing, no web view). `crates/agent` is the engine of native tabs,
`crates/core` the shared logic, `crates/stream` and `crates/claude-cli` read Claude Code, `crates/opencode` runs OpenCode.
Native tabs draw through `view/opencode` and `opencode_chat`, although the names say OpenCode. The widgets come from the
public repository `Kaan88/markdown-shared-rs`, pinned by commit. Read its `docs/CATALOGUE.md` at that commit before you write
input, menu, scroll, drag or dialog code. You cannot change the toolkit from here: name a gap in the pull request.

**Linux setup.** Install the packages of the `linux` job in `.github/workflows/ci.yml`, the fonts too: without them about 27
tests that measure text fail. Then:

- `ulimit -n $(ulimit -Hn)`: with 1,024 open files hundreds of tests fail or hang.
- Run tests with a disposable `HOME` and `XDG_CONFIG_HOME`, as the job does; keep `RUSTUP_HOME` and `CARGO_HOME`.
- Build the whole workspace once before single tests: some start the helper program `fake-mcp`.
- One or two tests refuse to work below `/tmp`: use another folder for the checkout.
- Checks: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`;
  `cargo clippy -p claude-switch --bins --locked -- -D warnings` (finds what only the tests use);
  `cargo test --workspace --locked -- --test-threads=4`.
- One test: `cargo test --locked -p claude-switch --bin claude-switch -- part_of_the_name`.
- Pictures without a window: the `shots` tests, with `CS_SHOT_DIR` set to a folder. Look at the pictures you make.

If the machine has too little disk, memory or time, run only `fmt` and what you can, push, and let CI do the rest. A build
without debug information (`CARGO_PROFILE_DEV_DEBUG=0` in your shell, not in the repository) needs much less space.

**CI.** A pull request starts `ci.yml` on Windows and Linux, about 45 minutes. macOS does not run on pull requests. Tracks 7
and 19 need it: start `ci.yml` by hand on your branch with `only_macos`. If you may not, say so in the report. Push joined work, not every
small commit: a new push cancels the run before it.
`workers-probe.yml` starts by itself when `crates/claude-cli` or `Cargo.lock` changes.

**Never start:** `release.yml`, `claude-code-withdrawn.yml`, `cli-compat.yml`, `compat-autofix.yml`, `opencode-compat.yml`. They publish, open issues or
use the owner's subscription. Push no tags.

**Generated, never edited by hand:** `THIRD-PARTY-NOTICES`, both lock files (the app's and `tools/screen-recorder/Cargo.lock`; a
new dependency of core or stream must update both).

## Rules for every track

- **Tests.** Every fix needs a test that fails without it: take the fix out once, see it fail, say so in the pull request.
  Tests use session files and events that Switch writes itself, not invented shapes. Never weaken, skip or simply rerun a
  test to get it green.
- **A failure that is not yours** needs proof: the same failure on `main`, or on your base. Known to fail at random on a busy
  machine: `step2_l11_opening_40mb_native_history_does_not_hold_window_thread`,
  `background_shell_keeps_identity_capture_and_read_ranges_across_reopen_file`,
  `handover_reads_only_a_preview_and_links_the_original_archive`,
  `the_output_of_a_command_is_bounded_and_keeps_its_start_and_end`,
  `undo_history_scroll_find_panel_and_cost_survive_model_change_and_reopen`,
  `a_file_left_out_again_after_it_fitted_is_said_again`, `randomised_native_tab_lifecycle`. Still read each failure: being on
  this list proves nothing.
- **CodeQL** raises "cleartext logging" for failure texts of `assert!` in tests that name a setting. Those are false. Do not
  rewrite a test for it and do not dismiss it: say it in the pull request.
- **The window's thread** never waits for a disk, a process or a server.
- **Data of the user** is never lost silently: drafts, chats, settings of another window. Nothing is deleted for good.
- **Keys** are never logged, shown or saved outside the key store. Every new text that can hold one goes through the masks.
- **What asks before it runs** goes on asking. `WINDOWS_AUTO_MODE_APPROVED` stays `false`.
- **Saved files** of older versions still open, and an older version is not broken by a new record.
- **Texts** in the app are short and plain, in the words Switch already uses.
- **The same thing exists once.** Look for the existing place before you write a second one; fix a cause, not each symptom.
- **Docs in the same pull request:** `CHANGELOG.md` under "Unreleased" (what a user notices), `docs/DESIGN.md` or
  `docs/NATIVE-AGENT.md`, and `docs/TODO.md`: move what is done to "Completed follow-ups" with what was not checked.
  Small leftovers do not go into the TODO (see `AGENTS.md`).
- **Other faults** you find: fix them only if your change makes them worse; else name them in the pull request.
- Commit in small steps with short plain messages: one line on what, a paragraph on why. Push early and often.

**Not your job:** merging, marking the pull request ready, releases, versions, tags, closing pull requests or issues, changing
another branch. Wait for no answers: decide, and write the decision under "Decided on the way" in the pull request.

**The end of a step**

1. The review described under "How to use subagents", its fixes, one check of them.
2. `git diff <base>...HEAD --stat` shows only this step's files; no `TASK.md`, no `cloud-notes/`.
3. CI is green on the newest commit. Red because of you: fix it.
4. The pull request's text: what changed and why; which tests failed before; the CI result with its commit; what was decided on the
   way; what is open; what nobody checked. Always: nobody has tried it in a running window on Windows.

**The end of the session:** one message with a table of all pull requests in the order of merging, each with its commit, CI and what is
open, and what the owner has to try or decide.

---
## 19. Faults and small things in native tabs

Item 1 is chat B's, the others chat D's. One commit or more each. Items 1 to 4 were met by the owner.

1. **The `/subagents` limit is lost when a chat is closed.** Set 10, close, open: it is 4. Only the command calls `set_subagent_limit`
   (`native_chat.rs`); every session starts at `DEFAULT_LIMIT` (`crates/agent/src/subagents.rs`). Save it with the chat and restore it
   before any subagent starts; add a setting for the default in new chats. An older version must still open the chat.
2. **With many tabs open the rightmost tab hides the toggles** at the right end of the tab strip, in a native tab. `tabs.rs` draws the
   strip; the cause is not known. Reproduce it offscreen with a full strip, at several widths and with every kind of tab active.
3. **ChatGPT's models stay in the picker after signing out,** with "Couldn't refresh models (ChatGPT)" (`sign_out` in
   `dialogs/settings/native_page.rs`, `native_chat_tab/model_refresh.rs`). While signed out: one line "Sign in to ChatGPT" in place of the
   models and the note, and no refresh. The endpoint stays in Settings, so signing in brings them back. A sign-in that cannot be read
   just now is not the same as none.
4. **A removed ChatGPT endpoint was there again later.** Seen once by the owner, not reproduced, cause unknown. Look at: Remove returns early
   when the saved key entry cannot be cleared (`REMOVE`, `remove_own_key`); a refused or older settings save, a second window or a model
   refresh that writes it back. Whatever you find: a Remove that fails says so, and one that worked is not undone by another writer.
5. **An automatic title can grow stale.** Rename the chat when its subject clearly changes, seldom and without a request of its own if
   that can be avoided. Never touch a title the user gave.
6. **Reopening a model can read history on the window's thread** (finding 12 of `cloud-notes/composer-review.md`, left open in #218). Measure it
   with a long chat first. If it stalls, move the reading to a worker without losing drafts, order or ownership of the file.
7. **macOS on `main`:** a test about links in the temporary folder failed on 2026-12-24. #218 may have fixed it. Run `only_macos` on your
   branch; fix what is still red.
## 2. Remove the OpenCode tabs

The owner: "no need. forget them and remove code." Built on `remove/opencode-tabs`; three reviews are in
`cloud-notes/opencode-removal-review-1.md` to `-3.md`.

- Merge this branch in. Eight files conflict. #217 already saves the pictures of unsent native messages and no longer
  loses every tab over one missing picture: keep that, and drop only the "opencode" arm.
- **Take the first-start notice out**, with its button. Old rows in `terminal-tabs.json` are skipped quietly. Reviews 1 and 2 list
  what goes, what must stay and what to watch: old rows are dropped while decoding, their missing pictures never stop the
  other tabs from loading, the file ends clean, and the side files of second windows are treated the same.
- Review 3, finding 2: "Review unfinished work…" lost its place in a native tab's menu, and a leftover answer then blocks
  "Restart to update". Put it back. Check whether a leftover whose card is gone should block at all.
- Bring back the deleted tests that protect shared code: attention (four), Cut with a failing clipboard, a chat tab cannot be
  split, session list selection, paste card metadata, the unified patch reader.
- Review 1: 3 and 7. Review 3: 3 (empty room in the list's controls). Leave 4, 5 (track 4) and 6 (track 18).
- **The converter goes too** (`crates/agent/examples/convert_opencode`), in a commit of its own. Chats converted earlier must still
  open. OpenCode stays as a writer of summaries and search answers, and for worker jobs. OpenCode's own data is not touched.
- Remove `opencode-compat.yml` with its recorder. Do not close issue #181: name it.
- Neutral names for `view/opencode` and `opencode_chat` are wanted later, once no other chat changes those files. Not now.

## 3. Native tabs look like Claude chats: rows and cards

The owner: apart from some design differences there is no reason for the two not to look the same. Plan and findings:
`cloud-notes/native-tabs-audit.md`. A native tab moves onto the Claude chat's rows and keeps its own message bar and permission
cards. **Settled by the owner:** the compact look goes; Claude's words on cards and buttons; one word each, Claude's, for
Rewind and Branch; native's own approval scopes stay and are worded in the same style.

1. `native/full-rows` in the audit: F1 to F5 and F7. Delete `view/ui/rows/compact.rs`. Keep what #209 brought: paths as links and
   a Task row that opens its subagent, also with the parent in full rows. File names on Read, Write and Edit rows become links too.
2. `native/cards`: F14, F24 to F27. A card shows the change or the arguments before one allows it.
3. `native/prompt-actions`: F20 to F23, and the small texts F29, F40, F45 to F48.
4. **Marks at the right edge** (`view/ui/jump_lines.rs`), in both kinds of chat: pointing at a mark grows it smoothly and its
   neighbours a little, unless reduced motion is set; a small card beside it shows the first lines of the message and
   that it has pictures. No flicker when marks are 6 px apart.
5. A last sweep for texts that still say OpenCode in a native tab.

Pictures in light and dark, normal and narrow, beside the same scene in a Claude chat: compare them. Claude chats must not change
where nobody asked for it.

## 4. Native tabs look like Claude chats: one decoder, Details pages, agents list

Same audit file.

1. `native/one-decoder`: F10 to F12, F15 to F17, F19. The open tab's items come from the reader Claude chats use
   (`crates/core/src/transcript.rs`), with the running turn laid over it. The proof is that `item`, `running_steps` and `todo_items` in
   `native_chat.rs` are gone. Measure reading the file against feeding the same functions from memory, and say which you took. The
   end of `cloud-notes/links-review-2.md` says what that decoder must read. The owner wants a clock on a running command, in both
   kinds of chat.
2. `native/details-pages`: F18, F32 to F37. Context and MCP stay native's own and also come into Claude chats (the owner: yes).
3. **One Agents list per chat, native and Claude, holds subagents and worker jobs.** A row opens the same view for both: task,
   steps, live output, result, Stop. The side panel shows the whole block of facts the Workers tab has today: name, job id,
   worker, model, effort, folder, state, running time, last tool, process, and Cancel, which asks first; a row that does not apply is
   left out. Move the drawing code, do not write it again. Then remove the Workers tab (`workers_tab.rs`), its strip tab and
   `--demo-workers`. Keep the log reader, the scan of the bridge's folder, `worker_calls.rs`, the check of the owner before Stop and
   Settings › Workers. The usage numbers and findings of track 11 (#221) move with it.
4. Two faults here: a finished worker keeps "Restart to update" blocked, since a hidden tab does not look again; jobs of a
   bridge allowed only by a native tab's `/mcp allow` with a state folder of its own are not found.

## 5. Subagents, messages and steering

1. **With no free place a subagent is refused at once** and starts nothing, in the foreground, in the background and on a resume:
   "Not started: 8 of 8 subagents are running. Wait for one to end, then call Task again.", with the names of the running ones.
   Today the call says it runs and waits in a queue (`crates/agent/src/subagents.rs`, `start`, `drive`). Take the place in
   `start`, under the same lock, so that several calls in one reply cannot overbook; the first ones start. Free it on every way
   out: refused, stopped before the start, panic, end. Lowering the limit stops nobody. Remove the queue
   for the Task tool only: the agents of a workflow (#231) take the same places and must go on waiting for one. Say the limit in the
   Task tool's description and in `docs/NATIVE-AGENT.md`.
2. **Stop one running subagent,** by the user in its row and by the parent (today `KillShell` refuses it). The parent is told once.
3. **A message to a running subagent,** from the user (a box under the opened subagent) and from the parent. It is read after the
   current step, exactly once, or the sender is told that the subagent had ended. For worker jobs a box only where the job can take
   a message; if the way from Switch to the bridge is not clear from this repository, leave it out and say so.
4. **Send without stopping.** On a waiting message, before "Stop and send now": the running command moves to the background, as one
   that reaches its timeout does; the model gets that as the call's result, reads the message in the next step and is told when
   the command ends. The same for a subagent the turn waits for. A call that cannot move keeps running and the button says that
   the message waits for it. "Stop and send now" says what it will end.
   A message behind a waiting goal is fixed (#218): keep it so.
5. **A message from one open tab to another.** The receiver shows who sent it, and an idle tab wakes. Ask the user the first time
   for each pair of tabs. Such a message is never the user's approval of anything. Two tabs must not wake each other
   without end: set a limit and say so in the chat. A closed or sleeping tab gives a clear answer.
6. **A shell command from the message box** (`!`), through the same permission and sandbox path as the agent's commands.

2 to 5 go into the seeded random test (`native_chat_tab/random_tests.rs`), each with a deliberate fault that it catches.

7. **Fast versions of the GPT models for subagents, with the ChatGPT sign-in.** Switch sends no service tier today. Find out from Codex's
   public source and the signed-in model list which models have one, how a request asks for it and what it costs of the plan. Offer it
   only where the account has it: its own entry in the Task tool's models, named as fast and with what is known of the extra cost. The
   agent takes it only when the user or an agent file asks for it. The subagent's card shows that it ran fast, also after a restart
   and a resume. Test: its requests carry the tier; the tab's own and other endpoints' stay as they are. If it cannot be found out
   without an account, build nothing on a guess and say what the owner has to look up.
## 6. Plan mode

The agent reads and plans and changes nothing. It shows the plan and starts only once the user accepts it. **The plan is a document
both can edit:** the user in the window; the agent in place, part by part, without writing it anew, and it sees the user's edits.

- "Changes nothing" is enforced in the engine for every tool, subagents and MCP included, not asked for in the prompt. Build it as
  one more `NativeMode` beside Ask, Edits, Open and Sandbox, through `rules.rs` and `approval.rs`.
- Accepting names the mode to go on in. Reject with a reason goes back to the agent. The plan survives a restart, a compaction, a
  model change and an undo.
- Use the Claude chat's plan card and its words where they fit.
- Start the pull request with a design of one page: states, file record, what an older version shows. Then build it.
- Say in the report that no real model has been tried.

## 7. Better sandbox and the site list

`feat/net-allowlist` contains `feat/better-sandbox` only up to 33984f99: the two newest commits of the sandbox (73d4b171, 0711ff34)
are missing there. Start from `feat/better-sandbox`, merge today's code in, get it green and commit. Then merge
`feat/net-allowlist` in and take the rest.

- Merge with today's code by hand in `native_chat.rs`, `approval.rs`, `session.rs` and `config/native_agent.rs`. #212 changed the
  same files: links, saved rules, protected names. Where two checks meet, the stricter one holds.
- The last review of `feat/better-sandbox` was answered in its commits f8c780f2 to 0711ff34, and **nobody has checked those answers.** Check by test, on
  Linux here and on macOS through CI, that:
  - no command can move a project, a worktree or a folder between two projects away, so that rules that go by path no longer fit;
  - a delete runs without a question only if everything it deletes is known to lie inside the writable folders;
  - a card approves only the repositories it names, and keeps its warning when a rule changes while it waits;
  - the tests `sandbox_git` and `planted_git` really run on both systems.
- `sandbox/top.rs` (files directly in the project folder on Linux) has never been reviewed as a whole: do it line by line.
- The site list: commands reach only listed hosts through a proxy on 127.0.0.1, on macOS, and on Windows once unlocked. Check: IP
  addresses, names that lead to local or private addresses, redirects, other ports, bad entries by the user, and that waiting
  threads end. "Allow all network" stays the full bypass. A site the user added never opens more than its name.
- Windows: `WINDOWS_AUTO_MODE_APPROVED` stays `false`. `walk_nested` still does not enter protected folders: fix it with a test, but
  unlock nothing. The suite in the test VM is the owner's.

This repository is public. In the pull request say what is protected and tested; do not write a recipe for a way around that is
open in `main` or a release. Tell the owner in your final message instead.

## 8. Reviewed mode, the phase that only logs

The sandbox comes first and a model decides only about what has to leave it. This phase decides nothing: where a card is shown,
the reviewer is asked in the background and its answer is kept beside what the user chose.

- Off by default, one setting that names the model and says what the reviewer is sent. Limits on number, length and time. No keys. No
  waiting for it: the card appears at once.
- The record stays on the PC, is bounded, and one page shows how often both agreed and where not.
- The command is data, never an instruction to the reviewer. Write down in the pull request what the next phase needs: one command at
  a time, a reason to the agent when blocked, a card after 3 blocks in a row or 20 in all.

## 13. Brave search, and models without pictures

1. **`feat/brave-search`.** SearXNG first; Brave when it fails or finds nothing; `WebResearch` searches and reads in one step. Decided by the
   owner: `WebResearch` has its own "Always allow"; an allowed `WebSearch` may fall back to Brave without asking; **mark ordinary
   `WebSearch` results as text from strangers too** (not built yet). A key removed in Settings no longer serves an open chat. Limit
   the output; on 429 say so and go back. Merge notes: the live change of settings must carry the new switch and rebuild
   `WebResearch`, and every provider's key is masked.
2. **#186.** Which models take no pictures, read from the endpoint: such a picture is stopped before it is sent, with a clear text,
   also from the Read tool inside a subagent. Six files conflict, some of it was since done by #194: keep only what is missing.
   An endpoint that says nothing is treated as before.

## 14. Settings, layout A

Picked by the owner. The pictures in `cloud-notes/settings/` are the agreement: A1 general, A2 handovers, A3 and A4 models, A5
permissions, A6 tools, A7 search, A8 and A9 narrow, A10 a Claude tab's page.

- First an inventory in the pull request: every setting of today, its page then and now. **No setting may get lost, change its value or
  its default.** A test walks through all of them.
- Each heading says what the setting applies to: Claude tabs, native tabs, both. The page "OpenCode" in the pictures goes with the tabs;
  what is left of it (OpenCode as a writer) moves to Handovers and Workers.
- Correct wrong texts on the way: "Sandbox" is the mode's name, not "Auto mode"; what is asked before it runs depends on the mode.
- Opening a page from elsewhere, the keyboard, screen sizes down to the smallest window, Peek, another window's change while a page is
  open. Pictures of every page in light and dark, beside A1 to A10.

## 15. Mockups for three redesigns

Pictures for the owner to choose from. **No change to the app's behaviour:** draw them offscreen with the app's own painter and made-up
data, in light and dark, normal and narrow, two proposals each, with a paragraph on what each is good and bad at. Put them in
`docs/mockups/` with one page that shows them. This pull request is for looking at and is not to be merged.

1. **New session,** the one way in for every kind of session. Today a Claude session has the dialog, native and Codex tabs have ways of
   their own, and the main menu has separate entries. One dialog: kind, folder with recent ones and a search, account or model,
   mode, worktree, options only where they apply; what a native choice shows without an endpoint.
2. **Review handover.** Today the place to go on is spread over three controls in the footer. One "Continue in" choice with the same
   picker as New session, one main button. Keep: name, preview, delete the original only once the new session exists, the
   same tab.
3. **Plain terminal tabs** apart from sessions, with a choice of shell (PowerShell 7, Windows PowerShell, Command Prompt, Git Bash, each
   WSL distribution; elsewhere the installed shells), a default, a folder, and a tab name that says which shell it is.

## 16. Thorough review of what was merged fast

Read-only at first. Best done by a model other than the one that wrote the code (Claude wrote it).

- What: #205 (no stop after 40 steps), #207 (small faults, one line of waiting messages), #209 (links, subagent rows; its first reviews are
  `cloud-notes/links-review-1.md` and `-2.md`, one fix round followed), and the merge commits of #217; then #210, #212 and #214 where they
  meet the others. After them #218, #221, #222, #223, #224, #225 and #228 where they meet: they had one round each and were joined quickly.
- Look for: a message lost, sent twice, out of order or to another model; something run without the user's yes; Undo that touches the
  user's own work; a tab that hangs or does not wake; keys in a file or a log; damage to files that are not UTF-8.
- For each finding: file and line, the exact sequence, how likely, the smallest fix, and "proved" (a test you ran) or "suspected".
- Then fix the proven ones that lose, leak, damage or hang, each with its test. The others go into the pull request, not into the TODO.
  Use all places for it at once, each reader on a different part. Fix nothing in a file another chat is rewriting: tell it in your pull request.

## 17. Memory round

`docs/OPENCODE-BORROW.md`: B, H, E, D, I, G, K, J, F, L and N are left. Look at each again first, since the files have changed. One
commit each, best effect first.

- Measure before and after with the harness (`memory_harness`, the `memory` job of `ci.yml` started by hand with `before`; or here in the release
  profile). A change that saves nothing you can measure is taken out again and its result noted there.
- F changes the file format: older files open, and an older version is not broken.
- The numbers against OpenCode on Windows need the owner's PC.

## 20. Dependency updates

#229 (`softprops/action-gh-release`) fails on Windows, #230 (ten Rust packages) on both systems and in the probe. Find out why. Known
trap: `tools/screen-recorder/Cargo.lock` must be updated with the app's. Take the updates into D's first pull request, one commit per group;
leave out, with the reason, one that needs more than small changes. #229 changes only `release.yml`, which cannot be tried here: read
the action's notes on what changed, and say that the next release is its first test. Do not close the two pull requests.

## 21. Remove Git worktrees in Housekeeping

They are only listed today; removal was cut after two reviews. Build it only with all of their conditions: the folder is held, and its
identity, HEAD, registration, lock, merged and pushed state and any unfinished operation are checked again right before the move; a
rest period, since an agent in the repository's root can work in a worktree by path; commits that only the worktree's own reflog
knows keep it; files Git ignores are counted and named in the question; no repository inside it, below `target` neither. Not knowing
means keep. Everything goes through the Recycle Bin with the checks #224 added. If one condition cannot be met, leave the removal
out and say why. The owner still has to move one real worktree by hand on Windows before this is merged.
