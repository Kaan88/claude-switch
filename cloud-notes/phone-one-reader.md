# Pull request #213: the quick read must not touch what saves compare with

The check of 5b849280 (`review-phone-213-astra-6.md`, attached) found one blocker and two smaller faults. Do not patch the three: they have one cause.

**Cause.** The independent read of the Remote settings exists so that the server follows the file quickly. But `adopt_saved_remote` also writes its result into `config_baseline`, `job.sent` and `config`, the values that a save uses to notice a conflict, and `config_applied` then has to guess with `follow` and `newest` which of two snapshots is newer. Values alone cannot tell that. And `configure`, called after every job, throws away the read under way and its deadline.

**Rules that replace it:**

1. **The server has one source: the last independent read.** Only one such read runs at a time, so they are in order. A job's result never configures the server. When a save or reload ends, a read begun before that is dropped and a new one starts at once, so a change saved here still counts within moments.
2. **An independent read never changes what a pending job compares with.** While a job runs, `config_baseline`, `job.sent` and `config` stay as they are; the read is kept beside them, for the server and for what the page shows in fields not edited here. With no job under way and nothing unsaved in Remote, it becomes `config` and baseline, as now. A save then meets the other window's change in the file against its true starting value, and the ordinary conflict check refuses it.
3. **Only the reader sets its deadline.** A reload or save that leaves Remote as it was does not move it later.

`newest`, the use of `follow` on `job.sent`, and `ConfigJob::remote` should go, if nothing else needs them. Keep: the running server's port goes over to the next server, an address no longer allowed is shut out as soon as it is read, a failed save puts Remote back to what is saved and says so, a read that fails changes nothing and is tried again.

If a rule does not work as written, say why before you build something else.

**Tests**, two real app states on one file, both alive to the end: the three sequences of the report (the first also for the email); Remote turned on and off elsewhere while a save here waits; unrelated saves elsewhere every few seconds while Remote is off here. The random test also edits the SAME field in both windows, and it checks two more things: no saved value of another window is overwritten without a message, and the server never goes back to settings older than ones it already used. See the new checks fail on 5b849280.

Nothing else. If main has moved, merge it first (#212 is in, #214 follows). Checks as in ci.yml, one push, stay a draft, follow Linux and Windows to their end. Final message: the commit, lines gone and come, each test, both job results, and the short A to G report.
