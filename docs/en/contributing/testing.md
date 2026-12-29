# Testing

Use the [acceptance selector](../../../scripts/acceptance/run.py) from the checkout under test. It requires Python 3.10+ and records the selected checks and their evidence.

## Verification selection

Use controlled provider fixtures for routine development and CI. Use [live provider checks](testing-advanced.md#live-protocol-acceptance) when the behavior under test depends on a real upstream, such as authentication, routing, usage reporting, or model behavior on a task.

| Change | Check |
| --- | --- |
| Documentation only | [Documentation checks](#documentation-checks) |
| Rust behavior and public contracts | `python3 scripts/acceptance/run.py contract --since HEAD` |
| Provider encoding, streaming, replay, or settings | `python3 scripts/acceptance/run.py protocol` |
| Rust changes ready for integration | `python3 scripts/acceptance/run.py integration --since origin/main` |
| Interactive components, transcript layout, colors or tool presentation | [TUI recording and replay](testing-advanced.md#tui-recording-and-replay) |
| TUI input, Session navigation, service discovery, embedded browser, or packaging | [Installed client acceptance](#installed-client-acceptance) |
| Acceptance runner or fixture tooling | `python3 -m unittest discover -s scripts/acceptance -p 'test_*.py'` |

Use `--since BASE` to check changes from the merge base with `BASE`, including staged, unstaged and non-ignored untracked files. Use `HEAD` for local edits or your target branch for the whole change. The [CI plan](../../../scripts/acceptance/ci_plan.py) selects the TUI, CLI and app for terminal changes, all host crates for client or server changes, and the workspace for SDK, shared or unclassified inputs. Omit `--since` for a full workspace check.

After formatting the edited Rust files, run `integration` once. It checks formatting, runs Clippy on all targets of the selected packages with warnings denied, and runs `contract` for those packages. Both enable `kuku/test_support`. The workspace check includes the gated runtime suites. `protocol` runs controlled provider fixtures without paid calls.

To focus on the feature-gated provider and Session execution suites, use the dedicated Cargo targets.

```bash
cargo test -p kuku --features test_support --test provider_integration --test session_execution
```

Before merging, confirm the selected ready-PR checks pass for the intended revision. Keep a PR check when it tests a distinct failure at a changed boundary. Rust tests cover state and rendering variants. Linux covers shared Unix behavior and representative PTY interactions. Web and shared HTTP changes add browser handoff to that same build. Reuse the contract’s Cargo package selection for the app and PTY helper.

Run Windows checks for native file, process, service and console changes. Add macOS for its process and directory implementations, terminal backend or platform dependencies. Test portable acceptance scripts once on Linux and desktop-specific behavior on the affected platform. Weekly runs cover the full platform matrix. The [release workflow](release.md) runs its own contracts and archive acceptance for the candidate.

## Performance and cache checks

Select checks for the changed path. Reuse the existing [acceptance fixtures and measurements](testing-advanced.md). Keep routine CI deterministic and offline with respect to model services.

- **[What enters context](../architecture/core-direction.md#what-belongs-in-model-context).** For changes to prompts or tool results, compare what the model first sees and how much context grows through completion. Count follow-up reads and model requests. Check both a task that needs an aggregate and one that needs the original evidence. Verify the answer, any reported gaps and the ability to inspect the relevant detail. Include a task that names no tool. Check that shortening file or script content cannot turn it into a runtime receipt. Compare authorization for direct and scripted calls with the same target, arguments, account, source and policy. After restart, recheck pending direct approvals and expire requests owned by a lost script VM.
- **Context changes.** Capture consecutive provider requests for the same Agent. Compare stable instructions, ordered tool definitions and the previously submitted messages, including tool results. Exercise the next Turn after a background update and after reopening. Fail on an unnecessary rewrite even if the segment ID changed. For a required reset, check its reason and the retained prefix. [Cache continuity](../architecture/core-direction.md#durable-facts-and-cache-continuity)
- **Model cost.** For changes affecting requests, count foreground and background calls, including child Agents and retries. Separate uncached input, cache reads, cache writes and output. Compare a warm continuation with the cost of a cold miss. Label estimates and missing measurements. Actual provider hit rates belong in live evidence.
- **Hot paths.** Compare the same workload before and after. Choose the relevant measures, such as first paint, input latency, large Session recovery, slow-disk reads and writes, peak memory or idle CPU. Check how work grows with history size or Agent count. Preserve durability and permission checks. For tool changes, separate catalog setup from repeated Steps and the next Turn. Measure the work behind small previews, full searches and sequential pages as well as bytes shown to the model.

Report the result and any remaining trade-off in the PR. For dependency changes, include the relevant [graph comparison](code-style.md#dependencies).

## Installed client acceptance

During development, select a relevant scenario. Omit `--cases` for the complete controlled terminal suite.

```bash
# Once per checkout or lockfile change, with Node.js 20.15 or newer
npm ci --prefix scripts/acceptance --ignore-scripts --no-audit --no-fund
python3 scripts/acceptance/run.py interactive --cases statusline
python3 scripts/acceptance/run.py interactive --binary PATH_TO_BINARY --cases statusline
```

These checks run the real client and service over PTY or ConPTY. Use aiMock on loopback for ordinary model responses and tool calls. Keep interaction scenarios and assertions in kuku. Reserve raw protocol fixtures for cases that need specific wire bytes or failures. The gateway is a test dependency only. For native smoke, browser handoff, release archives, package upgrades, desktop input, and replay, see the [installed client recipes](testing-advanced.md#installed-client-recipes).

## Test ownership and evidence

Keep unit tests close to their source and integration tests under `tests/` by domain. Reuse the existing fixtures. Put each invariant at the layer that owns it. For example, provider tests own retry timing and Session tests own interruption and recovery.

Look in `benchmarks/acceptance/<run-id>/result.json` for the source revision, features, selected commands, exit statuses, and evidence paths. Read the bounded command log, the failure summary when present, or `installed-interactive.log` for terminal scenarios. Build time reports, when collected, are under `target/cargo-timings/`. Keep a separate Cargo target for each worktree and verify the installed binary's revision before using it as evidence.

Report what actually ran and whether it passed, failed, or was skipped. Separate deterministic coverage, native platform results, and hands-on experience. Verify tool effects and cleanup through durable records and fixture assertions. Share bounded evidence and keep credentials, private requests, and Session contents out of public logs.

[Advanced acceptance](testing-advanced.md) explains how to select benchmarks and resource measurements and how to run authorized live checks.

When a test waits for a fixture provider, process, or journal event, give setup its own bounded wait. Verify product deadlines from the operation or its receipt.

## Documentation checks

Read the changed pages back, verify local links and anchors, and check that the English and Chinese pages agree. Run `git diff --check`. For an entry or navigation change, also check the [README](../../../README.md), [docs portal](../../index.md), and [English](../index.md) and [Chinese](../../zh/index.md) indexes.
