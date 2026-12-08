# macOS port (2026-12-08)

Built on the Linux port ([LINUX-PORT.md](LINUX-PORT.md)): most of Switch's Unix half already
compiled for macOS, but parts of it read `/proc` or used Linux-only calls and would have failed
quietly there. This port gives each of those a macOS half.

**Status: type-checked only.** Checked with `cargo check` and `cargo clippy --all-targets -D warnings`
for `aarch64-apple-darwin` from Linux. Nothing has run on a Mac yet. The new `macos` CI job
(macos-latest: clippy, the workspace's tests, `tools/package-macos.sh`) is the first real build;
expect fixes from its first runs.

## What macOS uses

| Area | Where | macOS |
|---|---|---|
| Folders | `Roots::from_env`, core/src/lib.rs | `$HOME`. `~/Library/Application Support` takes the place of `%APPDATA%`: Switch's `claude-switch/config.json` and Claude Desktop's `Claude` folder are there |
| CLI login | core/src/keychain.rs | Claude Code keeps a claude.ai login in the login Keychain, not in `.credentials.json`: a generic password whose service is `Claude Code-credentials`, with `-` and 8 hex digits of the SHA-256 of `CLAUDE_CONFIG_DIR` appended for every account but the first. Switch asks `/usr/bin/security` whether the item exists (cached for 5 s) and, for usage, reads its JSON, so no Keychain prompt shows. A `.credentials.json` still counts first |
| PATH | run.rs `with_install_dirs`, main.rs | An app opened from the Finder gets the short system PATH. At startup `~/.local/bin` (the native installer's `claude`), `/opt/homebrew/bin` and `/usr/local/bin` join its end when they exist |
| Title row | topbar.rs | The system's close, minimise and zoom buttons stay at the left: the logo and name start after them, and the app draws no caption buttons of its own |
| Shell | core/src/launch.rs | `$SHELL`, else `zsh` |
| Trash | core/src/delete.rs | `trash` crate through NSFileManager: no Finder scripting, no permission prompt, no sound. The Finder's "Put Back" may not be offered |
| Process reader | core/src/procfs.rs | libproc: `proc_listallpids`, `proc_pidinfo(PROC_PIDTBSDINFO)` (name, state, parent, group, start time, real and effective uid), `proc_pidpath` for the executable |
| Holding a process | core/src/bridge/process.rs | There are no pidfds. A process is held by its pid and its start time (µs), compared again before every signal |
| Process groups | stream/src/child.rs | `proc_listpgrppids`, with zombies left out |
| Claude Code installer's processes | cc_update/install.rs | Through `procfs` (`all`, `pids`, `exe`, `stat`) instead of `/proc` |
| Keys | termkeys.rs | Command is the window's: Command+C copies the selection (Command+Shift+C always copies), Command+V pastes, Command+F finds, and every other Command key does nothing. Control is the program's Ctrl, so Control+V is Claude Code's picture paste and Control+C interrupts. Option types the layout's character (`@`, `€`), as Terminal.app does by default. Option is Meta only for a key that typed nothing, or typed only itself |
| Tray | tray_linux.rs | The toolkit's `NSStatusItem` in the menu bar: a primary click opens the window, and a secondary click or Control-click opens the menu. The icon is a template image of the logo's two arrows, which the menu bar draws white on a dark bar (black on a light one) |
| Notices | tray_linux.rs | None: the toolkit's `notify` answers `Unsupported` on macOS. Notices fall back as they do when there is no notification server |
| Clipboard picture | view/chat/clipboard/unix/mac.rs | The general pasteboard's `public.png`, else its `public.tiff` turned into PNG by AppKit. The shared part (`unix.rs`) checks and stages it, as on Linux |
| Self-update | switch_update.rs | The toolkit's bundle install: the release asset `claude-switch-macos-<arch>.zip`, a zip of `Claude Switch.app`. A bundle opened from its download place, from its disk image, or from a folder this account cannot write to explains why it cannot update itself |
| Package | tools/package-macos.sh | The release build, the notices, `Info.plist` (`io.github.kaan88.claude-switch`), an `.icns` made from `assets/logo-256.png`, an ad-hoc signature, then the zip (for the self-update) and a disk image with an Applications link (for a person). A smoke test runs the bundled `--help`. The objc2 crates and `dispatch` ship no licence text: `write-third-party-notices.ps1` adds their upstream text from `tools/notice-assets` for each reviewed version |
| Update list | tools/write-switch-update.ps1 | `-MacArm64`, `-MacX64` add the `macos-aarch64` and `macos-x86_64` entries |

## Not done, or not known

- **Never run on a Mac.** All of the above was compiled for macOS only. Check these by hand
  first: the keys above, the menu bar icon and its menu, closing to the menu bar, a picture paste,
  a Trash delete, and an update.
- **The process name of a native Claude Code.** `resume_tabs_process.rs` looks for `claude`
  or `node` by name. On macOS the name comes from `pbi_name`, the file that was run. The native
  installer's file is named after its version (`~/.local/share/claude/versions/X.Y.Z`), unless
  Claude Code renames its process. Check this with `ps -o comm` on a Mac.
- **Gatekeeper.** The bundle has only an ad-hoc signature. A downloaded copy is quarantined, and
  macOS refuses to open it until the person allows it (right-click, Open, or System Settings →
  Privacy & Security). A Developer ID signature and notarization need the owner's Apple
  account: `--sign IDENTITY` takes the identity, and `notarytool` is not wired in.
- **Universal binary.** There is one zip per processor. CI builds Apple silicon only; build
  `--arch x86_64` for Intel Macs.
- **Claude Desktop.** Opening a session in it is still Windows-only (launch/desktop.rs). Claude
  Desktop exists for macOS, so this is the next feature to port.
- **Notifications** need a macOS backend in the toolkit (markdown-shared-rs). Add it to that
  repository's roadmap; don't patch it here.
- **Layout tests and fonts.** The layout tests measure text with the system's fonts. CI's Linux job
  installs a Plasma desktop's fonts for this. On the macOS runner some width checks may fail until
  the tests are set up for its fonts.
- **Codex, OpenCode and the ChatGPT link** stay off, as on Linux.

## Releases

`release.yml`'s job `macos` builds the tag on macos-latest and uploads `claude-switch-macos-aarch64.zip`
and `claude-switch-macos-aarch64.dmg` to the release; its job `linux` does the same for the
AppImage. The job `manifest` then downloads the Windows exe, the AppImage and the zip back from the
release and rewrites `claude-switch-update.txt` with all three entries, and only after that does
`carry` make the release the newest. Intel Macs get no package from it yet.
Builds that read the list accept the macOS keys, because the toolkit knows those platforms.
Ask the owner before any release.
