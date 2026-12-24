## Review of `19539d87..5b849280`

| Previous finding | Result | Reason |
|---|---|---|
| 1. Draft overwrites another window’s winning change | **Fixed for the reported sequence** | `dialogs/settings/remote.rs:169–173` now rebases the draft only when the original saved value survived. A different conflict remains below. |
| 2. Older reload restarts the server | **Partly fixed** | `state/recovery.rs:98–103,165–182` excludes Remote from native reloads and preserves intervening reads. The ordinary-save logic assumes an ordering that is not guaranteed. |
| 3. Obsolete fields during an unrelated save | **Fixed** | `state/recovery.rs:140–149` updates untouched fields individually while retaining local edits. |
| 4. Empty hostname accepted | **Fixed** | `dialogs/settings/remote.rs:52–60` validates hostname, Team domain and App AUD before allowing an empty email list. |
| 5. Incorrect synchronization documentation | **Fixed for the nominal intervals** | `docs/REMOTE.md:27–30` distinguishes three seconds when enabled and 30 seconds when disabled. Finding 3 below can extend that delay. |

## Findings

### 1. BLOCKER — A queued Remote edit can silently overwrite another window’s saved change

**Files** — `state/recovery.rs:140–147,188–190,210,250–253`, `remote/mod.rs:110–125`

**Steps**

1. Both windows have port P.
2. A changes an unrelated setting, such as **Show sessions archived**, while its writer is busy.
3. A enters port R before that save finishes.
4. B saves port Q.
5. A's independent Remote read observes Q while its first save is still pending.
6. Let A's writer finish.

The new `follow()` calls change `job.sent.remote.port` from P to Q but preserve A's pending R. When the original job completes, `carry_config_edits()` consequently treats Q as the starting value for A's edit. The follow-up save writes R over Q without reporting a conflict.

The same sequence works with email addresses. Both windows eventually agree on the overwritten value.

The new test at `dialogs/settings/remote.rs:881–920` exercises this ordering with different fields, which misses the conflict.

**Likelihood:** Low, but realistic with two windows and a busy writer. The overwrite is permanent.

**Evidence:** PROVED by source control flow.

**Smallest fix:** Preserve the original comparison value for fields already edited locally when adopting an independent read. Updating what Settings displays must not erase the evidence of a same-field conflict.

### 2. SHOULD FIX — An earlier independent read can override a newer successful save

**Files** — `state/recovery.rs:165–170,181–182,200–201,257`, `remote/mod.rs:268–291`

**Steps**

1. Remote is off on port P.
2. A enters a new port Q while its settings save is queued.
3. B enables Remote. A's independent read observes it enabled.
4. B disables Remote again before A's queued save reaches the file.
5. A's save succeeds, writing port Q with Remote disabled.

`newest()` preserves the previously observed `enabled = true` because it differs from the value when A submitted its job. It combines that earlier value with the newly saved port Q.

A can therefore start a server on Q even though the successful save returned Remote disabled. The next independent read normally corrects this within three seconds.

The new test at `state/recovery.rs:386–425` covers a job that read the file **before** the independent read. It does not cover a queued job that reads the file **after** it.

**Likelihood:** Very low. It requires two switch changes during the outstanding save.

**Evidence:** PROVED by source control flow for the stated ordering.

**Smallest fix:** Establish the ordering of the actual file snapshots, or perform a fresh asynchronous read before applying contradictory results. Comparing field values alone cannot establish which snapshot is newer.

### 3. SHOULD FIX — Native settings reloads can indefinitely postpone Remote synchronization while off

**Files** — `state/recovery.rs:80–105,257`, `remote/mod.rs:221–228,268–272,363–365`

**Steps**

1. A has Remote disabled.
2. B enables it.
3. B continues changing unrelated settings at intervals shorter than 30 seconds while A processes its normal refreshes.
4. Observe A's Remote page.

Each changed configuration file triggers a native-settings reload in A. This commit removes Remote from that reload, but completing it still calls `remote_saved()`. Because A believes Remote is disabled, `configure()` clears any outstanding Remote read and schedules another check 30 seconds from now.

Repeated unrelated saves can therefore keep A disabled indefinitely. Even one reload can delay takeover beyond the documented interval.

**Likelihood:** Occasional during simultaneous configuration in two windows.

**Evidence:** PROVED by source control flow.

**Smallest fix:** Preserve the existing Remote read and deadline when a native-only reload leaves Remote unchanged.

## Other checks

- First setup remains possible. Untouched empty fields create no draft and therefore trigger no validation.
- Refusing an invalid value consumes the draft without trapping keyboard focus or preventing Settings from closing.
- I found no separate regression that directly discards unrelated settings or introduces a new disk wait on the window thread.

I reviewed the requested diff and directly relevant callers only. No files were changed, and no builds or tests were run.

**MERGE AFTER 1, 2, 3**
