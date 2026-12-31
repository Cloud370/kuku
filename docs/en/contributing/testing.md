# Testing

Run the [acceptance selection script](../../../scripts/acceptance/run.py) from the checkout under test. It requires Python 3.10+ and automatically records selected checks and acceptance evidence.

## Choose verification scope

Daily development and CI use controllable Provider fixtures. Run [Live protocol acceptance](testing-advanced.md#live-protocol-acceptance) only when tested behavior depends on a real upstream (such as auth, routing, usage reporting, or actual model task performance).

| Change scope | Check |
| --- | --- |
| Docs only | [Documentation checks](#documentation-checks) |
| Rust behavior and public contracts | `python3 scripts/acceptance/run.py contract --since HEAD` |
| Provider encoding, streaming, replay, or settings | `python3 scripts/acceptance/run.py protocol` |
| Rust changes ready to integrate | `python3 scripts/acceptance/run.py integration --since origin/main` |
| Interactive widgets, transcript layout, colors, or tool views | [TUI recording and replay](testing-advanced.md#tui-recording-and-replay) |
| TUI input, Session nav, service discovery, embedded browser, or packaging | [Installed client acceptance](#installed-client-acceptance) |
| Acceptance scripts or fixture tools | `python3 -m unittest discover -s scripts/acceptance -p 'test_*.py'` |

`--since BASE` inspects all changes since the merge base with `BASE` (including staged, unstaged, and unignored untracked files): pass `HEAD` for local edits or the target branch for a full change set. The [CI plan](../../../scripts/acceptance/ci_plan.py) selects packages as follows: terminal edits select TUI, CLI, and app; client library or server edits select all Host crates; SDK, shared files, or unclassified inputs check the whole workspace. Omitting `--since` runs the full workspace.

After formatting changed Rust files, run `integration` once: it runs read-only formatting check, zero-warning Clippy across all targets of selected packages, and `contract` over the same scope—with `kuku/test_support` enabled for the latter two. Full-workspace checks include runtime suites gated on that feature. `protocol` runs against controllable Provider fixtures with zero paid calls.

Run feature-gated Provider and Session execution suites directly:

```bash
cargo test -p kuku --features test_support --test provider_integration --test session_execution
```

Before merging, confirm all ready PR checks pass on the candidate commit. Add or remove PR checks only when they catch an independent failure at a changed boundary. Rust tests cover state and render variants, Linux covers shared Unix behavior and representative PTY interactions, and Web/shared HTTP edits add browser handoff checks on the same build. App and PTY helpers reuse contract-test Cargo package selection.

Run Windows for changes touching native files, processes, services, or consoles; add macOS for macOS process/directory implementations, terminal backends, or platform dependencies. Portable acceptance scripts need one Linux run; verify desktop-specific behavior on the matching platform. Weekly scheduled jobs run the full platform matrix, and the [release flow](release.md) separately runs contract tests and archive acceptance on candidates.

## Performance and cache checks

Pick checks matching the paths you touched, reusing existing [acceptance fixtures and measurement recipes](testing-advanced.md). Regular CI keeps model services deterministic and offline.

- **[What enters model context](../architecture/core-direction.md#what-enters-model-context)** (when changing Prompts or tool results):
  - **Context growth and inspection**: Compare what the model first sees against context growth through task completion, counting follow-up reads and model requests. Verify answer accuracy, disclosed gaps, and drill-down inspection on both "needs summary" and "needs raw text" tasks, including at least one task without specifying a tool.
  - **Boundaries and permission alignment**: Confirm shortened file or script content cannot impersonate runtime receipts. Compare direct-call and script-call permission decisions across identical target, arguments, account, source, and policy. Re-verify pending direct calls after restart, and expire approval requests held by dead script VMs.
- **Context changes** ([Cache continuity](../architecture/core-direction.md#durable-facts-and-cache-continuity)):
  - Capture consecutive requests from the same Agent to the Provider, comparing fixed instructions, ordered tool definitions, and previously committed messages (including tool results), including the next Turn after background updates and continuation after reopen.
  - Fail unnecessary prefix rewrites even if the context segment ID changes; when a reset is unavoidable, verify its reason and preserved prefix.
- **Model cost**:
  - Count total foreground and background calls (including Subagents and retries), breaking down uncached input, cache read, cache write, and output, and comparing warm continuation against cold miss cost.
  - Mark estimates and missing measurements; record real Provider hit rates inside live evidence.
- **Hot-path overhead**:
  - Compare before/after on the same workload, measuring first-frame render, input latency, large-Session recovery, slow-disk I/O, peak memory, or idle CPU as relevant, checking scaling with history length or Agent count without weakening persistence or permission checks.
  - For tool changes, measure catalog preparation separately from repeated Steps and next Turns; for short previews, full scans, and pagination, measure both bytes shown to the model and underlying work performed.

Report measurements and residual trade-offs in the PR; attach [dependency graph comparisons](code-style.md#dependencies) for dependency changes.

## Installed client acceptance

Pick individual cases during development; omit `--cases` to run the full controllable terminal suite. The `aiMock` terminal fixture requires Node.js 20.15+; `--browser` or building `apps/web` requires Node.js 24 (see `apps/web/.nvmrc`).

```bash
# Run once on fresh checkout or after lockfile changes (Node.js 20.15+)
npm ci --prefix scripts/acceptance --ignore-scripts --no-audit --no-fund
python3 scripts/acceptance/run.py interactive --cases statusline
python3 scripts/acceptance/run.py interactive --binary PATH_TO_BINARY --cases statusline
```

These checks drive real clients and services through PTY or ConPTY: ordinary model replies and tool calls hit loopback `aiMock` while interactive scenarios and assertions live in the kuku repo; raw protocol fixtures are used only when cases need exact wire-byte control or fault injection. That gateway is a test dependency only. See [Installed acceptance operations](testing-advanced.md#installed-acceptance-operations) for native smoke, browser handoff, release archives, upgrades, desktop input, and replay.

## Test ownership and evidence

Keep unit tests next to source and organize integration tests by domain under `tests/`, reusing existing fixtures. Verify each invariant at the layer owning that behavior (e.g., Provider tests cover retry timing; Session tests cover interrupts and recovery).

Inspect source revision, features, selected commands, exit status, and evidence paths in `benchmarks/acceptance/<run-id>/result.json`. Check bounded command logs, failure summaries (if any), or `installed-interactive.log` for terminal cases. Build-timing reports (when collected) sit in `target/cargo-timings/`. Keep separate Cargo targets per worktree and verify an installed binary's source revision before citing it as evidence.

Report honestly what ran, passed, failed, or was skipped, separating deterministic coverage, native-platform results, and manual hands-on checks. Verify tool side effects and cleanup through durable records and fixture assertions. Share only bounded evidence externally—never leak credentials, private requests, or Session contents.

See [Advanced testing](testing-advanced.md) for benchmark selection, resource measurement, and authorized live-call flows.

When tests wait on fixture Providers, processes, or journal events, give setup/readiness separate bounded waits. Assert product timeouts via the operation's returned result or durable receipt, decoupled from test readiness timeouts.

## Documentation checks

Re-read all changed pages, verify local links and anchors resolve, confirm English and Chinese meanings match, and run `git diff --check`. When changing entry points or navigation, also check [README](../../../README.md), [docs entry](../../index.md), [English index](../../en/index.md), and [Chinese index](../../zh/index.md).
