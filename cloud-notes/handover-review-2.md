# Check of the fixes: pull request #215, fix/handover-lands (Fable, second pass)

Commit `fb6c1989` (main merged in at `38d4a4bc`), against the reviewed `77bef026`. Read in the
worktree `.claude/worktrees/handover-lands`. Read only: nothing was built, run or changed. "PROVED"
means proved by reading the code at that commit. Line numbers are of `fb6c1989`.

The merge of main brought only UI files of #206, one test line in `landing.rs` (`TAIL + 1`) and one
sentence of `docs/DESIGN.md`; the fixes are the two commits `0bd53d1e` and `8121e3f5`.

## Verdict

**The fixes hold. Merge.** No blocker and nothing that has to be fixed first. S1 to S4 and M1 to M6
are closed, M7 is dropped as documented. Five small things are new or left over (N1 to N5 below),
all MINOR; by the repository's rule they are fixed in this loop or dropped, none belongs in the TODO.

The failing key test is not this pull request's: it is the stale read of Windows Credential Manager,
a real fault on main, and #214 cures it (question 5).

I was wrong in the first report about mirrors, as the builder says (see "Mirrors").

## 1. The findings of the first report

| | State | Where | How |
|---|---|---|---|
| S1 | closed | `crates/core/src/transcript/handover.rs:633-661`, `crates/core/src/compact/newest.rs:135`, `:187-194` | One test for "the user said": `prompt_clean::main_user` + `user_blocks`. The ask (`rollover::is_ask`, `rollover.rs:214`) and a goal's nudge are in no part (`:640`). `isMeta` and internal records become `Who::Program`: headed "From Claude Code, not from the user", filtered, cut to 400 bytes, not counted in `added`. API errors, sidechains and subagent records are skipped at `:571`. |
| S2 | closed | `handover.rs:770`, `:869`, `:886-890`, `:911-927`; `compact/finished.rs` `fits` | The reader feeds `active::Active` exactly as the view does (`transcript.rs:1168-1183`) and leaves out every entry off the branch, for the summary's evidence, the prompts and the newest messages alike. Work the summary covers that was undone since gives `Fit::Undone` and a new summary (`handover.rs:787-790`, `:915-919`; `landing.rs:267`). |
| S3 | closed by reading; Claude Code's own prompt text not checked | `bins/claude-switch/src/view/chat/in_place.rs:451-463`, `:478-483`; `question.rs:2530-2544`, `:2574-2580`; `question/prompt.rs:181-187`, `:206-208`; `stream.rs:446-465`, `:233-236` | The scope stays after a Yes; `answered` holds the call whose Enter went, so each call gets one. `Read(<path> · lines 1541-1830)` and `· from line N` match only when what stands before `·` is the exact path and what follows is digits. The transcript must still name the lone pending call as a Read of exactly that file. JSON tabs: by request id until `TurnEnded`. New small fault: N1. |
| S4 | closed | `landing.rs:312-382` (`:345`, `:358-359`, `:370-373`), `:95-99`, `:131-139`, `:642-659`, `:189-196` | At the hard limit after three failures `THIN_SUMMARY` goes with the prompts and newest messages, with or without a note; `due` lets that try start although no summary may be paid for. A transcript that cannot be read (`InvalidData`, `InvalidInput`) is asked about at once, any other failure left at the hard limit on the third try. An unpaid failure waits 2, 4, 8 minutes. Notes: N3. |
| M1 | closed | `compact.rs:616-628`, `newest.rs:189`, `:255` | A prompt that is whole among the newest messages is not listed again; one that was shortened there still is. |
| M2 | closed | `in_place.rs:406-407` | `read.automatic &&` now stands before the rest. A Yes on its way gets the same answer each tick (`:410-411`). |
| M3 | closed | `landing.rs:531-533` | A tab without a session ID for the moment still takes the summary written ahead. (`id == session` there compares case, `is_of` beside it does not; harmless as long as IDs are lower case.) |
| M4 | closed | `handover.rs:497-541`, `landing.rs:234-242`, `:262` | One pass: parse, digest of the whole and digest of the first `since` bytes together. A free try is one read of the file. It holds the entries of the whole file until the end, tool text up to 32 MiB (`HELD`, `:109`). |
| M5 | closed as a document fault | `docs/DESIGN.md` ("with or without `[1m]`"), code unchanged at `auto_handover.rs:1198` | The earlier, safer point was the intent. |
| M6 | closed | `handover.rs:556-567`, `:870-876`, `:901-910` | The queue is followed from the file's start. Left over: N5. |
| M7 | dropped, as documented | `newest.rs:219-234`, `docs/DESIGN.md` "There is one note per handover" | Unchanged: an older answer that ends with the marker is left out whole, also one that came in after the summary. |

