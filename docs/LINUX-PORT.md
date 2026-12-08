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
| Clipboard | view/chat/clipboard/windows.rs | arboard / wl-clipboard (image paste on Wayland) | M |
| Single instance | mdshared-ui `single_mutex` | lock file + socket | S–M |
| Mica/Acrylic | windowlook/ | KDE blur or none | S |
| Preview (WebView2) | mdview-preview | webkit2gtk or off | S–M |
| Installer, self-update | installer/*.iss, switch_update.rs | AUR PKGBUILD or AppImage; updater off | M |
| Claude Desktop | launch/desktop.rs | off (no official Linux build) | S |
| Release scripts | tools/*.ps1 | bash | M |

To check on Linux: font shaping (no DirectWrite), IME and dead keys on Wayland, key mapping in termkeys.rs, fractional scaling.

## Windows sessions on Linux, and back

- Claude Code keeps a session at `<cli_dir>/projects/<mangled cwd>/<id>.jsonl`; the folder is the cwd with every non-alphanumeric character as `-`. `claude --resume` looks only in the folder of the current cwd, so a Windows session is invisible on Linux without mapping.
- Mapping: a per-machine prefix table (`C:\Users\kaank\` ↔ `/home/kaank/` or `/mnt/C/Users/kaank/`), separators, case (Windows is case-insensitive). On open, copy the jsonl into the Linux-mangled folder; paths inside old tool calls stay Windows paths (history only).
- Conflicts: a transcript is append-only. Two machines appending to one id fork it beyond merging. Rule: one writer per session; better, continue on the other machine as a new session through a handover, which Switch already makes.
- Sync options: Syncthing on `projects/` plus mapping (forks if both write), a mounted drive (risky with live writes), git (poor fit). Best fit: Switch's own export/import of a session or handover (start from core/src/share.rs, archive.rs).

## Settings and accounts

- Switch's data is `%APPDATA%\claude-switch` (settings, handover notes, tab memory, marks, groups, logs, caches). Accounts: core/src/accounts.rs, one `cli_dir` each.
- Secrets: `<cli_dir>/.credentials.json` on both systems (Claude Code on Linux uses this file, no keyring); `~/.claude.json` holds `oauthAccount`.
- Safe to sync: UI settings, themes, folder defaults, marks, groups, handover notes, shared skills/agents/settings.json (hooks and MCP commands with Windows paths need mapping).
- Per machine only: credentials, `~/.claude.json`, locks, caches, logs, running/tab state, update config. Each machine logs in each account itself; tokens are never synced.

## Phases

- **P0 compile** (1–2 weeks): Linux target check, stub every Windows-only module, XDG roots. Risk: gaps in the pinned shared libraries.
- **P1 core use** (2–3 weeks): session list, Chat, PTY tabs, launching `claude`, /proc process detection, Trash, symlinks, `$SHELL`. Risk: handover pipe and stream process semantics.
- **P2 desktop** (1–2 weeks): tray, notifications, clipboard, single instance, KDE effects, preview.
- **P3 packaging** (1 week): AppImage with the toolkit's AppImage updater.
- **P4 cross-machine** (1–2 weeks): path-mapping table, "Import as compact and open" from the mounted drive, one-time settings import.

## Decided (owner, 2026-12-08)

1. **Wayland** (KDE on CachyOS) is the target; X11 is not tested.
2. **The Windows drive is mounted** on Linux (`/mnt/C/...`), so Windows sessions are read from there; no sync tool.
3. **No carrying on across machines.** "Import as compact and open": Switch reads a Windows session from the mounted drive, makes a compact handover of it, and opens that as a new Linux session in the mapped folder. The Windows transcript is only read, never written, so nothing forks and nothing syncs back.
4. **Dropped on Linux:**
   - **Claude Desktop:** Anthropic ships it for Windows and macOS only, so there is nothing to launch or read.
   - **Opening in the ChatGPT app** (`codex:` links, bins/claude-switch/src/codex_open.rs): the ChatGPT desktop app does not exist for Linux, so the link has nothing to open.
   - **Kept:** handing over to the Codex CLI. It runs on Linux; only its `.exe` lookup and the PowerShell command parsing in core/src/bridge/log/codex.rs need a Unix half.
   - **Self-update is kept:** the AppImage updater in mdshared-app (`appimage/`, `swap.rs`) replaces the Windows installer path.
5. **The same accounts on both machines**, each signed in on each machine; credentials never synced.
6. **AppImage**, not AUR (mdshared-app `appimage/`, `bundle.rs`).

Settings: with the drive mounted, Switch on Linux can read the Windows settings, marks and groups at first start and import them once (paths mapped); after that each machine keeps its own.
