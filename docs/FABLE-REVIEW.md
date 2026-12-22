# Waiting for a Fable review

> **History (2026-12-22).** This list covers 0.1.9 and the days after it and is no longer kept: no entry was
> ever moved to "Done". Since 2026-12-06 the standing rule in [TODO.md](TODO.md) asks for a Fable review of
> everything since the last tag before each release. Whether the entries below were ever reviewed one by one
> is not recorded here.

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
  unknown-footer hold, generator of 7,392 layouts. Astra reviewed it on `astra/screens`. Read
  `blocked/tests.rs` first: the generator checks readers on all layouts and keys at nine sampled
  widths. The Ctrl+C case on Allow and the last page of a command preview are edits of recordings,
  not new captures. Record those, a focused tab below 24 columns, and the mixed approve/retry
  footer. Check what remains visible when the tab row scrolls off.
- **Handover pin** (0cb74b9 by Sonnet, b6f0588 by Fable): no second review of b6f0588; "ghost pin"
  left open.
- **Chat after a cut-off call, last round** (88def94): Astra removed the box, note reset,
  half-drawn-frame, young-call and shell/rename protections together in a disposable copy
  of 234e088. Five `interrupted_call_tests` failed at the corresponding checks; the other
  eight remained green. Read that module first, then the write assertions in `ready_tests.rs`.
  Restoring just the draft and shell-manager guards let the compound tests reach, and fail
  at, their separate command and rename assertions.
  Record a complete interrupt/resume with the transcript and the frames between paste and Enter.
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

- **Windows crash recovery** (`astra/crash`, local review on `234e088`). Read the
  `crash_review_*`, `crash_boundary_*` and `two_window_*` cases in `resume_tabs_autosave_tests.rs`
  first. Then follow `checkpoint_input` → `tabs_plan` / `side_plan` → `resume_tabs_disk::write`
  and `offer_loaded` → `partition`. For handovers, read `compact/storage.rs` (`save_revision`,
  `check_mark_owner`, `unopened_left`) and `InPlace::save_auto`. The fresh-tab test starts a
  Windows PTY with a local child in place of Claude. Still worth exercising: a real two-process
  kill during automatic launch and takeover; hard power loss on NTFS; input latency with a slow
  disk or very large drafts. A snapshot over 128 MiB is refused, not truncated. Older builds
  don't understand the large-snapshot header.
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
- **Accounts and settings sync** (7be4a76, caa0198, bd2ebe8; follow-up on `astra/accounts`).
  Read `settings_sync/plan.rs` (`choose_pref`, the record saved before account writes and its
  cleanup), `cc_config/lock.rs`, then `settings_sync/review_tests.rs`. Test a kill between the
  record and the copies, including after a successful copy but before cleanup, and a disposable
  CLI 2.1.332 actually saving at exit. Not every possible writer honors `.claude.json.lock`.
  Empty server lists are not deletion votes; sharing copies definitions, including secrets and
  local paths. A Keep-own comparison display is still a UI question. Do not use real profiles.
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
  dim case rests on an older fixture; six scripts need a fresh recording (TODO.md). Astra
  checked the additional queue hints against the bundled 2.1.332 source and replayed them
  with the older fixture's styling. Disabling the old dim-hint check also failed the existing
  echo assertion. Record a selected queue entry at narrow and normal widths.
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
- **Slash commands with attachments** (`todo/cmd-attach`, fc71974 and 69e49cb, Sonnet). The built-in list
  `CLI_COMMANDS` and the free-text built-ins that take attachments (/btw, /goal, /plan, /compact,
  /init, /recap, /insights, /bug, /feedback, /ultraplan) were not checked against 2.1.332. Pictures
  are PNG-encoded on the UI thread and saved under %TEMP%\claude-switch-pictures (cleaned after a
  day). The 4096-byte line limit applies to the line with the paths.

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
- How they were merged (Sonnet, main 234e088): #4's question-card edits re-applied in
  `question/cards.rs` (main had moved the painters; `chat.question.hit` recorded there); #4's CI
  failure was the TLS stand-in test fixed on main in 6cdfdc5, not the PR; #6's Cargo.lock
  regenerated over main's (getrandom 0.4.3 kept) and the recorder's lock regenerated; one
  `#[allow(deprecated)]` on #4's palette drag test for #6's deprecations. DirectWrite was never
  looked at in the running app.

