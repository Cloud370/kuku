# Module Contracts

This page defines each SDK module's single responsibility, allowed dependencies, and prohibited boundary crossings to keep the journal model clear and hard to misuse.

## Responsibility and dependency matrix

| Module | Ownership | Allowed dependencies | Strictly prohibited |
|---|---|---|---|
| `session/runtime/` | Agent addresses, receipts, admission, activation, Turn settlement, writer, and cleanup | Step and batch execution, `event/`, `permission/`, `config/` | Inferring task completion from progress streams |
| `session/runtime/harness.rs` | Scoped Turn view, next action, batch review, and default policy | Read-only facts and proposals for the current Turn | Dispatching actions or granting permissions |
| `query/` | Internal Step preparation, model request attempts, tool batch scheduling, and result pairing | Session operations, `context/`, `provider/`, `permission/`, `tool/` | Admitting new Turns or deciding Agent work algorithms |
| `conversation/` | Flat Agent address type and validation within a Session (`ConversationAddress`) | — | Provider/Host transport, event storage, permissions, or runtime state |
| `agent/` | Agent preset definitions, loading, and registry | `config/`, `prompt/`, discovery | Scheduling delegated work |
| `context/` | Message replay, provenance, and rewind planning | `event/`, `conversation/`, `prompt/`, `config/` | Provider calls, permission decisions |
| `provider/` | Model API wire protocol translation | Canonical messages, tool schemas, `config/` | Session state, event storage, permission checks |
| `kuku-acp` (Host) | ACP v1 sessions, stdio framing bounds, client callbacks, and remote process lifecycle | Public SDK, Host config | Taking over Turn scheduling, inferring permissions from client names, forwarding local authorization |
| `mcp` | On-demand stdio connections, tool discovery, and calls | SDK tool adapter and process cleanup | Selecting tools for Agents, approving, or replaying actions |
| `tool/` | Tool definitions, registry, dispatch, built-in implementations, and QuickJS runtime | `event/`, `conversation/`, shared context types | Provider protocols, slot scheduling policy |
| `execution/` | Structured workspace action facts, output references, image media checks, and receipt types | `event/`, `tool::run_js` types | Executing processes directly, reading/writing workspaces, or deciding permissions |
| `permission/` | Runtime permission gate decisions | `event/`, `conversation/` | Tool execution, Provider logic, Session ownership |
| `memory/` | Markdown note I/O, source hash verification, mode policies, and `<kuku_memory_update>` codec | `session/` paths, `tool/builtin/common`, `util/` | Issuing model calls or mutating frozen prefixes |
| `session/` | Session files, listings, and public runtime entry points | `session/runtime/`, `event/`, `config/` | Provider logic, Prompt wording |
| `event/` | Event types and `events.jsonl` storage | — | Providers, tools, permissions |
| `prompt/` | Prompt resource assets and rendering | — | Runtime decisions, Session state |
| `config/` | Config parsing, validation, defaults, and partial updates | — | Provider logic, tool execution |
| `log/` | Structured runtime logs, log pruning, and Provider Trace | `config/`, `session::validate_session_id` | Altering execution semantics or leaking unredacted credentials |
| `skill/` | Skill discovery, package validation and precedence, catalog registration, and recovery | Discovery, filesystem, `prompt/`, `event/` | Executing package code, granting permissions, handling Provider or Host transport |

## Key architecture boundaries

### ACP transport

The [ACP Host](../reference/acp.md) sits outside the core SDK so protocol dependencies never enter the core crate.

- **Frame and process protection**: Bound single-frame size before parsing and reuse shared process-tree cleanup; verify interoperability against independent peers in both directions.
- **JSON key-order stability**: Before introducing any dependency that may alter JSON object key ordering, compare frozen tool-definition bytes and request fingerprints between standalone and embedded builds.

### Session, Harness, and Step / batch

