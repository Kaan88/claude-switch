# GPT-6.3 Astra high, check of the fixes in #215, fb6c1989, 2026-12-23


# PR #215 — Fix verification

**Verdict: MERGE AFTER THE NAMED FIXES.**

Reviewed `77bef026...fb6c1989`, the previous report, and the first-parent history. The merge of main changes only a test expression in the handover implementation. I found no production handover regression attributable specifically to that merge.

The branch fixes several important problems. I would still hold it for credential leakage, missing human instructions, stale continuation notes, and the remaining retry and permission problems.

Everything below is from static inspection. **PROVED** means the indicated execution path follows from the code. **SUSPECTED** means a necessary runtime condition or user-visible consequence could not be established by reading alone.

Paths beginning `core/` refer to `crates/core/src/`. Paths beginning `app/` refer to `bins/claude-switch/src/`.

## 1. Disposition of F1–F13

| ID | Status | Verification |
|---|---|---|
| **F1** | **Still open** | `core/compact/withheld.rs:85–95, 195–215`. The nine previous examples are addressed. Other ordinary assignments, including forms protected by the previous implementation, now survive. See N1. |
| **F2** | **Closed with a new fault** | `core/transcript/handover.rs:787–790, 911–927`, `core/compact/finished.rs:53–61`. Summarize A+B, rewind to A, append C. Covered B is detected and excluded, including at the hard limit. Previously generated version-2 summaries remain a compatibility hole. See N4. |
| **F3** | **Closed with a new fault** | `core/transcript/incoming.rs:75–129`, `core/transcript/handover.rs:589–624`. Pointer followed by independent report, reversed order, and accompanying tool results are handled. The subsequent mirror matching can still discard distinct reports, and the background watcher still takes only the first notification. See N5–N6. |
| **F4** | **Still open** | `app/auto_handover/landing.rs:246–267, 609–640`. Rejected summaries and notes with identifiable obsolete offsets are cleared. A missing offset, or a note overtaken while the writer runs, escapes that check. See N3. |
| **F5** | **Closed** | `app/auto_handover/landing.rs:389–403, 443–466`, `core/compact/newest.rs:177–179`. After restart, a genuine prompt following the summary is detected even when more than 512 KiB of output separates it from the tail. The live equivalent remains in N3. |
| **F6** | **Closed with a new fault** | `app/view/chat/in_place.rs:404–418, 478–484`, `app/view/chat/question.rs:3172–3183`. Minimize after moving the highlight and the pending automatic approval can acquire unattended eligibility. Eligibility can also be retained across a subsequent dialog transition. See N8. |
| **F7** | **Closed** | `core/compact/finished.rs:77–87`, `app/auto_handover/landing.rs:395–403, 453–458`. A transient error gets another lookup. The third unsuccessful lookup deliberately permits proceeding without the cache, as documented. |
| **F8** | **Still open** | `core/transcript/handover.rs:181–213, 743–927`, `app/auto_handover.rs:2137–2205`. Cancellation exists during reading and the original PEM scan is bounded. Recall still builds the full history, has expensive uncancellable processing, and can repeatedly discard its work. See N9–N10. |
| **F9** | **Closed with a new fault** | `core/compact/withheld.rs:156–175, 189–193`. An unmatched example header followed by an ordinary compiler diagnostic no longer consumes the rest of the output. The replacement can expose actual key material in formatted output. See N1. |
| **F10** | **Closed** | `core/transcript/handover.rs:506–539, 957–970`, `core/compact/finished.rs:43–45`. The cache mark comes from the original read even for linked transcripts. The separate oversized-record recovery path still reopens the file. See N16. |
| **F11** | **Closed with a new fault** | `app/auto_handover.rs:826–853, 3022–3054`. Cancelling at 410K no longer immediately reopens at 410K. Cancelling sufficiently close to actual capacity can now require unreachable growth. See N12. |
| **F12** | **Closed with a new fault** | `core/rollover.rs:342–357`, `app/auto_handover.rs:1693–1701`. The third guarded running turn no longer receives `Force`. It can still receive the automatic Stop-hook request for a note. See N13. |
| **F13** | **Still open** | `app/view/chat/in_place.rs:179–181, 404–408`, `app/view/chat/stream.rs:446–464`. The ordinary manual terminal-dialog case is fixed. Accepted idle offers and JSON-tab approvals still bypass the intended distinction. See N7. |

