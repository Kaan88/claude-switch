# Astra, #211 OpenCode removal, 8685aa35 against 38d4a4bc, 2026-12-23

the removal itself causes in Claude chats, cards, converter, OpenCode as writer, or running workers. Paths below
bins/claude-switch/src/ unless they say otherwise.

**Checked by the assistant:** 1 is real on main (resume_tabs_pictures.rs:35 takes only kind "opencode"), but #207 (fix/small-faults) already fixes 1 and says it fixes 2. So #207 merges first; #211 then only keeps that and drops the "opencode" arm.

## Saved tabs

1. **BLOCKER, PROVED, older than the PR. Pictures in unsent native drafts are gone after a restart.**
   resume_tabs_pictures.rs:34-53, 121-161; resume_tabs.rs:759-765, 790-791, 1131-1133, 1347-1368;
   resume_tabs_disk.rs:137-154. The encoder writes draftFiles and unsent[].files with pictureSha256 for native rows, but
   the disk visitor visits only rows of kind "opencode": the picture is neither stored nor loaded, and cleanup deletes
   files not in the keep set. A picture shared by an OpenCode and a native draft is deleted once the OpenCode row goes.
   termapp.rs:523-530 counts prepared pictures as saved, so no warning. Fix: the visitor handles native rows (draft and
   unsent); forgotten OpenCode rows leave the keep set; digest check, size limits and cleanup order stay. Test with a real
   write and load: native only, and a shared digest.
2. **SHOULD FIX, PROVED, older. One missing old picture keeps every saved tab from loading.** resume_tabs_disk.rs:62-66;
   resume_tabs_pictures.rs:99-118, 142-160; resume_tabs.rs:1832-1844; resume_tabs_side.rs:174-180. Pictures are restored
   before rows are decoded, so skipping OpenCode rows in decode_with does not help. Fix: ignore pictures of forgotten rows;
   for native rows keep what is readable and mark the missing ones; writes stay strict. In docs/TODO.md:76-78 already.
   Needed with 1, since older native snapshots may refer to pictures never stored.
3. SHOULD FIX, PROVED, older, low likelihood. An unknown row kind is taken for a Claude row and can push out the real one with
   the same UUID (resume_tabs.rs:885-900, 935-962, 1160-1166). Fix: Claude only when `kind` is absent; skip unknown kinds
   before duplicate and active-tab counting.

## Native functions, all older than the PR

4. SHOULD FIX, PROVED. A finished worker can keep the restart blocked: a hidden pane does not poll again.
   opencode_chat_tab.rs:685-710; view/opencode/workers.rs:63-123; view/opencode/mod.rs:495, 618-619, 927, 966;
   native_chat_tab/work.rs:158; switch_update.rs:468-475, 581-584. Fix: poll active workers in the background, or refresh
   before refusing.
5. SHOULD FIX, PROVED, low. Jobs of a workers bridge allowed only by native /mcp allow with its own WORKERS_STATE_DIR are not
   found. native_chat_tab.rs:671-703; workers_tab.rs:727-746; bridge_folders.rs:30-53; view/opencode/workers.rs:43;
   panel.rs:172-176. Fix: register the approved bridge's state folder.
6. MINOR, PROVED. The phone omits native tabs' folders: remote/snapshot.rs:83, 150-155 reads tab.cwd, native uses tab.folder.
7. MINOR, PROVED. "Stop and send now" still speaks of OpenCode in native tabs: view/opencode/mod.rs:78-79, 1649-1656,
   1727-1734, 3781; test view/opencode/tests/send_now.rs:93.
8. MINOR, PROVED, from the PR. README's docs/screenshots/handover.png still shows "In OpenCode"
   (view/chat/readme_shots.rs:437 makes it).

## Tests the PR deleted or weakened

9. SHOULD FIX. composer_cut_waits_for_successful_clipboard_write (base opencode_chat_tab/integration_tests.rs:717-756):
   port it to the native open_offline helper.
10. SHOULD FIX. Session list (base list/opencode/tests.rs:648-686): automatic selection skips collapsed groups; a refresh
    between two clicks does not redirect a double-click. Keep both with Claude and native rows.
11. MINOR. Folder-only new-session window: 760x480 case and "no JSON checkbox" (newsession/tests.rs:310-325, 510-530).
12. MINOR. compact_dialog/tests.rs:936-963 no longer proves that a newer revision replaces the older: edit again before
    keep_for_elsewhere and check that the path differs.
13. Picture tests hand the encoder's map straight to the decoder (resume_tabs.rs:825-855, native_chat_tab/tests.rs:820-878) and
    never touch the disk: why 1 went unseen.

## Taking out the first-start notice

Remove together: resume_tabs_retired.rs and its tests; resume_tabs.rs:55-56, 481-483, 1867-1869, 1938-1941 (keep the ordinary
update-retry filter); resume_tabs_offer.rs:117-118, 162; app/events.rs:475, 591; dialogs.rs:55-56, 90, 252, 601, 751-760,
1023-1028; the legacy rows in resume_tabs.rs:902-934, 1136-1158, 1168-1175; the promises in CHANGELOG.md:5,
docs/OPENCODE-CHAT.md:21-28, docs/TODO.md:301-302, docs/DESIGN.md:714.

MUST STAY: go by the row's saved `kind`, never by `row.opencode` or `opencode_chat.is_some()`: Entry::native is built on the
OpenCode constructor (resume_tabs.rs:595-606) and native drafts live in opencode_chat. Native decoding, merge_native_work,
held messages, send IDs, handover data, opening placeholders; Claude rows without a mark, kind "new" drafts; Msg::OpenCode;
active-tab choice, offers, update retry. The variable `retired` at resume_tabs.rs:1924-1936 is about absorbed second-window
files and stays. The unfiltered snapshot stays the baseline for the compare in resume_tabs_disk.rs:119-132. The settings
openCodeChat and showOpenCodeSessions go on being read and saved.

Cases to test: Claude, new Claude draft, native draft, old chat and terminal together; old terminal with a parked chat and a
missing picture; native draft and held message with pictures over a real save and load; a shared picture; an unknown row before
a Claude row with its UUID; a second window alive and one crashed; Ask, Always, Never and forced update restore; old settings
followed by another edit.

Not read: every line of the deleted server code, recorder and fixtures, unchanged provider code, all documentation pictures.
