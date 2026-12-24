# Fable 5.2 high on #211 (remove/opencode-tabs, 8685aa35 against 38d4a4bc), 2026-12-23


**Verdict: merge after fixes.** No fault that this change introduces for native tabs or Claude chats. Restore the tests
of 2 to 4 and remove the notice with the replacement test. 5 to 7 optional. All 3,340 tests of the app crate pass on
Linux at this commit (43 ignored); 12 first failures came from its container and pass from a clean build.

NOTE BY THE ASSISTANT: finding 1 is the picture fault that #207 already fixes (native rows in `resume_tabs_pictures`).
#207 merges first; check after the merge that the fix survives, do not fix it twice.

## Findings

1. BLOCKER by definition, older than the PR, PROVED. **Pictures in unsent native messages are not saved.**
   `resume_tabs_pictures.rs:34-35`: `visit` walks only rows of kind "opencode". Paste a picture in a native tab, do not
   send, restart: the text returns, the picture is gone, though the quit warning (`tabs.rs:192`) says it is kept. Fix:
   walk "native" rows too (draftFiles, unsent[].files), with a disk round trip test.
2. SHOULD FIX, PROVED by search. **Attention tests deleted, shared code left almost untested.** `attention.rs:82`
   (`TabAttention::chat_status`), called for native tabs at `opencode_chat_tab.rs:767`. Deleted:
   `opencode_attention_requests_are_once_per_kind_session_and_id`, `review_buffered_turn_notifies`,
   `opencode_attention_ends_errors_restart_and_deletion`, `review_restart_restores_request_acknowledgement`. Left: only
   the "already seen" case, `native_chat_tab/tests.rs:1012`. Fix: port the four to a native pane.
3. SHOULD FIX, PROVED by search. **Cut test deleted.** `opencode_chat_tab.rs:898-906`, `view/opencode/composer.rs:508`;
   `composer_cut_waits_for_successful_clipboard_write`. Ctrl+X with a failing clipboard must not delete the text. Fix:
   restore it on a native tab.
4. SHOULD FIX, PROVED by search. **"A chat tab cannot be split and has no terminal commands" is untested.**
   `panes.rs:371-375`, `actions.rs:2046-2052`; the shared half of
   `chat_tab_hides_inappropriate_commands_and_exposes_open_in_terminal`. Left: `panes/tests.rs:206`, a Claude tab.
5. MINOR. Smaller test losses. `paste_card_metadata_is_all_or_nothing` and
   `paste_card_payload_is_one_complete_text_with_byte_ranges` (code at `opencode_chat/types.rs:232-257` still used by
   saved native drafts), PROVED. `automatic_selection_skips_collapsed_claude_groups` (`state.rs:1024-1030`), PROVED.
   `resizing_keeps_the_same_partial_card` lost its late-details case and
   `terminal_picker_keeps_filtered_selection_when_pointer_leaves_for_tab_strip` is gone, SUSPECTED.
6. MINOR, SUSPECTED. **/terminal in an opening native tab does nothing.** `native_chat_tab.rs:2003-2008` leaves
   `client_commands` empty, so `view/opencode/slash.rs:88` offers the old list and `opencode_chat_tab.rs:861` swallows
   the command. Fix: `client_commands: Some(crate::native_chat::CLIENT_COMMANDS)`, as `native_chat_tab/preparing.rs:87`.
7. MINOR, PROVED. Documents that still promise OpenCode tabs: `docs/NATIVE-AGENT-ROADMAP.md:309, 524, 530`,
   `docs/NATIVE-AGENT-HANDOFF.md:20`, `docs/NATIVE-AGENT-PLAN.md:247`. One dated line each, to `docs/OPENCODE-CHAT.md`.

## Taking the notice out (the owner: "forget them and remove code")

Goes with it: `resume_tabs_retired.rs`, `resume_tabs_retired_tests.rs`, `mod retired` (`resume_tabs.rs:55-56`); in
`resume_tabs.rs` the fields `retired`, `retired_told` (482-483), `retire()` calls (1869, 1940), `|| row.retired()`
(1867); in `resume_tabs_offer.rs` 117 and 162; in `dialogs.rs` `COPY_RETIRED`, `FORGET_RETIRED` (55-56),
`Pending::RetiredTabs` (89-92) and uses at 252, 601, 751-759, 1023-1027; in `app/events.rs` the two
`tell_retired_tabs` calls (475, 591); the section "Saved OpenCode tabs" of `docs/OPENCODE-CHAT.md` and the sentence in
`CHANGELOG.md:5`. Rewrite two tests in `resume_tabs_autosave_tests.rs`:
`an_offer_ignored_run_after_run_stays_small_instead_of_growing_with_every_run` (2296) and
`crash_review_duplicate_open_tabs_from_a_single_source_survive_an_unanswered_offer` (1627).

Watch:

- **Drop old rows at decode.** Removing only `retire()` lets them reach `pending`; `next_restore_tab` (2199) has no
  branch for them: "session is gone", kept for good through `defer_failed_tab`, counted in the offer.
- **A missing picture of an old row must not fail the load.** `disk::load` calls `pictures::restore`, which fails the
  whole file; then no native or Claude tab comes back. Skip old rows there.
- Picture files of dropped rows go only at the next write: check the main file and side files of second windows.
- Only old rows in the file: `pending` must end empty so that the after-update marker clears (1842-1845).
- The old row was the active one: some tab or Sessions must be shown.
- Never mode: `update_retry_rows` must stop keeping old rows.
- An old-version window still writes side files with OpenCode rows: drop them before `autosave.carry`. Say in the
  changelog that an older version then opens the file without its OpenCode tabs and their unsent text.
- One replacement test: a Claude row, a native row with draft and picture, the three old shapes, the old row active. No
  error; both kept rows offered in order under Ask, Always, Never and after an update; the first save drops only the old
  rows. Repeat for a side file.

## Not read or not checked

Bodies of the OpenCode client modules and most deleted tests (by name only). By a sub-reviewer only: the diffs of
`view/opencode/panel.rs`, `panels.rs`, `types.rs`, `session.rs`, `opencode_chat_tab.rs`. Windows and macOS code not
compiled; the Windows-only `a_reread_during_verification_only_defers_the_timed_out_row` not run. Merge base not built,
other crates' tests not run. The wiki, screenshots, `tools/opencode-record`, older changelog. Nothing tried in a window.
