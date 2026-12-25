<div align="center">

<img src="assets/logo-256.png" width="96" alt="Claude Switch logo">

# Claude Switch

**Every Claude Code session on your PC, in one window.**<br>
Find any session, open it as any of your accounts, and work with it in a real chat view,
while the CLI keeps running underneath.

[![Release](https://img.shields.io/github/v/release/Kaan88/claude-switch?label=download&color=d97757)](https://github.com/Kaan88/claude-switch/releases/latest)
![Windows](https://img.shields.io/badge/platform-Windows-0078d4)
[![MIT licence](https://img.shields.io/badge/licence-MIT-informational)](LICENSE)
![No telemetry](https://img.shields.io/badge/telemetry-none-success)

[**Download**](https://github.com/Kaan88/claude-switch/releases/latest) ·
[Guide](https://github.com/Kaan88/claude-switch/wiki) ·
[What's new](CHANGELOG.md)

<img src="docs/screenshots/hero.png" width="820" alt="A Claude Code session in the Chat view: the prompt, Claude's answers, quiet tool rows, a code block, the task list and the composer">

</div>

## Why you'd want it

**🔎 Never lose a session again.** Every CLI and Desktop session on the computer is listed with
its folder, branch, size and its conversation. Search titles, prompts and whole conversations; pin,
rename, group by project or thread, hide or archive. With search by meaning on, find a session by
what it was about ("where we fixed push").

**👥 Several accounts, one set of everything.** Each account keeps its own login, while
transcripts, skills, agents, plugins and settings are shared. Open any session as any account,
see each account's usage at a glance, and get a warning before you run out.

**💬 A chat view on top of the real CLI.** Read the conversation as a chat, with quiet tool rows,
pictures, plans and a details panel for tasks, agents, shells, files and outputs. Write in a real
editor with `@` paths, history and quick-command chips. Answer Claude's questions, permission
prompts and menus from cards, and rewind to an earlier prompt. Every key Chat sends is checked
against the terminal screen first, and the CLI keeps running in a drawer underneath.

**🧳 Hand over instead of compacting.** When a session gets long, Claude (Haiku, on the
session's own account) writes an editable handover, or OpenCode if you chose it. It continues in the same tab, in a new one, as another account, or in a native tab, Codex CLI or the ChatGPT app.
It can also start by itself when the context fills up, from Chat's Handover chip, or from
`/switch-compact` inside Claude Code.

**🛡️ Safe by default.** A session already running is never started twice. Deleting moves files to
the Recycle Bin. Switch works with Claude Code alone: OpenCode and claude-workers are used only
after you say yes once, and are tested before use. There is no telemetry.

**🖥️ A proper terminal, too.** Tabs for Claude Code, Codex CLI and plain shells, with Windows
Terminal mouse behaviour, Shift+Enter for new lines, your own themes, Mica and Acrylic
transparency, and session tabs that reopen after a restart. Press Ctrl+Shift+T to pick a shell
and folder for a plain terminal without changing your default.

<table>
<tr>
<td width="50%"><img src="docs/screenshots/sessions.png" alt="The session list with running, waiting and unseen sessions, a handover being written, and the selected session's details"><br>
<sub><b>Sessions.</b> What runs, what waits for you, and how sessions follow on from each other.</sub></td>
<td width="50%"><img src="docs/screenshots/chat-question.png" alt="A question from Claude answered from a card in the Chat view"><br>
<sub><b>Questions as cards.</b> Pick an answer or type your own; Chat sends the keys to the CLI.</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshots/handover.png" alt="Reviewing a handover before it opens a new session"><br>
<sub><b>Handover.</b> Read and edit it, then open it as any account, or in Codex CLI or the ChatGPT app.</sub></td>
<td width="50%"><img src="docs/screenshots/settings-appearance.png" alt="Settings, Appearance: the dark and light palettes"><br>
<sub><b>Appearance.</b> Dark and light palettes, Mica and Acrylic, your own accent.</sub></td>
</tr>
</table>

## Get started

1. Download **`claude-switch-setup.exe`** from [Releases](https://github.com/Kaan88/claude-switch/releases/latest)
   and run it. It installs for your Windows user, without administrator rights.
2. Have the [Claude Code CLI](https://docs.claude.com/en/docs/claude-code) installed (the native
   `claude.exe` on `PATH`) and, if you use it, the Claude desktop app.
3. Start Claude Switch. Your existing sessions and login are found on their own; add more accounts
   from the **⋯** menu, under **Accounts**.

Want to look around first? `claude-switch --demo` starts it with made-up sessions and accounts.

Claude Switch checks for app updates when it opens. A prepared update starts the next time
you open it, or you can choose **Restart to update** once your tabs and background work are
finished. Change automatic updates in **Settings › Claude tabs › Updates**, or check from
**About**.

## Learn more

The [guide](https://github.com/Kaan88/claude-switch/wiki) covers everything in detail:

| | |
| --- | --- |
| [Sessions](https://github.com/Kaan88/claude-switch/wiki/Sessions) | Search, filters, grouping, pins, archive, delete, search by meaning |
| [Chat view](https://github.com/Kaan88/claude-switch/wiki/Chat-view) | The composer, cards, rewind, the details panel |
| [Handover and compact](https://github.com/Kaan88/claude-switch/wiki/Handover-and-compact) | Handovers, automatic handover, `/switch-compact`, the command line |
| [Terminal tabs](https://github.com/Kaan88/claude-switch/wiki/Terminal-tabs) | Tabs, mouse, reopening tabs |
| [Accounts and usage](https://github.com/Kaan88/claude-switch/wiki/Accounts-and-usage) | Adding accounts, what is shared, usage warnings |
| [Settings](https://github.com/Kaan88/claude-switch/wiki/Settings) | Every setting, themes, quick commands |
| [Keyboard shortcuts](https://github.com/Kaan88/claude-switch/wiki/Keyboard-shortcuts) | All shortcuts in one place |
| [Troubleshooting](https://github.com/Kaan88/claude-switch/wiki/Troubleshooting) | Known limits and fixes |

### The native agent tab (experimental)

**New native agent tab…** in the ⋯ menu opens a coding agent built into Claude Switch, with no
Node or Bun process behind it. It talks to a model endpoint you add in Settings › Native tabs › Models,
such as a gateway, or your ChatGPT plan through OpenAI's sign-in. It replaced the OpenCode tabs.
[docs/NATIVE-AGENT.md](docs/NATIVE-AGENT.md) covers its tools, settings and what it sends where.
[docs/REMOTE.md](docs/REMOTE.md) shows how to read these tabs on your phone (off by default).

### `/switch-compact` inside Claude Code

The installer can add Claude Switch to `PATH` (on by default). Then register this repository's
[plugin marketplace](https://code.claude.com/docs/en/plugins/marketplaces) from the parent folder
of a checkout named `claude-switch`, and install the plugin:

```powershell
claude plugin marketplace add ./claude-switch
claude plugin install switch-handover@kaan88-claude-switch
```

`/switch-handover:switch-compact [agent:<name>] [what to keep]` then hands the session over in the
background. Claude Switch shows the continued session, or why it failed, in its own window. Claude
writes the summary by default; OpenCode does only if you chose it in Claude Switch.

## Privacy

Claude Switch has no telemetry. Some things run on their own, each with a setting to turn it off
(in Settings); the rest only when you ask:

- **Update checks** (on by default): when it opens, Claude Switch looks on GitHub for its own update and
  for the newest Claude Code version that was tested with this Switch version, and installs that
  Claude Code version before your tabs open (never a downgrade). Nothing about you is sent.
- **Usage figures** (Settings → General, on by default): reads each account's CLI login token and
  sends it only to Anthropic over HTTPS to ask for subscription usage. The figures are cached, the
  token is not. The endpoint is undocumented and may stop working.
- **Handovers, Suggest names and search by meaning** send conversation excerpts to a model: by
  default Claude (Haiku) on your own account, which already holds the conversation; to OpenCode or
  claude-workers only if you turned them on. The guide says exactly what each one sends.
- **Native agent tabs** send each turn to the endpoint you added, and web searches to the search
  provider you added, each search only after you allow it. Keys and the ChatGPT sign-in stay in
  the system's credential store.

Claude Code, Claude Desktop and OpenCode use their own network connections when you run them.

## Build from source

Install stable Rust with the MSVC toolchain (`x86_64-pc-windows-msvc`), Visual Studio Build Tools
with **Desktop development with C++**, and a Windows SDK with `rc.exe`. Then:

```powershell
cargo build --release --locked -p claude-switch
```

The executable is `target\release\claude-switch.exe`. The
[markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs) toolkit is fetched by Cargo.
`claude-switch --help` lists all options. [DESIGN.md](docs/DESIGN.md) explains how it works, and
[CONTRIBUTING.md](CONTRIBUTING.md) explains how to help.

## Licence

[MIT](LICENSE). [Third-party notices](THIRD-PARTY-NOTICES) are installed beside the executable and
published with each release.

Claude Switch is an unofficial tool, early software and Windows-only. It is not made by or
affiliated with Anthropic. "Claude" is a trademark of Anthropic.
