# Linux port: handoff to the Linux desktop (2026-12-08)

> **History.** The port is merged and released since 0.1.20 (2026-12-09), and `release.yml` has published
> the AppImage with every release since. How Linux stands today is in [LINUX-PORT.md](LINUX-PORT.md); the
> branches, CI runs and "open" lists below are as of 2026-12-08 and were not checked again.

Plan: [LINUX-PORT.md](LINUX-PORT.md) (scope, later, dropped, phases). Read it first.

## Where it stands

- **`main`** has "Import sessions…" (P4), built and tested on Windows only: `crates/core/src/import.rs`, `bins/claude-switch/src/import_dialog.rs`, the Hand over dialog's import path. Not checked: a real compact through Claude Code with a copied folder (does the model follow the path pairs?), the dialog in the running app, the system folder picker, Linux.
- **`feat/linux-p0`** (pushed, not merged; 6 commits on top of `4aff5eee`'s parent line):
  - `649829bb` roots from `$HOME` and `$XDG_CONFIG_HOME`
  - `754edfb2` plain shell from `$SHELL` (bash fallback); desktop launch Windows-only
  - `9888ad55` delete to the freedesktop Trash
  - `19e21ddb` the app compiles for Linux with the tray off (`cargo check --target x86_64-unknown-linux-gnu` from Windows)
  - `96c616e8`, `33a86694` a `linux` job on ubuntu-latest in `.github/workflows/ci.yml`
- **CI:** the run on `96c616e8` failed: `tiny-xlib` build script, `x11-xcb` not found by pkg-config. `33a86694` adds `libx11-xcb-dev`; its run was still going at handoff (run 48025647759).
- **Not verified on the branch:** the Windows checks (fmt, clippy `-D warnings`, tests) after these commits; nothing has run on a real Linux machine.

## On CachyOS (2026-12-08, second pass)

`main` merged into `feat/linux-p0`; built and tested natively (Rust 1.100.1). Packages: all were already there.

- **Tests:** all pass: core 664, stream 97 (child 6), opencode 6, app 2002. Run them with a throwaway `HOME` and `XDG_CONFIG_HOME`, keeping `RUSTUP_HOME`/`CARGO_HOME`, as CI now does.
- **Lint:** fmt and clippy `-D warnings` clean on Linux and for `x86_64-pc-windows-gnu` (from Linux, with the rustup 1.99.1 toolchain; MSVC's build script needs rc.exe). Windows tests themselves have not run: CI's Windows job covers them.
- **Product fixes for Linux:** terminal tabs could not start (only a `.exe` counted as a program; any executable file does now); `recent_folders::clean` turned `/` into `\` (New session's folders); a file marked read-only is refused before a replace, as Windows does; locks unlock before they close (flock stays taken in a child forked meanwhile); the Chat child runs in its own process group (`/proc` list, `killpg`, exit wake through `waitid`); the handover's `Read(//home/…)` rule and its automatic Yes; discovery and JSON-tab path comparisons keep case and `\`; the demo lives under `/home/demo`.
- **`cc_update` ported** (Claude Code update at start): `~/.local/bin/claude`, the running-version scan through `/proc/*/exe`, the installer in its own process group (held with `SIGSTOP`, let go with `SIGCONT`, ended with `killpg`), `install.sh` as the reinstall line, `sh` test fakes. Not tried against a real install yet.
- **Known, not changed:** folder keys fold case on Linux too (`sessions::folder_key`, trust lists), so `/a/Repo` and `/a/repo` count as one folder. Unverified: how Claude Code on Linux spells the path in its Read prompt (the automatic Yes needs the absolute path).
- **Not run yet:** the app itself on Wayland (session list, Chat, a PTY tab with `claude`, the import dialog).

## Third pass (2026-12-08): P1–P3 merged

Seven branches, each reviewed by Opus before merging, are merged into `feat/linux-p0`. All tests pass (app 2051, core 671, stream 97, opencode 6), and fmt and clippy `-D warnings` are clean on Linux and the Windows GNU target.

- **P1:** running sessions, worker cancel, config lock and tab processes from `/proc`; the handover channel on a Unix socket in a private runtime folder (lock file decides the owning window; peer uid checked); usage over ureq + rustls.
- **Window shadow and corners** (toolkit pin `6aef65e`; raised to `4d70dab` for the tray and notifier off the UI thread): the window host draws them (`host-shadow`, `client-margin`, and the winit and softbuffer forks under the root `[patch.crates-io]`). On Wayland the shadow is a client-drawn margin with rounded corners, on KDE too; on X11 the window stays opaque and square unless `MD_SHADOW=client`. Maximized, tiled and fullscreen windows are square with no margin. `MDSHARED_NO_SHADOW=1` or `MD_SHADOW=none` turns it off; `MDSHARED_SHADOW_LOG=1` prints the route taken. Switch has no shadow or corner code of its own; it saves no window place on Wayland (no position is given there), so the margin never enters a saved size.
- **P2:** tray (StatusNotifierItem) and notices through the toolkit's `notify`; pictures from the Wayland clipboard in Chat; plain window look (Backdrop rows hidden); single instance and preview needed nothing.
- **P3:** `tools/package-appimage.sh`; CI's linux job runs every test and uploads the AppImage; self-update through the toolkit's AppImage updater.
- **First Wayland run:** starts clean, screens right at 100–200 %; welcome screen, demo home and three xkb key bugs fixed. Screens: `CS_PLATFORM_SHOTS=<dir> cargo test -p claude-switch -- --ignored platform_screenshots`.

**Decided:** the LGPL-2.1+ file in winit's KDE blur/shadow code ships (owner, 2026-12-09; let through by name in the notices). **Owner's call:** the AppImage's glibc floor: 2.35 for now (the release builds on `ubuntu-22.04` and `package-appimage.sh` fails above `GLIBC_FLOOR`; `hypot` is what needs 2.35), lower only by building in an older container.

**Open:**
- `release.yml` builds the AppImage (job `linux`) and adds the Linux update entry (job `manifest`); not run on a tag yet.
- Inside an AppImage the handover starts the binary from its temporary mount (needs `$APPIMAGE`), and `/switch-compact` finds `claude-switch` only on PATH.
- A failed background handover with no window open is only printed to stderr.
- Terminal picture paste needs `wl-clipboard`.
- Terminal tabs don't show IME preedit; New session still shows a greyed "Desktop"; `workers_tab.rs` demo uses `C:\Users\demo`; no SIGTERM handler.
- Toolkit: `⏺` as colour emoji; combining accents dropped; no Insert key; Ctrl+letter on non-Latin layouts; `desktop_entry::ensure` trusts an inherited `$APPIMAGE`.
- Not run live: a real handover, two real windows, usage with a valid login, picture paste, the tray menu.

## Workers on Linux (claude-workers, 2026-12-08)

The bridge (Node, no build) has Linux code paths but has never been run on Linux. Install: clone claude-workers to `~/.claude/mcp-servers/workers`, run `./setup.sh`, then `node workers.mjs add`, `list`, `test`. Check first: `node test/test.mjs`, `node test/workers-cli.mjs`, then `node workers.mjs test <worker>` per worker. Claude Code, OpenCode and Codex workers should work once each CLI is installed and signed in; Codex's sandbox differs on Linux (check network and read-only jobs). Windows-only: the Claude Workers desktop app and its installer. State dir: `$TMPDIR/claude-workers`. Docs: its README, docs/bridge.md, docs/configuration.md.

## Rules that carry over

- Ask before any release; a Fable review of everything since the last tag and the open PRs settled first.
- Never drive the desktop's mouse, keyboard or windows; check screens with offscreen screenshot tests.
- Codex, OpenCode, Claude Desktop and the ChatGPT link stay off on Linux for now.
- The shared toolkit (markdown-shared-rs) is changed in its own repository, not patched here.
