# Fable 5.2 high, Composer #203 (merge 663cf0d, code read at 38d4a4b), 2026-12-23

Cloud review, read-only. Verdict: NOT SOUND as merged: 2 blockers, 4 should fix, 11 minor. None of 1 to 6 is fixed on
fix/small-faults at 37d9a97b. Not yet checked against the code by us.

## Blockers

1. **A waiting message that starts the next turn runs while the tab shows idle, without Stop.** PROVED; older than the
   merge. bins/claude-switch/src/native_chat.rs:2284 (Event::Taken only removes the row), :2431 (Event::Idle sets
   idle), crates/agent/src/session.rs:4131-4150 (the session starts the next message itself). Sequence: send 1; while
   its last answer streams, send 2; turn 1 ends, 2 starts itself. For all of turn 2: no Stop
   (composer/native_bar.rs:480), no "Working…", Send now greyed on other rows, finished mark too early. Heals at the
   turn's end, at a card's answer or at another send. The close warning stays right (native_chat_tab/work.rs:145).
   Likelihood high. Fix: in Event::Taken, `if self.status.run == RunState::Idle && self.session.is_running() {
   self.start_turn() }`. Tried in a copy: Running; 106 of 107 native_chat:: tests passed
   (refreshed_permission_card_updates_reason_when_rules_change failed, wants a path outside /tmp; NOT confirmed
   as unrelated).
2. **Up in the empty message box goes into a waiting permission card, and the next keys answer it.** PROVED; routing
   older, but the merge gave Up the meaning "recall". view/opencode/mod.rs:3488-3495, before composer/recall.rs:491.
   A card waits, box empty, Up: focus in the card's "what to do instead" field. Then Escape declines (asks.rs:1248);
   text and Enter decline with that text; Up three times and Enter on a shell card sends AlwaysWide, saving "all shell
   commands" for the folder (native_chat.rs:1365). Declines occasional, wide approval rare but silent and lasting.
   Fix: `&& !self.native` on that condition; Tab still enters the card (mod.rs:3479).

## Should fix

3. **A very long conversation cannot be shortened; each try spends 24 requests.** PROVED; from the merge.
   crates/agent/src/compaction/evidence.rs:26 (MAX_RECOVERY_REQUESTS = 24), :279-284, :409-436. The cap also counts
   the first request of each 60,000-byte excerpt, so above about 1.4 MB of text since the last summary (about 350,000
   tokens) it cannot finish. Happens after a change from a 1M to a 200K model (refused, summary fails, again on every
   send), with Compact or the idle summary on a reopened tab of that size (up to four tries), or when the catalogue's
   window is larger than the real one. Not a summary inside a turn whose cached request fits. Uncommon at the default
   250,000 tokens. Fix: cap = number of parts + 24. Proof: 1.19 MB, 21 requests, OK; 1.66 MB, 24, fails; without the
   cap 29, passes. Beside it: the turn ends as kind Other, so the "hand it over" advice is missing
   (native_chat.rs:2498).
4. **A message typed while a permission card waits overtakes one already waiting.** PROVED; older.
   crates/agent/src/session.rs:2705-2723: while a card waits `running` is false, so the new message starts at once and
   the queue is ignored. Turn runs; send A (queued); card; type B: the chat reads first, B, A. Low to moderate. Fix:
   not running and queue not empty: push the new one to the back and start with the front.
5. **An "Unsent draft" row vanishes when the tab is rebuilt with an empty box.** PROVED by a subagent's test, not rerun;
   from the merge. native_chat_tab.rs:1278 (restore_ui_state(ui_state, true)), with :1148 and :4274-4276. Draft row
   and empty box, then change model or effort (also /mcp allow, folder move): the text goes into the new box, then the
   old empty composer replaces it, and autosave drops it. Low likelihood, silent and permanent. Fix: keep the old
   composer only if it has content or the new box is empty, as :5673 does.
6. **A correct context window is lowered by 20 percent and saved for that model.** PROVED in the agent crate; the
   saving traced only; from the merge. compaction/overflow.rs:211-219, called from compaction/running.rs:589-592,
   saved at native_chat_tab.rs:5714-5747. The request really is too large and the refusal gives no number: 200,000
   becomes 160,000, then 128,000, for every tab on that model until cleared in Settings. Occasional; needs an endpoint
   that omits the number. Fix: lower only if the reported limit, or the refused request's size, is below the current
   window; otherwise compact and retry.

## Minor

7. A message sent right after Stop comes back as held (session.rs:2705-2708, :4120-4130). Nothing lost. Fix: do not
   bounce messages that came after the stop. PROVED (20 of 20 for the card case).
8. A failed goal review never says why (native_chat/goal.rs:36-55, :385, :505): code fence, extra field, reason over
   300 characters, request error. Fix: error in the note, strip one fence, cut a long reason. PROVED by a subagent.
   Traced only: a reviewer set in Settings stays on the old endpoint after a switch (native_chat_tab.rs:1185).
9. A goal waiting with nothing running has no time limit (goal.rs:469-478, native_chat.rs:3006-3009); the tab counts as
   busy, so Compact, idle summary, folder move and /mcp allow wait. Docs promise 20 minutes. PROVED by a subagent.
10. A met goal comes back after a restart as "Paused" with Resume (native_chat_tab.rs:4270, goal.rs:173-195). Fix:
    clear the mark on Met. SUSPECTED.
11. The toast says the handover waits when it was dropped (native_chat_tab.rs:5174-5185): send a message while its
    summary is written. Fix: set handover_waiting or change the words. SUSPECTED; older.
12. A model or effort change reads the whole history file on the window's thread (native_chat_tab.rs:1164,
    session.rs:1068, history.rs:1120, :962). Fix: on a job. SUSPECTED, stall not measured; older.
13. Stop during an MCP call never tells the server (crates/agent/src/mcp.rs:622-625); a browser tool goes on. Fix: a
    task sends the cancel. PROVED by a subagent; older.
14. Send now clicked just as the message is taken stops the turn (native_chat.rs:1801-1811). Fix: skip the stop when the
    session has the message. SUSPECTED.
15. A slash command sent while the target changes becomes a held plain message (view/opencode/mod.rs:802-805); Send now
    sends it unexpanded. Fix: put it back in the box. SUSPECTED.
16. A draft set aside by recall is not saved once the recalled prompt is edited or sent (composer/recall.rs:283-292,
    :360-376). Documented design. SUSPECTED.
17. Wrong notice for a refused shortcut send (view/opencode/mod.rs:844). SUSPECTED.

Dropped by it: Send now as a silent no-op while a card waits (the button is disabled there, mod.rs:2705).

## What held up

No doubled message; none sent to another model than chosen; Stop starts nothing by itself; goals stop at their limits;
keys in the message box do not reach a card without focus; older sessions open.

## Not read, or in part

In part: native_chat.rs, native_chat_tab.rs, view/opencode/mod.rs, composer.rs, session.rs, history.rs, slash.rs,
model_refresh.rs (not its tests), native_bar.rs (send row only), docs/NATIVE-AGENT.md. Not: handover_in_place.rs 1-1274
beyond the diff, session/ledger.rs, docs/DESIGN.md beyond searches, sleep and resume, anything on Windows.
