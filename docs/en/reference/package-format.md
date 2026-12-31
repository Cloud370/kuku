# Package format

When [package discovery](config.md#plugin) is enabled, kuku adds [Skills](skill-format.md) from user and project packages to the catalog. Packages currently distribute Skills only; manifests do not support other top-level tables such as `[hooks]` or `[tools]`.

## Locations and layout

Scans immediate subdirectories of `<data-dir>/packages/` (default `~/.kuku/packages/`) and `<workspace>/.kuku/packages/`. Each package contains a `kuku.toml` manifest, with one subdirectory per Skill:

```text
.kuku/packages/reviews/
├── kuku.toml
└── skills/
    └── review-tests/
        └── SKILL.md
```

## `[package]`

```toml
[package]
name = "reviews"
version = "1.2.0"
```

| Field | Requirement |
|---|---|
| `name` | Required. Starts with a lowercase ASCII letter; ≤ 64 lowercase ASCII letters, digits, or hyphens. |
| `version` | Required. String. |

- `[package]` is the only allowed top-level table; descriptive metadata may be placed inside it. Directories without a manifest are skipped; an invalid manifest fails package discovery.
- A project package replaces the entire user package with the same `name` (even if it contains no Skills). For duplicate Skill names across packages, project Skills take precedence. Run `kuku skills list` to inspect the final catalog.
