# Linux port: handoff to the Linux desktop (2026-12-08)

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

- **Tests:** core 664/664, stream 97/97 (child 6/6), opencode 6/6, app 1977 pass and 23 fail, all in `cc_update` (below). Run them with a throwaway `HOME` and `XDG_CONFIG_HOME`, keeping `RUSTUP_HOME`/`CARGO_HOME`, as CI now does.
- **Lint:** fmt and clippy `-D warnings` clean on Linux and for `x86_64-pc-windows-gnu` (from Linux, with the rustup 1.99.1 toolchain; MSVC's build script needs rc.exe). Windows tests themselves have not run: CI's Windows job covers them.
- **Product fixes for Linux:** terminal tabs could not start (only a `.exe` counted as a program; any executable file does now); `recent_folders::clean` turned `/` into `\` (New session's folders); a file marked read-only is refused before a replace, as Windows does; locks unlock before they close (flock stays taken in a child forked meanwhile); the Chat child runs in its own process group (`/proc` list, `killpg`, exit wake through `waitid`); the handover's `Read(//home/…)` rule and its automatic Yes; discovery and JSON-tab path comparisons keep case and `\`; the demo lives under `/home/demo`.
- **Left:** `cc_update` (Claude Code update at start) is Windows-shaped: `claude.exe` names, `~/.local/bin/claude.exe`, the running-process scan, batch-file test fakes. The install itself is `claude install <version>`, which Linux has. Port it or turn it off on Linux (then `DISABLE_AUTOUPDATER` must not be set there): owner's call.
- **Known, not changed:** folder keys fold case on Linux too (`sessions::folder_key`, trust lists), so `/a/Repo` and `/a/repo` count as one folder. Unverified: how Claude Code on Linux spells the path in its Read prompt (the automatic Yes needs the absolute path).
- **Not run yet:** the app itself on Wayland (session list, Chat, a PTY tab with `claude`, the import dialog).

Next: decide `cc_update`, run the app on Wayland, then the rest of P1 (`crates/core/src/running.rs`, the handover pipe), then P2/P3 as in LINUX-PORT.md.

## Workers on Linux (claude-workers, 2026-12-08)

The bridge (Node, no build) has Linux code paths but has never been run on Linux. Install: clone claude-workers to `~/.claude/mcp-servers/workers`, run `./setup.sh`, then `node workers.mjs add`, `list`, `test`. Check first: `node test/test.mjs`, `node test/workers-cli.mjs`, then `node workers.mjs test <worker>` per worker. Claude Code, OpenCode and Codex workers should work once each CLI is installed and signed in; Codex's sandbox differs on Linux (check network and read-only jobs). Windows-only: the Claude Workers desktop app and its installer. State dir: `$TMPDIR/claude-workers`. Docs: its README, docs/bridge.md, docs/configuration.md.

## Rules that carry over

- Ask before any release; a Fable review of everything since the last tag and the open PRs settled first.
- Never drive the desktop's mouse, keyboard or windows; check screens with offscreen screenshot tests.
- Codex, OpenCode, Claude Desktop and the ChatGPT link stay off on Linux for now.
- The shared toolkit (markdown-shared-rs) is changed in its own repository, not patched here.
