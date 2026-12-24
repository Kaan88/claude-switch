# OpenCode tabs (removed)

Switch had tabs for OpenCode until 2026-12-23: its terminal, and a chat over its server. The owner
removed them once native tabs ([NATIVE-AGENT.md](NATIVE-AGENT.md)) did the same work. The full
description, the plan and the recorded server contract are in git:
`git show 38d4a4bc:docs/OPENCODE-CHAT.md` (also `OPENCODE-CHAT-PLAN.md`, `OPENCODE-CHAT-CONTRACT.md`).

## What stayed

- **OpenCode's own data.** Switch never changes or deletes its sessions, database or settings.
- **The chat pane** (`view/opencode`) and the types it uses (`opencode_chat`, `opencode_chat_tab`).
  Native tabs draw with them. They keep their old names for now, and so do comments that name
  OpenCode as the origin of a rule.
- **The converter** of OpenCode sessions into native ones,
  `cargo run -p claude-switch-agent --example convert_opencode`: a dry run unless `--write` is
  given. It is a developer's command, with no place in the window.
- **Workers that run through OpenCode**, and showing their jobs.
- **OpenCode as the writer of handover summaries and search answers**, if the user chose a model for
  it, with its test call (Settings › OpenCode).

## Saved OpenCode tabs

A row of kind `opencode` in `terminal-tabs.json` never joins the offer to reopen
(`resume_tabs_retired.rs`). At the first start with such rows one notice names each tab with its
folder, and offers the text that was typed and not sent. The rows stay in the file as they were
until the notice is answered, so a crash, or going back to an earlier Switch, loses nothing.
The settings `openCodeChat` and `showOpenCodeSessions` are read and saved as they were, for the
same reason, and do nothing.