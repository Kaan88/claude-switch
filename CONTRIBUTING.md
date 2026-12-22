# Contributing

Use stable Rust on Windows, Linux or macOS. [Build from source](README.md#build-from-source) lists what
each system needs. Before a pull request:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Test against temporary folders, not real Claude profiles. On Windows,
`tools/test-release-workspace.ps1` runs the workspace's tests with a temporary profile, as CI does. On
Linux and macOS, set `HOME` (on Linux also `XDG_CONFIG_HOME`) to an empty folder and keep `CARGO_HOME`
and `RUSTUP_HOME` at your own.

A pull request is checked on Windows and Linux. The macOS job runs on `main`, and on a branch when CI
is started there by hand. `tools/screen-recorder` is outside the workspace and has its own
`Cargo.lock`: CI fails when a version or dependency change leaves it behind.

Read [the design](docs/DESIGN.md) before changing launch or account behavior, and
[the native agent](docs/NATIVE-AGENT.md) before changing its tools or permissions. Where things go:

| Folder | What it holds |
| --- | --- |
| `crates/core` | Filesystem and launch decisions: sessions, accounts, settings, handovers |
| `crates/agent` | The native agent: tools, permission rules, MCP, sandbox |
| `crates/stream` | Claude Code's JSON mode |
| `crates/claude-cli` | The screen reader shared with claude-workers |
| `crates/opencode` | The OpenCode command-line client |
| `bins/claude-switch` | The window |
| `bins/claude-switch-headless` | The native agent without a window |

Keep credential and running-session files separate, never overwrite conflicting shared settings, and
recheck whether a session is running before resuming it. Read only the bounded transcript slices
described in the design.
