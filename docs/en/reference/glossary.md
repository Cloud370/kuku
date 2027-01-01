# Glossary

## Core runtime

| Term | Meaning |
|---|---|
| `Workspace` | Project root directory used for a single run |
| `kuku home` | Runtime data directory (default `~/.kuku`) |
| `Session` | SDK entry point for running Agents and reopening their shared execution history |
| `Host` | Host program that embeds `Session`, supplies capabilities/permission policies, and schedules external inputs and timers (such as the HTTP server, CLI, ACP, or a custom Rust application) |
| `Harness` | Decision-policy interface bound to a specific Agent address that chooses the next action and reviews tool batches from `Turn` facts |
| `Agent` | Named member inside a Session with independent context and input queue |
| `Turn` | One round of work admitted by an Agent (may span zero or more model requests) |
| `Step` | One logical model request and the tool calls proposed by its response |
| `Receipt` | Acknowledgement returned after durably committing an input or control command, used for idempotent checks and outcome tracking |
| `Delegation` | Assignment relationship where one Agent dispatches work to another Agent in the same Session and collects its result |
| `Job` | Handle to a running or finished background execution and its output |
| `events.jsonl` | Append-only Session fact journal |
| `Memory` | Durable cross-Session notes stored in `memory.md` files |

## Models and context

| Term | Meaning |
|---|---|
| `Provider` | Model API adapter and connection configuration |
| Model pair | Connection name and exact model ID on that connection |
| `Think level` | Portable reasoning preference (`provider-default`, `off`, `low`, `medium`, `high`); runtime `reasoning_effort` and ACP options also allow provider-native tiers |
| `Service tier` | Service tier (such as speed or priority), overridable in model config or per request |
| Compaction | Summarizing earlier work to free space in an Agent's model context |

## Extensions

| Term | Meaning |
|---|---|
| [Agent preset](agent-format.md) | Markdown file defining initial instructions, tools, and an optional model |
| [Skill](skill-format.md) | Instructions and supporting files an Agent can load on demand |
| [Package](package-format.md) | A manifest and a collection of Skills |

## Tooling and wire protocol

| Term | Meaning |
|---|---|
| `Tool` | Callable capability with a JSON schema and risk class |
| Tool call | Model-proposed invocation identified by its call ID and paired with a result (even when execution is denied) |
| `Risk` | Tool risk class (`read`, `edit`, `command`, `execute`, `session`, etc.); maps to `ToolAccess` (`Read`, `Write`, `Execute`) in the SDK |
| `Permission` | Runtime authorization decision for a prepared action |
| `MCP` | Model Context Protocol, exposing external tools to a Session over a trusted local stdio server |
| `ACP` | [Agent Client Protocol](acp.md) for driving kuku from an editor over stdio JSON-RPC (v1 or v2) or calling external Agents from Rust (v1) |
| `Wire event` | NDJSON event emitted by the HTTP server to clients |