- **Single entry point and lock-free decisions**: `Session` exclusively owns input admission, identity verification, serialized wait/inbox commits, and Turn settlement. Default and custom Harnesses share read-only borrowed views, and both decisions and model/tool I/O execute outside the commit lock (see [Agent loop architecture](agent-loop.md) for full execution boundaries).
- **Single Step and controlled batches**: Each Step owns its prepared request and technical retries; only batches reviewed and committed by the Harness enter scheduling, where the runtime handles preparation, authorization, ordered dispatch, result pairing, and Job handoff (see [Agent loop architecture](agent-loop.md) · [Workspace execution](workspace-execution.md#host-facts-and-model-evidence) · [Recovery and side effects](../how-it-works/permissions.md#recovery-and-side-effects)).

### `event/`

The only module permitted to write `events.jsonl`. Related records may share one flush barrier as long as recovery interprets partially written prefixes correctly. Context admission takes effect only once the corresponding Step-prepared or compaction-success record commits.

### `context/` and `prompt/`

`prompt/` owns template rendering while `context/` owns request assembly and history replay, keeping text templates out of runtime state decisions.

- **Streaming recovery and bounded projections**: The Session writer rebuilds event offsets and committed segment anchors in a single streaming recovery pass; context cursors read the latest committed segment and its suffix. Session keeps only bounded in-memory file snapshots and recent execution metadata updated incrementally from new journal records; Agent history and file rewind data always derive from the journal.
- **Frozen commit and confirmation boundary**: Raw Prompt assets and rendered static materials commit with the segment before model dispatch so reopens never depend on current disk templates, instructions, or Memory files. Newly selected inputs and exact tool-result views are admitted once; each Step records only segment/message boundaries, source fact watermarks, effective limits, and wire hashes. Unconfirmed segments never determine frozen assets, and admitted suffixes are confirmed only by a prepared Step matching both source fact watermark and contiguous sequence boundary (retries may replace unconfirmed candidates). Handoffs and incompatible route changes create successor segments holding complete selected Turns; switching connections, protocols, models, or endpoints clears Provider-native replay state.
- **Tool result fidelity**: Admitted tool results preserve exact call ID, status, and `model_content` (including empty text). Cursors retain only small structured facts needed to render images or shorten previews again (such as output references or next-page offsets); full diagnostics stay in `tool.result`. Providers never replace admitted bodies with metadata; Messages sets `is_error` from status.

### `provider/`

Provider adapters handle only protocol translation, endpoint capability validation, authentication, and transport correlation—never journal, conversation, or permission logic.

- **Deferred credential resolution and selection by name**: Connection/model/settings inspection retains only unresolved Host credential sources; only the default HTTP transport resolves them right before dispatch. Connections are selected strictly by configured name, never by picking the first wire-protocol match. Requested settings, effective wire settings, and optional Provider-reported values are stored separately.
- **Single encoding and upfront capacity**: The runtime passes stable Session/Agent/connection correlation and prepared context. Acquire model execution quota before building and encoding the request body (so waiting Agents do not hold encoded buffers); one encoding feeds admission, durable hashing, transport, and retries without re-rendering behavioral Prompt assets on replay.
- **Native reasoning replay and stream decode limits**: Native reasoning replay data persists on assistant messages and is consumed only by matching protocols—Messages preserves thinking signatures and block order, Responses preserves reasoning/output items, and Chat preserves reasoning details; incompatible protocols start a successor segment. Stream decoding preserves UTF-8 across chunks, handles SSE line endings and multi-line `data`, and immediately cancels the HTTP reader task when consumers drop. Hard caps: `2 MiB` per SSE event, `512 KiB` retained native replay, and `512 KiB` raw usage; exceeding any cap errors explicitly before dependent tool dispatch.
- **Unified usage semantics**: Across all protocols, `ProviderUsage.input_tokens` means total input including available cache read/write (cache counts are subsets). Raw usage objects and optional reported model, upstream, service, thinking, and cost stay separate; missing confirmation stays unknown.

## Related pages

- [Prompt assembly](prompt-assembly.md)
- [Architecture overview and extension points](overview.md#extension-points)
- [Code style](../contributing/code-style.md)
