# Plan mode in native chats

Choose **Plan** while the chat is idle. Switch keeps one editable document for this
chat. The agent may inspect local files under the usual read permissions. It can
read or revise the document but cannot execute its steps until you accept it.

## States and decisions

* Entering Plan requires an idle tab with no pending approval, background process,
  workflow or child. A busy tab keeps its current mode. A restored planning chat
  stays read-only until you make a choice.
* In Plan, ask for a proposal and edit the document in the window. Each save
  advances a revision. The agent reads the current document with PlanRead.
  PlanEdit names the revision, a unique passage and its replacement. An empty
  passage creates a new document only when the document is empty. A stale edit
  leaves both versions available to their authors for review.
* Reject sends your reason back to the agent in Plan. Accept names the mode for
  execution and applies only to the saved revision you reviewed. It starts a new
  turn with that text under the chosen permissions. Leaving without accepting
  never starts execution. No automatic wake supplies consent.

## Enforcement

The tool list stays stable across mode changes and edits so providers can reuse
the cached conversation. A note after the prompt tells the model about Plan and
its revision. The engine checks the mode before approval and again at dispatch.
Only local read and search tools, conversation lookup and the two plan operations
are eligible. Normal read restrictions still apply. Shell commands, file edits,
MCP tool calls, subagents, workflows and external requests through tools stay unavailable.
An old grant or a tool request restored from history cannot override Plan.

On the first request, Switch starts MCP servers already allowed for the folder
and lists their tools, even when a chat starts or reopens in Plan. This keeps
the same tools in the request when you accept the plan. Servers awaiting your
permission stay stopped. While Plan is active, Switch refuses every MCP tool
call, including calls that would normally run without asking.

## Storage and compatibility

A native-plan journal record contains the session ID and a revisioned document.
The newest valid record wins, independent of the conversation boundary used by
Undo and compaction. The single writer masks keys and saves on a worker. A failed
save prevents acceptance. A model change and a restart load the same document.
A fork takes the last document saved before the fork point. A native handover
in Plan carries the saved document into the new session before its first prompt.
Unsaved text blocks handover, including edits made while the summary is being
written. Clear lists an unsaved plan draft in the confirmation.

Older builds skip the unfamiliar record and show the ordinary conversation.
They cannot enforce Plan or display the shared document. Finish reviewing in a
version that supports Plan before switching versions.