### Mirrors

The first report called the handling of second copies sound. It was not, for a record with more
than one notification: at `77bef026` `incoming::mirror` asked `task_payload`, which gives the first
matching text only, and `points_to_report` then judged the whole record by it. A record with a
pointer to a hand-back in its first block and another task's result in its second was dropped
whole, and so was one text holding both, and a tool result in the same record.

Now each notification of each text is judged by itself (`incoming.rs:75-129`), tool results of the
record are read before the return for a delivery (`handover.rs:602-625`), and a pointer or copy is
left out only when the report it stands for is found on the active branch (`handover.rs:181-213`).
It errs towards keeping: a copy whose summary is not contained in the report it copies stays, as a
short second line.

## 2. The reader and the rule for tool results

**A user prompt lost: no route found.** Every `user` record that is no delivery and passes
`main_user` becomes a prompt; it is in "User prompts (verbatim)" (cut at 4,000 characters, as on
main) unless it is whole among the newest messages. A message typed while a turn ran
(`queued_command`, origin human) is now there too while it is recent (`handover.rs:715-722`); on
main it was nowhere. A message still in the queue at the end is shown as still queued (`:901-910`).
A record that starts with `<task-notification>` and has no origin is taken for a report, as on main
and in the view: mislabelled, not lost.

**An unanswered result lost: only by room, and then with a pointer.** `answered`
(`newest.rs:208-215`) points to successful results that stand before the agent's last text. That is
right: the model had every result before a text of its own in its context. Results after the last
text, and all failed ones, keep their text (6,000 bytes, 400 once more than 60,000 came in). Before
the summary's end they are subject to the room for older messages (`older`, `:240-263`); a turn too
long for it says "Earlier tool calls of this message are left out".

**The newest work lost: no route found.** A try whose transcript moved is `Moved` (`landing.rs:240`,
`:278`), the taker checks the stamp again and the gate's cover check stands before `/clear`, as in
the first report.

**Undone text included: one narrow case, N2.** Everything off the branch is left out. The summary
itself is redone only when *work* it covers was undone (`Step::work`, `handover.rs:125-127`).

## 3. Enter or approval for anything but a Read of exactly the handover file

**No route found.** Before each key: the first prompt is still the handover's and the only one
(`in_place.rs:423-437`), the session's identity is rechecked (`:469`), the transcript names the lone
pending call of the main conversation as `Read` of the exact path (`question.rs:2523-2527`; a
subagent that may ask, or a second pending call, ends it), it is not the call already answered, and
the screen shows the Read dialog whose path, with or without a line range, is that file and nothing
else after it (`prompt.rs:216-262`). The Enter after a highlight move is written only while the same
rows, the same call and the same turn still stand (`question.rs:3172-3179`, `:3315-3316`). A file
really named `h.md · lines 1-2` would draw the same row, but its transcript path differs, so it is
refused.

A Switch dialog over the window never receives these keys: they go to the tab's terminal. Against
Claude Code's own dialogs the protection is what it was: the screen as last read, fresh and quiet.
That gap is now passed once per Read instead of once in all.

