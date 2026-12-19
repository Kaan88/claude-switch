Read `crates/agent/src/tools/edit.rs` and tell me in two sentences how an edit is matched.

Then use Grep to find: every place that calls `write_atomic`, the definition of `MIN_MAX_TOKENS`,
and every test whose name contains `ask`.

Then make two small edits: in `crates/agent/src/tools/read.rs`, change the comment above the line
limit to say "two thousand lines" in words; in `crates/agent/src/tools/glob.rs`, add a one-line
comment above the cap that says why there is a cap.

Then run `cargo check -p claude-switch-agent` and report whether it passed, with the three Grep
findings as a short list.
