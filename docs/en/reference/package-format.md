# Package format

Enable [package discovery](config.md#plugin) to include [Skills](skill-format.md) from user and project packages in the catalog.

## Locations and layout

kuku scans the immediate subdirectories of `<data-dir>/packages/` (by default `~/.kuku/packages/`) and `<workspace>/.kuku/packages/`. Each package has a `kuku.toml` manifest and a directory per Skill.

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

The only top-level table is `[package]`. You can include descriptive metadata inside it. Both fields shown here are required. `name` starts with a lowercase ASCII letter and contains up to 64 lowercase ASCII letters, digits or hyphens. `version` is a string. Directories without a manifest are skipped. An invalid manifest fails package discovery.

A project package replaces the entire user package with the same manifest `name`, even if the project package has no Skills. For Skill names shared across packages, project Skills take precedence over user Skills. Run `kuku skills list` to see the resulting catalog.
