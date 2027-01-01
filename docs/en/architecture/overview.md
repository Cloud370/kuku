# Architecture Overview

This page is for maintainers. It defines workspace crate boundaries, SDK module structure, Host entry point shapes, extension point ownership, and core runtime invariants.

## Workspace crate boundaries

The SDK owns runtime facts, event persistence, context reconstruction, Provider calls, tool dispatch, and permission decisions. Hosts own presentation, transport, and user interaction.

| Path | Responsibility |
|---|---|
| `crates/kuku/` | Core SDK holding the `Session` execution engine, persistent journal, context assembly, tools/MCP/Memory, and Provider protocol adapters |
| `crates/kuku-cli/` | CLI commands and script entry points |
| `crates/kuku-client/` | Shared Rust HTTP/NDJSON client used by CLI and TUI |
| `crates/kuku-tui/` | Interactive terminal interface (primary interactive client) |
| `crates/kuku-server/` | HTTP Server holding opened Sessions and observation streams on behalf of product clients |
| `crates/kuku-acp/` | ACP Host adapter (stdio JSON-RPC server and remote Agent client) |
| `apps/kuku/` | Unified release binary assembly entry point |
| `apps/web/` | Browser development preview and protocol fixture client |

## SDK directory layout

```text
crates/kuku/src/
|- session/       # Session lifecycle, driver, Harness, and observation API
|- query/         # Step preparation, model request retries, and tool batch scheduling
|- context/       # Context segment replay, provenance, and rewind planning
|- prompt/        # Prompt template assets and MiniJinja rendering
|- provider/      # OpenAI Chat / Responses and Anthropic Messages adapters
|- tool/          # Built-in tool definitions, registry, dispatch, and QuickJS script runtime
|- execution/     # Structured workspace action facts, output references, media checks, and receipt types
|- permission/    # Runtime permission gate decisions
|- memory/        # Markdown note I/O, source hash verification, and mode policies
|- mcp/           # On-demand MCP stdio client and tool bindings
|- skill/         # Skill discovery, package validation, and runtime snapshots
|- agent/         # Agent preset definitions and registry
|- conversation/  # Flat Agent address validation within a Session (ConversationAddress)
|- event/         # Event types and events.jsonl storage
|- config/        # Config parsing, validation, and partial updates
|- log/           # Runtime logging and Provider Trace
|- util/          # Common helpers (ProcessTree cleanup, restricted directories, and private files)
|- adapter.rs     # Host adapter trait definitions
|- discovery.rs   # Skill and Agent preset discovery
|- wire.rs        # UiEvent serialization mapping to streaming wire JSON
`- error.rs       # Unified error type
```

## Host entry points and multi-window boundaries

| Entry point | Implementation |
|---|---|
| `kuku` and `kuku run` | TUI and script commands share `kuku-client`; each terminal independently owns its draft, focus, and scroll position |
| `kuku server` | Long-lived HTTP process holding opened Sessions so client disconnects do not interrupt execution; serves commands, snapshots, history, observation, and retained output endpoints |
| `kuku acp` | Exposes sessions, permissions, and progress over stdio to ACP v1 and v2 clients such as editors via `kuku-acp` (see [ACP reference](../reference/acp.md)) |
| Rust embedding | Applications call the public `Session` SDK directly and supply their own configuration, authorization policy, and observation strategy |

- **Managed local service**: Each resolved user data directory maps to a single managed local service instance.
- **Independent observation cursors**: Each client window supplies its target workspace, Session, and Agent and maintains its own observation cursor.
- **Browser client**: Web is an optional development verification target; see [Interactive clients](interactive-clients.md) · [Web client](web-client.md).

## Extension points

The [Session runtime](module-contracts.md) owns admission, scheduling, dispatch, recovery, and cleanup across all Hosts. Callers plug in extensions at the corresponding decision points as needed:

| Decision to customize | Owner and extension mechanism |
|---|---|
| What the Agent does next and which tool call batches to accept | Inject a [Harness](../reference/sdk.md#choose-the-next-action) per Agent address when opening a Session |
| Whether a prepared operation is allowed, denied, or sent for review | Host-supplied [`ToolAuthorizer` and permission modes](../how-it-works/permissions.md) |
| Available model transports or extra tools | Host-registered [`ModelAdapter` and `ToolAdapter`](../reference/sdk.md#host-adapters) |
| How to execute a reusable workflow | On-demand [Skills](../reference/skill-format.md) selected by the Agent |
| When to deliver external events or activate queued work | Host application submits input or advances work explicitly via Session |

- **Skills in packages**: A [package](../reference/package-format.md) contributes only Skill directories—never executable code or policies. Once [package discovery](../reference/config.md#plugin) is enabled, they enter the same catalog as standalone Skills; loading a Skill never expands permissions. Hosts can compose extension points orthogonally (for example, a review Harness with a path authorization policy; see [SDK examples](../reference/sdk.md#review-an-entire-tool-batch)).

## Runtime invariants and data layout

- **Disk is the source of truth**: Authoritative Session state lives solely on disk; every in-memory view is discardable and rebuildable.
- **Append-only journal**: `events.jsonl` is strictly append-only while running and never rewrites history in place. Only a clean close meeting the threshold atomically publishes a sealed compressed frame with an embedded checkpoint.
- **Incremental prefix preparation**: The SDK prepares each Step from the Agent's committed context prefix and admits only new messages incrementally.
- **Stateless Providers**: Provider adapters only translate wire protocol formats and hold no runtime state.
- **Permissions stay in the runtime**: All permission decisions execute in the runtime and are never delegated to Host UI.
- **Data layout**: The default data root is `$KUKU_HOME` or `~/.kuku`, holding configuration, Memory, project policies, and Session journals; the workspace holds project instructions and user files, and Sessions also accept an explicit standalone data root (see [File layout](../reference/file-layout.md)).

## Further reading

- **Request construction and caching**: [Prompt assembly](prompt-assembly.md)
- **Module dependency rules**: [Module contracts](module-contracts.md)
- **Single-turn execution loop**: [Agent loop architecture](agent-loop.md)
- **Public runtime behavior**: See [How it works](../how-it-works/index.md); do not substitute architecture pages.
