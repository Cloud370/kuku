# Development

This page defines the daily contributor workflow, common commands, Git and platform rules, and internal maintainer practices for multi-session coordination and workflow acceptance gates. See [Core direction](../architecture/core-direction.md) for product decisions and [Core evolution and contract boundaries](../architecture/evolution.md) for architecture boundaries.

## Before editing

1. Check the target checkout, branch, current commit, working tree changes, and active tasks; protect in-flight work.
2. Read the task's goal, scope, dependencies, and acceptance criteria before inspecting relevant code and owning docs. For core work, start with [Core direction](../architecture/core-direction.md)—no full-history or full-docs onboarding required.
3. Before touching documentation, read `docs/AGENTS.md`. `docs/en/**` is the canonical source; update the matching Chinese page in the same change.

## Working loop

1. **Define the outcome**: Before coding, write down the observable outcome and minimal acceptance check. Update the owning design doc first if changing a settled commitment; ordinary engineering trade-offs need no separate design doc.
2. **Implement in small steps**: Complete one cohesive loop reusing existing tools and helpers. Use `cargo check` or targeted behavioral checks to resolve specific uncertainties.
3. **Wrap up integration**: Once editing stops, format changed Rust files per [Code style](code-style.md) and run the required checks per [Testing](testing.md); reuse passing evidence unaffected by new edits.
4. **Review the diff**: Inspect the actual diff against the task and evidence. Fix failures or state missing verification plainly—skipped live-model tests never count as passes.
5. **Commit and update**: Commit a logically complete result and update the task. In PRs, state the problem, final behavior, checks actually run, and key limitations, flagging any unfinished parent tasks or boundary limits.

When iterating on TUI interactions, consider the [optional tmux review workflow](testing-advanced.md#watch-a-tui-run-together-optional) so developer and coding Agent can inspect before/after screens in separate windows.

## Primary commands

The workspace uses Rust Edition 2024 and the stable toolchain pinned in `rust-toolchain.toml`. Pass process-level test settings when launching isolated test subprocesses.

```bash
cargo check
make build
make release-linux
```

Select verification commands via [Testing](testing.md); see [Advanced testing](testing-advanced.md) for benchmark reproduction and live-call prerequisites. Everyday development uses the default glibc target; release packaging uses the musl path.

## Git and platform rules

Use Conventional Commits, one logical change per commit; never amend pushed commits. Merge local worktree branches with `git merge --ff-only`. See [Release](release.md) for release flow.

Default to Linux, Windows 10+, and macOS. Product code must not depend on shell-specific behavior; normalize paths with `std::path::Component`, never string slicing.

## Task tracking and progress (maintainers / multi-session)

> External contributors collaborate through public Issues and PRs. The guidance below applies to maintainers and coding Agents advancing long-running work across sessions.

Pick one work tracker as the single source of truth for task state. Each task maps to one reviewable outcome—not a single tool call or source file. Split tasks only when there is a distinct verification boundary, dependency, or owner.

Record on each active task: expected outcome, scope and owner, dependencies, acceptance criteria, current status, code references, evidence location, blockers (if any), and next action. Omit inapplicable fields and link existing context instead of duplicating it. Distinguish planned, in progress, blocked, and verified—writing code is not verification.

Update the same task only at start, key blocker or decision change, verified completion, and owner handoff. Do not paste every command, poll continuously, or invent unsupported completion percentages. History belongs in commits, PRs, and run artifacts; architecture docs carry no progress tables or dated logs.

Maintainers track internal tasks in a private GitHub Project with these visibility boundaries:

- **[Draft items](https://docs.github.com/en/issues/planning-and-tracking-with-projects/managing-items-in-your-project/adding-items-to-your-project)**: Live solely inside the Project and stay out of the repository.
- **Public/private separation**: A private Project does not make linked public Issues or PRs private. Verify [visibility rules](https://docs.github.com/en/issues/planning-and-tracking-with-projects/managing-your-project/managing-visibility-of-your-projects) before publishing, and store internal discussion and private evidence in access-controlled locations.

The tracker is an async coordination surface only—never a build, test, or SDK dependency. Batch updates at key milestones with existing tools; if syncing fails, state that plainly rather than claiming it was published. Do not build extra tracking services, duplicate local status boards, or Project automation before a concrete need arises.

## Fresh-session handoff (maintainers / multi-session)

Record worktree, branch, and commit in the handoff, checking with `git worktree list`, `git status --short --branch`, and `git rev-parse HEAD`. On start, read that worktree's `AGENTS.md`, active task, and owning design doc; check [Interactive clients](../architecture/interactive-clients.md) when working on interactive clients.

Task location and handoff details must let a fresh session identify directly: current branch and commit, uncommitted changes, active processes or owners, verified results and limits, unfinished work, and next action. Inspect the live worktree and artifacts before continuing—never rely on prior chat or living previous Agents, and never start duplicate writers.

Maintainers may use a gitignored local `benchmarks/rewrite-state.json` pointing to the private Project, task ID, and local spend ledger (external contributors do not have this file and can ignore it). Worktrees with this file follow its references rather than creating a second board; pass the tracking entry point when dispatching work across checkouts. Reproducible commands live in [Choose verification scope](testing.md#choose-verification-scope); link bounded run records directly from tasks rather than maintaining parallel handoff pages.

See [Test ownership and evidence](testing.md#test-ownership-and-evidence) for local evidence layout and [Credentials and run artifacts](testing-advanced.md#credentials-and-run-artifacts) for credential loading. Handoffs cite config paths only—never copy keys or private request bodies.

## Workflow acceptance gates

When modifying SDK or Host code, keep the development workflow and acceptance entry points meeting these standing gates (matching the contracts in [Core evolution and contract boundaries](../architecture/evolution.md)):

| Surface | Workflow acceptance gate |
| --- | --- |
| Public SDK / CLI entry points | A fresh session can locate a task and reproduce results through public entry points; one maintained test runner or compact case manifest selects relevant checks and emits bounded, reviewable evidence |
| Independent Agents and protocols | One verification path supports both deterministic protocol fixtures and budgeted live calls; selected model, capabilities, usage, and missing coverage remain explicit |
| Waits, recovery, and resources | Fault/reopen checks and resource probes are repeatable; a fresh session can resume unfinished work from the task, worktree, and evidence alone without reconstructing chat history |

Keep test helpers, scripts, PR guidance, and CI aligned as behavior evolves: remove obsolete checks and close gaps such as feature-gated tests being silently skipped, rather than only editing command lists in docs. CI runs the full supported-platform matrix; local development prioritizes fast targeted feedback and required integration checks.

Stay lean: no standing services, generic workflow frameworks, mandatory Skill stacks, per-task report files, or automated gates for every prose rule. Enforce only key invariants that catch concrete failures; long-term rationale belongs in design docs, and task history belongs in task records.

> **Reference**: This workflow's separation of current contracts, task state, and acceptance evidence borrows from [DSH docs rules](https://github.com/deepseek-ai/deepseek-harness/blob/39163dd30f703a79079e2d2446545cff3c453738/docs/AGENTS.md) and [testing strategy](https://github.com/deepseek-ai/deepseek-harness/blob/39163dd30f703a79079e2d2446545cff3c453738/docs/testing.md), without adopting their heavy note lifecycle or Project automation as kuku prerequisites.