## 2. Remaining and newly discovered findings

### N1 — BLOCKER — Previously protected credentials can now enter the handover

**PROVED · High likelihood**

`core/compact/withheld.rs:71–95, 135–175, 195–219, 240–250`  
`core/compact/newest.rs:72–85`  
`core/compact.rs:230–235, 611–614`

Run a command or obtain a failed or unanswered result containing one of these illustrative values.

| Fictitious input | What happens |
|---|---|
| `password = example123` | The `.netrc` branch intercepts the word and returns no match outside a `.netrc` context. It never falls through to the ordinary assignment parser. |
| `password = "example123"` | Same issue, despite the quotes. |
| `{"token":"abcdefghijklmno"}` | A bare `token` value without digits and shorter than 20 characters is exempted. |
| `ACCESS_TOKEN=1234567890123456` | All-numeric values are exempted even for a qualified token name. |
| `curl -u "alice:example password"` | The password scan stops at whitespace and leaves the remainder visible. |
| `Cookie: session="example123456"` | The cookie scan stops at the opening quote, leaving the value visible. |

The first four include forms the previous filter would withhold.

The private-key change also introduces a regression. A tool returning a private key with a line-number prefix on each line can defeat `key_body()`. Its complete-frame validation rejects the decorated lines and its fallback stops at the first short or non-base64 word. The previous implementation removed the body through the closing marker.

The command list remains an independent exposure even when a successful result has already been reduced to a pointer.

**Smallest fix:** Fall through from unsuccessful special-case parsers to ordinary credential parsing. Keep strong credential assignments protected regardless of numeric content. Make quoted cookie and authentication values consume the complete quoted value. Recognize common line-number decorations when processing a key frame.

### N2 — BLOCKER — A queued human instruction can disappear completely

**PROVED · Medium to high likelihood**

`core/transcript/handover.rs:715–726`  
`core/compact/newest.rs:126–141, 148–150, 240–263`  
`core/compact.rs:190–196, 364–405, 615–625`

1. While Claude is working, the user sends a steering instruction recorded as a human `queued_command` attachment.
2. The instruction changes the task, for example asking Claude to leave a particular file alone.
3. Enough subsequent work accumulates to put the instruction outside the recent-message budget, or Claude compacts the conversation.
4. Switch writes or refreshes the summary and hands over.

The queued instruction becomes `Entry::Came(Who::User, ...)`. `Pieces::take()` consumes it without returning an `Entry::Prompt`.

Consequently, it exists only in the temporary newest-message collection. It is absent from the persistent prompt list and the summary writer's work. Compaction clears that collection entirely.

The successor can receive no record of the instruction.

**Smallest fix:** Record human queued instructions as prompts with their transcript offsets as well as newest pieces. Use the existing `shown` set to suppress duplicate rendering.

### N3 — BLOCKER — A superseded note can still direct the successor

**PROVED · Medium likelihood**

`app/auto_handover.rs:869–879, 1756–1759, 1804–1837, 2810–2851`  
`app/auto_handover/landing.rs:246–277, 294–305, 460–464`  
`core/rollover.rs:181–188`

1. Claude writes a ready note directing the successor to perform task A.
2. Switch keeps the note while waiting for background work or preparing the handover.
3. The user changes the instructions to task B. Either this happens during preparation, or sufficient output follows that the next watcher sample cannot see the intervening prompt.
4. The full landing read includes B.

The full read is capable of answering `user_since()`, but `note()` only checks whether the stored offset is before a rejected basis or belongs to hidden/compacted history.

The old note can still be placed at the top, followed by the explicit closing instruction to continue with its next step.

There is a second hole. `receive_note()` stores `sample.turn`, which comes from the bounded tail's prompt or delivery offset. The final-answer offset is discarded. If `note_turn` is `None`, the rejection check using `is_some_and()` cannot invalidate the note.

Restored notes also receive a synthetic `basis - 1` offset instead of their actual originating record.

**Smallest fix:** Preserve the actual assistant note offset, including in saved state. Before composing or saving, reject a note if its origin disappeared or a genuine later user instruction exists. Treat an unprovable note origin conservatively when the conversation was replaced.