## Reviewed by GPT-6.2 Astra (high), for Fable to check (2026-11-30)

Astra reviewed each area above in place of Fable and fixed what it found, one branch per area
(`astra/*`). Fable should read Astra's changes as well as the original work: an Astra review is
not a Fable review, and every entry above stays on this list.

One sub-entry per area, in the order the branches were merged for 0.1.10. Severity is the
merge's reading of each fix's effect on the user (High: a wrong action, a lost message or lost
work; Medium: a wrong state or a hang; Low: appearance or an edge), not Astra's own label.

### Hand merges and the toolkit pin (`astra/merges`, ca11028)

Compared the merge results with both parents in `64cef24..ecc2454` (0.1.9),
`5fd743f..b366e7d` (follow-ups), and `6e9c5c2..234e088` (PRs #3–6). In the follow-ups
the hand resolution in `view/ui/rows.rs` keeps message times alongside the new agent cards;
the other remerge differences were in the changelog and TODO. In #4, both the preview
press and the answer-field press survived; the field geometry moved with the painter to
`view/chat/question/cards.rs`. The older test supplied that geometry itself. The new one
presses and drags the field from a painted frame, then replaces the card.

Fixed:

- **Handover:** Reproduced losing a user's new pin and name when an early link was rolled
  back. Rollback now compares just the installed fields. Successful delivery still moves
  the old pin; linking immediately after `/clear` does not. The two clocks are now tested
  together: block the window with `/clear` typed, unblock it without an echo, then echo
  it. Enter must go once; a permanently focused drawer still times out.
- **Submission:** A dialog that closed before a new paste could lend that paste an hour
  of extra echo time. The wait now owns its pause. `follow_owned` still distinguishes
  an exact goal marker from a managed rename's wrapped rows; a goal paste expires
  behind a dialog but its Ctrl+U waits. The cut-off-call tests check the `Menu` reason on
  a Recently blocked screen even with answer cards off, as well as which bytes were written.
- **Background work:** Reproduced a goal pressing Enter when a shell appeared after paste,
  a goal overlooking a shell without an output path or treating an agent's intermediate
  report as final, and the streaming handover watcher believing printed foreground output
  or closing a revived run on an older enveloped notification. The tests use recorded-screen
  fixtures, transcript records and captured writes. The ten-minute shell exception remains.
- **Input:** Focus loss now disarms a button, a split terminal selection and divider, and
  the Sessions details reader. The palette uses the toolkit's full pointer route and its
  edit menu, timer and cancellation. The app already masks base hover while a menu is up;
  drawing a popup over a row is not permission to hover or click the row.
- **Toolkit `48eedb8..7613c96`:** Reviewed the change inventory and the Windows paths used
  here: DirectWrite and its fallback, press loss and popup routing, ConPTY close, and the
  boundary between host defaults and opt-ins (background HWND, textarea, native children).
  Inspected the updater/engine environment gates, fetch restrictions, atomic saves and
  package/asset changes. The reviewed-git list in `tools/write-third-party-notices.ps1`
  is a license/asset allowlist, not a runtime safety certificate. The viewer still
  brings its own older toolkit revision. No toolkit source was changed.
- **Toolkit `7613c96..4969c96`, then up to `f70174e` (read 2026-12-01, F58; pin now `f70174e`):**
  Read the diffs of `mdshared-ui` `host/run.rs`, `host/frame.rs`, `host.rs`, `host/children.rs`,
  `host/child_window.rs`, `dropdown.rs`, `controls/field.rs`, `gfx.rs` and `gfx/fixed.rs`,
  `splitter.rs`, `textarea/input.rs`, `termview/draw.rs`, `mdshared-text` (`fonts.rs`,
  `text.rs`, `text/directwrite.rs`) and the file list of the rest. `mdshared-pty` and
  `mdshared-term` are unchanged. Findings: (1) wake and redraw: the only change in `host/run.rs`
  and `host/frame.rs` is `Config::release_when_hidden`, off by default and not set by Switch,
  so when the host wakes or redraws is as at `7613c96`; "a frame no longer asks for the next
  one" is Switch's own change, not the toolkit's. (2) `host.rs`: `background(true)` now exits
  rather than open an activatable window; Switch does not use background mode in the app.
  (3) `children.rs`: child ids are unique in the process (an atomic counter); Switch uses no
  native children. (4) `field.rs`: `with_face` and `with_underline_edge` are opt-in, a field
  that does not call them draws as before; focus and keys untouched. (5) `dropdown.rs`: a doc
  line only. (6) `gfx.rs`: the layout cache turns over by text size as well as count and keeps
  what is asked again; a heavier long-text chat is bounded, drawing is the same. (7) `splitter`
  and textarea menu paste: bug fixes, no API change. (8) `termview`: the see-through backdrop
  (829d66b) now gives every default-background cell one alpha and lifts ink instead; block
  elements stay opaque; screenshots of the Chat view were looked at, the terminal itself was
  not seen on a real screen. (9) DirectWrite: a failed loader restart drops the cache and
  starts a new one instead of using a broken one; emoji ranges are capped (parley panic).
  Non-Rust changes: docs, CI and `.github` files only; no new embedded asset in the crates
  Switch ships; the notices script was run and the list names `f70174e`. Verdict: nothing that
  changes focus, keyboard or timing for Switch; no deprecation warning in the build. Not
  checked: the terminal backdrop on a real screen.

Severity: handover rollback losing the user's pin and name, and a goal pressing Enter when a
shell appeared after the paste, are High; the hour of echo time, the watcher believing foreground
output or closing a revived run, an overlooked shell or an agent's interim report taken as final,
and a drag left armed after focus loss are Medium; the palette's pointer route is Low.

**Left for Fable.**

- Start with `handover_in_place.rs::in_place_failed` and `marks.rs::undo_continuation`.
  Try two real windows editing the continuation's marks while `/clear` and the first
  message are in flight; the regression uses one window.
- Read `submission.rs::follow_owned`, `stages.rs::hold_echo` and `goal.rs::open_tasks`
  beside `transcript/background.rs` and `background/watch.rs`. The tail reader and the
  streaming watcher deliberately have different history. Get a real revival/late report
  and a legacy shell result without structured metadata; the tests use constructed records.
- On Windows try native capture loss, a palette edit menu at the edge of a translucent
  terminal, and the actual terminal drawer during `/clear`. Frame and state tests do not
  establish what the desktop compositor or a live Claude Code process showed.
- Toolkit, report only, at `7613c96`: `crates/mdshared-text/src/text/directwrite.rs:228–241`
  clears the maps but keeps the old loader if creating/registering its replacement fails.
  Repeated failure could retain font blobs beyond the cache reset; no COM failure was induced.
  At `:389–392` and `:418`, extreme native bounds can overflow the area check or top
  negation; no installed font was shown to return such bounds.
  `crates/mdshared-ui/src/platform/background.rs:119–122` does not check the style write
  before returning success. Switch does not request this host mode. On pre-24H2 Windows
  check the documented synchronous fallback in `crates/mdshared-pty/src/windows.rs:110–117`
  when terminating a still-live process fails.

### Chat redesign (`astra/redesign`, 0cf99de)

Reviewed: the Chat cards of the 0.1.5 redesign, painted at 500 px and wide, in light and dark
(a second review after the one in TODO.md), with their queue, copy and diff paths.

Fixed:

- High: a held click could answer another turn or permission prompt after a redraw; Stop held
  across a turn change stopped the next turn. Input is now bound to the painted subject.
- Medium: fast scrolling counted a request as read before its rows reached the screen; long
  grant labels hid the folder or command they would allow (now wrapped); a short window could
  not scroll to the choices and Open terminal; drawing a queued message in a sliver of space
  crashed.
- Low: the toolbar left narrow columns; opening a file kept the old buttons; two identical
  queued messages merged; copied code lost indentation of fences and zero-width characters;
  measured headings and code headers were not reused when repainting; invalid patch line
  numbers did not fall back to the edit summary.

**Left for Fable.** A live pass with the subagent permission card in a short window, two
identical queued drafts, and Stop held while a turn ends. The regression tests use the painted
frames and recorded fixtures only. TODO.md's list of what was never tried in a real session stands.

### Search, Chat footers and agent panes (`astra/lists`, 66f23da)

Read the three 0.1.9 search commits and `fda7f7a`, the Chat footer change `79dedc3`, and both
agent-pane changes (`1e5bd5d`, `528fe27`). The entries above are still waiting for Fable.

- **Search:** reproduced missing quoted phrases followed by punctuation, single-letter names
  with a leading underscore, rooted paths, literal names incorrectly matched by fuzzy search,
  and chip changes that turned a word back into a filter. Read `tokens` and `rekey` in
  `list/search.rs` alongside the chip tests. The long-field acronym test uses `ses`; the short
  label test uses `se`. They test different rules: a three-letter mid-word run may match a
  short label by fuzzy search; that is not a word boundary.
- **Transcripts:** the list now indexes delivered human prompts. Conversation search also
  reads human queue deliveries and paste wrappers, searches past a too-wide record while
  reporting it, and highlights the part of a long match still visible beside a shorter one.
  Read `fulltext::record`, `Query::excerpt` and `fulltext/tests.rs`. The opt-in 64-file scan
  found all 64 needles in 1.27 s over 1,072,355,968 bytes here (synthetic files, warm cache).
- **Chat:** 6,000 short turns took 2.53 s just to decide which footers could branch; the
  regression test now finishes in 0.02 s here, including fixture setup. Read
  `view/model.rs::branch_points` and `view/ui/rows.rs::MessageActions`. Drawing and activating
  now use the same cuts. A projection test checks the last answer while the next prompt waits;
  bitmap tests cover a narrow reading column, Markdown copy feedback, and changing transcripts mid-press. The
  Windows clock test crosses both Eastern daylight-saving transitions without changing the
  system zone.
- **Agents:** a reader fixture demonstrated that resuming a parent made its old open call
  appear Running. Read `transcript/decode.rs::AgentCalls`, `Reader::refresh_agents`, the
  process boundary in `Term::spawn`, and `view/agent_status.rs`. Chat card hits are tied to
  the reader and agent roster: an unrelated update used to cancel an ordinary click, and a
  repeated revision in a different reader could open the wrong agent.
- **Temp paths:** `recent_folders::tests::a_folder_that_is_not_on_disk_is_dropped_once_the_worker_has_looked`
  failed inside a linked checkout and passed under `C:\t\al`. The product rightly excludes
  linked worktrees; the fixture now supplies its own checkout boundary. The pane path check in
  `panes/tests.rs::a_new_pane_starts_in_the_tabs_folder_takes_the_keys_and_a_press_gives_them_back`
  passed with the long nested temp path: `text_of` already joins wrapped rows. A different
  test in that file, `a_drag_selection_stays_in_the_pane_it_started_in`, failed at `C:\t\al`:
  the fixed click hit a blank row when the folder label was short. The test now places known
  text at the selected cell and checks that it really selected the right pane's text.

Severity: a resumed session showing an old call as running, a click opening a card from a
different session, and a Branch press carrying into another transcript are High (a wrong
action); search missing what was typed, the 2.5 s footer scan on a long chat and the missing
Copied/queue/pasted-message coverage are Medium; the temp-path test fixes are Low.

**Left for Fable.**

1. Try a live resume with a quiet agent. The call and process have wall-clock times, not a
   shared process ID; a copied undated transcript or a changed system clock can mislead. The
   independent two-minute recent-write fallback deliberately still applies after a resume.
2. Try the narrow footer, a card moving under the pointer and Copy/Branch end to end with a
   disposable session. The tests use the bitmap painter and real input handlers; they don't
   inspect the system clipboard or resume a branched conversation in Claude Code.
3. Compare a cold scan of a real long transcript with the synthetic run, especially a single
   large Unicode prompt. The benchmark is mostly ASCII and is not a worst-case latency bound.

### Goal (`astra/goal`, 5be19e7)

Reviewed: the goal's reading of the reminder's own turn, its wait for background work, and the
echo check and Enter in `submission.rs`.

Fixed:

- High: a goal reminder typed or entered over running background work (a launch older than the
  visible chat, or a shell seen after the paste); a status line or idle prompt belonging to a
  different turn taken as the answer. Both now pause when the evidence is missing.
- Medium: a handover waiting for its first reply; the goal-over notice counted before Enter
  succeeded and lost with files or pictures attached.
- Merge note (0.1.10): the pause after the ten-minute wait now covers a running shell too, so the
  earlier test "a shell that the goal already waited out allows the echo Enter" was rewritten as
  "a shell that outlasts the goal wait pauses the goal and sends nothing".

**Left for Fable.**

Read `view/chat/goal.rs` (`read`, `current_sample`, `work_hold`) and the `review_` tests in
`view/chat/goal/tests.rs` first. Follow `work_hold` to `TabAuto::goal_background` and the
incremental background watcher. The original ten-minute shell release and the MCP Resume
exemption no longer apply. Then read the echo check and `submit_enter_kind` in `submission.rs`:
the session's goal-over notice counts at Enter, including sends with file paths or pictures.

The regression cases use synthetic transcripts and recorded screens. Still worth exercising
against CLI 2.1.332: `/btw`, a permission dialog appearing during echo, a long job reporting
across `/clear`, and a real multiline paste with an attachment. ConPTY writes and CLI state
changes have no shared transaction. An unreported asynchronous Stop hook and an identical
hand-typed replacement for a lost reminder cannot be positively identified from the records.
Check responsiveness on a large transcript with embedded pictures: the goal's incremental
scan yields between records, so one large record can take longer than its four-millisecond budget.
The one-time end notice is session-scoped in memory and does not survive a restart.

### Screen readers and the send gate (`astra/screens`, 8a4b44d)

Reviewed: which Claude input owns each Chat key, and the Recently blocked list's readers (the
generator of 7,392 layouts, the cut-off-call protections, the queue hints).

