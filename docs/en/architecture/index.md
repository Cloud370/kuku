# Architecture Documentation

This section is for maintainers. It defines crate boundaries, Host structure, prompt assembly, and internal runtime contracts.

## Pages

- [Core direction (read first)](core-direction.md) — Target architecture baseline, preserved strengths, non-goals, and engineering principles
- [Core evolution and contract boundaries](evolution.md) — Runtime and Harness evolution boundaries, implementation evidence entry points, and external reference boundaries
- [Architecture overview](overview.md) — Top-level crate layout, SDK directory structure, Host entry points, extension point ownership, and runtime invariants
- [Agent loop architecture](agent-loop.md) — How the Harness decides next actions, and how Session schedules tools, handles waits, and settles Turns
- [Module contracts](module-contracts.md) — Single responsibility, allowed dependencies, and prohibitions for each SDK module
- [Prompt assembly](prompt-assembly.md) — Context segment creation, project instruction loading, Step preparation, and conditional template rendering
- [Workspace execution and session values](workspace-execution.md) — Cross-platform scripting, Host facts, command output handling, and named data
- [Interactive clients](interactive-clients.md) — Client contracts and testing for Server, the shared Rust client, Rust TUI, and WebUI
- [Web client](web-client.md) — Target design and strongly typed projection contract for the browser workbench

## Reading paths

- **Core design and changes**: Read [Core direction](core-direction.md) first, then inspect task-relevant source code and [Core evolution and contract boundaries](evolution.md).
- **Current implementation structure**: Go straight to [Architecture overview](overview.md) or [Module contracts](module-contracts.md).
- **Document scope**: Only [Core direction](core-direction.md), [Core evolution and contract boundaries](evolution.md) (the undecided interaction evolution section), and [Web client](web-client.md) describe forward-looking targets; the remaining pages document current implementation contracts.