### N4 — BLOCKER — A stale version-2 summary survives upgrading

**PROVED · Low likelihood overall, higher for existing branch users**

`core/compact/finished.rs:43–61, 71–72, 90–100`  
`core/transcript/handover.rs:787–790, 915–919`

1. On `77bef026`, rewind from B to A and continue with C.
2. The old reader generates a version-2 summary which includes the physically retained but undone B.
3. Restart on `fb6c1989` with that saved summary.
4. Make no further rewind before handover.

The fingerprint matches. The new reader only looks for work newly hidden since the saved basis. B was already hidden at that basis, so the old summary passes.

Regenerating the appendix correctly excludes B, but cannot remove it from the already-written summary.

**Smallest fix:** Increment the saved summary version. Alternatively, reject version-2 summaries whose covered history already contains hidden conversational records.

### N5 — SHOULD FIX — Mirror detection suppresses unrelated reports

**PROVED · Medium likelihood**

`core/transcript/handover.rs:164–175, 181–213`  
`core/transcript/incoming.rs:132–136`

1. A report from task A contains a short result such as `done`.
2. A transcript-only notification from task B independently reports `done`.
3. No other copy of B's result exists.

The search prioritizes matching task IDs, then searches **all** accumulated `Came` text using substring containment.

That collection includes other tasks, program messages and queued human messages. A match in any of them suppresses B. A short result can even match part of an unrelated word.

The pointer branch similarly treats a matching task identifier as sufficient evidence that the corresponding report exists.

**Smallest fix:** Deduplicate using task identity and normalized report equality. Only use a text-only fallback when identity is genuinely unavailable, with whole-message matching and a suitable minimum length.

### N6 — SHOULD FIX — Multiple completed jobs can leave a new-tab handover waiting forever

**PROVED for the supported record shape · Live frequency SUSPECTED**

`core/transcript/incoming.rs:27–57, 75–85`  
`core/transcript/background/watch.rs:310–328, 554–585`  
`app/auto_handover.rs:1100–1133`

1. Two background jobs are tracked as running.
2. Their completion notifications arrive in one wrapped record with separate text blocks.
3. No separate completion record arrives for the second job.
4. The handover is configured to continue in a new tab.

The new appendix reader processes multiple blocks. The background watcher still calls `task_payload()`, handles the first matching payload, and returns.

The second job remains open. After the background wait expires, automatic continuation pauses although both jobs finished.

**Smallest fix:** Use the same per-notification classification for background completion tracking. Process each completion before returning.

### N7 — SHOULD FIX — Some user-requested handovers still approve Reads unattended

**PROVED · Medium likelihood**

`app/auto_handover.rs:3507–3551, 3090–3145, 3353–3355`  
`app/handover_in_place.rs:575–585, 679–689`  
`app/view/chat/in_place.rs:179–181, 241–274, 404–408`  
`app/view/chat/stream.rs:229–236, 446–464`  
`app/view/chat/input.rs:394–416`

There are two routes.

**Idle offer.** The user accepts **Hand over** on an idle chat. The job initially knows it was explicitly requested. On success it goes through `continue_auto_in_place()` and becomes `Message::Automatic`. Its Read therefore qualifies for unattended approval.

**JSON tab.** Start a manual file-based handover and minimize before the Read arrives. Stream draining approves the matching request without consulting the window state or `read.automatic`. Stream draining even runs before the minimized state is calculated.

The ordinary manual terminal handover is fixed.

**Smallest fix:** Carry an explicit user-requested versus automatic flag from initiation through delivery. Apply the same window eligibility policy to JSON requests and terminal Reads.

### N8 — SHOULD FIX — An intervening dialog can inherit an earlier unattended approval

**PROVED · Low to medium likelihood**

`app/view/chat/input.rs:415–423, 509–511, 652–658`  
`app/view/chat/in_place.rs:404–418, 1026–1031`  
`app/view/chat/question.rs:3170–3184, 3315–3319`  
`app/view/chat/submission.rs:1105–1124`

1. An automatic handover is allowed to progress because the window is minimized.
2. Switch moves a permission highlight toward Yes.
3. Restore the window with a dialog or menu covering it before the pending Enter.
4. The terminal redraws the expected highlight.

`read.unattended` and `job.seen.unattended` retain their earlier value while writes remain blocked. The new dialog does not start a fresh two-minute wait.

