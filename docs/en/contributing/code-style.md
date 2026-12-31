# Rust Code Style

Objective rules are enforced by the automated checks below. New code follows the defaults on this page; existing modules offering equivalent guarantees may keep their established conventions.

## Required checks

- **Formatting via `rustfmt`**: Run read-only `cargo fmt --all -- --check`; format changed Rust files once after editing stops.
- **Zero Clippy warnings**: Follow workspace lint configuration; any warning fails CI. Run `cargo clippy -p PACKAGE --all-targets -- -D warnings` on affected crates, adding features needed to activate changed paths; full checks go through the integration runner (see [Testing](testing.md)).
- **Explicit `unsafe` and safety notes**: Wrap every unsafe operation in an explicit `unsafe` block even inside an `unsafe fn`. Place `// SAFETY:` comments right next to each `unsafe` block/impl stating preconditions and why they hold; document caller obligations under `# Safety` on public `unsafe` APIs.
- **Minimal-scope lint exemptions**: Give every exemption `reason = "…"` on the narrowest applicable scope. Prefer `#[expect(...)]` when the lint is guaranteed to trigger under checked configs; use `#[allow(...)]` when firing depends on features, platform, or test binary.
- **Check platform and feature coverage**: Cargo's `--all-targets` covers lib, bin, example, and test targets for the active platform; confirm affected platforms and features are covered before submitting.

## SDK and runtime contracts

- **Narrowest visibility**: Use the narrowest visibility callers need. Everything externally reachable (including re-exports) belongs to the public SDK surface; document relied-on behavior including errors, side effects, and cancellation semantics where applicable (see [Delivery and engineering choices](../architecture/core-direction.md#delivery-and-engineering-choices)).
- **Input validation and error handling**: Return errors pinpointing the operation and offending value when external input is malformed or out of bounds; range-check narrowing conversions. Route expected file, network, and SDK failures through `Result`; document invariants on internal `expect` calls and use `debug_assert!` for internal assertions. Input validation, authorization, and required side effects must execute in release builds too.
- **Filesystem and paths**: Handle errors from required file operations directly; fall back to defaults on `NotFound` only for optional files. Use atomic exclusive creation for paths meant to be new. Keep path identity in `Path` or `PathBuf` with lossless persistence; use lossy strings only for human-facing display labels.
- **Credential redaction and explicit environments**: Credentials must never enter diagnostic output. Reuse redaction types and test changed diagnostic paths with fake credentials. The SDK always uses explicit workspaces and settings; pass child-process environment and working directory explicitly on each command, isolating test env changes via injected settings or separate subprocesses.
- **Lifecycle of side-effecting tasks**: Define owner, bounds, cancellation path, and completion condition clearly. Drop sync locks before async I/O and centralize cleanup and joins in the resource owner. Propagate outcome-affecting errors; confirm persistent side effects only after required writes succeed (see [Core direction](../architecture/core-direction.md#waiting-and-resource-lifecycle)).
- **Closed states and strong types**: Model closed states as enums and handle state transitions, authorization decisions, and error mappings exhaustively; handle unknown values explicitly on open protocol boundaries. Separate easily confused IDs or units into distinct types; mark custom handles that must be held with `#[must_use]`.

## Everyday style

- **Cohesion and comments**: Organize logic by responsibility; extract cohesive steps into named functions, reuse existing helpers for identical behavior, and split long files along ownership boundaries. Comments explain non-obvious invariants, platform constraints, and rationale.
- **Idiomatic control flow**: Propagate errors with `?`, exit early on guards with `let ... else`, branch locally with `if let`, test booleans with `matches!`, use `match` when arms yield distinct results, and use Rust 2024 let chains when binding and condition form one check. Prefer stdlib primitives with clear semantics, such as `floor_char_boundary` for UTF-8 byte truncation.
- **Imports and naming**: Group imports as std → external crates → local crates, preferring explicit imports (`use super::*` is fine inside test modules). Name things after the domain and stay consistent within each module.
- **Testing habits**: Place unit tests next to code and test public contracts through real entry points; add context to assertion messages when failures would be opaque. Reuse existing fixtures and keep paid calls opt-in (see [Testing](testing.md)).

## Dependencies

State the exact operation a dependency solves, then check existing modules, the standard library, and crates already used by the owning crate. When implementing correct or cross-platform behavior in-house would require substantial custom code, pick a maintained third-party crate, justifying its benefit and the minimal feature set required.

When multiple workspace members share a direct dependency, share its version in `[workspace.dependencies]` and declare needed features explicitly on each member. Review manifest and lockfile diffs together.

Compare the affected dependency graph before and after changes: even a crate already in the lockfile may enter the SDK runtime for the first time when a new feature is enabled or a build/test dependency becomes a normal dependency.

- Inspect the SDK with `cargo tree --locked -p kuku --edges normal` and the app with `cargo tree --locked -p kuku-app --edges normal`; inspect build, test, and platform-specific dependencies separately as needed.
- Find multiple versions with `cargo tree --locked --workspace --target all --duplicates` and trace origins with `cargo tree --locked --target all --invert NAME@VERSION`. Eliminate avoidable overlap, keeping distinct versions only when upstream constraints require them.
- Report material changes to transitive dependencies, native requirements, build time, binary size, or runtime footprint, and verify affected platform behavior. Keep dev tooling and optional integrations isolated from unrelated runtime paths.
