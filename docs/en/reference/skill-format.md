# Skill format

## Locations and layout

- User scope: `<data-dir>/skills/<name>/` (default `~/.kuku/skills/<name>/`)
- Project scope: `<workspace>/.kuku/skills/<name>/`

```text
<skill>/
├── SKILL.md
├── references/
├── scripts/
├── examples/
└── assets/
```

Only `SKILL.md` is required; supporting files stay on disk and are read on demand. See [discovery](config.md#discovery) for external tool directories and duplicate-name precedence.

## `SKILL.md` format

YAML frontmatter followed by Markdown instructions:

```markdown
---
name: tdd
description: Write tests before implementation. Follow red-green-refactor.
---

# TDD

Before writing any code:

1. Write a failing test
2. Write minimal code to pass
3. Refactor
```

## Frontmatter fields

| Field | Rule |
|---|---|
| `name` | Defaults to the directory name and must match it; 1–64 lowercase ASCII letters or digits, with optional single hyphens between groups. |
| `description` | Required nonempty string explaining purpose and when to use the Skill. |
| `license` | Optional license note. |
| `compatibility` | Optional environment requirements. |
| `metadata` | Optional descriptive mapping; keys here take precedence over top-level extension fields with the same name. |

Extra extension fields are retained as metadata. Model selection, execution budgets, and tool authorization remain governed by Agent configuration, runtime limits, and host policy. Any `SKILL.md` missing frontmatter, with an invalid `name`, missing `description`, or unreadable file logs a warning to stderr and is silently skipped without blocking other Skills from loading.

## Runtime snapshotting

Skills are discovered at the start of each fresh Turn (including packaged Skills when `plugin.enabled = true`). The [Session journal](file-layout.md#session-layout) stores one immutable snapshot per distinct catalog; Turns sharing the same catalog reference the same entry in `events.jsonl`.

- **Initial catalog**: A default Session's initial model context lists all available Skill names. Descriptions share an estimated ~8,192-token budget (kept verbatim when they fit, marked when shortened, and names are never omitted); instruction bodies are loaded on demand.
- **Incremental notices**: The first request of a new Turn appends a notice for additions, revisions, and removals since the last model-visible catalog without mutating the frozen prefix; the catalog stays constant within a Turn. Reordering or restoring an unchanged catalog after compaction does not trigger another notice. Manual compaction defers revision notices until the next task request. Revision notices indicate that previously loaded instructions are stale.
- **Snapshot semantics**: `list_skills`, `search_skills`, and `use_skill` all read the current Turn's snapshot; resuming a Turn restores its original snapshot; edits on disk take effect on the next fresh Turn.
- **Steering**: Validated against the active Turn's catalog before delivery. Selecting a Skill installed after the current Turn started rejects only that input without interrupting the Turn; send it as a new Turn instead.
- **Reuse, compaction, and size limit**: A Skill counts as loaded only when its exact body is present in context. If the same revision is already in context, `use_skill` reports reuse without resending it; after a file change or once the body leaves context, it can be reloaded. On first load, if the full body plus its revision header exceeds 80,000 characters (`MAX_SKILL_BODY_CHARS`), `use_skill` rejects it with an error; shorten `SKILL.md` or read it in chunks with `read_file`. A Skill explicitly selected by an input keeps that exact revision through compaction for the remainder of the Turn; selections from earlier Turns are not automatically reloaded.

## Path resolution

Loading prepends a location marker before the body:

```markdown
<!-- loaded: /home/user/.kuku/skills/tdd -->
```

Use it to locate supporting files. Relative paths in workspace file tools resolve against the Agent's workspace and follow standard path authorization.

## Skill resources

Built-in Skills are installed locally in the service data directory, with the version covering both `SKILL.md` and the embedded docs under `references/docs/`. Active or resumed Turns keep their original directory; new Turns can discover updated versions.

- The first load of a built-in Skill in a Turn verifies its reference files and restores missing or damaged files from the archive of the same version. Browsing the catalog does not scan bundled references; ordinary file tools follow standard path and authorization rules.
- Call `use_skill` first to obtain instructions and the real directory, then use `read_file`, `find_files`, or `search_text` (known absolute paths can be read directly). Relative scripts and resources resolve from the Skill directory, while commands default to running in the Agent workspace. Bundled files are read-only for file-editing tools.
