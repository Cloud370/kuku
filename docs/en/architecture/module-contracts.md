# Module Contracts

This page defines what each SDK module owns, what it may depend on, and what it must not do.

## Core Rule

Each module should have one clear job. Dependency rules keep the ledger model understandable and hard to misuse.

## Ownership Map

| Module | Owns | May depend on | Must not |
|---|---|---|---|
| `session/runtime/` | Agent addresses, receipts, admission, activation, Turn settlement, writer and cleanup | Step and batch execution, `event/`, `permission/`, `config/` | derive completion from a progress stream |
| `session/runtime/harness.rs` | scoped Turn view, next action and batch review, default policy | read-only Turn facts and proposals | dispatch actions or grant permission |
| `query/` | internal Step preparation, model attempts, tool batch scheduling and result pairing | Session operations, `context/`, `provider/`, `permission/`, `tool/` | admit a new Turn or choose the Agent's algorithm |
| `conversation/` | conversation addresses, bindings, reduction, conversation-scoped status | `event/`, `context/` | provider logic, host transport |
| `agent/` | Agent preset definitions, loading and registry | `config/`, `prompt/`, discovery | schedule delegated work |
| `context/` | message replay, provenance, rollback planning | `event/`, `conversation/`, `prompt/`, `config/` | provider calls, permission decisions |
| `provider/` | protocol conversion for model APIs | canonical messages, tool schemas, config | session state, event store, permissions |
| `kuku-acp` (host) | ACP v1 sessions, stdio framing, client callbacks and remote process lifetime | public SDK, host configuration | own Turn scheduling, infer permission from a client name or forward local grants |
| `mcp` | opt-in stdio connection, discovery and calls | SDK tool adapters and process cleanup | select tools for an Agent, approve actions or replay them |
| `tool/` | definitions, registry, dispatch, built-ins | `event/`, `conversation/`, shared context types | provider protocol, slot scheduling policy |
| `permission/` | runtime gate decisions | `event/`, `conversation/` | tool execution, provider logic, session ownership |
| `session/` | Session files, listings and public runtime access | `session/runtime/`, `event/`, `config/` | provider logic, Prompt wording |
| `event/` | event types and `events.jsonl` storage | — | provider, tools, permissions |
| `prompt/` | prompt assets and rendering | — | runtime decisions, session state |
| `config/` | config parsing, validation, defaults, patching | — | provider logic, tool execution |
| `skill/` | Skill discovery, package validation and precedence, registry and recovery | discovery, filesystem, `prompt/`, `event/` | execute package code, grant permissions, handle providers or host transport |

## Important Boundaries

### ACP transport

The [ACP host](../reference/acp.md) bounds frames before parsing and uses the shared process tree for cleanup. Test each direction with an independent peer. Keep protocol dependencies out of the core SDK. Before linking an SDK that changes JSON map ordering, verify frozen tool bytes and request fingerprints across standalone and embedded builds.

### Session and Harness

`Session` is the SDK execution entry point. Its [admission boundary](../../../crates/kuku/src/session/runtime/boundary.rs) assigns the Turn and records accepted inputs before the first Harness decision. The [driver](../../../crates/kuku/src/session/runtime/driver.rs) distinguishes a committed pause from completion, failure and cancellation. A resumed Turn keeps its identity and uses a new execution ID. The Session checks execution ownership before accepting writes.

The [default and application Harnesses](../../../crates/kuku/src/session/runtime/harness.rs) use the same borrowed Turn view. Decisions and model or tool I/O run outside the Session commit lock. The Session serializes changes to waits and inboxes so a reply arriving during a decision cannot be lost. [Input outcomes](../../../crates/kuku/src/session/runtime/receipts.rs) follow the admitting Turn independently of worker and observer lifetimes.

### Steps and batches

One Step owns the prepared request and its technical retries. A model proposal is recorded before review. Only a submitted batch enters scheduling. The runtime owns preparation, authorization, ordered dispatch, result pairing and cancellation of outstanding calls. A Job can take ownership of a running operation. See [workspace execution](workspace-execution.md#host-facts-and-model-evidence) and [recovery rules](../how-it-works/permissions.md#recovery-and-side-effects).

### `conversation/`

`conversation/` retains the event codec and history-reduction representation. Public Session Agent identities are validated flat addresses, owned by `session/runtime/`.

### `event/`

`event/` is the only module that writes to `events.jsonl`. Related records can share one durability barrier when recovery can interpret a partially written prefix. Context admissions take effect only after their matching prepared Step or successful compaction record.

### `context/` and `prompt/`

`prompt/` renders assets. `context/` assembles requests and replays conversation history. Keeping those separate avoids mixing text templates with runtime state decisions.

The Session writer rebuilds event offsets and committed segment anchors in the same streaming pass as Session recovery. The context cursor reads the latest committed segment and its suffix. The Session keeps a bounded projection of file snapshots and recent execution metadata, updated from new journal records. Agent transcripts and file restore data come from the journal. Original Prompt assets and rendered static material are committed with the segment before model dispatch, so reopening does not depend on today's templates, instructions, or memory files. Newly selected inputs and exact tool-result views are admitted once, while each Step records segment/message boundaries, source heads, effective caps, and a wire hash. An unconfirmed segment never selects frozen assets, and each admission suffix is confirmed only by a matching prepared Step's source watermark and contiguous ordinal boundary; retries may replace unconfirmed candidates. Handoff and incompatible route changes create successor segments with complete selected Turns; protocol-native replay state is removed when crossing connections, protocols, models, or endpoints.

An admitted tool result keeps the call ID, status and exact `model_content`, including empty text. The cursor keeps only the small set of structured facts needed to render images or shorten a preview again, such as an output reference or the next page offset. Full diagnostics stay in `tool.result`. Providers never substitute metadata for the admitted text. Messages uses the status for `is_error`.

### `provider/`

Provider adapters own protocol translation, endpoint capability validation, authentication, and transport correlation. Connection/model/settings inspection preserves the host's unresolved credential source; only the default HTTP transport resolves it, immediately before dispatch. They should not grow ledger, conversation, or permission behavior. Connections are selected by their configured names; a wire format never selects the first matching connection. Requested settings, effective wire settings, and optional provider reports remain separate facts. The runtime supplies stable Session/Agent/connection correlation and prepared context; the adapter freezes the wire request before dispatch and does not render behavioral Prompt assets during replay. Encode the body once for admission, durable hash evidence, transport, and retries. Acquire model capacity before preparing that body so waiting Agents hold no encoded request. Native reasoning replay data stays attached to the assistant message and is used only by its matching protocol.

Native replay preserves Messages thinking signatures and block order, Responses reasoning/output items, and Chat reasoning details. An incompatible protocol requires a successor context segment. Stream decoding preserves UTF-8 across network chunks, accepts SSE line endings and multiline data, and closes the HTTP reader when its consumer is dropped. Each SSE event is limited to 2 MiB; retained native replay and raw usage are limited to 512 KiB each. Limits fail explicitly before dependent tool dispatch. `ProviderUsage.input_tokens` means total input including available cache reads/writes in every protocol; cache counters are subsets, while the original usage object and optional reported model, upstream, service, reasoning, and cost remain available separately. Missing provider confirmation stays unknown.

## Related Pages

- [Prompt Assembly](prompt-assembly.md)
- [Extension Runtime](extension-runtime.md)
- [Code Style](../contributing/code-style.md)
