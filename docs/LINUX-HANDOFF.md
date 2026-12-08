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

## Next steps on CachyOS

1. `git fetch && git checkout feat/linux-p0`; `git merge main` (import landed after the branch started; only `crates/core/src/lib.rs`'s module list is shared).
2. Build and run natively: `cargo build`, `cargo test --workspace`. Packages likely needed: `libx11`, `libxcb`, `libxkbcommon`, `wayland`, `pkgconf`, `dbus` (pacman names).
3. Fix what fails, then run on Wayland: session list, Chat, a PTY tab launching `claude`, the import dialog against a copied `.claude` folder.
4. Before merging into `main`: the Windows checks must pass too (CI's Windows job covers it).
5. Then P1 in LINUX-PORT.md: process handling (`crates/core/src/running.rs`, the handover pipe, the stream crate's child) is stubbed or Windows-only and is the largest piece; then tray (StatusNotifierItem), notifications, clipboard, single instance (P2), AppImage with the toolkit's updater (P3).

## Workers on Linux (claude-workers, 2026-12-08)

The bridge (Node, no build) has Linux code paths but has never been run on Linux. Install: clone claude-workers to `~/.claude/mcp-servers/workers`, run `./setup.sh`, then `node workers.mjs add`, `list`, `test`. Check first: `node test/test.mjs`, `node test/workers-cli.mjs`, then `node workers.mjs test <worker>` per worker. Claude Code, OpenCode and Codex workers should work once each CLI is installed and signed in; Codex's sandbox differs on Linux (check network and read-only jobs). Windows-only: the Claude Workers desktop app and its installer. State dir: `$TMPDIR/claude-workers`. Docs: its README, docs/bridge.md, docs/configuration.md.

## Rules that carry over

- Ask before any release; a Fable review of everything since the last tag and the open PRs settled first.
- Never drive the desktop's mouse, keyboard or windows; check screens with offscreen screenshot tests.
- Codex, OpenCode, Claude Desktop and the ChatGPT link stay off on Linux for now.
- The shared toolkit (markdown-shared-rs) is changed in its own repository, not patched here.
