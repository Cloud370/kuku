# kuku

> A fast, low-memory, file-native agent runtime and Rust SDK.

kuku stays light enough that a **371 MiB RAM ARM64 board** can open and continue a 1,000+ turn conversation in the terminal while paging through older history. [Performance measurements](docs/en/how-it-works/performance.md#low-memory-arm64-device)

[English Docs](docs/en/index.md) · [中文文档](docs/zh/index.md) · [Docs Portal](docs/index.md) · [Contributing](CONTRIBUTING.md) · [中文贡献指南](CONTRIBUTING.zh.md)

## Why kuku

- **File-native & disconnect-safe**: Every Session persists to an append-only `events.jsonl` journal. Closing your TUI, CLI, or browser leaves accepted work running in the local service; reopen later with `/resume`.
- **Prompt-cache continuity**: Each Agent freezes its request prefix and appends dynamic updates (rules, runtime notices, memory corrections) at the tail, preserving cache reuse across Steps, Turns, and reopens.
- **Traceable, undoable Markdown memory**: `main` saves lasting instructions and verified project lessons as plain Markdown, checks source file hashes on load so stale facts degrade to path hints, and lets you inspect or undo any change in `/memory`.
- **Multi-Agent collaboration & ACP**: Run concurrent Agents inside one Session with explicit delegation, non-blocking questions, background Jobs, and Agent Client Protocol (`kuku-acp`) support.
- **Embeddable Rust SDK**: Use the exact same `Session` and `Harness` runtime directly in-process, or connect over HTTP/SSE.

> [!WARNING]
> kuku supports only its current interfaces and file formats. Updates may break existing integrations or make older configurations and Sessions unreadable.

## Install

Install published release [`v0.1.0-alpha.14`](https://github.com/Cloud370/kuku/releases/tag/v0.1.0-alpha.14) ([release guide](https://github.com/Cloud370/kuku/tree/v0.1.0-alpha.14#quick-start) · [中文安装](docs/zh/start/install.md#安装已发布版本)), or [build from source](docs/en/start/install.md#build-from-source).

### Linux and macOS

Linux x86-64, Linux ARM64, and Apple Silicon Macs:

```sh
curl -fsSL https://raw.githubusercontent.com/Cloud370/kuku/v0.1.0-alpha.14/scripts/install.sh | sh -s -- \
  --source https://github.com/Cloud370/kuku/releases/download/v0.1.0-alpha.14/latest.json \
  --version 0.1.0-alpha.14
```

### Windows

Run in PowerShell on Windows x86-64:

```powershell
$kukuTag = 'v0.1.0-alpha.14'
$kukuInstaller = Invoke-RestMethod "https://raw.githubusercontent.com/Cloud370/kuku/$kukuTag/scripts/install.ps1"
& ([scriptblock]::Create($kukuInstaller)) -Source "https://github.com/Cloud370/kuku/releases/download/$kukuTag/latest.json" -Version ($kukuTag.Substring(1))
```

Open a new terminal after installation.

## Quick Start

The guides below apply to binaries built from this source tree ([build from source](docs/en/start/install.md#build-from-source)).

Open a terminal in your project directory and run:

```bash
kuku
```

Pick a connection and model, then type `Inspect the files in this directory` and press Enter. Press `Ctrl+P` for shortcuts, or ask `How do I use kuku?`. [Terminal quickstart](docs/en/start/quickstart.md)

## Documentation

| Entry | What you get |
| --- | --- |
| [Start in the terminal](docs/en/start/quickstart.md) | Configure a model, send a first task, and steer running work |
| [Inspect and manage Memory](docs/en/guides/manage-memory.md) | See what the Agent saved, what it received, and undo or edit notes |
| [Run from a script](docs/en/guides/run-a-task.md) | Configure headless runs via CLI and parse structured results |
| [Embed the Rust SDK](docs/en/reference/sdk.md#first-request) | Open a `Session`, supply a `Harness`, and run Agents in-process |
| [How it works](docs/en/how-it-works/index.md) | Sessions, execution loop, Memory, permissions, and benchmarks |

## Repo Map

| Path | Role |
| --- | --- |
| [`crates/kuku/`](crates/kuku/) | Core Rust SDK: `Session`, `Harness`, journal, providers, tools, memory |
| [`crates/kuku-cli/`](crates/kuku-cli/) | CLI subcommands (`run`, `reply`, `list`, `show`, `events`, `config`, `auth`) |
| [`crates/kuku-server/`](crates/kuku-server/) | Managed/standalone HTTP & SSE runtime service |
| [`crates/kuku-client/`](crates/kuku-client/) | Shared Rust HTTP/SSE client and wire types |
| [`crates/kuku-tui/`](crates/kuku-tui/) | Primary interactive terminal client (Rust TUI) |
| [`crates/kuku-acp/`](crates/kuku-acp/) | Agent Client Protocol (ACP) adapter |
| [`apps/kuku/`](apps/kuku/) | Unified `kuku` binary |
| [`apps/web/`](apps/web/) | Web client (development preview) |

## License

Licensed under either of:

- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://opensource.org/licenses/LICENSE-2.0)

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