Additionally, submission progression precedes the read-specific eligibility update. An existing question step can act using the preceding tick's authorization.

The broader `window_allows_writes` override is also passed to ordinary question and submission progression, rather than being restricted to the handover operation.

**Smallest fix:** Track why the window is blocked. Recalculate authorization before advancing submissions, restart the timer when the blocking reason changes, and scope the exception to the particular handover operation.

### N9 — SHOULD FIX — A busy transcript can prevent recall and landing indefinitely

**PROVED control flow · User-visible frequency SUSPECTED, medium on busy large sessions**

`app/auto_handover.rs:2137–2145, 2186–2205, 2477–2484`  
`app/auto_handover/landing.rs:234–241, 389–403`  
`core/transcript/handover.rs:743–970`

1. Restart with a large transcript and a saved summary.
2. The watcher starts reading the transcript to validate that summary.
3. A background report, usage record or ordinary bookkeeping append changes the file stamp before the read completes.
4. The watcher discards the sample.
5. Another append occurs during the next attempt.

The expensive recall result is never installed. The next poll can repeat the complete read. The watcher is shared by other tabs, which also wait for this work.

The landing reader has a similar requirement that the complete file stamp remain unchanged throughout reading. It rejects even a harmless append which the later coverage checker could have accepted.

**Smallest fix:** Validate the captured prefix independently of subsequent appends. Retain successful recall results and process the appended suffix separately. Apply conversation coverage checks to the final delivery boundary.

### N10 — SHOULD FIX — Long inputs still have quadratic and uncancellable processing

**PROVED implementation cost · Duration SUSPECTED**

`core/compact/withheld.rs:135–140, 195–198`  
`core/transcript/handover.rs:181–213, 775–782, 911–956`  
`core/transcript/active.rs:241–275`

Three remaining cases stand out.

- Many `-u` arguments without a colon cause `user_password()` to search the entire remaining input for a colon repeatedly. A long generated command or diagnostic can trigger quadratic work.
- Many transcript-only reports and ordinary reports cause repeated substring searches across the entire report collection. There is no cancellation check inside `settle()`.
- A long disconnected parent chain can repeatedly execute `path.contains()` while walking the chain. The traversal terminates, but can be expensive.

The full reader also retains all assistant messages, incoming reports and many other entries. The 32 MiB limit only bounds selected tool bodies.

**Smallest fix:** Bound authentication parsing to one argument before looking for a colon. Index normalized reports by identity and content. Use a set for parent-walk membership and check cancellation during expensive postprocessing.

### N11 — SHOULD FIX — Permanently incomplete and malformed transcripts have inconsistent outcomes

**PROVED · Low to medium likelihood**

`core/transcript/tail.rs:174–203`  
`core/transcript/background/watch.rs:278–305`  
`app/auto_handover.rs:774–781, 1107–1133`  
`app/auto_handover/landing.rs:224–241, 297–299, 336–353, 631–634`  
`core/transcript/handover.rs:867–891`

**Incomplete final record.** Claude exits or stops writing after leaving a partial line behind a valid completed turn. The ordinary tail can still see the previous completed turn. The background watcher returns `Partial`, which becomes `Scanning`. The tab repeatedly clears its stamp and eventually reports a pause, but continues checking the unchanged incomplete input.

Where the landing reader encounters the incomplete record, `whole()` fails and the result is treated as movement. It does not count toward the failure limit.

**Malformed terminated record.** A damaged conversational JSON line ending in a newline can instead be silently skipped by the handover reader. Its bytes still contribute to the digest and covered length. A valid later turn can then cause the handover to proceed despite missing intervening content.

**Smallest fix:** Distinguish an actively growing partial record from an unchanged damaged one. After a bounded number of unchanged observations, surface a persistent read error. Reject malformed recognizable conversational records rather than marking them covered.

### N12 — SHOULD FIX — Cancellation can suppress handover through the remaining context

**PROVED arithmetic · Actual exhaustion SUSPECTED**

`app/auto_handover.rs:826–853, 2495–2499, 3022–3054`  
`core/rollover.rs:32`

On a 200K model, cancel at 198K context. The new minimum growth requirement produces a target of at least 202K.

If the model cannot accept enough additional context, the guard never passes naturally. A sufficiently large context reduction clears it, but the user may reach the model limit before that happens.

