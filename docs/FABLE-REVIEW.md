# Waiting for a Fable review

Work that no Fable review has read in its final form, for a later review round (owner,
2026-11-30). Each entry names the commits to read and what to look at first. When Fable has
reviewed an entry and its findings are fixed, move it to "Done" with the date and the commit.

## In 0.1.9 (released 2026-11-29)

- **Chat redesign (0.1.5)**: never reviewed by Fable; see TODO.md, "Review later: the Chat
  redesign".
- **Search** (`fix/search-019`, merged in 0.1.9): reviewed and fixed by Opus only (b8199cd, 442e18d,
  4e1b088). Look at `list/search.rs` word rules (`bare_word`, literal words, plural acronyms,
  spaced filters), `field_chips.rs`, core `fulltext.rs` folding.
- **Goal, last round** (76da506): background work held (moved commands, PowerShell, workflows,
  `async_launched` agents), self-started turns as deliveries, `rest_end`. Fable wrote it; no second
  review.
- **Blocked list, last round** (14dcaa5): footer reader, tab row, other tabs, Ctrl+C footer,
  unknown-footer hold, generator of 7,392 layouts. Fable wrote it; no second review. The layouts
  are derived from the binary, not recorded.
- **Handover pin** (0cb74b9 by Sonnet, b6f0588 by Fable): no second review of b6f0588; "ghost pin"
  left open.
- **Chat after a cut-off call, last round** (88def94): fixed by the Fable reviewer itself; not
  re-reviewed; its new tests were not checked to fail without the fixes.
- **Account folders, last round** (caa0198): `behind` carried forward, three-way merge of a behind
  account, BOM `.claude.json`. Fable wrote it; no second review.
- **Handover, last round** (b6b05b8): "Handover waiting" bar, one handover at a time, stricter
  empty summary, partial-record holds, pause of the gate's echo deadlines. Fable wrote it; no
  second review. The 0.1.9 defect "in-place handover stops with `/clear` typed" points here.
- **Crash safety, last round** (f850d90): bounded offer (`resume_tabs_offer.rs`), M2 exit carry,
  window locks for `.unopened`, `hold_lock`. Fable wrote it; no second review.
- **The 0.1.9 merges** (a5a2130 to 2a468ce, by Sonnet): hand merges in `submission.rs`
  (`follow_owned`, echo waits), the two background trackers kept side by side (`start` and
  `start_tolerant`), `link_continuation`'s `move_pin` flag, goal pastes exempt from the
  hold-while-blocked rule. Never reviewed.

## After 0.1.9 (owner's TODO items, built by Sonnet and GPT-6.2 Sol)

Entries are added here as each branch lands.

- **Handover review (`astra/handover`, Astra).** Read `view/chat/input.rs::chat_input_tick`
  first: the submission gate advances *before* the in-place job. Then read `exact_clear`,
  `follow_owned`, `in_place_step`, and `compact_open.rs::finish_launched_handovers`. The
  focused regression is `a_clear_typed_and_held_for_good_is_taken_back_not_left_on_the_input`:
  it checks the bytes for Enter and Ctrl+U and uses the actual Chat layout switch. For a
  shell that starts but writes no transcript, see `delete/tests.rs` (the original stays
  pinned). The in-place `Real` fixture uses real tab identity and transcript code with simulated
  writes. `ready_tests` uses recorded screens and scripted writes, not an end-to-end CLI run.
  Still to verify: the owner's live 2.1.332 drawer/skill sequence and ConPTY redraw timing.
  A screen that no longer proves which text Switch typed is intentionally left alone.
  A launch that produces no transcript can leave a reserved link; no delete is replayed on restart.

  Three short reproductions from the review (test names are Cargo filters):

  | Filter | Before the fix | Required result |
  |---|---|---|
  | `a_split_or_padded_clear` | `/cl` followed by `ear` on the next row produced `[13]` (Enter). | No terminal write for any split or padded variant. |
  | `a_regeneration_that_cannot_be_saved` | Holding `retention.lock` during regeneration left zero unopened copies. | The first copy remains on disk and is still offered. |
  | `exit_keeps_a_finished_worker` | Exiting after the worker finished but before a tab took the result saved zero files. | One marked file containing the worker's text, no terminal write. |

  `cargo test -p claude-switch -- review_ a_split_or_padded_clear a_regeneration_that_cannot_be_saved exit_keeps_a_finished_worker --test-threads=2`
  runs those cases and the tab/identity regressions. `cargo test -p claude-switch-core -- review_retention`
  checks that 20 newer saves cannot evict a file still in delivery.

  For the live check, use a disposable session and a handover with a unique first line. Run the
  skill from Chat's terminal drawer. Try returning focus to the drawer after `/clear` appears,
  and, on a fresh run, switching Chat off at that point. Capture the input row, cursor, focus
  and both transcript IDs. An unentered command must not change sessions; taking it back must
  leave the drawer focused. After a successful clear, look for exactly one user turn containing
  that first line in the new transcript and none in the old one. For a file-based handover,
  look for the single prompt naming the saved file instead. A successful Enter write in a
  fixture does not establish any of those facts about a live CLI.

