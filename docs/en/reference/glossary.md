# Glossary

## Core runtime

| Term | Meaning |
|---|---|
| `Workspace` | Project root directory used for a run |
| `kuku home` | Runtime data directory (default `~/.kuku`) |
| `Session` | SDK entry point for running Agents and reopening their shared execution history |
| `Agent` | Named participant inside a Session with independent context and inbox |
| `Turn` | One round of work admitted by an Agent (may span multiple model requests) |
| `Step` | One logical model request and the tool calls its response proposes |
| `Job` | Handle for a running or finished background execution and its output |
| `events.jsonl` | Append-only Session fact journal |
| `Memory` | Durable cross-Session notes stored in `memory.md` files |

## Models and context

| Term | Meaning |
|---|---|
| `Provider` | Model API adapter and connection configuration |
| Model pair | A connection name and the exact model ID on that connection |
| `Think level` | Portable reasoning preference including `provider-default`, `off`, `low`, `medium`, and `high` |
| Compaction | Summarizing earlier work to free space in an Agent's model context |

## Extensions

| Term | Meaning |
|---|---|
| [Agent preset](agent-format.md) | Markdown file defining initial instructions, tools, and an optional model selection |
| [Skill](skill-format.md) | Instructions and supporting files an Agent can load on demand |
| [Package](package-format.md) | A manifest and a collection of Skills |

## Tooling and wire protocol

| Term | Meaning |
|---|---|
| `Tool` | Callable capability with a JSON schema and risk class |
| Tool call | A model proposal identified by its call ID and paired with a result, even when execution is denied |
| `Risk` | Tool risk class (`read`, `edit`, `command`, `session`, etc.) |
| `Permission` | Runtime authorization decision for a prepared action |
| `Wire event` | Client-facing NDJSON event emitted by the HTTP server |