The base is also established on the first subsequent sample, so growth between cancellation and that sample is effectively ignored.

The original immediate reopening failure is fixed.

**Smallest fix:** Preserve the growth guard while adding a one-shot emergency exception for a new completed turn near actual model capacity. Record the context at cancellation when available.

### N13 — SHOULD FIX — The chain guard still allows an automatic note request and summary preparation

**PROVED · Medium likelihood for rapid handovers**

`core/rollover.rs:342–357, 485–493`  
`app/auto_handover.rs:1693–1701, 2517–2531, 2564–2566, 2621–2623`

1. Two automatic handovers occur within 30 minutes.
2. The successor reaches the threshold during a running turn.
3. The new chain check correctly returns `Wait` instead of `Force`.
4. `leave_hints()` nevertheless publishes `Hint::Ask`.
5. The Stop hook consumes it and returns `decision: block`, asking Claude to spend another turn producing a note.

Switch can also begin writing a paid summary ahead while the chain permits only a user-approved continuation.

The original forced interruption is fixed, but the third conversation can still be made to do automatic handover work before the user approves it.

**Smallest fix:** Expose the chain's automatic-continuation eligibility and use it consistently for force hints, note requests and speculative summary writing.

### N14 — SHOULD FIX — Failed and unanswered results can be reduced to pointers before selection

**PROVED · Low to medium likelihood**

`core/transcript/handover.rs:109, 149–162, 617–620, 706–708`  
`core/compact/newest.rs:72–84, 98–101, 143–146, 208–215`

1. A finished summary already exists.
2. A tool returns an important failed diagnostic or an unanswered result.
3. Later tool output pushes retained tool bodies beyond 32 MiB.
4. The handover uses the existing summary, particularly at the hard limit.

`Steps::hold()` discards the earlier result body before determining whether the agent answered it. It can also charge the size of the entire assistant record separately for each tool call within it.

The successor receives only the byte-count pointer. The separate failure excerpt does not repair the appendix when an existing summary is reused.

The repository's own large-result test at `core/compact/newest.rs:626–636` confirms the intended eviction behavior. It conflicts with the stated failed/unanswered-result guarantee.

**Smallest fix:** Retain a bounded, filtered excerpt for evicted failed and potentially unanswered results. Charge individual tool input sizes.

### N15 — SHOULD FIX — Large handovers still perform blocking work on the window thread

**PROVED synchronous work · Visible delay SUSPECTED**

`app/auto_handover.rs:392–398, 448–466, 532–543, 2754–2761, 3310–3315, 3357–3375`  
`app/view/chat/in_place.rs:1274–1288`  
`app/handover_in_place.rs:374–385`  
`core/compact/storage.rs:423–428, 468–472`  
`core/util.rs:628–635`

A large hard-limit handover can include substantial accumulated reports. When the terminal becomes ready, the UI path saves that content synchronously, including the private atomic write and file synchronization.

Other paths synchronously reread a kept handover and parse up to 8 MiB of appended transcript data. The coverage routine can additionally sleep four times for 10 ms while checking an incomplete append.

The new full transcript reader itself runs off-thread. These remaining paths can nevertheless produce visible freezes, particularly under slow storage or antivirus scanning.

**Smallest fix:** Move saving, saved-file loading and substantial coverage parsing to a worker. Keep a final inexpensive identity/stamp check immediately before dispatching the guarded operation.

### N16 — MINOR — Oversized native records retain a separate read race and memory exception

**PROVED code path · Low likelihood**

`core/transcript/handover.rs:436–492, 756–764, 793–814, 957–970`

The ordinary linked-transcript fingerprint race is fixed.

For an oversized record, however, the reader reopens `path` and seeks back to the record. The digest still belongs to the initial handle. A replacement between those operations can provide different evidence from the evidence being fingerprinted.

The fallback can also read an entire oversized record into memory if its first 4 KiB contains the native-agent or conversation marker. The 48 MiB limit is therefore not a universal allocation bound.

This primarily affects native transcript recovery, outside the usual Claude terminal path.

**Smallest fix:** Recover oversized records from the same opened file identity and establish a hard allocation limit for the fallback.

### N17 — SHOULD FIX — Changing sessions can throw away a reusable paid summary

