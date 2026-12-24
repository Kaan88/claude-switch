# Native tabs against Claude Code chats: review of the plan and a fresh audit (2026-12-23)

Read at `origin/main` 38d4a4bc (after #206). Nothing was built, run or tested; no file of the repository was changed. Every line number below is at that commit. "Not rechecked" means I took the state from `audit-checklist.md` (2026-12-22) and did not read the code again.

Short paths: `B/` = `bins/claude-switch/src/`, `U/` = `B/view/ui/`, `C/` = `B/view/chat/`, `O/` = `B/view/opencode/`, `N` = `B/native_chat.rs`, `T` = `B/native_chat_tab.rs`, `A/` = `crates/agent/src/`, `R` = `crates/core/src/transcript.rs`.

---

## 1. The recommendation

**Do not move native tabs onto the Claude chat's pane (`view/chat`), and stop patching the OpenCode-derived view item by item. Put the native tab on the Claude chat's rows, transcript data and Details pages, and keep its own message bar and permission cards.**

Why, in four facts from the code:

1. **The drawing is already shared.** Both tab kinds draw through `U/` (9,000 lines). A native tab looks different because of three switches, not because of a different renderer:
   - `O/mod.rs:579` sets `model.compact`, and `U/rows.rs:1025-1027` then leaves the full row builder for `U/rows/compact.rs` (its first line: "OpenCode Compact");
   - its model is the in-memory one (`B/view/model.rs:983-1042`), whose `files`, `outputs`, `shells`, `tasks`, `launched` stay empty, so everything the full rows and the Details pages draw from them never appears;
   - it has its own side panel (`O/panel.rs`) instead of `C/side.rs`.
2. **`view/chat` is not a view, it is the driver of Claude Code.** 51,500 lines, about 1,160 references to the terminal, the send gate, screen reading, `/clear`, mode and effort steps. Its terminal-free path (JSON mode, `C/stream.rs:1-3`) is bound to one concrete type, `claude_switch_stream::session::Session`, which speaks Claude Code's SDK protocol, at about 200 places in 25 files. A native tab there needs a third engine at each of those places, or an in-process imitation of the SDK protocol.
3. **The native history was designed to be read by the Claude transcript reader.** `A/history.rs:1-6`: "one append-only JSONL file in Claude Code's record shape […] so Switch's transcript reader and handover read it with no second parser" (decision D3, `docs/NATIVE-AGENT-PLAN.md:577`). The Sessions list, search and handover already read it that way. The open tab does not: `N:3695-3762` (`item`) is a second, poorer decoder, and that is where durations, pictures, denials, subagent links and queued marks are lost.
4. **OpenCode's removal takes away the reason for the fork.** Once OpenCode tabs are gone, `compact.rs` has no other user, the roughly 75 `if self.native { … } else { … }` places in `O/` lose their second arm, and the rule in `brief-transcript.md` ("Everything in U/ is shared with Claude and OpenCode tabs: their pictures must not change") no longer limits anything.

### The two ways, compared

| | A. Patch the OpenCode-derived pane (today's plan) | B. Native tab becomes a Claude chat pane (`view::Pane` + `chat::Chat`) | C. Recommended: shared rows, data and Details pages; own bar and cards |
|---|---|---|---|
| What is done | Each finding gets data through `Shown` → `item()` → in-memory model, and drawing in `compact.rs` or `O/panel.rs` | `Chat` gets a third engine beside terminal and JSON stream; `O/` is deleted | Native leaves the compact path; its items come from the same decoder as Claude's; `C/side.rs` pages draw from the model for both |
| Terminal and screen reading | Not touched | Blocks it: gate, staging, `/clear` guard, mode and effort steps, rename, in-place handover all assume a CLI (`C/submission.rs` 146 KB, `C/question/screens.rs` 130 KB, `C/in_place.rs` 288 KB) | Not touched |
| Transcript file | Not used by the open tab | Fits: `Model::new(Source::File(path), …)` (`B/view/model.rs:496`) reads any file in Claude's shape | Used: this is step 3 below |
| Tool names | `compact.rs:16` knows "Agent", native says "Task" (`A/subagents.rs:31`); each such mismatch is found one by one | Same mismatches, in more places (`C/side.rs:433` names "TodoWrite") | Same, but in one decoder |
| Ids | Item ids are made up per message and block | File offsets, as in Claude; undo's `replace` records are already understood (`R:12-16` `native_record_at`) | Same as B for finished records; the running turn needs ids that survive being written |
| Undo, redo, fork | Kept (`O/revert.rs`, `T`/fork.rs) | Must be rebuilt on Claude's rewind cards, which drive the CLI (`C/question/rewind.rs`) | Kept |
| Streaming | Kept | Lost or rebuilt: a Claude chat shows whole records only (`docs/JSON-MODE.md:175`: partial messages are not asked for) | Kept as an overlay on the newest record |
| Message bar | Kept (#203, 25 findings closed there) | #203's work is thrown away or ported | Kept |
| Permission cards | Kept (rule scopes, "Always allow commands starting with…") | Claude's cards have no place for scopes (`C/question/cards.rs` 158 KB reads CLI menus) | Kept; wording aligned |
| Phone access | Kept (`B/remote/mod.rs:328` reads native tabs through the pane's status) | Must be rebuilt | Kept |
| Size | 29 open findings plus the new ones below, most M | Several L; months | Five branches, two of them M to L |
| Risk | Low per branch; high that differences keep turning up "under other words", as with paths and subagent clicks | High, and in the owner's daily tool: every change goes through `view/chat` | Medium, confined to `U/rows.rs`, the model and `C/side.rs`; Claude chats change only where `C/side.rs` stops taking a whole `Pane` |
| Becomes unnecessary | Nothing | `O/` (19,300 lines) | `compact.rs` (300 lines), `N` `item`, `running_steps`, `todo_items`, the Tasks/Agents/Shells/Files half of `O/panel.rs`, items 6 and 7 of `brief-transcript.md` as written |

B is the right end state only if JSON mode becomes the default for Claude chats and `Chat` is first split into "view" and "CLI driver". That is a question for the owner (section 7), not a step to take now.

### Steps, each mergeable alone

0. **In flight, finish first:** `native/links-and-agents` (paths, subagent and worker clicks), #205, #207, #208.
1. **`remove/opencode-tabs`** (approved). Before the steps below, so they delete instead of keeping two arms.
2. **`native/full-rows`** (S to M). The native pane no longer sets `model.compact`; the children list moves to a field of its own. The four places that ask `m.compact.is_some()` to mean "child views go through the port" (`U/input.rs:397-398`, `B/view/ui.rs:1003, 1109`, `U/paint.rs:115`) ask that field instead. The full builder gets what it lacks for a native "Task" call: the child's name and state on the row. `compact.rs` is deleted. Closes old 9 and 10, findings F1 to F5 and F7 below, in one branch, and is what the owner sees every minute. The in-memory model already makes the groups the full builder needs (`B/view/model.rs:1054`).
3. **`native/one-decoder`** (M to L). The open tab's items come from the decoder in `R`, not from `N` `item()`. Either the reader on the session file with the running turn laid over it, or the same decode functions fed from memory: the builder measures both and says which; the test is that `item`, `running_steps` and `todo_items` are gone. The agent writes what the reader needs and does not get today: call times, the reason a call did not run, an interruption, the queued mark, result pictures, the result's patch (`A/history.rs` writes no `toolUseResult`). Closes old 31, 32, 35, 36, 55, 56, 59 (and 30, if the owner wants a clock on a running call: F13) and fills `files`, `outputs`, `tasks` for step 4.
4. **`native/details-pages`** (M to L). `C/side.rs` takes the model and a sink for actions instead of `super::super::Pane` (`C/side.rs:11`), and the native tab shows its Tasks, Agents, Shells, Files and Outputs pages. Native keeps Context, MCP, the turn's diff with comments and Workers as sections of its own. Closes old 16, 17, 58, 60, 63, 65, bug 4, new 3.
5. **`native/cards`** (M): old 5, 34, new 2, the card texts (F26 to F30).
6. **`native/prompt-actions`** (M): old 44, 50, 53 and the words Rewind/Undo, Branch/Fork.
7. **`native/viewers`** only when remote mode needs it. Its "move `item`, `running_steps`, `form_ask` to items.rs" commit is dropped: step 3 deletes them.
8. **`native/larger-parts`** as briefed (plan mode, message to a subagent, Send now, shell mode, foreground to background).
9. Neutral names for `view/opencode` and `opencode_chat`, own commit, no behaviour.

Steps 2 and 5 can run side by side; 3 and 4 one after the other; 6 after 3.

---

## 2. Part 1: the plan as it stands

### State of the old findings at 38d4a4bc

Since the checklist was written, #203 (Composer) is on main, so every row it marks "composer" is now closed on main: findings 1-4, 6-8, 18-28, 33, 37, 43, 47-49, 51, wording W5-W12, bugs 3, 11, 13-15, 17, 19, 20.

| Old # | State now | Evidence at 38d4a4bc |
|---|---|---|
| 5 | open (partly) | `N:1451` `add_ask`; not re-read in depth |
| 9 | open | `U/rows/compact.rs:57-68` |
| 10 | open | `U/rows.rs:1025-1027`, `compact.rs:96-119` |
| 11 | open, in flight | `compact.rs:16` "Agent"; `A/subagents.rs:31` "Task"; `N:3743` `subagent: None` |
| 16 | open | `O/panel.rs:1200` "Latest turn" |
| 17, 63 | open | `O/panel.rs:89-105`: `PanelHit` has no shell row |
| 29 | open | `N:2331` `reasoning: 0` |
| 30, 31 | open | `N:3565` `started: None`; `N:3741` `duration_ms: None` |
| 32 | partly | `N:3716-3725`: card from the call's input |
| 34 | open | `set_awaiting` is called only at `C/paint.rs:356` |
| 35 | **partly, changed** | `N:3745-3757` now marks a call nobody answered; a rejected or stopped call is still "failed" (`N:3731`) |
| 36 | open | `A/shown.rs:28-44`: no kind for an interruption |
| 39, 40 | partly | `B/app/pointer.rs` native arm: goal text, "paused", the tab's handover point; no rounds, no limit wait |
| 44 | open | `O/mod.rs:472` |
| 50 | open | `U/input.rs:432-435, 442-445, 455-458` |
| 53 | open | `U/rows.rs:354-358`; `O/mod.rs:3130` |
| 54 | open, in flight | `compact.rs:63, 76, 115` pass no files |
| 55 | open | `N:3742` |
| 56 | open | `N:3705` |
| 57 | open | `N:1798`; tip at `O/mod.rs:78` |
| 61 | open | `O/mod.rs:565` hides the box when a child is shown |
| 64 | **unclear** | The panel has a Retry button (`O/panel.rs:1574`, `:551` → `Command::RefreshMcp`); whether `N` acts on it was not confirmed |
| 65 | open | `O/panel.rs:685-694`: four tabs, no Outputs |
| 67, new 4 | open | native tab menu (`T`, `native_tab_menu_items`) has neither item |
| 76 | open | nothing in `A/` or `B/native_chat_tab/mode.rs` |
| 52, 58, 59, 60, 62 | not rechecked | |
| W4 | open | `B/opencode_tab.rs:30` |
| W15, W16, W17, W20 | open | `O/asks/layout.rs:61,63`, `O/asks/draw.rs:360`; `O/mod.rs:78`; `B/opencode_chat/session/send_now.rs:27`; `B/opencode_chat/types.rs:168` |
| new 1 | open | no `status.compaction` set for an automatic summary in `N` or `T` |
| new 2, new 3, new 5 | open | `N:3636`; `A/session.rs:2270` (`stop_children` only; one stop is being added on links-and-agents); `O/mod.rs:1568-1575` |

### Doubled

These are one cause each, listed as several findings, and were scheduled as several items:

- **9, 10, 11 (row half), 54 (chips), 65 (chips):** the compact path. One branch (step 2).
- **30, 31, 32, 35, 36, 55, 56, 59:** the second decoder `N` `item()`. One branch (step 3).
- **16, 17, 58, 60, 63, 65, bug 4, new 3:** the second side panel. One branch (step 4).
- **34 and the cards' missing content (5, new 2):** the card knows the call, the row does not know the card.

### Wrong or out of date

- Checklist row 35 says `denial: None`; main sets one kind.
- Checklist row 64 says "No retry"; the button exists, only the native answer to it is unknown.
- `brief-transcript.md` item 6 says "the detailed timeline as in Claude tabs" and then treats `compact.rs` as the thing to extend (item 7: "compact.rs sets `files: None`"). After OpenCode's removal the right change is to leave that file, not to fill it.
- `brief-transcript.md` branch 1 moves `item`, `running_steps`, `form_ask` into a new file. If step 3 is taken, two of the three are deleted.
- The old audit's "features checked and already present" lists "Message and code copy operations" as equal; they are, except the order of feedback (50).

### Missing a brief

F4, F7, F18, F22, F27, F29, F47 and F54 below have no brief. So do the app-level checks that the old audit's last section named and no branch took: closing, find, rename and similar still ask `tab.pane` or `tab.opencode_chat` one by one.

### Is the order right for daily use?

No. The planned order is viewers (nothing visible) → transcript and panels → larger parts, and inside the transcript brief the timeline and clickable paths are items 6 and 7 of 11. What the owner meets on every turn is the folded timeline, dead paths, dead subagent and worker rows, and missing times. Those come first in the order of section 1. Inside the panels brief the order (worker card, shells, …) is right.

---

## 3. Part 2: the fresh audit

Class: **MUST** = must match; **DESIGN** = a choice for the owner; **N/A** = does not apply (Claude Code or its terminal is the reason). Frequency: daily, sometimes, rare. "Old" = number in the old audit or checklist; "new" = not in either.

### 3.1 Message rows, tool rows, groups

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 1 | Tool calls are one folded line ("Edited 2 files · Ran 3 commands"). No run with steps on a timeline, no line per call; even a single call is inside a group. An edit is not a card with its file name and +n −n until the group is opened | `U/rows.rs:1056-1079` (runs, steps, solo calls), `:1241-1266` (edit card) | `U/rows.rs:1025-1027` → `compact.rs:96-119` | daily | S-M | MUST | 10 |
| 2 | A running run does not say what it does ("Running cargo bench"); it says "Running 1 command" | `U/rows.rs:1127-1135`, `:1147-1155` | `compact.rs:244-255` | daily | with F1 | MUST | new |
| 3 | An answer that is followed by tool calls has no Copy button and no time | `U/rows.rs:1217-1222` ("Every answer has Copy", owner, 2026-12-04) | `compact.rs:57-68` | daily | S | MUST | 9 |
| 4 | "Context compacted" is not a card: it is a folded line "1 Notice". Every other notice is folded the same way | `U/rows.rs:1226-1238` (card with local time) | `compact.rs:28`, `:104-105`; made at `N:3711` | sometimes | with F1 | MUST | new |
| 5 | A failed or denied call inside a run is counted on the run's line ("2 denied · 1 failed"); native shows the name of one failed tool only | `U/rows.rs:1108-1137`, `:1453-1457` | `compact.rs:168-170` | sometimes | with F1 | MUST | new |
| 6 | A subagent's call is an ordinary tool inside a group: no name, no state, no way to its conversation from the row | `U/rows.rs:1329`, chip "Open agent transcript ›" `U/paint.rs:365-373` | `compact.rs:16` (knows "Agent"), `A/subagents.rs:31` ("Task"), `N:3743` | daily | in flight | MUST | 11 |
| 7 | Once F6 is wired through `compact.rs`, a running subagent's row will read "Updated", a finished one "Completed", any other state the code's own name for it ("Unknown", "Failed") | row title from the tool's words, `U/rows.rs:1292-1307` | `compact.rs:86-90` | daily | S | MUST | new |
| 8 | Paths and folders in answers and tool rows cannot be clicked | `U/rows.rs:1052, 1075` pass `m.files`; opened at `U/input.rs:343-349` | `compact.rs:63, 76, 115` pass none; `B/view/model.rs:1008` (map stays empty) | daily | in flight | MUST | 54 |
| 9 | No file chips under a turn that wrote Markdown files | `U/rows.rs:1039-1042, 1157-1163, 1512-1534`; `U/paint.rs:171-190` | not reached | sometimes | S after F8 | MUST | 54 |
| 10 | No chips or pictures for what a turn produced (outputs) | `U/rows.rs:1031, 1081-1095`; `U/paint.rs:191-200` | `B/view/model.rs:1010-1011` empty | sometimes | M | MUST | 65 |
| 11 | A picture a tool returned is not shown | `R:1299-1302`; `U/rows.rs:1330-1334` | `N:3742` | sometimes | M | MUST | 55 |
| 12 | A finished call shows no duration | `U/rows.rs:1308` | `N:3741` | daily | M | MUST | 31 |
| 13 | A running call has no clock of its own. Checked: a Claude chat has none either (no start time on a tool row in `U/rows.rs`); the slot is the native working line's own detail | none | `N:3565` `started: None`; shown at `O/mod.rs:1597-1601` | daily | M | DESIGN: fill native's own clock or leave it | 30 |
| 14 | A call that waits for the user's permission looks like a running one; Claude says "Waiting to run …" and "waiting" | `U/rows.rs:1150-1151, 1251`; set at `C/paint.rs:356` | never set | daily | S-M | MUST | 34 |
| 15 | A call the user rejected, or one cut by Stop, reads "failed". Claude names who refused it and why | `U/rows.rs:1293-1300, 1321-1325` | `N:3726-3732`; only "unanswered" has a reason, `N:3745-3757` | daily | M | MUST | 35 |
| 16 | No "Interrupted" line where the user stopped a turn | `R:1328-1330`; `U/rows.rs:1436` | `A/shown.rs:28-44` | daily | S-M | MUST | 36 |
| 17 | A message that was queued while a turn ran does not keep its mark after it is sent | `ItemKind::Prompt { queued }`, `U/rows.rs:1039` | `N:3705` | sometimes | S | MUST | 56 |
| 18 | A command moved to the background has no "background" badge on its row, and nothing to click to reach its shell | `U/rows.rs:1030, 1073`; `U/paint.rs:155-161`; `U/input.rs:382` | model has no shells (`B/view/model.rs:1012`); `Release::Shell` is dropped at `O/mod.rs:3244` | sometimes | M | MUST | new (part of 17) |
| 19 | An edit shows what the model asked for, not the patch that was applied, and has no line numbers | `R:1648`; `U/rows.rs:1255-1264` | `N:3716-3725` | daily | M | MUST | 32 |

### 3.2 Buttons under messages, right click, copy

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 20 | No button under a prompt to go back to it; only the right-click item | `U/paint.rs:308-310` | `O/mod.rs:472` switches it off; menu at `O/mod.rs:3127` | daily | S | MUST | 44 |
| 21 | No Branch button, and no branch after an answer at all; "Fork from this prompt" exists by right click on a prompt only | `U/paint.rs:311-313`; `U/rows.rs:354-358`; `Release::Branch` `B/view/mod.rs:1195` | `U/rows.rs:354-355` (none for a memory model); `O/mod.rs:3128-3131`; `Release::Branch` dropped at `O/mod.rs:3244` | sometimes | M | MUST | 53 |
| 22 | The same two actions have different names: "Rewind" and "Rewind to here…" against "Undo to here…"; "Branch" against "Fork from this prompt". If F20 is switched on as it is, the button will say "Rewind" and the menu "Undo" in the same tab | `U/paint.rs:309, 312`; `U/select.rs:282` | `O/mod.rs:3127, 3130` | daily | S | DESIGN: one word for each | new |
| 23 | "Copied" appears before the clipboard took the text | `U/input.rs:447-450, 460-463` | `U/input.rs:432-435, 442-445, 455-458` | rare | S | MUST | 50 |

Right-click menu (Copy, Quote reply, Select all, Copy message), selection, find (`U/find.rs`), picture viewer, "Load earlier", "Jump to latest", the unread mark and Markdown drawing (`U/rows.rs:872-887`) are the same code on both sides. No difference found.

### 3.3 Permission and question cards, plan mode

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 24 | Before allowing an edit or a new file, the card does not show the change; other tools do not show their arguments | `C/question/cards.rs` (not re-read) | `N:1451` `add_ask`; `O/asks/layout.rs` draws resources only | daily | M | MUST | 5 |
| 25 | The cards use other words for the same answers. Claude: "Do you want to proceed?", "Yes", "Yes, and don't ask again for …", "No, and tell Claude what to do instead". Native: "Permission request", "Do you want to allow this?", "Allow once", "Allow for this session", "Always allow …", "Reject", "No, and tell the agent what to do instead…" | `C/question/stream_card.rs` | `O/asks/draw.rs`, `O/asks/layout.rs` | daily | S-M | DESIGN: which words; native's scopes have no Claude wording | new |
| 26 | A question's option previews are dropped | `C/question/preview.rs` | `N:3636` `form_ask` | sometimes | S-M | MUST | new 2 |
| 27 | A question card with no fields offers "Open in terminal" as its main button, and three texts send the user to "OpenCode's terminal". A native tab has none. Whether a native question can reach these was not confirmed | none | `O/asks/layout.rs:61, 63, 705`; `O/asks/draw.rs:360, 608` | rare | S | MUST | W15, button new |
| 28 | Plan mode and the plan card ("Approve this plan?") do not exist | `U/rows.rs:1312` (plan always open); `C/stream.rs` (`/plan`) | nothing | sometimes | L | DESIGN: wanted for native? | 76 |

### 3.4 Working line, compaction, limits

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 29 | While an automatic compaction writes its summary, nothing says so | "Compacting…", `B/view/working.rs:152-153` | line exists (`O/mod.rs:1577-1585`), status never set for the automatic case | sometimes | S | MUST | new 1 |
| 30 | An opened subagent that still runs shows no working line | not confirmed from code that Claude shows one | `O/mod.rs:1568-1575` | sometimes | S | MUST if Claude shows it | new 5 |
| 31 | Native shows the text as it arrives; a Claude chat shows whole messages | `docs/JSON-MODE.md:175` | `O/mod.rs:546`; `U/rows.rs:1176-1178` | daily | none | N/A (Claude Code's records) | new |

The working line itself ("Working… (12s)", "Retrying (2/5)…", "Stopping…") matches Claude's JSON tabs (`B/view/working.rs:138-161` against `O/mod.rs:1577-1595`).

### 3.5 Details pages

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 32 | A worker job's card does not open in place with label, worker, effort, times, start of the reply, "Full result", "Output", "Show call"; a click goes to the Workers tab | `C/side/extra.rs:154, 196-201` | `O/panel.rs:95-96` → `PanelEvent::WorkerJob` | daily | M | MUST | bug 4 |
| 33 | A shell's row cannot be clicked: no output, no "Follow", no "Stop…", no "Show call" | `C/side/extra.rs:123, 138-139`, `C/side/workflows.rs:231` | `O/panel.rs:89-105` | daily | M-L | MUST | 17, 63 |
| 34 | Files lists the latest turn only; Claude lists the session's changed files, each edit, and opens the file | `C/side/paint.rs:245` ("Changed files · from tool results") | `O/panel.rs:1200` | daily | M | MUST | 16 |
| 35 | No Outputs page | `B/view/chat.rs:246-253`; `C/side/paint.rs:247` ("Session outputs") | `O/panel.rs:685-694` | sometimes | M | MUST | 65 |
| 36 | A task does not lead to the place in the conversation that set it | `C/side/paint.rs:680` ("Show the latest plan update") | `O/panel.rs:97` (unfolds text) | sometimes | S-M | MUST | 58 |
| 37 | One running subagent cannot be stopped on its own (being added on links-and-agents) | `C/question/background.rs` | `A/session.rs:2270` | sometimes | in flight | MUST | new 3 |
| 38 | Context and MCP sections exist in the native panel only | none in `C/side.rs` | `O/panel.rs:1269, 1566` | daily | none | DESIGN: keep as native's own | new |
| 39 | Monitors, server tasks and workflow runs have rows in Claude's panel | `C/side.rs`, `C/side/workflows.rs` | none | rare | none | N/A (tools only Claude Code has) | new |

### 3.6 Message bar, welcome screen

The bar is close after #203: model, effort, mode, context, Handover, Compact, Clear, Commands, own commands, Attach, Send and Stop are on both (`O/composer/native_bar.rs:70-80`).

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 40 | The empty tab's hint differs: "Describe a task, / for commands, @ for files" against "Write a message below. Enter sends, Shift+Enter adds a line." | `C/welcome.rs:22` | `O/mod.rs:1558` | daily | S | MUST | new |
| 41 | "Send now" stops the turn; in Claude the message is taken at the next step. Its tooltip speaks of "OpenCode's current step" | `C/queued.rs` | `N:1798`; `O/mod.rs:78, 3785` | daily when queueing | L (S for the text) | MUST for the text; DESIGN for the behaviour | 57, W16 |
| 42 | No box under an opened subagent to message it | `B/view/chat.rs:419-421`; "Message {name}…" | `O/mod.rs:565` | sometimes | L | MUST | 61 |
| 43 | No shell mode (`!`) | `B/view/chat.rs:429-430`; `C/shell.rs` | none | sometimes | L | MUST | 52 |
| 44 | A running command cannot be moved to the background ("Run in background") | `U/paint.rs:136-154` | none | sometimes | L | MUST | 62 |
| 45 | Texts that name OpenCode in a native tab: Take back ("OpenCode would send everything still waiting"), picture limit ("OpenCode accepts up to 20 MiB") | none | `B/opencode_chat/session/send_now.rs:27`; `B/opencode_chat/types.rs:168` | rare | S | MUST | W17, W20 |

### 3.7 Tab strip, menus, window

| F | What the user sees or cannot do | Claude chat | Native tab | Freq | Size | Class | Old |
|---|---|---|---|---|---|---|---|
| 46 | Tab menu has no "Open a copy" and no "Review unfinished work…" | `B/tabcontrols.rs:185` ("Open a copy as …"), `tab_menu` | `T` (`native_tab_menu_items`, ends near `T:4453`) | sometimes | S | MUST | new 4, 67 |
| 47 | The tab's hover text lacks the goal's rounds, what it waits for, and a usage-limit wait | `C/limit_wait.rs:198` (`limit_tab_tip`), used in `B/app/pointer.rs` | `B/app/pointer.rs:192` (native arm) | sometimes | S | MUST | 39, 40 |
| 48 | After "Continue in another folder…" the tab can read "OpenCode · folder" | — | `B/opencode_tab.rs:30` | rare | S | MUST | W4 |
| 49 | No "Split right" / "Split down", no shell beside the chat | `B/tabcontrols.rs:223` | none | sometimes | L | DESIGN | old 4.4 |
| 50 | Closing a native tab ends its turn (the menu says so); a native session does not go on without its tab | Close has no such note | `T:4453`: "Close" · "ends its turn" | daily | L | DESIGN | new |
| 51 | Phone access lists native tabs only; Claude chats are not there | none | `B/remote/mod.rs:328` | sometimes | L | DESIGN (the gap runs the other way) | new |
| 52 | Claude tabs can sleep to save memory; native tabs have no such state | `B/tab_memory.rs` | none | rare | none | N/A (it frees the CLI's process) | new |
| 53 | Cost shows no reasoning share and no split between the chat and its subagents | — | `N:2331` | rare | S-M | DESIGN (Claude chats show no cost at all) | 29 |

### 3.8 Not confirmed from code

- Whether the Markdown reading panel opens well inside a native tab once paths are clickable: the native pane never calls `set_panel` (`U/markdown.rs:217`; Claude: `B/view/mod.rs:829`), so the saved width is not applied. Look at it in the running app when links-and-agents lands.
- Narrow windows: the two side panels have different code for when they hide; the thresholds were not compared.
- How a subagent's conversation is kept on disk, and so whether the Claude reader could show it as it shows Claude's sidechains.
- F27's reach, F30's Claude side, old 64.
- Look (fonts, spacing, colours): the same constants are used wherever the same row style is reached; the visible difference is F1 to F5. No picture was compared.

### Counts

| Class | Findings |
|---|---|
| MUST | 41 |
| DESIGN | 9 (F13, F22, F25, F28, F38, F49, F50, F51, F53; F41 is half and half and counted under MUST) |
| N/A | 3 (F31, F39, F52) |
| Total | 53 |

Of the 53, 14 are new (F2, F4, F5, F7, F18, F22, F25, F31, F38, F39, F40, F50, F51, F52); 6 are in flight (F6, F8, F37 and their parts).

---

## 4. The ten that matter most to a daily user

1. **F1/F2** The timeline is folded into "Edited · Ran · Read" lines.
2. **F8/F9** Paths and folders are dead text (in flight).
3. **F6/F7** Subagent rows have no name, no state, no click (in flight), and will read "Updated" if wired as the code stands.
4. **F32** A worker job's card does not open in place.
5. **F33/F18** Shells: no output, no stop, no badge on the command's row.
6. **F24/F14** The permission card does not show the change, and the waiting call does not say it waits.
7. **F12** No duration on a finished call.
8. **F15/F16** A rejected or stopped call reads "failed"; no "Interrupted" line.
9. **F3/F20/F21** No Copy and time on answers between calls; no Rewind or Branch under messages.
10. **F34** Files shows the latest turn only.

---

## 5. What the old audit missed or had wrong

- **It listed symptoms where there is one switch.** Five of its transcript findings are the compact path, eight are the second decoder, eight are the second panel. It proposed six parallel branches by file; nothing in them removed a cause.
- **It did not say that the open tab ignores the file format chosen so that one reader serves both** (D3).
- **It did not see that the Claude chat already runs without a terminal** (JSON mode), which is what makes "move native onto it" look cheaper than it is: the JSON path is bound to Claude Code's protocol.
- **Missed:** the compaction card folded into "1 Notice" (F4); a run that does not say what it runs (F2); the "Updated" wording (F7); the "background" badge (F18); the two card vocabularies (F25); Rewind/Undo and Branch/Fork (F22); the welcome hint (F40); the "Open in terminal" button (F27); phone access the other way round (F51); closing ends the turn as a choice (F50).
- **Wrong or stale:** 35 (one denial kind exists now); 64 (the Retry button exists); "copy operations already present" without the order of feedback.
- **Right and still the most useful sentence in it:** "make shared operations ask what a conversation supports". No branch was ever given that job.

---

## 6. Proposed order of branches

1. Finish: `native/links-and-agents`, #205, #207, #208.
2. `remove/opencode-tabs`.
3. `native/full-rows` (F1-F5, F7; deletes `compact.rs`).
4. `native/cards` (F14, F24-F27), beside 3.
5. `native/one-decoder` (F10-F12, F15-F17, F19; deletes `item`, `running_steps`, `todo_items`).
6. `native/details-pages` (F18, F32-F37).
7. `native/prompt-actions` (F20-F23) and the small texts (F29, F40, F45-F48).
8. `native/viewers`, when remote mode needs it.
9. `native/larger-parts` (F28, F41-F44).
10. Neutral names.

---

## 7. Questions only the owner can answer

1. After OpenCode is gone, may the compact look be deleted, so that a native tab has exactly Claude's timeline? (Step 3 assumes yes.)
2. Card words: Claude's ("Yes, and don't ask again …") or native's ("Allow once", "Always allow …")? Native's scopes need words Claude's cards do not have.
3. One word each: Rewind or Undo; Branch or Fork.
4. Should "Send now" hand the message to the running turn, as in Claude, or keep stopping it? The first is engine work.
5. Should a native session go on when its tab is closed?
6. Is plan mode wanted for native tabs?
7. Should Claude chats be on the phone too?
8. A shell beside a native chat (split or drawer): wanted?
9. Context and MCP in the panel: native's own, or should Claude chats get them?
10. Is JSON mode meant to become the default for Claude chats? Only then is a later full merge of the two panes worth planning.
