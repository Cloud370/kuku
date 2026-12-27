# AGENTS.md

Agent instructions for working in this repository.

## What this is

kuku — a Rust SDK for file-native agent execution. SDK (`crates/kuku/`), CLI (`crates/kuku-cli/`), server (`crates/kuku-server/`), unified binary (`apps/kuku/`).

The Rust TUI is the primary interactive client. Prioritize terminal workflows and native terminal tests. The Web client remains a development preview and follows the shared contract.

## Protect performance, cache reuse and a small footprint

- **Preserve each Agent's reusable request prefix across Steps, Turns and reopens.** Append changing information. Never start a new context segment just to refresh memory, instructions or catalogs. Explain and test any unavoidable reset. [Cache continuity](docs/en/architecture/core-direction.md#durable-facts-and-cache-continuity)
- **Keep the foreground fast and idle work cheap.** Bound CPU, memory, disk I/O, concurrency and model calls. Avoid polling, full-history scans and copies on hot paths. Check the affected path under a representative load, including the next Turn after background work. [Performance and cache checks](docs/en/contributing/testing.md#performance-and-cache-checks)
- **Keep dependencies small.** Check existing code and the standard library first. Justify additions and feature expansions against their cost to SDK users and the shipped app. Keep optional tooling out of the default runtime. [Dependency review](docs/en/contributing/code-style.md#dependencies)

## Keep only the current implementation

**Do not preserve backward compatibility with older kuku versions.** Replace old interfaces, formats and behavior directly. Do not add or keep legacy aliases, wrappers, fallback readers, dual writes or migrations for previous versions. See [Delivery and engineering choices](docs/en/architecture/core-direction.md#delivery-and-engineering-choices).

**Clean up in the same change.** Before committing, search for retired names and paths. Update callers, prompts, examples, tests and docs. Remove superseded implementations, dead branches, unused dependencies, obsolete fixtures and commented-out code. Keep regression coverage for current behavior. Preserve user files and verification evidence.

## Core work: read this first

Read [Core Direction](docs/en/architecture/core-direction.md) ([中文](docs/zh/architecture/core-direction.md)) before core design or implementation. It is the concise target baseline, not a claim of shipped behavior. Read one language, then only task-relevant code and sections of [Evolution](docs/en/architecture/evolution.md); do not require full-history or full-docs onboarding. Keep settled decisions in that baseline and design rationale in the owning page. Follow [Development](docs/en/contributing/development.md) for task tracking and fresh-session handoff, and [Testing](docs/en/contributing/testing.md) for acceptance evidence; do not append progress history to architecture docs. Preserve the external Prompt assets and explicit Prompt/context/provider boundaries; a core rewrite is not permission to discard them. Branch/worktree creation and implementation remain separate actions from documentation planning.

## Project map

Full document map: [docs/en/index.md](docs/en/index.md). Key: [start](docs/en/start/index.md) · [guides](docs/en/guides/index.md) · [how-it-works](docs/en/how-it-works/index.md) · [reference](docs/en/reference/index.md) · [architecture](docs/en/architecture/index.md) · [contributing](docs/en/contributing/index.md).

## Documentation

For any work touching `docs/**`, `README.md`, translation pages, docs homepages, or docs navigation, read and follow `docs/AGENTS.md` first.

## Commands

```bash
cargo check                                            # fast compile check
python3 scripts/acceptance/run.py integration          # workspace format, lint and contracts
cargo fmt --all                                        # format before commit
make build                                             # local release build (glibc, fast)
make release-linux                                     # portable release build (musl, via cross+Docker)
```

Use the default glibc target for Linux development and tests. See [Release](docs/en/contributing/release.md) for the static musl targets and package verification.

## Code conventions

- Follow [Code Style](docs/en/contributing/code-style.md) for workspace lints, SDK contracts, and everyday defaults.
- Module dependencies follow [module-contracts.md](docs/en/architecture/module-contracts.md).

## Editing tips

- **Don't run `cargo fmt` mid-edit.** It shifts line numbers and invalidates previously read files, wasting context on re-reads. Run it once at the end.
- **`cargo check` is fine mid-edit.** It validates without modifying files. Never `cargo fix`.
- **Pipe long output through `head` or `tail`.** `cargo test | tail -30` shows failures without burning context on passing tests. Same for `grep -rn` in large repos.
- **Verify the changed behavior.** Follow [Testing](docs/en/contributing/testing.md) for required Rust integration checks, explicit feature/live-test selection, and documentation-only checks. Reuse valid results instead of rerunning solely for commit or push.
- **For transcript and theme iteration**, use the regular TUI. Compare the same [recorded Session events](docs/en/contributing/testing-advanced.md#tui-recording-and-replay) at the same terminal size when checking dynamic output. Keep recordings private.
- **For collaborative TUI debugging, consider tmux.** See [Watch a TUI run together](docs/en/contributing/testing-advanced.md#watch-a-tui-run-together-optional) for setup. For color reviews, clear inherited `NO_COLOR` on the dedicated preview server before opening windows and verify color escapes with `capture-pane -e`.

## Workflow

1. Read relevant docs and code to understand the change.
2. Edit. Run `cargo check` as needed. Do not `cargo fmt`.
3. Verify: follow [Testing](docs/en/contributing/testing.md), formatting the changed Rust scope once after editing has stopped.
4. Commit: conventional commits, one per logical chunk. No amend on pushed commits.

## Cross-platform

Default to Linux / Windows 10+ / macOS. No shell-specific behavior. Normalize paths with `std::path::Component`, never string manipulation.
