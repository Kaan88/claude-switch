# Cloud work for Claude Switch

You are an unattended session. The text that started you names **one track or several** from the table below. Do every
point of the tracks named, and nothing of another track. If none is named, do track 1. With several: one after the other in the
order given, each on a branch and in a pull request of its own, green before the next one begins.

**Goal:** one DRAFT pull request to `main` for your track, with CI green on its newest commit.

This file stands alone: you have no other history. `cloud-notes/` holds review reports and pictures that are not in the
repository otherwise. Notes made before 2026-12-24 give line numbers of older commits: search for the function instead.
Statements in notes are findings, not facts. **Check each against the code first.** If one is wrong or already fixed, say
so with the proof and go on.

## The tracks

| # | Track | Needs first | Starts from |
|---|---|---|---|
| 1 | Faults in native tabs | - | this branch |
| 2 | Remove the OpenCode tabs | 1 is better in main first | `remove/opencode-tabs` (#211) |
| 3 | Native tabs look like Claude chats: rows and cards | 2 | new |
| 4 | Native tabs look like Claude chats: one decoder, Details pages, agents list | 3 | new |
| 5 | Subagents, messages and steering | 1; 4 for its side panel parts | new |
| 6 | Plan mode | 5 | new |
| 7 | Better sandbox and the site list | 1 is better in main first | `feat/better-sandbox` (0711ff34), then `feat/net-allowlist` (06790112) |
| 8 | Reviewed mode, the phase that only logs | 7 | new |
| 9 | Claude tabs: handovers that land, and other accounts | - | `fix/handover-lands` (#215), then `fix/accounts-just-work` |
| 10 | Claude Code 2.1.332 to 2.1.353 | - | `feat/claude-code-catchup` |
| 11 | What work costs: usage facts | - | `feat/usage-facts` |
| 12 | Housekeeping and duplicates | - | `fix/housekeeping` (#208) |
| 13 | Brave search, and models without pictures | - | `feat/brave-search`, `fix/gateway-vision` (#186) |
| 14 | Settings, layout A | 2 | new |
| 15 | Mockups for four redesigns | - | new, no change to the app |
| 16 | Thorough review of what was merged fast | - | this branch |
| 17 | Memory round | 4 | new |
| 18 | Phone view | put off by the owner: only when your start text names it | `claude/optimistic-pascal-ue5mzj` (#213) |

"Needs first": look at `main`. If that work is not there but has an open pull request with green CI, start from its branch
and say so at the top of your pull request. If there is neither, stop, and report that the track is not ready.

## How it works here

**Start.** This branch is `main` eeb54692 (with pull request #217, "m7", b867a7eb, merged), this file and `cloud-notes/`. #217 passed
CI on Windows and Linux on that commit. Work on a branch of your own that starts at the commit your start text names. Merge
`origin/main` in first. If your track starts from an older branch, merge that in too: every one of them conflicts with today's
code in one to eight files. `CHANGELOG.md` conflicts always: keep the lines of both sides. After a merge check that nothing
of either side was lost, not only that it compiles.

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

**CI.** A pull request starts `ci.yml` on Windows and Linux, about 45 minutes. macOS does not run on pull requests. Tracks 1
and 7 need it: start `ci.yml` by hand on your branch with `only_macos`. If you may not, say so in the report.
`workers-probe.yml` starts by itself when `crates/claude-cli` or `Cargo.lock` changes.

**Never start:** `release.yml`, `claude-code-withdrawn.yml`, `cli-compat.yml`, `opencode-compat.yml`. They publish, open issues or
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

**The end of a track**

1. One strict review of your own whole diff, as a reviewer who wants to find faults. Fix them, check those fixes once, stop.
2. Last commit: delete `TASK.md` and `cloud-notes/`. Neither may reach `main`.
3. Wait for CI on that commit. Red because of you: fix it and delete nothing else.
4. Final message and pull request text: what changed and why; which tests failed before; the CI result with its commit; what
   is open; what nobody checked. Always: nobody has tried it in a running window on Windows.

If the track is too large for one session, finish the parts in the order given. The pull request must be whole and green
after each part. Say where you stopped.

---

## 1. Faults in native tabs

In this order, one commit or more each.

1. **A test depends on the length of the temp folder.**
   `paths_in_a_native_tab_are_links_under_the_same_rules_as_a_claude_chat` (`view/opencode/tests/native_work.rs`) fails where
   the temp folder is long, as in `tools/test-release-workspace.ps1` on the owner's PC. The opened row shows 180 characters
   of a line (`native_chat.rs`, `take(180)`), so the folder loses its closing separator and the test looks for a name
   that is not there. Commit b867a7eb calls it a race: that is wrong, take its wait back. Give the Read's output a folder
   named relative to `work`, and show that the test passes with a temp folder of 120 characters and still fails without the links.
2. **macOS, `main` is red:** `a_folder_that_is_no_longer_allowed_while_a_tool_writes_is_not_written_to` (`tools/write.rs`). A write
   into a folder the user allowed is refused with "now leads outside the working folder". Probable cause: allowed folders are
   compared as written, and the temp folder of macOS lies behind the link `/var` to `/private/var`. The same test in
   `crates/agent/tests/ask_less.rs` (`private_and_protected_paths_by_dotdot_case_env_tilde_and_symlink`) failed there before.
   A user meets it with any allowed folder behind a link. Compare both sides resolved, and keep refusing a link that
   changed after it was allowed. Show it on Linux with a linked folder; then run macOS.
3. **A chat looks frozen while a model or effort change waits.** To see it: pick another effort while subagents run. Until
   all of them end, finished background work does not wake the chat, and the bar "Model switch waiting" is hidden while an MCP
   or worker call runs. Causes, read in the code: `waiting_for_children` in `native_chat.rs` has
   `&& !self.meter.has_running_calls()`; `State::suspended` in `crates/agent/src/session.rs` refuses every wake while
   `switching` is set, and `wake_now` throws the reason away. To do: (a) show the bar whenever a change waits, with its Cancel;
   (b) a change on the same endpoint does not stop finished work from waking the chat: the wake runs on the old model
   and the change follows; (c) keep the last reason a wake was refused, with the number of waiting reports, and show it
   while reports wait. Extend `model_switch_waiting_for_child_shows_bar_and_cancels` with two workers of which one still runs: the
   bar shows, and the finished one's report arrives exactly once.
4. **A command that ran and gave a code other than 0 is shown as failed.** Show a neutral "Exit code N": no red, no failed
   mark, in the row, in a folded group and in what the phone page is given. Red stays for a command that could not start, timed
   out, was stopped, was refused or was blocked by the sandbox, and for every other tool. What the model gets stays the same
   byte for byte. `tools/bash.rs` makes the result, `native_chat.rs` turns `is_error` into failed. Carry the code as data
   beside the result; never read it from the text, since a command can print "Exit code 1". Older chats have no such data
   and stay as they are. An earlier attempt that guessed what a code means (#216) was closed: do not repeat it.
5. **The findings of the composer review:** `cloud-notes/composer-review.md`. 1 and 2 are fixed in #217: confirm it. Check 3 to
   6 and fix what is still there: 3 and 5 lose work, 6 lowers a correct context window for good. Then 7 to 17 where
   the cause is sure and the fix small; list the others with the reason.
6. **The findings of the Undo review:** `cloud-notes/undo-review.md`, 1 to 5. 1 and 3 belong together. The minor ones only if they
   come with it.
7. **An Undo card stays armed** when a subagent is opened from the Agents panel: its keys still undo the parent's messages and
   files. The panel takes the press before the card is closed (`view/opencode/mod.rs`).
8. **A long subagent title leaves only Reject on its permission card** (`view/opencode/asks/draw.rs`): the badge counts as read
   only if the whole title fits on one line. Wrap the title.
9. **Handovers and searches written by OpenCode leave a session behind each time.** `compact_runner.rs` uses `--archived`, which only
   hides it. Take the session id from the run's output and delete the session after the answer, and after a failure, a
   timeout and a cancel. At the start remove leftovers older than a day, but only sessions Switch made: its title and its
   `cs-` agent. There is no OpenCode here: test with the fake.
10. **A summary of a native chat loses IDs, branches and commits.** Let Switch add them itself after the writer's text, from its
    own records: running commands and subagents with IDs, and the worktrees, branches and commits last used. Mask as elsewhere.
    What an outside writer is sent must not change.
11. **A notification of a native tab always says "Waiting for you".** Say what happened, from the tab's status: the question, the
    command that needs approval, the error, or the first words of the answer without Markdown, one or two lines; and how much
    still runs. Mask keys. Add a setting that hides the text. `attention.rs`, `attention_tick`.
12. **Ctrl+K and Ctrl+N do nothing in a chat tab**, though the main menu shows Ctrl+K (`app.rs`, `termkeys::shortcut`). In a chat view
    Ctrl+K opens the palette and Ctrl+N New session, unless the message box uses the key. In a real terminal, and in the
    terminal drawer while it has the keyboard, Ctrl+K stays the program's and the menu shows Ctrl+Shift+K.
13. Two tests on `main` that fail at random because they do not wait for what they check:
    `model_switch_via_composer_succeeds_while_background_mcp_call_runs_...` (macOS; the wait must include `meter.jobs`) and
    `undo_history_scroll_find_panel_and_cost_survive_model_change_and_reopen` (waits for the cost, not for the end of the turn).
14. **Signing in to ChatGPT with another account or workspace is refused.** OpenAI's page says "This app is only available to members
    of its workspace. Sign in with an account in that workspace or ask the app owner for access." Code: `sign_in` and `sign_out` in
    `dialogs/settings/native_page.rs`, `chatgpt_login.rs`, `crates/agent/src/chatgpt.rs`.
    - Sure, read in the code: "Sign in again" sends the saved `client_id`, which OpenAI binds to one user and workspace, so any other
      account is refused. OpenCode had the same fault (anomalyco/opencode, issue 56298, fixed by its #64945).
    - **Not explained:** the owner met it after pressing Sign out first. The saved sign-in was really gone, so the next request should
      have carried `dynamic_agent_client`. Guesses: a browser page opened before the sign-out was used; OpenAI's page took another
      workspace; the `ext_agent_host_id`, which stays the same, still leads to the old registration. Show by test which `client_id` goes
      out after a sign-out, a failed sign-in and a restart. Do not present a guess as the cause.
    - Build it as OpenAI's guide says (https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions): keep the
      registration of each account apart; offer "Sign in again" for the same account and "Use another account", which registers anew;
      replace the working sign-in only once the new one is complete and checked. Sign out ends the session at OpenAI before the
      tokens go, and says so if that is not confirmed. Two endpoints with two accounts do not touch each other.
    - The refusal stays on OpenAI's page and Switch only waits: while it waits, say what to do about this message, with a Cancel.
    - No real account here: say in the pull request that the owner has to try it with two accounts.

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
- Last, in its own commit without any change of behaviour: neutral names for `view/opencode` and `opencode_chat`.
  Skip this if another open pull request still changes those files, and say so.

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
   Settings › Workers. If track 11 is open or merged, its numbers move with it.
4. Two faults here: a finished worker keeps "Restart to update" blocked, since a hidden tab does not look again; jobs of a
   bridge allowed only by a native tab's `/mcp allow` with a state folder of its own are not found.

## 5. Subagents, messages and steering

1. **With no free place a subagent is refused at once** and starts nothing, in the foreground, in the background and on a resume:
   "Not started: 8 of 8 subagents are running. Wait for one to end, then call Task again.", with the names of the running ones.
   Today the call says it runs and waits in a queue (`crates/agent/src/subagents.rs`, `start`, `drive`). Take the place in
   `start`, under the same lock, so that several calls in one reply cannot overbook; the first ones start. Free it on every way
   out: refused, stopped before the start, panic, end. Lowering the limit stops nobody. Remove the queue. Say the limit in the
   Task tool's description and in `docs/NATIVE-AGENT.md`.
2. **Stop one running subagent,** by the user in its row and by the parent (today `KillShell` refuses it). The parent is told once.
3. **A message to a running subagent,** from the user (a box under the opened subagent) and from the parent. It is read after the
   current step, exactly once, or the sender is told that the subagent had ended. For worker jobs a box only where the job can take
   a message; if the way from Switch to the bridge is not clear from this repository, leave it out and say so.
4. **Send without stopping.** On a waiting message, before "Stop and send now": the running command moves to the background, as one
   that reaches its timeout does; the model gets that as the call's result, reads the message in the next step and is told when
   the command ends. The same for a subagent the turn waits for. A call that cannot move keeps running and the button says that
   the message waits for it. "Stop and send now" says what it will end.
   **Given to track 1 as its item 15 (pull request #218). In track 5 do not build it: check that #218 has it, and only if it is missing
   there fix it here.**
   **The bug (the owner, m7 b867a7eb, 2026-12-24): a message never goes in while a goal waits to start.** Seen: "Working… 6m 26s",
   2 agents running, "Goal · 0 of 5", and the message under it says "Goes in once the goal has started." for as long as the turn runs.
   To see it: set a goal while a turn runs, then send a message. Read in the code, not reproduced:
   - An ordinary message joins the running turn at its next step. One sent after a goal that has not started is held in the tab's
     `line` instead (`turn_of`, `goal_first`, `AFTER_GOAL` in `native_chat.rs`, new with b8daa310), so it cannot steer the turn.
   - The goal starts only when the session is at rest (`advance_goal`). At the end of a turn, finished background work starts the next
     turn at once (`Next::News` at the end of the loop in `session.rs`), before the goal gets its place. Agents that keep reporting can
     put off goal and message again and again.
   To do: a message sent during a running turn goes into that turn, also when a goal waits; the goal starts at the first end of a turn,
   ahead of a turn made only for background news, which it takes along. Keep what b8daa310 was for: with no turn running, goal and
   message go in the order they were sent, and nothing is sent twice. `a_goal_and_a_message_go_in_the_order_they_were_sent` and
   `a_message_behind_a_goal_is_held_when_the_turn_fails` fix today's rule for a running turn: change them on purpose and say so. New
   tests: the message reaches the running turn; the goal starts although two agents report one after the other.
5. **A message from one open tab to another.** The receiver shows who sent it, and an idle tab wakes. Ask the user the first time
   for each pair of tabs. Such a message is never the user's approval of anything. Two tabs must not wake each other
   without end: set a limit and say so in the chat. A closed or sleeping tab gives a clear answer.
6. **A shell command from the message box** (`!`), through the same permission and sandbox path as the agent's commands.

2 to 5 go into the seeded random test (`native_chat_tab/random_tests.rs`), each with a deliberate fault that it catches.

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

## 9. Claude tabs: handovers that land, and other accounts

1. **#215.** Reviews: `cloud-notes/handover-review-1.md` (18 points) and `-2.md` (5 small ones). They disagree: check N1 to N4 of the
   first yourself, and whether each fault is new or on `main` too. A fix round has already failed its check once, so **look for the
   common causes before you change anything** and write them into the pull request: a filter for credentials that has special cases
   before the general rule; a user's instruction that is no prompt in the reader; a note and a summary that do not know which part
   of the chat they belong to. Then N5 to N14, and the others where the fix is small. #214 is in `main` since: it cures the random
   key test named in the second report.
2. **`fix/accounts-just-work`**, after that: `cloud-notes/accounts-after-handover.md` names three places that Git does not show. Then:
   the user picked an account, so no question, a copy with Undo; a tab whose account is out of usage; an original is deleted only if
   its copy is proven whole.
3. Leave alone what to do when a plain shell signs the main account in as someone else: the owner has not decided.

## 10. Claude Code 2.1.332 to 2.1.353

`feat/claude-code-catchup`: "Run anyway?" cards, Code Mode sessions, `rules` for further accounts, `/changelog`, asking Claude Code
itself before saying it waits. Merge today's code in, review the branch as if it were someone else's, finish it.

- Three recordings of real screens are missing and cannot be made here. Where a reader rests on a guess, it must fall back to "answer
  it in the terminal". List what each recording has to show, ready to run on the owner's PC (`tools/screen-recorder/README.md`).
- "Claude Code's own point" and the names behind `sonnet` and `haiku` are also changed by track 9: leave them there.
- One more fault of Claude chats: the question card stalls on an answer of your own on one page of a form when only the screen shows
  the question (`view/chat/question/screens.rs`, `question.rs`; the recorded screen is `ask340_form_page2.ansi`).

## 11. What work costs: usage facts

`feat/usage-facts`, with `cloud-notes/spending-ideas.md` (ideas 1, 3, 4 and 6; 2 is track 9; 5 belongs to another repository). Merge
today's code in. Several commits say "unfinished, untested": treat all of it as unreviewed.

- The numbers decide: a job, its session and its branch apart; each response counted once; a session that is reused, replayed, cut
  or reset. Wrong or incomplete numbers are said to be so, never guessed.
- A list of findings without open points never says that a change may be merged.
- Suggestions only: nothing is started, switched or asked of a server. A reading that is old says so.

## 12. Housekeeping and duplicates

#208. Its scope was cut after two reviews: Git worktrees are listed only, build folders can be removed on Windows only, notes and empty
former worktrees everywhere, everything through the Recycle Bin. Keep that scope.

- Merge today's code in. Review the whole branch afresh for one question: can anything be lost that exists nowhere else? Not
  knowing means keep.
- The checks before a move are made again right before it. A move that cannot use the Recycle Bin does not happen.
- "Clean up duplicates": copies differ in `requestSessionId`, `promptId`, `slug`, `forkedFrom` and `turnAttributionKey`; a row that
  cannot be ticked says why.
- "Open a copy, then delete the original" is repaired in track 9. If that is not in `main`, do not build it twice.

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

## 15. Mockups for four redesigns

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
4. **Workflows** in a native tab: a script with phases whose agents run outside the chat; a panel with progress, cost so far, pause, stop
   and resume, an estimate and a hard limit before the start. Add a plan for the measurement that comes before any building: one
   real task in a single chat, with subagents and as a workflow, with what to record. Low usage is a requirement.

## 16. Thorough review of what was merged fast

Read-only at first. Best done by a model other than the one that wrote the code (Claude wrote it).

- What: #205 (no stop after 40 steps), #207 (small faults, one line of waiting messages), #209 (links, subagent rows; its first reviews are
  `cloud-notes/links-review-1.md` and `-2.md`, one fix round followed), and the merge commits of #217; then #210, #212 and #214 where they
  meet the others.
- Look for: a message lost, sent twice, out of order or to another model; something run without the user's yes; Undo that touches the
  user's own work; a tab that hangs or does not wake; keys in a file or a log; damage to files that are not UTF-8.
- For each finding: file and line, the exact sequence, how likely, the smallest fix, and "proved" (a test you ran) or "suspected".
- Then fix the proven ones that lose, leak, damage or hang, each with its test. The others go into the pull request, not into the TODO.
  If nothing has to be fixed, open no pull request: report only.

## 17. Memory round

`docs/OPENCODE-BORROW.md`: B, H, E, D, I, G, K, J, F, L and N are left. Look at each again first, since the files have changed. One
commit each, best effect first.

- Measure before and after with the harness (`memory_harness`, the `memory` job of `ci.yml` started by hand with `before`; or here in the release
  profile). A change that saves nothing you can measure is taken out again and its result noted there.
- F changes the file format: older files open, and an older version is not broken.
- The numbers against OpenCode on Windows need the owner's PC.

## 18. Phone view

Put off by the owner ("defer this feature"). **Only when your start text names track 18.** Off by default, read only.

1. #213, 28d0d07c. `cloud-notes/phone-one-reader.md` gives the rules, `cloud-notes/phone-review.md` the three faults they answer. The branch says that it
   follows those rules, but nobody has checked it. Check it with two real app states on one file, then merge today's code in.
2. A setting, off by default: Cloudflare decides who gets in. Switch then trusts the owner's Access rules and drops its own check of
   the sign-in, so it also works where a rule lets an address in without one. The page says plainly what that means; the listener stays on
   127.0.0.1 only, and the check of the Host stays.
3. The page shows a native tab's folder (it reads `tab.cwd`, native tabs use `tab.folder`).

Later stages (sending, approving) are not part of this.