**PROVED · Medium likelihood**

`app/auto_handover.rs:2057–2061`  
`app/auto_handover/landing.rs:665–672`  
`core/compact/finished.rs:104–108`

1. Switch writes a summary ahead for session A.
2. The user changes that tab to session B without completing A's handover.
3. `forget_landed()` sees the changed resume ID and deletes A's finished summary.
4. The user resumes A.

The transition is treated as proof that A landed. A manual session change is sufficient to delete the cache, even if the original transcript remains valid.

A second window using the same cache can lose its reusable summary as well.

**Smallest fix:** Forget a saved summary after confirmed successful delivery or expiration. On an unrelated session change, detach the in-memory state and leave the disk cache available for revalidation.

### N18 — MINOR — A shortened ordinary prompt can be printed twice

**PROVED · Medium likelihood with large pastes**

`core/compact/newest.rs:240–258, 267–275`  
`core/compact.rs:615–624, 666–670`

An ordinary prompt immediately preceding the summary boundary is too large for the available newest-message budget.

`older()` shortens the unit but only adds prompt offsets to `shown` when the unit fits without shortening. The earlier prompt list consequently prints another copy, capped independently at 4,000 characters.

This wastes context and can give a long instruction two differently truncated representations.

**Smallest fix:** Keep one authoritative prompt representation. When a shortened prompt is already present, either omit that excerpt and retain the prompt-list version, or mark the excerpt as a reference to the full retained prompt.

## 3. Specific checks that passed

**Ordinary threshold calculation.** I found no new arithmetic regression in the requested default settings.

| Model | Claude point | Force point | Behavior |
|---|---:|---:|---|
| Default 1M model with 400K compaction window | 367K | 403.7K | Agent mode can force |
| Ordinary 200K model | 167K | 167K | Fixed mode waits for completion |

See `app/auto_handover.rs:1193–1236, 1609–1622` and `core/rollover.rs:87–104, 332–348`.

**Terminal permission identity.** I found no confirmed route that approves a different visible tool or file through the ordinary terminal permission reader. It checks the lone pending tool, saved path, session, prompt, visible permission body, choices and highlight. Delayed Enter rechecks the tool and turn. The new line-range suffix support also requires numeric ranges. See `app/view/chat/question.rs:180–203, 2523–2562, 3170–3183` and `app/view/chat/question/prompt.rs:127–161, 180–261`.

The remaining concerns are when approval is permitted and how long that authorization survives. JSON matching also accepts paths resolved with Switch's own `std::path::absolute()` at `app/view/chat/in_place.rs:295–306`. A relative request interpreted against a different CLI working directory is a **suspected** wrong-file risk. I could not establish that Claude emits such a request here. Requiring an absolute path would eliminate that ambiguity.

**Paid retry pacing.** The ordinary per-attachment payment schedule is correctly bounded at 2, 4, 8, 16, 32 and then 60 minutes. I found no immediate same-session paid retry loop through the normal `landing_ended()` path. Session changes, discarded cache recalls and unnecessary chain-guard preparation remain separate sources of repeated expense.

**Intentional filtering exclusions.** Keeping human and agent messages verbatim is consistent with the established behavior. Background reports remain a broader exposure because they can contain copied command output. The documentation acknowledges the limitation. The separate Claude writer still receives failure excerpts, while the consented external-writer path excludes them. I would retain those boundaries and fix the regressions in N1.

## 4. Merge recommendation

The minimum corrections I would require before merging are:

- **N1–N4** for credential protection, human instructions, stale notes and saved-summary compatibility.
- **N5–N8** for report handling and unattended approval boundaries.
- **N9–N13** for forward progress, bounded processing and the chain guard.
- **N14** to preserve the promised failed and unanswered result information.

N15–N18 are additional concrete corrections, with N15 particularly relevant for large real-world sessions.

**What I did not read or verify:** I did not exhaustively review the unrelated settings, appearance, scrolling and OpenCode UI changes brought in by main, every unchanged transcript decoder, the complete Phone access and native-agent implementations, or external toolkit and Claude Code internals. I did not reproduce live CLI timing, benchmark large transcripts, inspect the hosted PR, or verify CI results. No files were changed, and no builds or tests were run.

**VERDICT: MERGE AFTER THE NAMED FIXES.**
