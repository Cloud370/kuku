# How it works

Understand the mental model and public runtime behavior behind kuku — why Sessions live on disk, how a Turn advances, and the real boundaries for permissions, memory, and performance.

- [File-native execution](file-native-model.md) — `events.jsonl` journal, append-only context replay, disconnect recovery, and the Rust SDK
- [Agent loop](agent-loop.md) — how a Harness drives Turns and Steps, reviews tool batches, and delivers an answer
- [Sessions](sessions.md) — message delivery, delegation, background Jobs, journal sealing, compaction, rewind, and cleanup
- [Memory](memory.md) — scope, source-hash verification, size limits, and write-review policies for project and global notes
- [Agents and Skills](agents-and-skills.md) — when to load a Skill versus delegate to another Agent
- [Tool permissions](permissions.md) — permission modes, `ToolAuthorizer`, MCP bindings, `run_js`, and side-effect recovery
- [Performance](performance.md) — idle memory, large-Session reopen latency, ARM64, and installer measurements

If you are new to the internals, read in this order: [File-native execution](file-native-model.md) → [Agent loop](agent-loop.md) → [Sessions](sessions.md).