Fixed:

- High: Send now and Enter going into an input that was not the main composer (a clipped
  permission prompt, a Rewind choice, an agent's input, a selected queued message), or without
  the full echo; redraws turning blocked-list hints into approval controls.
- Medium: Recently blocked acting while the tab header had focus, the marks disagreed with the
  footer, or Ctrl+C hid what Esc would do; a command with hidden lines marked from the card;
  multiline drafts with terminal marks or borders losing their Enter.

**Left for Fable.** The blocked-list generator: read `blocked/tests.rs` first (readers on all
layouts, keys at nine sampled widths); the Ctrl+C case on Allow and the last page of a command
preview are edits of recordings, not new captures. Record those, a focused tab below 24
columns, the mixed approve/retry footer, what remains visible when the tab row scrolls off, a
complete interrupt/resume with the frames between paste and Enter, and a selected queue entry
at narrow and normal widths. The details are in the "Blocked list" and "Chat after a cut-off
call" entries under 0.1.9 above.

### Crash safety (`astra/crash`, 431765c)

Reviewed: Windows crash recovery of tabs, drafts and handovers, on `234e088`.

Fixed:

- High: tabs and draft text lost when a crash followed typing or a tab click (now saved before
  input returns); a second window's close overwriting the owner's tabs and settings; a handover
  not yet delivered being claimed or pruned by another window or by revision cleanup.
- Medium: long pastes silently cut; a dismissed offer coming back after a crash during cleanup;
  a crash during automatic reopening repeating the launch; damaged files overwritten.

**Left for Fable.** Read the `crash_review_*`, `crash_boundary_*` and `two_window_*` cases in
`resume_tabs_autosave_tests.rs` first; then `checkpoint_input` to `tabs_plan` / `side_plan` to
`resume_tabs_disk::write`, and `offer_loaded` to `partition`; for handovers `compact/storage.rs`
(`save_revision`, `check_mark_owner`, `unopened_left`) and `InPlace::save_auto`. Try a real
two-process kill during automatic launch and takeover, hard power loss on NTFS, and input
latency with a slow disk or very large drafts. A snapshot over 128 MiB is refused, not
truncated, and older builds do not understand the large-snapshot header. (Also in the "Windows
crash recovery" entry under "After 0.1.9".)

### Handover (`astra/handover`, 7f30244)

Reviewed: in-place and automatic handovers, from the `/clear` the gate types to the first message
and the kept summary.

Fixed:

- High: a pin moved or the original deleted before the new Claude tab had a transcript; an
  in-place handover following a session that Switch's own `/clear` had not made, or pasting
  into a draft of spaces or a non-composer; a cancelled paste sending itself later; a paid
  summary lost on tab close or a busy folder; rewriting a handover deleting the old copy first.
- Medium: Switching Chat off after `/clear` was typed; a stopped job leaving or taking more than
  its own `/clear` line and moving keyboard focus; two sessions on half-written records waiting
  on each other; time spent verifying the tab using up the wait for a record; a `[cut]` note making
  an empty summary usable.

**Left for Fable.** The live 2.1.332 drawer and skill sequence and ConPTY redraw timing: start
with `view/chat/input.rs::chat_input_tick` (the gate advances before the in-place job), then
`exact_clear`, `follow_owned`, `in_place_step` and `compact_open.rs::finish_launched_handovers`.
A screen that no longer proves which text Switch typed is intentionally left alone. A launch
that produces no transcript can leave a reserved link; no delete is replayed on restart. The
full reproduction table and the live-check recipe are in the "Handover review" entry under
"After 0.1.9". Merge note (0.1.10): `astra/merges` and this branch both fixed the rollback of
an early link; the merge kept the merges version (`EarlyLink`, `undo_continuation`) and this
branch's gate that withdraws its own `/clear` without moving focus.

### Accounts and settings sync (`astra/accounts`, 4b1ca71)

Reviewed: the settings sync across accounts (7be4a76, caa0198, bd2ebe8) and the primary memory root.

Fixed:

- High: a missed write turning an old copy into the next sync winner and putting everyone's old
  settings back; syncing the whole MCP list discarding another account's edit to a different
  server (now merged by server name); shared files changed without Claude Code's lock.
- Medium: losing the sync record treated stale files as new (now stops sharing); a new account with
  sharing off getting servers; a byte-order mark breaking sign-in detection and Advanced settings.
- Low: a link to a file named `projects` setting the memory folder.

**Left for Fable.** Read `settings_sync/plan.rs` (`choose_pref`, the record saved before account
writes and its cleanup), `cc_config/lock.rs`, then `settings_sync/review_tests.rs`. Test a kill
between the record and the copies, including after a successful copy but before cleanup, and a
disposable CLI 2.1.332 actually saving at exit. Not every possible writer honors
`.claude.json.lock`. Empty server lists are not deletion votes; sharing copies definitions,
including secrets and local paths. A Keep-own comparison display is still a UI question. Do not
use real profiles.

## Done

(none yet)
