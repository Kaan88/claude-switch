# **Magic Context + Claude Switch: technical feasibility study**

**Research date:** 14 December 2026\
**Scope:** Magic Context, CortexKit's Thalamus gateway, Claude Switch, and Anthropic's current Claude Code policies.

The central distinction is between three different things:

1. **Managing context inside an existing Claude Code session** — changing the messages sent to the model before each request.
2. **Managing context between Claude Code sessions** — preserving and reconstructing useful history when starting a new process.
3. **Managing context outside Claude Code** — running an agent host such as OpenCode or Pi, which gives the context manager direct access to its conversation lifecycle.

These are not equivalent engineering problems.

My initial assessment is that **Switch can borrow a substantial part of Magic Context without adopting Thalamus or replacing Claude Code.** The most promising route is to reuse its memory and history-processing infrastructure, while letting Switch remain responsible for Claude Code process management.

There is also an important policy distinction: Anthropic's current documentation explicitly differentiates a customer using their own subscription with Anthropic's native Claude Code from a third-party developer routing requests through subscription credentials on behalf of users. A local proxy does not automatically make those two situations equivalent.

## **1. Source snapshots and research method**

I inspected the three repositories at these commit snapshots:

| Project                                                                                                                          | Commit inspected | Version information                          |
| -------------------------------------------------------------------------------------------------------------------------------- | ---------------- | -------------------------------------------- |
| [Magic Context](https://github.com/cortexkit/magic-context/tree/85f5b0071432f7c0d7f7d540ee077ff4aada03aa?utm_source=chatgpt.com) | `85f5b007`       | 0.49.138                                     |
| [Thalamus](https://github.com/cortexkit/thalamus/tree/ab61562d4f3566f99be39814ac0e5263509a7360?utm_source=chatgpt.com)           | `ab61562d`       | Claude Code 2.1.346 pinned                   |
| [Claude Switch](https://github.com/Kaan88/claude-switch/tree/ab8886252b7a90536a3eeb4d4c379864ba076c6c?utm_source=chatgpt.com)    | `ab888625`       | Source snapshot; no package version asserted |

I examined source files, architecture documentation, compatibility declarations, and relevant implementation tests. I also checked Anthropic's current official documentation rather than relying on older discussions of its hooks or authentication rules.

I use these labels throughout:

- **[Source]** Directly established by repository code.
- **[Docs]** Established by project or official documentation.
- **[Inference]** An engineering conclusion based on the implementation.

One limitation: I can inspect the public source and tests, but I cannot certify that either CortexKit project is operationally stable in a production deployment. Nor have I run the applications against live Claude accounts.

## **2. How Magic Context works today**

Verified in source

Magic Context is not just a summarization plugin. It is a context transformation system with four interacting layers:

**1. Host adapter**

OpenCode or Pi provides the current conversation and lifecycle events.

**2. Context transformation**

Tagging, reduction, protected history, compartment selection and rendering.

**3. Persistent context**

SQLite storage, historian, memories, embeddings and dreamer.

**4. Rendered model request**

A reconstructed, cache-conscious representation of the conversation.

The important distinction is that the host adapter supplies the conversation, but most of the context-management logic is shared.

### **2.1 OpenCode interface**

There are two relevant OpenCode integration generations.

**OpenCode's original plugin interface**

[Source: `packages/plugin/src/plugin/messages-transform.ts`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/plugin/messages-transform.ts?utm_source=chatgpt.com)

The plugin uses:

`experimental.chat.messages.transform`

The hook receives an output object containing an ordered `messages` array. Each message has:

- `info`: message metadata, including its role.
- `parts`: the message's content parts.

Magic Context can mutate the array and its parts before the provider receives the request.

This is the particularly important capability that Claude Code does not expose through its ordinary lifecycle hooks.

**OpenCode 2 interface**

[Source: `packages/plugin/src/v2/hooks/context.ts`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/v2/hooks/context.ts?utm_source=chatgpt.com)

The newer adapter has a different lifecycle and uses OpenCode 2's context hook system.

It also has access to the current context messages and coordinates:

- Historian execution.
- Compartment injection.
- Tool-result reduction.
- Cache stability.
- Memory and search hints.
- Context-boundary management.

This is not simply the old plugin copied into another directory. It is a separate host integration using shared feature code.

One important limitation: the Rust transform mode described later is not currently supported by the OpenCode 2 adapter. Its source explicitly falls back to TypeScript.

### **2.2 Pi interface**

Pi support confirmed

Magic Context has a dedicated Pi package:

`@cortexkit/pi-magic-context`, version `0.49.138`.

[Source: Pi package.json](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/pi-plugin/package.json?utm_source=chatgpt.com)

Pi provides a particularly useful interface:

```
pi.on("context", async (event, ctx) => {
    return { messages };
});
```

The important properties are:

- It fires immediately before an LLM invocation.
- It supplies the full `AgentMessage[]` that is about to be sent.
- The extension can return a replacement message array.

[Source: `packages/pi-plugin/src/context-handler.ts`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/pi-plugin/src/context-handler.ts?utm_source=chatgpt.com)

This makes Pi a particularly interesting integration target for anyone trying to build a host around Magic Context.

It is not, however, identical to OpenCode.

### **2.3 How different is the Pi adapter?**

The project has an explicit document explaining its intentional divergences:

[Pi ↔ OpenCode parity document](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/pi-plugin/PARITY.md?utm_source=chatgpt.com)

The most important differences:

| Area                | OpenCode                                 | Pi                                             |
| ------------------- | ---------------------------------------- | ---------------------------------------------- |
| Context event       | OpenCode transform/context hooks         | `pi.on("context")`                             |
| Input               | Message objects with `parts[]`           | `AgentMessage[]`                               |
| Mutation            | Direct mutation of source parts          | Adapter accumulates changes and commits        |
| History             | OpenCode SQLite session store            | Pi JSONL session files                         |
| Placeholder removal | Empty sentinel retained in message array | Message spliced out                            |
| Compaction          | OpenCode-specific marker mechanism       | Pi cancels native compaction and owns boundary |
| Subagents           | Native OpenCode subagents                | No native Pi subagent concept                  |
| UI                  | OpenCode TUI/RPC                         | Pi UI notifications, commands and renderers    |

The transcript abstraction is an important design decision.

[Source: `packages/plugin/src/shared/transcript.ts`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/shared/transcript.ts?utm_source=chatgpt.com)

It defines a common interface for content parts, including operations such as:

- Read text.
- Change text.
- Replace tool output.
- Obtain tool metadata.
- Identify the type of a part.
- Replace dropped content with a sentinel.

But it deliberately avoids creating a third serialized message format.

OpenCode mutates its source array directly. Pi maintains a view and reconstructs affected messages when committing.

This is a sensible adapter design: the shared pipeline does not need to understand every host's native data structures.

**Pi's subagent behaviour deserves special attention.**

Pi does not have OpenCode's native subagent architecture. Magic Context's own historian and dreamer run in separate `pi --print` processes using a deliberately restricted child extension. They do not recursively initialize the full context pipeline.

OpenCode's native subagents share the plugin process, so the plugin explicitly suppresses certain context features for child sessions.

This means Pi parity is substantial, but it is not a claim that every OpenCode feature behaves identically.

### **2.4 What actually does the work?**

The main components can be separated as follows.

| Component     | Responsibility                                          | Host dependency                       |
| ------------- | ------------------------------------------------------- | ------------------------------------- |
| Tagger        | Assigns identifiers to eligible message parts           | Adapter supplies parts                |
| `ctx_reduce`  | Lets the agent request removal of older context         | Host tool interface                   |
| Historian     | Produces summaries of older conversation material       | Shared logic, host data required      |
| Compartments  | Stores tiered representations of earlier history        | Shared storage                        |
| Renderer      | Reconstructs model-visible context                      | Shared logic plus serializer          |
| Dreamer       | Maintains memories and performs background memory tasks | Shared logic, scheduling integration  |
| Memory search | Retrieves relevant project/user memories                | Shared storage and embedding services |
| MCP facades   | Exposes context tools to external agents                | MCP/service interface                 |

The key operations are not all just one summarization pass.

The historian manages older conversation segments, while the live request keeps a protected recent tail. The renderer selects and materializes the context needed for the next request.

The agent can also request reductions explicitly. Those reductions are persisted and applied at suitable transformation boundaries.

The system additionally maintains stable request prefixes for provider prompt caching.

[Source: OpenCode transform and shared feature implementation](https://github.com/cortexkit/magic-context/tree/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/hooks/magic-context?utm_source=chatgpt.com)

### **2.5 Storage and persistent memory**

The Pi package explicitly documents that Pi and OpenCode share the same SQLite database:

`~/.local/share/cortexkit/magic-context/context.db`

Session-specific records are distinguished by a harness identifier.

This means memories and project-level information can survive switching between OpenCode and Pi.

The MCP-style context tools include:

- `ctx_memory`
- `ctx_search`
- `ctx_expand`
- `ctx_reduce`
- `ctx_note`

These are more useful than treating the database as a collection of summary strings.

For example, `ctx_search` finds relevant stored material, while `ctx_expand` retrieves more detail about selected results.

### **2.6 The Rust implementation:&#x20;**`ck-mc`

This is one of the most significant findings in the research.

Magic Context already has a Rust implementation.

Directly confirmed

[Source: `docs/architecture/rust-module.md`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/docs/architecture/rust-module.md?utm_source=chatgpt.com)

The Rust workspace implements:

- The cache-stability transform.
- The historian.
- Context rendering.
- Memory-related module operations.
- MCP-style tool facades.
- Session operations and state management.

Its components include:

| Crate          | Function                                   |
| -------------- | ------------------------------------------ |
| `mc-core`      | Pass classification and decay mathematics  |
| `mc-store`     | SQLite store and migrations                |
| `mc-tokenizer` | Token estimation                           |
| `mc-module`    | Service implementation and request routing |

The binary is called `ck-mc`.

The crate manifest explicitly describes it as a harness-agnostic cache-stability transform, backed by `mc-store`, served over the Subc wire.

[Source: `crates/mc-module/Cargo.toml`](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/crates/mc-module/Cargo.toml?utm_source=chatgpt.com)

There is an important distinction here:

**The Rust implementation is reusable infrastructure, but&#x20;**`ck-mc`**&#x20;is not currently a simple standalone library that Switch can import and call with an arbitrary JSONL transcript.**

It has a service architecture:

- Subc transport.
- Role contracts.
- Persistent store.
- Leases and state synchronization.
- Host-specific serializer profiles.
- Request/session operations.

The `mc-core` crate is a genuine library component, but it is not the entire Magic Context system. The `mc-module` service is much closer to what Switch would need.

### **2.7 A particularly important discovery: Claude Code support already exists**

The Rust module documentation says:

> The Rust workspace ... re-implements the cache-stability transform and the historian as `ck-mc`, a module of the subconscious daemon (subc). It serves Claude Code through the Thalamus gateway.

It also documents a Claude Code serializer profile:

`claude-code-anthropic`

And it explicitly says that the module exposes MCP-style facades for all five context tools, which is how Claude Code reaches them.

This changes the feasibility assessment considerably.

Magic Context and Thalamus are not merely two unrelated projects that might theoretically be connected. **There is already a designed integration between them.**

The existing architecture is approximately:

**Claude Code**

Headless process, stream-json

**Thalamus gateway**

Request reconstruction and tool routing

**ck-mc**

Historian, compartments, rendering and memory

**Persistent storage**

context.db and store.db

The module also supports OpenCode 1 Rust transform mode. OpenCode 2 and Pi currently use the TypeScript transform instead.

**Conclusion:** Magic Context has already made much of the work of separating its context engine from its original host. Switch does not need to port the entire plugin from scratch. It needs to integrate with the service's host contract or reuse its existing integration path.

## **3. Thalamus in detail**

Read directly in Rust and JavaScript source

Thalamus is considerably more than an HTTP proxy.

It is a Claude Code process host, a request gateway, a session-history reader, a tool-routing system and an integration layer for CortexKit's context services.

Its design is worth understanding because it explains both what Switch could reuse and why simply changing an environment variable is insufficient.

### **3.1 Process architecture**

[Source: `crates/thalamus-harness-module/src/claude_code/process.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/process.rs?utm_source=chatgpt.com)

Thalamus launches Claude Code approximately as follows:

```
claude \
  -p \
  --input-format stream-json \
  --output-format stream-json \
  --verbose \
  --tools "" \
  --strict-mcp-config \
  --setting-sources "" \
  --mcp-config mcp-config.json \
  --system-prompt-file system-prompt.txt \
  --permission-mode dontAsk
```

It also sets:

```
ANTHROPIC_BASE_URL=http://127.0.0.1:<gateway>
ANTHROPIC_API_KEY=<random launch secret>
DISABLE_AUTO_COMPACT=1
```

The process runs with a private environment:

- Private HOME.
- Private XDG directories.
- Private Claude configuration.
- Private session directory.
- Private MCP configuration.
- Private system prompt.

It does not simply inherit the machine's normal Claude Code configuration.

This isolation is intentional. Thalamus needs to know exactly which settings, tools, system instructions and credentials apply to a session.

### **3.2 Why built-in tools are disabled**

This is a fundamental design choice, not an arbitrary restriction.

The argument:

```
--tools ""
```

disables Claude Code's native tools.

Thalamus then supplies the session's tools through its own MCP server.

Why?

Because Thalamus wants to own the complete tool-execution path.

Its tool architecture works like this:

1. A plan defines which tools are available.
2. Thalamus exposes those tools through MCP.
3. Claude Code sends requests containing the MCP tool definitions.
4. The gateway transforms tool names into the names expected by the model.
5. The model returns a tool call.
6. The gateway translates the tool name back.
7. Claude Code invokes the corresponding MCP tool.
8. Thalamus's tool provider handles the execution.

This is important for Magic Context because the gateway needs to control the relationship between tool calls, tool results, history and context reduction.

If native Claude Code tools remain active, some tool execution happens outside Thalamus's tool lane.

That creates problems for:

- Tool-call identity.
- Tool-result accounting.
- Context reconstruction.
- Permissions.
- Tool history.
- The ability to reason about which results are safe to discard.

[Source: `process.rs`, `gateway/request.rs`, `claude_code/host.rs`](https://github.com/cortexkit/thalamus/tree/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code?utm_source=chatgpt.com)

**This is also the biggest obstacle to using Thalamus unchanged in Claude Switch.**

Switch's current Claude Code experience depends on Claude Code's native tool system. Replacing it with an MCP-only tool environment is a major product change.

### **3.3 How the gateway reconstructs requests**

[Source: `gateway/mod.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/gateway/mod.rs?utm_source=chatgpt.com)

The gateway receives Claude Code's Messages API requests.

It does not merely forward them unchanged.

Its responsibilities include:

| Operation              | What happens                                                     |
| ---------------------- | ---------------------------------------------------------------- |
| Session identification | Identifies the hosted session from request headers               |
| Authentication         | Checks the session's launch secret                               |
| Request filtering      | Refuses requests that are not the supported main-thread requests |
| Tool rewriting         | Renames tools to the plan's names                                |
| Placeholder removal    | Removes `DeferredToolPlaceholder`                                |
| History reconstruction | Reconstructs the relevant model-visible conversation             |
| System prompt          | Renders the plan's system text                                   |
| Notes                  | Adds plan and turn notes                                         |
| Cache markers          | Places cache markers at the appropriate boundaries               |
| Response handling      | Translates tool names back and forwards the response             |

The gateway does not indiscriminately process every API request Claude Code might make.

In particular, it distinguishes the main agent loop from other requests.

[Source: `gateway/request.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/gateway/request.rs?utm_source=chatgpt.com)

It checks:

- The Messages endpoint.
- The main-thread identity.
- The main-loop beta header.
- The presence of the expected tools, when applicable.

Subagent requests and various side requests are refused.

That matters because Claude Code can make additional model requests for purposes other than the main conversation, including compaction, subagents and internal operations.

A context engine must not accidentally treat all of these as ordinary user-facing conversation turns.

### **3.4 How Thalamus reads Claude Code's transcript**

This is one of the most technically interesting parts.

[Source: `claude_code/journal.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/journal.rs?utm_source=chatgpt.com)

Thalamus reads Claude Code's own session JSONL file.

But it does not simply concatenate every conversation entry.

Its journal reader understands Claude Code's request journal records, including:

- `api-request`
- `api-request-blob`
- `api-request-shape`

The implementation reconstructs the model request using:

- The base request.
- The number of messages retained from that request.
- The content hashes of subsequent messages.
- Stored request blobs.
- The conversation rows corresponding to those hashes.

The content hashes are calculated using Claude Code's canonical message representation.

The reader maintains byte offsets and references rather than retaining every message body in memory.

It also incrementally reads newly appended journal lines.

This is an important distinction from a normal transcript parser.

A transcript is what Claude Code recorded. A request journal describes how Claude Code assembled the actual messages sent to the model.

Those are not necessarily the same thing.

For example, Claude Code can merge content into a request or add internal material that is not represented as an ordinary user/assistant conversation row.

Thalamus needs to reconstruct the actual request, not merely the apparent conversation.

**Implication for Switch:** its existing JSONL transcript reader is useful, but a Thalamus-compatible integration needs more than the normal conversation projection. It must understand the exact request structure or operate through the gateway.

### **3.5 How its compaction mechanism works**

This is where Thalamus and Magic Context fit together.

Thalamus disables Claude Code's native automatic compaction:

```
DISABLE_AUTO_COMPACT=1
```

It does not want Claude Code independently deciding what history to discard.

Instead, it uses a fake compaction mechanism.

[Source: `claude-code-plugin/thalamus/hooks/thalamus.mjs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/claude-code-plugin/thalamus/hooks/thalamus.mjs?utm_source=chatgpt.com)

The plugin registers Claude Code's mod hooks.

When Thalamus wants to establish a compaction boundary:

1. The host writes a special marker.
2. Claude Code receives a `/compact` command carrying that marker.
3. The plugin intercepts the compaction operation.
4. It returns a synthetic message containing the marker.
5. Claude Code does not ask the model to generate its normal compaction summary.
6. The gateway recognises the marker in subsequent requests.
7. The gateway restores the messages required by the context view and renders the model-visible history.

A marker looks like:

```
<thalamus-marker id="..." checkpoint="..."/>
```

The marker is not a natural-language summary.

It is a reference to a context boundary controlled by the runner.

The original conversation is not replaced with an ordinary Claude-generated summary. The runner controls what is rendered for future model requests.

[Source: `gateway/compaction.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/gateway/compaction.rs?utm_source=chatgpt.com)

This is a crucial architectural distinction:

**Thalamus separates Claude Code's recorded conversation from the history that the model actually sees.**

Magic Context can then manage the latter without requiring Claude Code to understand all of its internal context compartments.

### **3.6 A second important mechanism: removing Claude Code's own prompt injections**

The Thalamus plugin also intercepts prompt construction.

Its source describes several categories of content that Claude Code injects:

- Environment information.
- Model name.
- Date.
- Token counters.
- Deferred tool listings.
- Agent and skill listings.
- Git attribution reminders.
- Instruction files.
- Account information.
- System prompt sections.

The plugin removes these injections where necessary, allowing Thalamus to control the prompt.

It uses hooks such as:

- `prompt.attachment`
- `prompt.context`
- `prompt.compose`
- `attribution.text`
- `session.compact`
- `turn.step`

The source specifically says that only the conversation-related `queued_command` attachment is retained.

This is important because a context manager cannot guarantee a stable prompt prefix if Claude Code independently inserts changing text into the request.

It also explains why the gateway and plugin are complementary:

- The plugin controls certain pieces of Claude Code's prompt assembly.
- The gateway reconstructs and transforms the actual Messages API request.

This is more sophisticated than a simple HTTP proxy.

### **3.7 Claude Code version compatibility**

Version-sensitive integration

[Source: `process.rs`](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/process.rs?utm_source=chatgpt.com)

The inspected source defines:

PINNED_VERSION

```
2.1.346
```

The explicitly supported versions are:

| Version | Supported   |
| ------- | ----------- |
| 2.1.330 | Yes         |
| 2.1.331 | Yes         |
| 2.1.332 | Yes         |
| 2.1.335 | Yes         |
| 2.1.336 | Yes         |
| 2.1.337 | Yes         |
| 2.1.341 | Yes         |
| 2.1.346 | Yes, pinned |

Other versions should not be assumed compatible.

Why so restrictive?

Because the integration relies on details that are not equivalent to a stable public API:

- Session JSONL structure.
- Request journal records.
- Message hashing.
- Stream-json event formats.
- Compaction marker behaviour.
- Plugin mod hooks.
- CLI flags.
- Tool execution semantics.

The process source itself notes that the CLI arguments were checked against Claude Code 2.1.318, while the current staged pin is 2.1.346.

The journal and compaction implementation also contains historical references to 2.1.318.

That is not necessarily a defect, but it is a useful reminder that compatibility knowledge has accumulated incrementally and must be maintained.

**I would not build a Switch integration that silently accepts whatever Claude Code version happens to be installed.**

A compatibility check and an explicit supported-version policy would be essential.

### **3.8 How mature is Thalamus?**

My assessment: substantial engineering, but still an alpha-grade integration rather than a mature general-purpose Claude Code replacement.

Evidence of engineering maturity:

- A dedicated Rust process host.
- Private session directories.
- Session-specific authentication.
- A journal reader.
- A request gateway.
- MCP tool hosting.
- Compaction management.
- Windows-specific process handling.
- Explicit supported-version declarations.
- Real Claude Code integration tests.
- Security checks on gateway and MCP access.
- Conformance probes.

For example, the source includes real integration tests using:

```
claude -p
  --input-format stream-json
  --output-format stream-json
  --tools ""
  --strict-mcp-config
```

[Source: real Claude Code MCP tests](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/mcp/tests/real.rs?utm_source=chatgpt.com)

However, it has substantial operational complexity:

- Claude Code version changes can break it.
- Journal changes can invalidate reconstruction.
- A failed context render can prevent a request from proceeding.
- It has to maintain a separate process and session lifecycle.
- The supported tool environment differs from native Claude Code.
- It has to maintain consistency across the runner and context store.

The source includes recovery, refusal and fail-closed mechanisms, which is good engineering, but also demonstrates how much complexity is involved.

I could not independently verify a production SLA, long-term compatibility guarantee or broad user deployment history.

## **4. Checking the earlier conclusions about Claude Code**

The earlier Switch-side study was broadly right, but two details need updating.

### **4.1 Can Claude Code hooks rewrite earlier conversation messages?**

Not through the ordinary public lifecycle-hook interface.

The normal hooks provide useful control:

| Hook               | Capability                               |
| ------------------ | ---------------------------------------- |
| `SessionStart`     | Inject context at session startup        |
| `UserPromptSubmit` | Inspect and influence submitted prompts  |
| `PreToolUse`       | Inspect or block tool calls              |
| `PostToolUse`      | Inspect tool results and provide context |
| `Stop`             | Control whether a turn ends              |
| `PreCompact`       | Influence or block compaction            |
| `PostCompact`      | Observe the resulting summary            |

But none provides a general-purpose replacement for OpenCode's message-array transformation hook or Pi's `context` event.

There is an important qualification: Thalamus uses Claude Code's plugin *mod* interface, which exposes additional prompt-construction hooks. Those can manipulate certain injected prompt components, but they still do not provide a general-purpose, supported replacement for the entire conversation history.

[Anthropic hooks reference](https://code.claude.com/docs/en/hooks?utm_source=chatgpt.com) · [Thalamus mod implementation](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/claude-code-plugin/thalamus/hooks/thalamus.mjs?utm_source=chatgpt.com)

### **4.2 Can PreCompact block compaction?**

Yes. The old conclusion that PreCompact cannot block compaction is outdated.

Current Claude Code documentation says a PreCompact hook can block compaction by:

- Exiting with code 2.
- Returning `{"decision":"block"}`.

There is also a distinction between proactive and recovery compaction. Blocking proactive compaction allows the conversation to continue uncompacted; blocking recovery compaction after a context-limit error causes the underlying error to surface.

It can also output instructions for the compaction summary, with a 10,000-character limit.

What it cannot do is directly substitute an arbitrary new conversation or supply a replacement summary as the completed compaction result.

`PostCompact` can read the resulting summary, but has no decision control.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://code.claude.com\&sz=32)

Claude Code Docs+1



### **4.3 Is a request-rewriting gateway still necessary?**

For **live, arbitrary message-level context transformation inside the same Claude Code session**, yes, unless Anthropic introduces a more suitable host API.

There are two alternatives:

- Rebuild context between sessions, using a new Claude Code process.
- Use a different host that exposes its request messages to extensions.

Neither is equivalent to transparently modifying every request in a running native Claude Code session.

Thalamus solves the live transformation problem by controlling the API boundary.

## **5. Ways to integrate Magic Context with Claude Switch**

Here is the high-level comparison.

| Approach                                  | Feasibility                 | Effort                                 | Main risk                                           |
| ----------------------------------------- | --------------------------- | -------------------------------------- | --------------------------------------------------- |
| a. Switch Chat through Thalamus           | Possible, not plug-and-play | High                                   | Replacing native tools and process ownership        |
| b. Interactive terminal through gateway   | Technically possible        | Very high                              | Tool lifecycle, interactive hosting and credentials |
| c. Switch hosts Magic Context core        | Very promising              | Medium–high                            | Implementing the host contract correctly            |
| d. Add OpenCode/Pi as first-class agent   | Very promising              | Low–medium for OpenCode; medium for Pi | Separate agent behaviour and UI                     |
| e. Read Magic Context memory for handover | Very promising              | Low–medium                             | Stale or incorrectly selected memories              |

### **5a. Switch Chat (JSON) tabs through Thalamus**

Technically feasible

This is the most obvious place to experiment because Switch already uses the same basic Claude Code execution mode as Thalamus:

```
claude -p \
  --input-format stream-json \
  --output-format stream-json
```

But there are two distinct approaches.

**Approach A: Switch delegates process ownership to Thalamus.**

This is the route that uses the existing architecture most faithfully.

The arrangement would become:

```
Claude Switch UI
       |
       v
Thalamus runner
       |
       +---- Claude Code process
       |
       +---- Thalamus gateway
       |
       +---- ck-mc
       |
       +---- MCP tool providers
```

Switch would no longer directly own the Claude Code child process in the same way it does now.

Instead, it would need to interact with Thalamus's session/runner interface.

What Switch would need to change:

1. Add Thalamus as a process/session provider.
2. Let Thalamus launch Claude Code.
3. Pass project identity and session settings.
4. Map Switch's account selection to an appropriate credential provider.
5. Forward prompts and steers to Thalamus.
6. Consume its stream/session events and render them in the Chat UI.
7. Map Switch's Stop, interrupt and session lifecycle actions to Thalamus.
8. Handle Thalamus's tool and permission model.

The advantage is that Switch would not have to reproduce Thalamus's internal gateway implementation.

The disadvantage is that it would be a fairly significant change to Switch's process ownership architecture.

**Approach B: Keep Switch's Claude process, use Thalamus as a gateway.**

This sounds easier:

```
Switch
  |
  v
Claude Code process
  |
  v
Thalamus gateway
  |
  v
Anthropic
```

But merely setting `ANTHROPIC_BASE_URL` is insufficient.

Thalamus expects:

- A registered hosted session.
- A session identifier.
- A launch secret.
- Its own process/session state.
- Its journal reader.
- Its own context and tool-provider configuration.

The gateway is not simply an unauthenticated HTTP forwarding endpoint.

Switch would have to register and manage its session with Thalamus, or implement an adapter that satisfies the relevant runner and gateway contracts.

That is a much larger undertaking than changing an environment variable.

#### **What would Switch users lose?**

The biggest issue is the tool environment.

Thalamus launches with native tools disabled and uses MCP tools supplied by the plan.

That means the existing native Claude Code tool environment would have to be replaced.

Other consequences include:

| Existing Switch behaviour | Thalamus implications                                       |
| ------------------------- | ----------------------------------------------------------- |
| Native filesystem tools   | Must be provided through MCP                                |
| Native Bash               | Must be provided through MCP                                |
| Native permissions        | Thalamus plan/permission system takes over                  |
| Claude Code subagents     | Main-thread gateway refuses subagent model requests         |
| Existing MCP setup        | Must be reconciled with Thalamus's strict MCP configuration |
| Existing system prompt    | Replaced by plan-controlled system text                     |
| Claude Code settings      | Private Thalamus environment, not normal user settings      |
| Switch's own rollover     | Replaced or coordinated with Thalamus context management    |

A particularly important point: the current Thalamus request filter refuses subagent requests. That is not a minor compatibility issue for a user who depends on Claude Code's agent and background-worker functionality.

**My conclusion:** possible, but I would not make this the first integration.

It is a product-level decision to replace part of Claude Code's native environment, not merely to add better context management.

### **5b. Interactive terminal tabs through a gateway**

Possible in principle; unsupported by current Thalamus host

This is worth separating into two questions.

**Can an interactive Claude Code process use a custom API endpoint?**

Yes.

`ANTHROPIC_BASE_URL` is not exclusive to `-p` mode. The official environment-variable documentation describes it as an endpoint override for routing requests through a proxy or gateway.

Therefore, the interactive CLI is not inherently incapable of sending its Messages API requests through a local gateway.

The gateway does not care whether the CLI is displaying a terminal UI or sending JSON events. It receives HTTP requests.

**Can the existing Thalamus host manage an interactive Switch terminal tab?**

Not as implemented in the inspected source.

Its Claude Code host is explicitly built around:

- Headless `-p`.
- Stream-json input.
- Stream-json output.
- Process event monitoring.
- A journal reader.
- Thalamus-controlled session lifecycle.
- Its own MCP tool server.

It does not currently implement a general interactive terminal host.

There are additional complications.

#### **Problem 1: tool execution**

In the terminal, Claude Code executes its native tools.

A generic request-rewriting gateway could theoretically leave those tools intact and only modify the conversation messages.

That would be different from Thalamus's current architecture.

Thalamus wants to own tool execution. A new Switch gateway would need to preserve native tool calls and results without accidentally breaking their relationships.

#### **Problem 2: context history**

The gateway needs to know exactly which tool results and messages were sent in each request.

Reading the terminal's transcript is not sufficient if the gateway must reconstruct the actual request.

It would need a compatible journal reader or another reliable way to capture the outgoing message array.

#### **Problem 3: commands and subagents**

The interactive CLI has more internal activity than the main conversation:

- Slash commands.
- Internal model requests.
- Subagents.
- Tool permission handling.
- Compaction.
- Model switching.

The gateway would need to distinguish these correctly.

#### **Problem 4: session configuration**

Thalamus's plugin mod and private process environment are designed around its own host.

Switch would have to arrange the plugin, system prompt, hooks, MCP configuration and version restrictions for terminal launches.

It would also have to reconcile this with the user's normal Claude Code configuration.

#### **My conclusion**

A custom gateway for interactive sessions is technically possible, but I would treat it as a separate research project.

I would not try to make Thalamus's current headless host pretend that it supports an interactive terminal.

A gateway that preserves native tools would be a different architecture from Thalamus's existing MCP-only model.

### **5c. Switch hosts Magic Context's core itself**

My preferred long-term integration

This is where I think the most interesting opportunity lies.

Switch already has a considerable amount of the information Magic Context needs:

- Session ID.
- Project path.
- User prompts.
- Assistant messages.
- Tool calls.
- Tool results.
- Edited files.
- Shell commands.
- Transcript offsets.
- Session lifecycle.
- Token estimates.

However, one important qualification:

**Switch sees the conversation and transcript, but does not see Claude Code's exact outbound Messages API request before it is sent.**

That distinction prevents Switch from implementing Magic Context's full live transformation simply by calling the Rust historian.

It can manage context between turns and sessions. To rewrite every live request, it still needs a gateway.

I would split the integration into two stages.

#### **Stage 1: use Magic Context for persistent history and handovers**

This is relatively straightforward conceptually.

```
Switch Chat session
       |
       v
Transcript reader
       |
       +------> Existing Switch handover
       |
       +------> Magic Context historian
                       |
                       v
                 Compartments
                       |
                       v
                 Persistent memory
                       |
                       v
                ctx_search / ctx_expand
                       |
                       v
                Enhanced handover
                       |
                       v
                New Claude session
```

Instead of summarizing the entire transcript only when rollover occurs, Switch could periodically process completed sections in the background.

The historian could create progressively updated compartments.

At rollover, Switch would combine:

1. Its existing seven-field handover.
2. The relevant Magic Context compartments.
3. Relevant project memories.
4. Recent verbatim user prompts.
5. The last six assistant turns.
6. Edited files and shell commands.

This would be a significant improvement without modifying Claude Code's live request pipeline.

**An important advantage:** Switch could keep its existing handover format and preserve the user's current workflow.

It would simply have more useful material available when generating the handover.

#### **Stage 2: integrate the actual Rust context service**

Rather than importing random internal TypeScript functions, I would investigate using `ck-mc` as an external service.

The Magic Context architecture already provides:

- A context transformation service.
- A historian.
- Storage.
- Memory operations.
- MCP facades.
- A Claude Code serializer profile.

The missing part is a Switch-specific host adapter.

That adapter would have to translate Switch's transcript representation into the format expected by the module.

It would also need to supply:

- Stable session identity.
- Project identity.
- Message and part identities.
- Tool-call and result relationships.
- Token estimates.
- Session lifecycle events.
- Context-boundary information.

There is a useful architectural clue in Magic Context's documentation: its Rust module already has a `claude-code-anthropic` serializer profile.

That suggests the Claude Code representation is not an afterthought.

#### **What about rebuilding a conversation?**

There is an important limitation.

Switch can create a new Claude Code session and provide a handover as the first prompt.

But this is not equivalent to recreating the previous conversation as if Claude Code had never stopped.

Claude Code's normal headless input interface accepts user messages and steers. It does not expose a general supported interface for injecting an arbitrary sequence of historical assistant messages, tool calls and tool results into a new session.

Writing a fabricated session JSONL file to simulate that history would be brittle and unsupported.

So I would favour:

- A compact but information-rich first prompt.
- Rendered Magic Context compartments.
- Relevant memories.
- References to the original transcript.
- A preserved transcript that the agent can inspect when needed.

This is a more reliable model than attempting to fabricate a native conversation.

#### **Can Switch expose&#x20;**`ctx_reduce`**?**

Yes, but with a distinction.

Switch could expose the tool to Claude Code through MCP and record the agent's requests to discard context.

However, without a gateway, Switch cannot apply those changes to arbitrary messages in Claude Code's next live model request.

It could apply them to its own stored history and use them in a subsequent rollover.

For true live reduction, it needs the gateway integration.

### **5d. Add Pi or OpenCode as a first-class Switch target**

Best way to use Magic Context immediately

This option avoids much of the Claude Code integration complexity.

Both Pi and OpenCode already have dedicated Magic Context adapters.

Switch can let those agents manage their own long-running context.

There are differences worth considering.

[OpenCode | The open source AI coding agent](https://images.openai.com/static-rsc-4/fZaKMwY08tU_NsPC5Z90BrdvnAdHmQQdJ3pq27R0oomkAdJRBJdLBZvtamSXzQ5cNC1jyI08aUf-dXYgAx7Nt3VM6zAFVR_9bTr1ZKRZ8CNqfbbMzaoM-XO7Y4nJN3wZubryGDdAZS4C_Brvjq9Q5Z9lni1tb-0rXk4LikzS3LI?purpose=inline)

**OpenCode**

My first choice

Existing Switch integration and primary Magic Context target.

- Dedicated plugin: `@cortexkit/opencode-magic-context`.
- Full context transformation pipeline.
- Native subagent integration.
- Existing Switch handover target.
- Existing OpenCode-based handover summarization infrastructure.
- More mature integration with Magic Context's UI and configuration ecosystem.

  [Package Catalog · Pi](https://images.openai.com/static-rsc-4/DQvJIoTaKGwQMm1pQMiHoUR7U99fcUY9ukwa4VGxoxjNfDkpfYs-nSHsm3d9sHbcIwqyOAi-8yuQXwJXATXIcPo9LfXlR2MzfGQJT5BmFwYNV7D47J1d5Zgbt1EP73zT7blREYb-o9ZhVaQ5s0AOAeHJlfcuxP-tqnskb8e_mU4?purpose=inline)

  **Pi**

  Alternative

  Direct context event and independent extension architecture.
- Dedicated plugin: `@cortexkit/pi-magic-context`.
- Full `AgentMessage[]` context replacement.
- JSONL session storage.
- Own compaction-boundary management.
- Shared Magic Context database.
- No native Pi subagent architecture; different child-process behaviour.

#### **Why OpenCode first?**

Switch already has an OpenCode handover target.

The OpenCode plugin is the original Magic Context integration, and it already has the relevant context lifecycle hooks.

The simplest route would be:

1. Start an OpenCode session through Switch.
2. Ensure the Magic Context plugin is available.
3. Configure the appropriate Magic Context settings.
4. Let OpenCode manage the conversation and context.
5. Keep Switch responsible for account/session selection and its UI integration.

The user gets long-running context management without Switch needing to understand Magic Context's internal implementation.

#### **When would Pi be better?**

Pi is interesting if the goal is to add a lightweight, highly controllable agent target.

Its context API is clean: the extension gets the full message array before each request and can return a replacement.

Its JSONL session format also offers a different integration surface from OpenCode's SQLite storage.

However, Switch would need to build more of the Pi-specific integration itself:

- Tab/process lifecycle.
- Model selection.
- Tool display.
- Session persistence.
- UI event handling.
- Handover conversion.

I would not build both integrations simultaneously.

**Recommendation: OpenCode first, Pi second.**

### **5e. Reading Magic Context's database for Switch handovers**

Low-risk concept, with an important implementation caveat

This is an excellent idea, but I would not make Switch depend directly on Magic Context's internal SQLite schema.

The shared database contains more than a single memory table.

It has:

- Project identities.
- Memories.
- Memory mutation history.
- Embedding-related records.
- Compartments.
- Session metadata.
- Search indexes.
- Historian state.
- Tool/tag state.
- Other persistence and consistency information.

There is also a separate `store.db` used by the Rust module.

The architecture documentation makes an important point: `context.db` and `store.db` form a consistency unit and should be backed up or restored together.

[Source: Rust module storage architecture](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/docs/architecture/rust-module.md?utm_source=chatgpt.com)

#### **Why not directly read the live SQLite database?**

There are several reasons:

1. Internal schemas can change between releases.
2. The project identity system determines which memories belong to a project.
3. Memory visibility and mutation rules matter.
4. Embedding search and retrieval logic should not be duplicated.
5. The Rust module has its own store migrations and state.
6. A direct query can return technically valid but semantically inappropriate memories.

A read-only connection prevents Switch from modifying the database, but does not solve those problems.

#### **Better solution: use the existing memory interfaces**

I would use:

| Operation    | Purpose                                                |
| ------------ | ------------------------------------------------------ |
| `ctx_search` | Find memories relevant to the current project and task |
| `ctx_expand` | Retrieve more detail for selected memories             |
| `ctx_memory` | Access the memory functionality exposed by the module  |
| Historian    | Generate or update durable historical context          |

The Switch handover could contain a section such as:

```
## Relevant project memories

- Decision: ...
- Architecture: ...
- Known limitation: ...
- Outstanding issue: ...

## Historical context

The following information comes from persistent project memory.
Check the original transcript when exact details or evidence are required.
```

The important thing is to retain provenance.

A remembered design decision should not be presented as something the agent verified in the current source tree.

I would also include a timestamp or memory version where the service exposes it.

That would give Switch the benefit of persistent memory without making it responsible for maintaining Magic Context's database schema.

## **6. Anthropic policy and terms**

Important before implementing a subscription proxy

This is probably the biggest non-engineering issue.

I checked Anthropic's official documentation:

- [Claude Code — Legal and compliance](https://code.claude.com/docs/en/legal-and-compliance?utm_source=chatgpt.com)
- [Claude Code — Environment variables](https://code.claude.com/docs/en/env-vars?utm_source=chatgpt.com)
- [Claude Code — Authentication](https://code.claude.com/docs/en/authentication?utm_source=chatgpt.com)

### **6.1 Does Anthropic allow&#x20;**`ANTHROPIC_BASE_URL`**?**

Yes. It is an officially documented environment variable.

Anthropic describes it as an override for the API endpoint, allowing requests to be routed through a proxy or gateway.

The documentation does not say that setting this variable automatically changes the authentication method.

There are three important cases:

| Configuration              | Behaviour                                                          |
| -------------------------- | ------------------------------------------------------------------ |
| `ANTHROPIC_BASE_URL` only  | Changes the endpoint; existing authentication can remain in effect |
| `ANTHROPIC_API_KEY` set    | Uses the API key instead of subscription authentication            |
| `ANTHROPIC_AUTH_TOKEN` set | Supplies a custom Bearer authentication value                      |

There is a particularly important distinction for Switch's JSON tabs:

Anthropic documents that `ANTHROPIC_API_KEY` takes precedence over subscription credentials in non-interactive mode (`-p`).

In interactive mode, Claude Code asks for approval before using that key instead of the subscription.

The official documentation also says that, as of Claude Code 2.1.196, Remote Control is disabled when `ANTHROPIC_BASE_URL` points to a host other than `api.anthropic.com`.

[image](https://www.google.com/s2/favicons?domain=https://code.claude.com\&sz=32)

Claude Code Docs

### **6.2 Does this mean Thalamus can route Pro/Max credentials?**

Not automatically.

Anthropic's legal documentation makes a distinction between personal use of Claude Code and developers building products or services that interact with Claude.

Its current position is:

1. OAuth authentication is intended for purchasers of Claude subscription plans and ordinary use of native Anthropic applications.
2. Developers building products or services should use API-key authentication through Claude Console or a supported cloud provider.
3. Third-party developers may not offer Claude.ai login in their own applications.
4. Third-party developers may not route requests through Free, Pro, Max or Ultra credentials on behalf of their users.
5. Developers may not collect, store or intermediate Claude.ai credentials or session tokens.

The documentation also says customers can host the unmodified Claude Code binary, provided the relevant product/service conditions are met, including end-user authentication and no reselling or intermediating usage.

[image](https://www.google.com/s2/favicons?domain=https://code.claude.com\&sz=32)

Claude Code Docs

### **6.3 Applying that to Thalamus**

Thalamus's process source sets a random launch secret as `ANTHROPIC_API_KEY`.

The gateway uses that secret to identify the launch and then forwards requests using the account's credential.

This is an interesting implementation detail:

**Claude Code does not directly hold the real upstream account credential in the Thalamus process environment.**

But the gateway does act as an intermediary.

If the upstream credential is a Pro/Max OAuth subscription credential, that raises the precise issue addressed by Anthropic's restriction on third-party developers intermediating subscription usage.

The fact that the gateway runs locally does not, by itself, establish that this is permitted.

### **6.4 Applying that to Claude Switch**

There are two different scenarios.

**Scenario A: personal local software**

A user runs Switch on their own computer, authenticates with their own account through Anthropic's login flow, and uses their own Claude Code installation.

This is materially different from a cloud service that sells access to a shared subscription.

However, the documentation does not provide a blanket exemption for every locally running third-party proxy.

**Scenario B: Switch distributes a product that routes users' subscription credentials through its own context gateway**

This is much more concerning.

The fact that users own their subscriptions and the proxy runs on their machines does not automatically resolve whether the developer is intermediating their usage.

I would not advertise or distribute that functionality as an officially permitted Pro/Max integration without obtaining clarification from Anthropic.

### **6.5 What about API-key users?**

This is the cleaner route.

A Switch integration using:

- The user's own Claude Console API key.
- A supported cloud inference provider.
- An organization-managed API-key configuration.

is much easier to reconcile with Anthropic's documented developer authentication guidance.

There are still ordinary contractual and security responsibilities, but the subscription-credential restriction is no longer the same obstacle.

### **My policy recommendation**

I would separate the engineering work from the authentication decision.

Build the context integration so it can operate with an explicitly supported API credential or inference provider.

Do not make its architecture depend on intercepting Pro/Max OAuth tokens.

Before supporting subscription-authenticated traffic through a Thalamus-style proxy, seek written clarification from Anthropic.

This is not a legal opinion, but the current documentation gives a sufficiently clear reason to treat the subscription-proxy design as a policy risk.

## **7. Recommended implementation strategy**

I would not start by porting Thalamus into Claude Switch.

I would build this incrementally.

## **Proposed architecture**

**Claude Switch**

Owns accounts, tabs, UI, Claude Code processes and transcripts

**Transcript adapter**

Incremental ingestion, identity, tool relationships

**OpenCode / Pi**

Alternative long-running agent targets

**Magic Context service (**`ck-mc`**)**

Historian, compartments, rendering and persistent memory

**Subc + SQLite**

Service lifecycle, durable state and memory storage

**Optional future component: Thalamus-style gateway**

Live request reconstruction and in-session context transformation, subject to authentication policy

### **Phase 1 — Persistent memory in existing Switch handovers**

Build first

This is the best return on engineering effort.

Keep the existing rollover process.

Add a Magic Context integration that:

1. Reads completed transcript segments.
2. Sends them to the historian.
3. Stores the results in the persistent context database.
4. Retrieves relevant memories at handover time.
5. Includes selected memories in the existing handover.
6. Preserves original prompts and the last six assistant turns.
7. Leaves the old transcript untouched.

The important difference from the current approach is that the historian can operate incrementally rather than starting from scratch when the context threshold is reached.

Switch would also be able to share memories across different Claude accounts and sessions, provided the same project identity is used.

I would keep this integration optional initially.

A user should be able to disable it and return to the existing handover mechanism without losing anything.

### **Phase 2 — Make OpenCode a first-class long-running target**

Low-risk integration

This is the fastest way to give users Magic Context's full live transformation capabilities.

Use the existing OpenCode plugin.

Switch can retain its existing session-management functionality while allowing OpenCode to own the actual context lifecycle.

I would make the handover target capable of carrying:

- Project identity.
- Relevant Switch handover.
- Existing session transcript reference.
- Relevant memories.
- Working directory.
- Current task.

The important thing is not to duplicate Magic Context inside Switch.

Let OpenCode run its own plugin.

### **Phase 3 — Build a Switch-specific Magic Context host adapter**

Long-term engineering project

Once Phase 1 proves useful, investigate integrating `ck-mc` more deeply.

I would make a small Rust module in Switch responsible for:

- Translating Switch transcript entries into the module's expected representation.
- Maintaining stable message identities.
- Supplying project and session identity.
- Maintaining synchronization watermarks.
- Calling historian and memory operations.
- Retrieving rendered compartments.

Do not make this adapter responsible for implementing the historian itself.

That would duplicate the hardest part of Magic Context and create an ongoing maintenance burden.

### **Phase 4 — Evaluate live request rewriting**

Only after the previous phases are working would I investigate integrating the Thalamus gateway.

At that point there are two realistic choices:

- Integrate with Thalamus as an actual process/session host.
- Develop a smaller Switch-specific gateway that implements the necessary Claude Code request-rewriting functionality and connects to `ck-mc`.

I would not attempt to implement the full Thalamus runner inside Switch unless there is a compelling reason to replace the existing process model.

## **8. What I would avoid**

| Avoid                                                               | Reason                                                 |
| ------------------------------------------------------------------- | ------------------------------------------------------ |
| Porting all Magic Context TypeScript code into Switch               | Duplicates host and storage logic                      |
| Reading internal SQLite tables as the primary API                   | Schema and semantic compatibility                      |
| Running Thalamus as a simple reverse proxy                          | Its gateway expects registered sessions and host state |
| Disabling native tools in all Switch sessions                       | Major reduction in current Claude Code functionality   |
| Fabricating Claude Code JSONL transcripts                           | Unsupported and fragile                                |
| Depending on undocumented journal formats without version pins      | Breakage on Claude Code upgrades                       |
| Intermediating subscription OAuth credentials without clarification | Anthropic policy risk                                  |
| Implementing Pi and OpenCode integrations simultaneously            | Unnecessary initial complexity                         |

## **9. What to monitor as the projects evolve**

Both projects move quickly. I would specifically watch these areas.

| Project       | Watch                                | Why                                                       |
| ------------- | ------------------------------------ | --------------------------------------------------------- |
| Magic Context | `mc-module` API and role contracts   | Most important for external host integration              |
| Magic Context | `claude-code-anthropic` serializer   | Direct relevance to Switch                                |
| Magic Context | `context.db` migrations              | Persistent memory compatibility                           |
| Magic Context | OpenCode 2 Rust transform support    | Could change the preferred implementation                 |
| Magic Context | Pi context and compaction APIs       | Could simplify a Pi integration                           |
| Thalamus      | Supported Claude Code versions       | Gateway and journal compatibility                         |
| Thalamus      | MCP-only tool requirement            | Determines how much native functionality is lost          |
| Thalamus      | Gateway/runner contract              | Determines whether Switch can reuse the host              |
| Claude Code   | Journal and mod APIs                 | Main source of integration breakage                       |
| Anthropic     | OAuth and third-party harness policy | Determines which authentication configurations are viable |
| Claude Switch | JSON-mode transcript representation  | Foundation for a native host adapter                      |

## **10. Final assessment**

Here is how I would rank the options for Claude Switch.

**1. Magic Context memory in Switch handovers**

First

# **Best overall starting point**

High practical value, does not require replacing Claude Code or routing its live requests through a proxy.

**2. First-class OpenCode integration**

The existing integration makes this a relatively inexpensive way to offer genuine Magic Context-managed long-running sessions.

**3. Switch-specific&#x20;**`ck-mc`**&#x20;host adapter**

The best longer-term architecture if you want Magic Context's capabilities to become a native part of Switch rather than just an external agent option.

**4. Thalamus integration**

Technically attractive, but much more disruptive because of process ownership, native-tool replacement, version compatibility and authentication questions.

**5. Interactive terminal gateway**

Possible, but the most complicated path and the least attractive first implementation.

### **The three findings that matter most**

**First:** Magic Context already has a Rust service implementation, `ck-mc`, and it explicitly supports Claude Code through Thalamus. This is much more useful than trying to reuse an OpenCode plugin directly.

**Second:** Switch's Chat tabs are a particularly good candidate for a native context adapter, but Switch does not see the exact outgoing API request. It can already do a great deal between sessions; live arbitrary request rewriting still needs a gateway.

**Third:** OpenCode is the pragmatic first-class long-running alternative. It already has the Magic Context plugin, and Switch already has an OpenCode handover path.

My recommendation is to build the persistent-memory/handover integration first, while keeping the possibility of a future live gateway open.

That gets the majority of the practical value without turning Claude Switch into a second Thalamus.

## **11. Primary source index**

These are the most useful files to keep bookmarked. All repository links point to the exact snapshots inspected, rather than moving `main` branches.

**Magic Context**

- [Rust module architecture](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/docs/architecture/rust-module.md?utm_source=chatgpt.com)
- [OpenCode transform](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/plugin/messages-transform.ts?utm_source=chatgpt.com)
- [OpenCode 2 context integration](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/v2/hooks/context.ts?utm_source=chatgpt.com)
- [Pi context handler](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/pi-plugin/src/context-handler.ts?utm_source=chatgpt.com)
- [Shared transcript abstraction](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/plugin/src/shared/transcript.ts?utm_source=chatgpt.com)
- [Pi/OpenCode parity](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/packages/pi-plugin/PARITY.md?utm_source=chatgpt.com)
- [`mc-module` manifest](https://github.com/cortexkit/magic-context/blob/85f5b0071432f7c0d7f7d540ee077ff4aada03aa/crates/mc-module/Cargo.toml?utm_source=chatgpt.com)

**Thalamus**

- [Architecture](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/ARCHITECTURE.md?utm_source=chatgpt.com)
- [Claude Code process host](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/process.rs?utm_source=chatgpt.com)
- [Claude Code host](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/host.rs?utm_source=chatgpt.com)
- [Request gateway](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/gateway/request.rs?utm_source=chatgpt.com)
- [Compaction renderer](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/gateway/compaction.rs?utm_source=chatgpt.com)
- [Journal reader](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/crates/thalamus-harness-module/src/claude_code/journal.rs?utm_source=chatgpt.com)
- [Claude Code mod](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/claude-code-plugin/thalamus/hooks/thalamus.mjs?utm_source=chatgpt.com)
- [Security model](https://github.com/cortexkit/thalamus/blob/ab61562d4f3566f99be39814ac0e5263509a7360/SECURITY.md?utm_source=chatgpt.com)

**Claude Switch**

- [JSON mode documentation](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/docs/JSON-MODE.md?utm_source=chatgpt.com)
- [Handover data model and summarization](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/crates/core/src/compact.rs?utm_source=chatgpt.com)
- [Handover runner](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/bins/claude-switch/src/compact_runner.rs?utm_source=chatgpt.com)
- [Rollover policy](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/crates/core/src/rollover.rs?utm_source=chatgpt.com)
- [Rollover hooks](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/bins/claude-switch/src/rollover_hook.rs?utm_source=chatgpt.com)
- [JSON Chat implementation](https://github.com/Kaan88/claude-switch/blob/ab8886252b7a90536a3eeb4d4c379864ba076c6c/bins/claude-switch/src/view/chat/stream.rs?utm_source=chatgpt.com)

**Anthropic**

- [Legal and compliance](https://code.claude.com/docs/en/legal-and-compliance?utm_source=chatgpt.com)
- [Environment variables](https://code.claude.com/docs/en/env-vars?utm_source=chatgpt.com)
- [Hooks reference](https://code.claude.com/docs/en/hooks?utm_source=chatgpt.com)

**One concrete next step:** I would prototype a small Rust adapter that ingests a Switch JSONL transcript into `ck-mc`, generates persistent project memories, and enriches an otherwise unchanged Switch handover. That would test the most valuable integration boundary before committing to Thalamus or a live request gateway.