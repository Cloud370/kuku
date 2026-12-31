# kuku Docs

kuku is a lightweight, low-memory, file-native agent runtime and Rust SDK. On an ARM64 device with just 371 MiB of RAM, it can open and continue a 1,000+ turn conversation in the terminal while smoothly paging through older history. [Performance measurements](how-it-works/performance.md#low-memory-arm64-device)

> **Note:** kuku supports only its current interfaces and file formats. Updates may break existing integrations or make older configurations and Sessions unreadable.

## Sections

- **[Start](start/index.md):** Install kuku, run your first task, and configure a model connection.
- **[Guides](guides/index.md):** Step-by-step workflows for tasks, Sessions, Memory, Agents, Skills, the server, and debugging.
- **[How It Works](how-it-works/index.md):** The file-native model, Agent loop, Session lifecycle, permissions, and performance measurements.
- **[Reference](reference/index.md):** CLI commands, ACP, config keys, environment variables, tools, file formats, SDK, and HTTP Server API.
- **[Architecture](architecture/index.md):** Crate boundaries, host structure, prompt assembly, and internal runtime contracts.
- **[Contributing](contributing/index.md):** Development workflow, testing rules, code style, and release process.

## Run your first task

- **[Terminal UI](start/quickstart.md):** Configure a model in the TUI and send your first message.
- **[Scripted runs](guides/run-a-task.md):** Configure from a shell, submit a headless task, and parse its output.
- **[Embed the Rust SDK](reference/sdk.md#first-request):** Open a Session and send a first request from Rust.

## Key pages

- [Core Direction — Read First](architecture/core-direction.md) (concise target baseline for core development; not a claim of shipped behavior)
- [Performance](how-it-works/performance.md)
- [File-native execution and the Rust SDK](how-it-works/file-native-model.md)
- [Agent loop](how-it-works/agent-loop.md)
- [File layout](reference/file-layout.md)
- [Server API](reference/server-api.md)
- [Development](contributing/development.md)