## 4. A loop, or never

**Loop: none found.** A handover without a summary carries at most the room for older messages, so
the new session starts small. The large one at the hard limit (all reports since the summary) is
held by the chain guard: after two handovers in half an hour the next is asked about, and a running
turn is no longer stopped for that (`rollover.rs:344`). A summary redone for undone work is redone
once: the next reading has that work hidden from the start.

**Never: bounded everywhere I looked.**

- Writer broken, at the hard limit: goes without a summary on the third failure. If all three
  happen at the limit they are spaced by the paid pause (2 and 4 minutes at the least; longer when
  the session already paid for several summaries).
- Writer broken, below the hard limit: tried again for good with pauses up to an hour and said
  once, as the design says ("no longer gives up"). Nothing breaks while the context stays there.
- Summary no longer fits (compacted, undone) and none may be paid for yet: waits out the pause, at
  most an hour.
- A later part of the file in a form `part_of` does not know (not `lines a-b` or `from line a`):
  not answered, the chat waits at the prompt. Safe side.
- Older than this change: the first Read must show within `READ_WAIT`, 120 seconds after the send
  (`in_place.rs:97`, `:461`); a model that thinks longer before its first call leaves an unattended
  chat at the prompt. Not part of this fix round.

## 5. The test that failed once

`a_result_arriving_after_a_handover_to_a_replaced_key_is_masked_with_every_key`
(`bins/claude-switch/src/native_chat_tab/keys/tests.rs:401`).

**Cause, by reading: the new session's first read of the key store falls right after the save, and
nothing tells that session of the change afterwards.**

1. `tests.rs:462` → `:241`: `save_at` writes KA2 (`CredWriteW`, `crates/core/src/secret.rs:363-379`).
   `:242` `native_key_saved` flags only the sessions that exist then (`native_chat_tab.rs:4061-4077`).
2. `tests.rs:464` `continue_native_here` makes the destination session with a flag of its own, false
   (`native_chat_tab.rs:4288`, `:4309`), and without reading the key at opening: that is done only
   for a session opened in the background (`:4264-4265`, `:4312`).
3. The first `wait` round (20 ms sleep) sends the armed handover. Its worker reads the key through
   the loader: `keys.rs:24` → `crates/agent/src/keys.rs:29` → `secret/native.rs:50` → `CredReadW`
   (`secret.rs:394-403`). That is some tens of milliseconds after the write.
4. The session keeps what it read (`crates/agent/src/session/keys.rs:146-147`, `:184`) until its flag
   is set, which nobody does.

If Credential Manager still shows KA at step 3, the handover's turn, its title and the turn that
hears of the command's end all carry KA, and `tests.rs:495-500` fails with "unexpected credential
for new session (previous key=true, …)". If it shows none, `for_endpoint` gives an empty key
(`crates/agent/src/keys.rs:31`) and the same assertion fails with "previous key=false".

So the candidate explains it, with one reservation: that Credential Manager shows the value before
for up to about 260 ms is #214's measurement, not something reading can prove. Under load it fits:
other tests of the same binary save and remove entries in the same store all the time.

**#214 would cure it.** Its `secret/entry.rs` remembers what this process wrote for two seconds and
does not give out the value it replaced, nor a gap (`settled`). The test saves and reads in one
process, through `secret::save_at` and `secret::read_at`, both of which go through it.

**Not this pull request's.** #215 touches none of that path (`native_chat_tab.rs`, `crates/agent`,
`crates/core/src/secret*` are not in its diff). "Random" is the wrong word, though: it is a fault a
user can meet on main (a tab that stays on the replaced key after a handover right after saving
it). Land #214 first, or rerun and say so.

