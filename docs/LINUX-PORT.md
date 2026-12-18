# Linux port: preliminary plan (2026-12-08)

From reading the code only (v0.1.19); nothing was built for Linux yet.

## Where it stands

All `windows-sys` use is already behind `cfg(windows)`. The work is writing the missing `cfg(unix)` half of each module, not removing Windows code. The UI (winit + softbuffer via mdshared-ui) already targets X11 and Wayland, and mdshared-pty has a Unix PTY.

Works as is (crates/core): session scan, transcript parsing, search, grouping, naming, handover/rollover logic, compact, stats, full-text and meaning search.

## Windows-only parts and their Linux replacement

| Area | Where | Linux | Effort |
|---|---|---|---|
| `%USERPROFILE%`, `%APPDATA%` | `Roots::from_env`, core/src/lib.rs | `$HOME`, XDG config/data | S (first) |
| Recycle Bin | core/src/delete.rs | freedesktop Trash (`trash` crate) | S–M |
| Junctions between accounts | core/src/share.rs, share/junction.rs | symlinks | S |
| Plain shell (pwsh/cmd) | core/src/launch.rs | `$SHELL`, else bash | S |
| Processes: Job Objects, ToolHelp, named pipes | core/src/running.rs, bridge/process.rs, cc_config/lock.rs, handover_pipe.rs, resume_tabs_process.rs, stream child.rs | /proc, process groups + PDEATHSIG, Unix sockets, flock | M–L (riskiest) |
| Usage over WinHTTP | usage_fetch.rs | rustls HTTP client | M |
| Tray | tray.rs | StatusNotifierItem (ksni) | M |
| Notifications | mdshared-ui notify | org.freedesktop.Notifications | S–M |
| Clipboard | view/chat/clipboard/windows.rs | Done: text through the toolkit (arboard, Wayland data-control). Chat reads a picture as `image/png` (`clipboard/unix/wayland.rs`, wl-clipboard-rs) and stages it as a PNG in a private folder (`$XDG_RUNTIME_DIR`), pasting the path alone so Claude Code shows `[Image #N]`; caption and Enter follow the marker as on Windows; the clipboard is never written. A browser's "Copy image" (PNG and HTML, no plain text) pastes the picture. A terminal tab's picture paste is Ctrl+V, which needs `wl-clipboard` installed (Claude Code runs `wl-paste`) | M |
| Single instance | (none) | Nothing of its own: Switch never used `single_mutex`; several windows are allowed on Windows too, and the handover pipe picks the window that restores tabs. Until the Unix pipe (P1, `claude/linux-p1-handover-pipe-6b50a1`) is merged, every Linux window takes that part, so two windows both reopen the saved tabs | — |
| Mica/Acrylic | windowlook/ | Plain: the toolkit draws no backdrop off Windows, and Settings hides the Backdrop and terminal opacity rows; KDE blur is the toolkit's ROADMAP row CS21 (branch `docs/roadmap-kde-blur`, after W1b) | S |
| Preview | view/preview.rs | Nothing to port: the Markdown preview is drawn by the toolkit's `mdshared-md-render`, no WebView2 (`mdshared-md-preview` only gives a size constant) | — |
| Installer, self-update | installer/*.iss, switch_update.rs | AppImage (`tools/package-appimage.sh`), which updates itself through the toolkit (`mdshared_app::updater`, `appimage`): the running `$APPIMAGE` is replaced with the release's `claude-switch-x86_64.AppImage`; an AppImage in a folder this account cannot write to, or one the toolkit cannot verify, says why instead, and a bare binary is not updated. Not yet tried from one real release to the next (TODO) | M |
| Claude Desktop | launch/desktop.rs | off (no official Linux build) | S |
| Release scripts | tools/*.ps1 | bash | M |

To check on Linux: font shaping (no DirectWrite), IME and dead keys on Wayland, key mapping in termkeys.rs, fractional scaling.

## Scope (owner, 2026-12-08)

**Now:** Claude Code only, on Wayland (KDE, CachyOS), shipped as an AppImage with the toolkit's AppImage updater. The same accounts as on Windows, each signed in on Linux itself.

**Import a session from elsewhere:** the user picks a transcript (`.jsonl`) from any folder, for example one copied from another machine. Switch compacts it into a handover note and opens that as a new session in a folder the user chooses. The original file is only read.

Its paths are the other machine's (`C:\Users\kaank\Desktop\x\src\main.rs`). Switch handles that in three steps:

1. **Find the old folder.** The transcript's records carry their `cwd`; the most common one is the session's folder. The import dialog shows it beside the new folder the user picks, and a home pair (`C:\Users\kaank\` → `$HOME/`) found from the same records; both pairs can be edited.
2. **Tell the compact.** The compact prompt gets the pairs and is asked to write every path in its new form, with `/` separators.
3. **Check the note.** After the compact, Switch rewrites any old path the model left (longest prefix first, `\` to `/`, Windows case ignored). A path no pair covers stays as written, and the note gets one line at the top: "Imported from Windows: `C:\...\x` is now `/home/.../x`; other Windows paths may not exist here."

**Picking sessions:** "Import sessions…" opens a window where the user gives a Claude folder (a copied `.claude` or its `projects` folder). Switch lists its sessions the way the main window does (names, folders, dates, the same search, read through the same core scan with that folder as the root) instead of bare ids. The user ticks one or more; each is compacted and opened as above, and the path pairs are asked once per old project folder. Nothing in the picked folder is written.

Old paths inside the original transcript are not rewritten: they are history, and the new session only sees the note.

## Later

- **Codex CLI handoff and OpenCode:** both run on Linux; they need the `.exe` lookup and the PowerShell parsing (core/src/bridge/log/codex.rs) given a Unix half.
- **Settings import from Windows** and reading sessions from a mounted Windows drive: left out as too personal for now.
- **Carrying one session on across machines:** not planned; import and compact instead.
- **X11.**

## Dropped on Linux

- **Claude Desktop:** Anthropic ships it for Windows and macOS only.
- **Opening in the ChatGPT app** (`codex:` links, bins/claude-switch/src/codex_open.rs): there is no ChatGPT desktop app for Linux.

## Settings and accounts

- Secrets: `<cli_dir>/.credentials.json` (Claude Code on Linux uses this file, no keyring) and `~/.claude.json`; never copied or synced.
- Each machine keeps its own settings.

## Phases

- **P0 compile** (1–2 weeks): Linux target check, stub every Windows-only module (Codex, OpenCode, Desktop off), XDG roots. Risk: gaps in the pinned shared libraries.
- **P1 core use** (2–3 weeks): session list, Chat, PTY tabs, launching `claude`, /proc process detection, Trash, symlinks, `$SHELL`, handovers. Risk: handover pipe and stream process semantics.
- **P2 desktop** (1–2 weeks): tray, notifications, clipboard, single instance, KDE effects, preview.
  - Clipboard, look and preview done on `claude/linux-p2-desktop-bd4355` (2026-12-08); single instance waits for the P1 handover pipe. Not run in a Wayland session yet: the picture paste end to end (that a pasted PNG path shows as `[Image #N]` was read from Claude Code 2.1.337's paste handler, not tried).
- **P3 AppImage** (1 week): build in CI, the toolkit's updater.
- **P4 import** (1 week): "Import and compact" with the path pairs above. Works on Windows too (a session copied from Linux, or from another Windows user). Built on Windows (2026-12-08): "Import sessions…" in the main menu and the palette (`bins/claude-switch/src/import_dialog.rs`, `crates/core/src/import.rs`); not yet run against Claude Code with a real copied folder.

## Diagnosing a frozen window

When the window freezes (KDE greys it out) under load, a trace of the window thread says what held it. Quit Switch, then start it from a terminal with the trace on, reproduce the freeze, and quit again:

```sh
CLAUDE_SWITCH_KEYTRACE="$HOME/switch-trace.tsv" ./claude-switch-x86_64.AppImage
```

(A built binary takes the same variable: `CLAUDE_SWITCH_KEYTRACE=$HOME/switch-trace.tsv target/release/claude-switch`.) The file is appended to and holds no typed text or session content, only names of pieces of work and times. Off, the trace costs one flag check per event.

One tab-separated line per key, and per event, worker message, frame or present that held the window thread 2 ms or more (`bins/claude-switch/src/keytrace.rs` has the full rules):

`kind  what  latency_ms  queued_ms  handler_ms  draw_ms  cpu_ms  majflt  vcsw  ivcsw  spans`

- `kind`/`what`: `other wake` (the timed tick), `other msg:woke` (a worker finished), `other msg:term` (terminal output), `other raw`, `other draw` (a frame), `present frame` (pixels handed to Wayland or X11 after the draw), `key`/`echo` (typing).
- `handler_ms`: wall time the window thread spent in it.
- `cpu_ms`: CPU time the thread itself got in that time. `majflt`: pages it had to read back from swap or disk. `vcsw`: times it blocked by itself (a file, a lock, D-Bus). `ivcsw`: times the scheduler took the CPU from it.
- `spans`: the named pieces inside, `name=ms`, or `name=msxN` when one ran N times; nested pieces are inside their parent (`take_jobs` holds `apply_scan` and `apply_activity`).

Reading a slow line, `handler_ms` minus `cpu_ms` is time the thread was not running:

- `cpu_ms` close to `handler_ms`: the work itself is slow; the largest span names it.
- Low `cpu_ms`, `majflt` above 0: swap. The thread waited for its own memory to be read back (each fault is a disk read, often milliseconds under swap pressure).
- Low `cpu_ms`, many `ivcsw`, no faults: CPU starvation; it was runnable but other processes had the cores.
- Low `cpu_ms`, `vcsw` high, no faults: blocking I/O or a lock in the span named (a save, a `/proc` scan, the notification or tray bus).
- No slow line during the freeze: the time went outside Switch's callbacks (the toolkit's event loop or the compositor); a long `present` line points at the present.

Example (debug build, `--demo`, under Xvfb):

```
other	wake			19.94		18.60	0	4	0	attention_tick=0.01 auto_handover_tick=0.02 memory_tick=0.80 session_tick=19.03 timers=0.01
other	msg:woke			20.48		20.18	0	3	0	identify_tabs=0.01 apply_scan=2.23 take_jobs=2.29 take_usage_jobs=0.01 take_claude_code_jobs=0.01 restore_tabs_if_always=0.02 auto_handover_tick=0.01 session_tick=18.10 timers=0.01
other	draw			62.64		62.62	0	0	0	
present	frame			6.14		6.15	0	0	0	
```

Send the whole file with the time of the freeze.
