# claude-switch: design history

How some decisions in [DESIGN.md](DESIGN.md) came about: options that were rejected, how older
versions worked, and long investigations. DESIGN.md keeps each conclusion and its reason and is the
one that holds; nothing here describes the app as it is now. Moved here from DESIGN.md on 2026-12-22,
with the original wording of the longer passages kept.

## Claude Desktop's notifications and second windows

- **Desktop toast notifications and second instances** (read from desktop app 19.9903.1.0,
  `AppxManifest.xml` and `app.asar`, 2026-12-14): Switch's own notices only watch Switch's
  terminal/JSON tabs and `notice_clicked` (`bins/claude-switch/src/attention.rs`) never starts
  Claude Desktop; a toast from a Desktop session is posted by Claude Desktop itself via Electron's
  `Notification` (`index.chunk-CuEwp1H5.js`). Every instance of the packaged app unconditionally
  calls `app.setAppUserModelId("Claude_pzs8sxrjxfjjc!Claude")` regardless of `--user-data-dir`,
  `AppxManifest.xml` registers only `Claude` (and `ClaudeDirect` for unvirtualized default-profile
  handoff) with no COM toast activator, and Electron's Windows toast XML carries no
  `--user-data-dir` or profile identifier. For the **first account**, Switch launches
  `claude-desktop.exe` (`Claude_pzs8sxrjxfjjc!Claude`) with no `--user-data-dir` (or via
  `claude --desktop --resume <id>` → `claude://resume?session=<id>` → `Claude_pzs8sxrjxfjjc!Claude`
  with no `--user-data-dir`), which uses the same default `userData`
  (`%LOCALAPPDATA%\Claude-Data\Claude_pzs8sxrjxfjjc`, excluded from MSIX write virtualization in
  `AppxManifest.xml`, or `%APPDATA%\Claude`) and the same Chromium single-instance lock as a Windows
  toast activation, so clicking a toast reaches the running instance and exits. For a **further
  account**, Switch must pass `--user-data-dir=<desktop_dir>` so its profile stays separate from the
  first account's; `index.pre.js` keeps that folder (`chosen: true`) and acquires
  `app.requestSingleInstanceLock()` on `<desktop_dir>`, not on the default profile. When Windows
  activates a toast from that further-account instance (for example after the banner times out into
  Notification Center, where `nZa` removes it from `activeNotifications` on `close` with
  `reason: "timedOut"`), Windows starts `Claude_pzs8sxrjxfjjc!Claude` with no `--user-data-dir`.
  That new process locks the default profile instead of `<desktop_dir>`, succeeds because the first
  account is not running there, and opens a second Claude Desktop window. That second window can
  show the **same session** when the default profile is signed in to the same Claude.ai login (its
  cloud/remote sessions and last-viewed session match) or lists the session from the shared
  `%USERPROFILE%\.claude\projects` transcript folder while the first process's in-process click
  handler also brings the original window to it. **What Switch can and cannot do:** Switch is not on
  the toast-activation path, cannot override the MSIX package's AppUserModelID (Claude Desktop
  resets it to `${packageFamilyName}!Claude` on startup and MSIX only permits manifest-declared
  AUMIDs; `CLAUDE_USER_DATA_DIR` is also ignored in signed builds), and cannot give a further
  account the default `userData` without breaking per-account separation. Fixing this requires
  Claude Desktop itself (for example routing toast activations by profile or supporting multi-account
  profiles within one `userData` / single-instance lock).

## The scales of automatic handover

What the percentage of **Hand over at** counted from ("that compaction window" is the one Claude Code
has configured for the model, `autoCompactWindow`):

Until 0.1.11 the percentage counted
from that compaction window, so the owner's 40 % with a 400K `autoCompactWindow` for Opus 5.5 came
at 160K, said nowhere; it now comes at 400K, and a window started with a percentage saved by an
older version is told so once (`compact.auto.scaleTold`; the number itself is kept); a percentage
chosen in Settings since is on the new scale and marks itself told.

The tab that showed why a tab started before the setting is not watched:

The toolkit tab of 2026-12-01 (session `eb8eeca8`) was one: resumed at 22:58, before the
evening's first automatic handover at 23:06, and never restarted, it was compacted by Claude Code at
its own point (367,490 of a 400,000-token window) while the other tabs were handed over at 40%.

What happened to a saved percentage: one out of range (an older build dropped the
owner's 25 % and fell back to Claude Code's point, 380K of a 400K compaction window) is the
default.

Nothing starts before the point: the soft point of 0.1.12 (**Earlier, when quiet,
from**) is gone, as it started handovers from 200K while subagents still ran.

## How a goal's status was read

Four rounds of reading GOAL
MET, GOAL BLOCKED and GOAL WAITING out of free prose each opened new holes (restatements,
lists, negations, conditionals), so the protocol itself is now strict and the reader small.
The rules are in DESIGN.md, "A goal kept by Switch".

What versions until 2026-12-01 lost, except where no date is given:

- `/model` or `/effort` typed at rest in the two seconds a status waits for the screen used to cost
  the status (no date recorded).
- A command typed while the reminder's turn still ran cost one reminder.
- A second delivery before Switch read the reminder's turn cost one reminder.

## Where the list of checked Claude Code versions is published

Decided 2026-12-02: an asset of the newest release.

Rejected: a tag per version (a list needs the API, rate-limited without credentials), a
file committed to a branch (the check would need write access to the code), a fixed release of
its own (then not beside the update manifest).