To be sure, read the failure's text. The two messages above are the key store. Anything else is
not, and #214 does not touch it: a `wait` that ran out ("…: N requests", `tests.rs:143-145`, 40
seconds each, with a PowerShell start and an MCP stand-in in between), `tests.rs:454` (the MCP
stand-in's lock is counted right after the first turn, without a wait), or `:540`.

## New and left over

**N1. The scope for the handover's Reads has no end of its own once one was answered.** MINOR, PROVED.
`in_place.rs:424`, `:433`, `:454`, `:461`; `input.rs:464-465`, `:714`.
- Sequence: a mode that asks; the first Read is answered. From then on the scope ends only when a
  tick sees the model's latest phase as `EndTurn`, or on the user's input, another prompt, another
  session, or the model paging out its start. A chat whose first turn ends and is woken by a report
  within one poll never shows `EndTurn` to a tick: the scope goes on into the next turns. All that
  time the window wakes every `SUBMISSION_POLL` for it.
- What the user meets: nothing wrong is answered (only a Read of exactly that file ever is); a
  Read of the handover file in a later turn is answered too, against "until the first turn ends",
  and the window polls for as long as that turn runs.
- How likely: the long scope in every handover by file in an asking mode; the miss of the turn's
  end in chats woken by reports, which this branch is about.
- Smallest fix: also end it on a turn boundary after the first prompt (`model.chat.delivery` past
  it), or some minutes after the last answered Read.

**N2. A summary can still tell of a prompt that was taken back.** MINOR, SUSPECTED (I did not read how
the writer's evidence is put together; the turns it is made from hold the prompts, `compact.rs:195`).
`handover.rs:125-127`, `:915-919`; the test's words at `newest.rs:737`.
- Sequence: the summary is written just after a prompt and before any answer to it (written ahead
  while the chat works); the user rewinds that prompt and writes another. No work was undone, so
  `Fit::Fits`: the summary may name the taken-back wish as goal or instruction, beside the newest
  messages that show the new one.
- How likely: rare; needs a summary made within seconds of a prompt, then a rewind.
- Smallest fix: count a prompt before the basis that is hidden now and was not then as undone, or
  leave it and correct the test's comment.

**N3. Notes on S4.** MINOR, PROVED. `landing.rs:631-634` against `:545` and `:622`.
`failed` is set back when a handover lands or a summary written ahead arrives, not when `make`
writes one and the chat moved (`End::Moved(Some)`). With three old failures and that summary later
dropped (undone), the hard limit goes without a summary at once while none may be paid for,
although the writer works again. Rare. Fix: set `failed` to 0 where `landing.finished` gets a new
summary.

**N4. An answer of white space marks the piece before it as the agent's.** MINOR, PROVED, no effect
worth a change. `newest.rs:164-171`: when the text is empty after trimming no piece is added, and
`last_mut().filter(|p| p.at == at)` then finds an earlier piece of the same record.

**N5. The queue still goes by count for an entry without text.** MINOR, SUSPECTED (no such record
seen). `handover.rs:559`: an `enqueue` whose content is no string or is empty is not put in, but
its `dequeue` takes one out. A delivered message could read "still queued (it may arrive again)",
or a queued one be missed. Fix: put a place holder in.

## Not read, not checked

- Nothing was built or run; no test, no CI.
- Other reviewers' reports on this branch; the user's transcripts.
- What Claude Code really draws for a part Read. The builder says `· lines 1541-1830` was seen with
  2.1.355; the test changes a recorded full Read by hand.
- Credential Manager's behaviour (question 5 rests on #214's measurement); #214 beyond
  `secret/entry.rs` and its commit text.
- The files main brought in (`app/`, `dialogs/settings/`, `view/opencode/`).
- `compact/parts.rs`, `compact/storage.rs`, how the writer's request is built (N2).
- `auto_handover.rs` outside its diff and the places named above; `handover_in_place`,
  `in_place/stream.rs`, `question/screens`, `submission`.
- `compact/withheld.rs` only as a diff: the new patterns were not tried against inputs, and its
  slicing was checked by eye only.
- The old `handover.rs` line by line against the new one; I read the new file whole.
