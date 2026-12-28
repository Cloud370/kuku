# How it works

Mental model and runtime behavior behind kuku.

- [Session files and the Rust SDK](why-kuku.md) — journal inspection, resumable Sessions, and SDK embedding
- [File-native execution](file-native-model.md) — on-disk Session logs, context snapshots, and recovery
- [Agent loop](agent-loop.md) — how a Harness chooses the next action, reviews tool batches and delivers an answer
- [Sessions](sessions.md) — delivery, Background Jobs, journal sealing, compaction, rewind, and cleanup
- [Performance](performance.md) — measured install, idle memory, reopen latency, and ARM64 numbers
- [Memory](memory.md) — how Agents save project and global notes and when those notes enter context
- [Agents and Skills](agents-and-skills.md) — when to load a Skill vs. delegate to another Agent
- [Tool permissions](permissions.md) — `ToolAuthorizer`, deferred approval, `run_command`, and `run_js`

New to the internals? Start with [Session files and the Rust SDK](why-kuku.md), then [File-native execution](file-native-model.md) and [Agent loop](agent-loop.md).
