# Switch changes ranked by likely saving per engineering day

For the coordinator · 20 December 2026 · source snapshot 21b0732d

Build 1 first. Prototype 2 and 3 with its measurements. Numbers refer to a local study. Codex scores use the [standard credit table, checked 20 December 2026](https://developers.openai.com/codex/pricing/) as a comparison scale. No job gets assigned a percentage of the weekly allowance. Estimates overlap.

Paths below use **Core** for `crates/core/src/` and **App** for `bins/claude-switch/src/`. Sizes are rough single-developer days including tests. No app changes were made.

## 1. Show the cost of this job and its branch · 3–5 days

**User sees** separate columns for this job, session total and branch total. Expanding a job shows fresh input, cached input, output, reasoning within output, model, effort and whether the data are complete. One apparent 452.22M job added 30.05M. Summing reported Sol totals gave 6.98B against 2.03B in actual responses. This fix improves every routing decision. Its direct saving is zero.

**Existing pieces** include the Workers log, effort and details. Native P9 already estimates cost for a tab. Neither is a cross-job ledger.

**Build** from Core `bridge.rs`, `Job::parse` and `scan_all`. Add optional session and task fields. Use the event handling in Core `bridge/log/codex.rs`, `Pending::observe`, as the format reference. Read the sibling log independently from byte zero, off the UI thread. Core `bridge/log.rs` can begin near the tail for display. Store an offset and a rotation check. Accept usage updates only for a turn started by this job. Prefer response records when locally available and deduplicated. Fall back to the change in monotone totals across known boundaries, then sum last updates with an uncertainty flag. Never add the sources together.

Join by state folder and job ID through App `worker_calls.rs::fill`. Snapshot worktree, branch and base revision at launch when available. Allow a manual task tag across directories. Put totals in App `workers_tab.rs::detail_facts` and `draw_details`. Store numbers locally. Leave unsupported providers blank.

**Risk and test**. A resume can replay a previous turn before the new one starts. Test two turns, replay, truncated logs, counter resets, cancellations, detached heads, branch reuse and duplicate folders. Replay the 422.17M to 452.22M case and require 30.05M once, including after restart. Flag disagreement instead of claiming precision.

## 2. Finish a handover once · 2–4 days for the first fix

**User sees** a pending handover with its latest complete note, a count of newer events and a visible retry reason. Two chats produced 67 and 85 marked replies. Earlier marked replies across nine chats contained 93,238 output tokens. Preventing half would save about 4.2% of coordinator output.

**Already planned** in `docs/TODO.md` lines 57–73, including retries, intervening reports and newest-note retention. Coordination focus exists. Native already supports compaction. Prioritise this item inside that work.

**Build** in App `auto_handover.rs::auto_handover_tick` and `start_auto_handover`. Track the transcript position of the last accepted note. Use Core `rollover.rs::marker`, `note` and `compose` to retain one complete note plus subsequent changes. Stop asking for another full note on each wake. Use Core `compact/focus.rs::built_in` for Coordination and `compact.rs::make` for the summary. Keep live jobs, revision, pending decisions, tests and merge order. Preserve recent evidence and earlier explicit user constraints. Show a retry reason and fall back to the saved note plus new turns if summarising fails.

**Risk and test**. A newer note may be incomplete. Do not delete transcript history. Simulate 85 markers, a rule changed halfway, one late blocker, restart and a failed summary. Require one current note, the changed rule, complete pending work and exactly one blocker delivery.

## 3. Offer a bundled review and fix pass · 2–4 days

**User sees** one review checklist per change, with findings awaiting fixes, evidence and reviewer disposition. After two unsuccessful passes show “Resolve disagreement” and the open items. Third and later runs represented 41% of the day's score. Reducing that work by a fifth would save 8.3% under the stated assumptions.

**Existing pieces**. App `worker_calls.rs::fill` links jobs to calls. App `opencode_chat/session/worker_runs.rs::from_tool` recognises worker launches. Native A5 tracks worker jobs. These do not certify a reviewed revision.

**Build** on 1. Add a local change ID, base and reviewed head, reviewer session reference and structured finding rows. Offer two copyable briefs in App `workers_tab.rs::draw_details`. The first requests one full review. The second includes the complete fix list, revision range, test evidence and unresolved findings. Ask the reviewer to inspect the changes and affected interactions. Keep a full-review option.

**Risk and test**. A later job can be unrelated. Require an explicit change link. A clean reply alone cannot authorise merging. Test a changed base, stale head, missed finding, reopened bug and third legitimate fix. A blocker must survive every handover. Compare reopens, failed integrations and usage per accepted change.

## 4. Suggest a plan and effort before launch · 2–3 days

**User sees** the remaining weekly allowance beside a task choice. A routine build offers GLM if its allowance is known to be healthy. A review keeps Astra high. Medium Sol workers accounted for 16.3% of the score. Moving half would release 8.2% before rework. No measured causal saving from lowering effort.

**Existing pieces**. Core `workers.rs::bills` and `job_effort` know the plan label and effort. App `workers_page.rs::rows` and `bridge_job_effort` display configured workers. Native P7 has an effort picker. App `usage.rs::reading` and `usage_warnings.rs::observe` already handle usage and thresholds.

**Build** an optional recommendation and copyable launch settings. Use existing readings only. Show age and reset, plus manual remaining-room input where no reading exists. At 60/80/95% suggest routing, serial work or holding new jobs. Show the latest shared change once per plan. Keep the existing account display and controls. No additional endpoint calls, silent worker substitution or automatic account changes.

**Risk and test**. A nominal effort may be unsupported. Test stale readings, weekly reset jitter, no GLM data, unavailable workers and review jobs. Compare like-sized tasks including subsequent fixes. Reject a cheaper route if more defects escape.

## 5. Batch routine reports at the source · 4–7 days with bridge support

**User sees** one digest per coordinator every five minutes when results overlap. Blocked work, failures, approvals and critical findings arrive immediately. The timing replay grouped 64 of 166 likely worker starts. The upper estimate is 4.9% of all coordinator calls.

**Existing pieces**. The TODO covers holding reports during handover. App `workers_tab.rs::poll_workers` observes job state. `crates/claude-cli/src/turn.rs::read` recognises notifications after delivery. Hiding rows in the app cannot prevent a Claude turn.

**Build** an opt-in group wait in the worker bridge or coordinator's waiting tool. Key queued IDs by owner, destination and batch. Flush on a fixed deadline, dependency release, immediate event or manual request. Deliver only outcome, revision, test result and evidence pointer. Persist acknowledgement and transfer pending IDs through App `auto_handover.rs::start_auto_handover`. If the terminal owns delivery, offer a single grouped wait brief and label automatic batching unavailable.

**Risk and test**. Never swallow a report. Simulate simultaneous completions, duplicate callbacks, an urgent failure, two owners, a crash and a handover. Verify bounded delay and one delivery per ID. Track actual coordinator calls and time until the next useful action.

## 6. Warn about a costly continuation · 2–3 days after 1

**User sees** “Continue” and “Fresh with brief” beside the last input size, cache share and recent call count. Of 45 large resumes, 17 began with at least 100K fresh input. The restart simulation ranged from a loss to a modest gain.

**Existing pieces**. Native compaction and the earlier idle-handover proposal address tab history. This is a Codex worker decision. Keep the Claude rollover default unchanged.

**Build** from 1 in App `workers_tab.rs::draw_details`, using the last response's input size, never lifetime tokens. Start with a soft alert at 200K when the user expects a new phase. Estimate whether avoided repeated input outweighs the new brief and file reads. Core `compact/focus.rs::built_in` supplies a template pattern. Assemble the short brief from the change record, failed attempts, constraints, revision, evidence links and next step. Preview locally. Preserve the previous session.

**Risk and test**. A warm fix can be cheaper and safer in place. Test a warm two-call fix, a cold 300K continuation, compaction, missing usage and a long new investigation. Measure re-reading and regressions through final approval. Do not auto-reset.

## Release test

Start in observation mode on comparable changes. Compare the next ten matched pairs by completed-change score, wall time, number of review returns and defects after integration. Keep full review and merge checks identical. This is a pilot. Stop a trial on lost instructions, missed notifications, weaker verification or an unsafe merge. Keep raw measurements separate across plans.

