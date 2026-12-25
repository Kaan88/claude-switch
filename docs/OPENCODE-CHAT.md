# OpenCode tabs (removed)

Switch had tabs for OpenCode until 2026-12-23: its terminal, and a chat over its server. The owner
removed them once native tabs ([NATIVE-AGENT.md](NATIVE-AGENT.md)) did the same work. The full
description, the plan and the recorded server contract are in git:
`git show 38d4a4bc:docs/OPENCODE-CHAT.md` (also `OPENCODE-CHAT-PLAN.md`, `OPENCODE-CHAT-CONTRACT.md`).

## What stayed

- **User sessions, database and settings.** Switch only cleans up temporary sessions it creates for its own writer jobs.
- **The chat pane** (`view/opencode`) and the types it uses (`opencode_chat`, `opencode_chat_tab`).
  Native tabs draw with them. They keep their old names for now, and so do comments that name
  OpenCode as the origin of a rule.
- **Previously converted chats** still open as native chats. The one-off converter has been removed.
- **Workers that run through OpenCode**, and showing their jobs.
- **OpenCode as the writer of handover summaries and search answers**, if the user chose a model for
  it, with its test call (Settings › OpenCode).

## Saved OpenCode tabs

Switch skips OpenCode rows in `terminal-tabs.json` and secondary window snapshots before
loading pictures or reserving session IDs. It shows no notice. Unsent OpenCode drafts are
not recovered and the next save omits those rows. Previously saved settings for OpenCode
tabs are preserved for other versions.
