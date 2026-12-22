# Linux port

Planned on 2026-12-08, released with 0.1.20 (2026-12-09): `claude-switch-x86_64.AppImage`, for
x86-64 systems with glibc 2.35 or newer, on Wayland or X11. The macOS port ([MACOS-PORT.md](MACOS-PORT.md))
is built on it.

Checked by CI on every pull request: the `linux` job in `.github/workflows/ci.yml` checks the
workspace and runs its tests on Ubuntu; on `main` it also builds the AppImage. `release.yml` tests the
tag again, and builds the AppImage on `ubuntu-22.04`, which sets the glibc floor.

## What Linux uses

| Area | Where | Linux |
|---|---|---|
| Folders | `Roots::from_env`, core/src/lib.rs | `$HOME`, `$XDG_CONFIG_HOME` |
| Recycle Bin | core/src/delete.rs | The freedesktop Trash (`trash` crate) |
| Links between accounts | core/src/share.rs | Symlinks (junctions on Windows) |
| Plain shell | core/src/launch.rs | `$SHELL`, else bash |
| Processes | core/src/running.rs, core/src/procfs.rs, core/src/bridge/process.rs, stream/src/child.rs | `/proc`, process groups |
| Handover channel | handover_pipe/unix.rs | A Unix socket in a private runtime folder; both ends check the other's user. The window that owns it restores the saved tabs, so two windows do not both reopen them |
| Usage | usage_fetch.rs | ureq with rustls (WinHTTP on Windows) |
| Tray and notices | tray_linux.rs | A StatusNotifierItem and the desktop's notification server, through the toolkit |
| Clipboard | view/chat/clipboard/unix/wayland.rs | Text through the toolkit. Chat stages a picture as a PNG in a private folder (`$XDG_RUNTIME_DIR`) and pastes its path, so Claude Code shows `[Image #N]`; the clipboard is never written. A terminal tab's picture paste is Ctrl+V, which needs `wl-clipboard` installed (Claude Code runs `wl-paste`) |
| Window look | windowlook/ | Plain: no Mica or Acrylic, and Settings hides the Backdrop and terminal opacity rows. There is no blur on KDE |
| Self-update | switch_update.rs | The toolkit replaces the running `$APPIMAGE` with the release's `claude-switch-x86_64.AppImage`. An AppImage in a folder this account cannot write to, or one the toolkit cannot verify, says why instead; a bare binary is not updated. Checked by the owner on a real machine (2026-12-14) |
| Package | tools/package-appimage.sh | The release build, the notices and the AppImage |

## Not there on Linux

- **Claude Desktop** (`detect_desktop`, launch.rs): not offered, no official Linux build when this was planned.
- **The ChatGPT app** (`codex:` links, bins/claude-switch/src/codex_open.rs): opened on Windows only.
- **OpenCode and Codex CLI** were left out of the plan, and no record says they were tried on Linux. The
  welcome screen does not offer OpenCode there, but nothing blocks it: an `opencode` or `codex` found on
  `PATH` is used as on Windows.
- **Settings import from Windows**, reading sessions from a mounted Windows drive, and carrying one
  session on across machines: not planned; import and compact instead (below).
- **Input method preview in terminal tabs**: the text being composed is not shown there (`app/events.rs` drops it).
- **SIGTERM**: the app has no handler for it, so it ends without its normal close.
- **Folder names that differ only in case** (`/a/Repo` and `/a/repo`) count as one folder (`sessions::folder_key`).
- **Background handover from the AppImage** starts the program from the AppImage's temporary mount, not from
  `$APPIMAGE` (`compact_cli/background.rs`).

Claude Code on Linux keeps its login in `<cli_dir>/.credentials.json`; it is never copied or synced.
Each machine keeps its own settings.

## Importing sessions

**Import a session from elsewhere** (`import.rs`, `import_dialog.rs`; every system): the user picks a Claude folder, for example one copied from another machine, and the sessions to take from it. Switch compacts each into a handover note and opens that as a new session in a folder the user chooses. The original files are only read.

Its paths are the other machine's (`C:\Users\kaank\Desktop\x\src\main.rs`). Switch handles that in three steps:

1. **Find the old folder.** The transcript's records carry their `cwd`; the most common one is the session's folder. The import dialog shows it beside the new folder the user picks, and a home pair (`C:\Users\kaank\` → `$HOME/`) found from the same records; both pairs can be edited.
2. **Tell the compact.** The compact prompt gets the pairs and is asked to write every path in its new form, with `/` separators.
3. **Check the note.** After the compact, Switch rewrites any old path the model left (longest prefix first, `\` to `/`, Windows case ignored). A path no pair covers stays as written, and the note gets one line at the top: "Imported from Windows: `C:\...\x` is now `/home/.../x`; other Windows paths may not exist here."

**Picking sessions:** "Import sessions…" opens a window where the user gives a Claude folder (a copied `.claude` or its `projects` folder). Switch lists its sessions the way the main window does (names, folders, dates, the same search, read through the same core scan with that folder as the root) instead of bare ids. The user ticks one or more; each is compacted and opened as above, and the path pairs are asked once per old project folder. Nothing in the picked folder is written.

Old paths inside the original transcript are not rewritten: they are history, and the new session only sees the note.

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
