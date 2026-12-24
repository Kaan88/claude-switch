# Merging fix/accounts-just-work after fix/handover-lands

Read from fix/handover-lands at 04d1abfe, looked at again at df7d7118 (same places, same conflicts), and fix/accounts-just-work at 6bab9712 (2026-12-22). Nothing here is built or tested.

## Git does not show this: three places in `auto_handover/landing.rs`

On fix/handover-lands a summary that fails ends in `landing_ended` and is tried again with pauses. It no longer reaches
`auto_failed`, where fix/accounts-just-work looks for "You've hit your weekly limit". After a plain text merge the
handover would go on trying on the used-up account. The test `a_summary_refused_for_the_limit_opens_the_dialog_and_is_remembered`
calls `auto_failed` itself, so it would still pass.

1. `landing_ended`, the `Err(why)` arm: after `log_not_landed`, before `auto_land_again`, call
   `if self.failed_out_of_usage(tab, session, &why) { return None; }`.
2. `write_ahead`: return early when `self.tab_out_of_usage(tab)`, so no summary is written ahead on such an account.
3. `take_ahead`, the `Err(why)` arm: a refusal there should be remembered too (`usage.refused`), without opening the dialog
   while the chat works. Take that part out of `failed_out_of_usage` as a function of its own.

Add a test that ends a try with `Err("Claude did not write the summary on Main: You've hit your weekly limit ...")` through
`landing_ended`: the dialog opens with the other account, and no retry is planned. It must fail without step 1.

Check too: a summary kept from before (`landing.finished`) needs no writer. `due_out_of_usage` runs before `landing_due`, so the
dialog opens although such a summary exists. That is right for going on in place (the account cannot answer), but the kept
summary is not offered in the dialog.

## Text conflicts

- `auto_handover.rs`, `auto_failed`: keep both, `log_not_landed` first, then the `failed_out_of_usage` check.
- `docs/DESIGN.md`, "asks first and says so ...": the text of fix/handover-lands, then the sentences from
  "When the tab's account is known to be out of usage" to "the handover waits."
- `CHANGELOG.md`: keep both (also with fix/housekeeping).

## Order with fix/housekeeping

"Open a copy, then delete the original" now proves the whole copy with `fork_digest`. Until fix/housekeeping's list of ignored
run fields is in, real copies may fail that proof, and the original is then kept, with a notice.