- **MCP servers synced across accounts** (`todo/mcp-sync`, bd2ebe8, Sonnet). Read first:
  `settings_sync.rs`, the `PREFS ... chain([MCP])` loop and the `value:` filter above it; DESIGN's
  "user-scope MCP servers". Open points: the list is one value (two changes between syncs: one is
  lost; a three-way merge as `join_behind` does would be better); emptying the list does not
  spread; the first sync lets the master's list replace a deliberately different one, and copies
  account-specific paths or secrets in `env`; the race with Claude Code's own writes is narrowed,
  not closed; no "differs" display for accounts with sharing off. Temp-folder tests only.
- **Message times and the last reply's buttons** (`todo/msg-times`, 79dedc3, GPT-6.2 Sol). Read
  first: `rows_end()` in `view/ui.rs` (scroll limit now counts the button row) and the long-reply
  test in `view/ui/input.rs`. Not exercised: a live session, a daylight-saving change, the clipboard
  and a real branch.
- **Search leftovers** (`todo/search-left`, fda7f7a, GPT-6.2 Sol): a fallback word no longer lights
  its chip and picking the chip makes it a filter; "Add a word" only for a real filter, no scan for
  a filter alone; `/` and `\` alike In conversations; "OSes" one word. Read first:
  `list/search.rs`, `list/field_chips.rs` (chip state against scan scope with spaced prefixes,
  quotes and words mixed), then core `fulltext.rs` byte-offset mapping. Not checked: the live UI,
  speed on large scans.
- **Goal status after the goal** (`todo/goal-after`, b627dd6 and bfdbf87, Sonnet; bfdbf87 hides
  the notice from the user's prompt, copies, search and history, and tests the queued and picture
  sends): the
  reminder asks for the line in its own reply only; a met or cleared goal tells Claude once, in
  front of the user's next plain message. Read first: `send_with_intent` and `finish` in
  `submission.rs` (search `goal_over`), then `goal_settled`, `clear_goal`, `set_goal`,
  `toggle_goal`. Open points: the notice is marked told when written, so a message given back to
  the box loses it (never twice over never lost); the notice makes a one-line message take the
  paste path (not tried on a real CLI); the state is not kept over a restart; a goal carried by a
  handover and cleared before any reminder gets no notice; whether Claude obeys is untested.
- **Crash-safety leftovers** (`todo/crash-left`, 96d39be and a follow-up, Sonnet): L1 to L6 and the
  three weak tests. Read first: `inherit_tab_restore`, `autosave_reread`, `offer_loaded`,
  `keep_draft`, `rows` in `resume_tabs*.rs`, then `exit_saves` in `app/events.rs`. Open points:
  a claim whose read fails now makes a first window that writes nothing until it can read (new,
  tested only through `exit_saves`); a kept row that keeps failing is offered at every start until
  dismissed; orphans offered while the tabs file is unread can start a second restore round in
  Always mode; ended tabs leave the running save up to 10 s late; the `restore_fresh` success path
  through a real launch is still not covered; the `mark_unopened` test starts a real PTY shell.
  Follow-up 0294757: an unverified session tab with a draft is saved as a session row marked
  `"unverified": true` (resumes with the draft, or the draft becomes a new conversation when the
  session is gone); a tab opening with no message box keeps its draft as a new conversation row;
  an "already open" row appends its draft after what is in the box (`Chat::append_draft`); the L1
  test uses a fault hook. Read `rows()` (the `unverified` closure), `keep_draft`,
  `restore_tab_extras`, `append_draft`. Open: the demo path differs from a real restore (no pane),
  and a kept draft can show as a second tab beside the resumed session.
- **In-place handover left with `/clear` typed** (`todo/clear-stuck`, d98d2a0, Sonnet). Inferred
  cause, not proven on the owner's run: the skill was typed in the terminal drawer of a tab already
  showing Chat; `show_in_place_tab` did not release the drawer's keyboard, and the gate writes
  nothing while the drawer has it, so `/clear` was typed by the step but never entered. Now the
  focus is released, the Clear step waits while the drawer has the keyboard, a typed `/clear` not
  entered within 20 s fails the job and is taken back off the input, a Chat-off tab finishes its
  own typed `/clear`, and closing the tab settles the job (no stale `.unopened`). Read first:
  `in_place_step` (Clear and Follow), `show_in_place_tab`, `in_place_failed`, the input.rs
  gate-skip condition, `ENTER_WAIT`. Open points: the trigger is inferred; releasing focus on
  failure drops the user's own drawer focus; the Follow hold notice still says "The conversation
  was cleared" when `/clear` was only typed; the take-back is tested only in `ready_tests`.
- **Compatibility failures of 0.1.9** (`todo/compat-queued`, ec2f5c6, GPT-6.2 Sol): Chat reads
  Claude Code's dim "Press up to edit queued messages" hint as an empty input (the same words
  without dim stay text); the `/context` expectation was wrong (no colours in the recording), not
  the reader; `symlink-write` failed at `mklink`, so the recorder now makes and checks the junction
  first. Read first: `submission/screen.rs` and the fixture tests in `screens/recorded.rs`. Open
  points: the recorded queue screens had no dim at all (probably an inherited `NO_COLOR`), so the
  dim case rests on an older fixture; six scripts need a fresh recording (TODO.md).
- **Chat's agent cards, running agents, sort** (`todo/agents-pane`, 1e5bd5d and a follow-up,
  GPT-6.2 Sol): shared cards (`view/agent_card.rs`), running first then newest start, a recent
  transcript write (2 min) or a tool call in flight while the parent runs reads as Running. Read
  first: the transcript reader in `transcript.rs` and status precedence in `view/agent_status.rs`.
  Open points: not tried against a live session; an exit with no record can look Running for a
  while; cards moving between groups while clicked; narrow panes. Follow-up 528fe27: a tool call
  with no result while the verified parent tab's process lives keeps the agent Running with no time
  limit; after the process exits it reads Unknown even if the terminal list shows a stale row. Read
  tool-call matching in `transcript/decode.rs` and tab liveness in `view/mod.rs`. Open: a resumed
  session may carry an old unmatched call that looks live under the new process; synthetic tests
  only.
- **Test setup (seen by three Sol jobs):** two existing tests fail when the temp folder sits inside a
  linked worktree or has a long path (one rejects folders inside a worktree, one checks a pane label
  that wraps). Not changed; worth checking whether the tests or the code are wrong.

## Pull requests merged at the owner's word without a review (2026-11-30)

- **#6 toolkit pin 48eedb8 to 7613c96**: DirectWrite glyphs by default on Windows
  (`MDSHARED_DIRECTWRITE=0` opts out), K9 textarea, popup `route_pointer`, background host
  windows, R3 fixes. The toolkit diff itself was added to the audited list in
  `tools/write-third-party-notices.ps1` without being read; read it, then the app's palette and
  pointer changes in the PR.
- **#4 lost focus ends every drag; the question card's answer field takes the mouse**: input
  wiring (`fieldmouse.rs`, `app/pointer.rs`, `app/events.rs`, question card).
- **#3 getrandom 0.3.4 to 0.4.3** (Dependabot, major bump).
- **#5 toolkit guide** in `CLAUDE.md`/`AGENTS.md` (docs only).
- How each was rebased onto main and any conflict resolutions (Sonnet).

## Done

(none yet)
