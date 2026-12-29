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

Only `SKILL.md` is required. Supporting files stay on disk until needed. See [discovery](config.md#discovery) for matching directories in other tools and the order for resolving duplicate names.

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
| `name` | Defaults to the directory name and must match it. Use 1–64 lowercase ASCII letters or digits, with optional single hyphens between groups. |
| `description` | Required nonempty string explaining what the Skill does and when to use it. |
| `license` | Optional license text. |
| `compatibility` | Optional description of environment requirements. |
| `metadata` | Optional descriptive fields. Keys in this mapping take precedence over extra frontmatter fields with the same name. |

The loader keeps extra frontmatter fields as metadata. The Agent's configuration, runtime limits and host policy control model selection, execution budgets and tool authorization.

## Runtime snapshotting

At the start of a fresh Turn, kuku discovers Skills, including packaged Skills when `plugin.enabled = true`. The [Session journal](file-layout.md#session-layout) stores each distinct Skill catalog once. Turns that use the same catalog reference the same immutable snapshot in `events.jsonl`.

- A default Session’s initial model context lists every available Skill name. Descriptions share an estimated 8,192-token budget. Kuku keeps descriptions intact when they fit, marks shortened descriptions, and never removes a name to fit that budget. Instructions are still loaded on demand.
- At the first request of a new Turn, the runtime adds one notice for catalog additions, revisions, and removals since the last model-visible catalog. It leaves the frozen prefix intact. The same Turn keeps its catalog. Reordering or restoring an unchanged catalog after compaction does not trigger another notice. Manual compaction leaves any new revision for the next task request. A revision notice tells the Agent when previously loaded instructions are out of date.
- `list_skills`, `search_skills`, and `use_skill` all read from the current Turn's snapshot rather than live disk.
- Resuming a Turn restores its recorded snapshot.
- Edits on disk take effect on the next fresh Turn.

A steering input is checked against the active Turn’s catalog before delivery. If the selected Skill was installed after that Turn started, the request is rejected without interrupting the active Turn. Send it as a new Turn instead.

A Skill is loaded only when its exact instructions are present in the Agent’s context. If that revision is already present, `use_skill` reports reuse instead of repeating the instructions. If the file changes or those instructions leave context, the Agent can load the applicable revision again.

When an input explicitly selects a Skill, compaction keeps that exact revision available for the rest of the active Turn. It does not automatically reload selections from earlier Turns.

## Path resolution

When a Skill is loaded, kuku prepends a location marker:

```markdown
<!-- loaded: /home/user/.kuku/skills/tdd -->
```

Use the location marker to find a user or project Skill's supporting files. Relative arguments to the workspace file tools resolve from the Agent's workspace, and those tools apply normal workspace path authorization.

## Skill resources

Kuku installs the built-in Skill as a local directory in the service data directory. Its version includes both `SKILL.md` and the embedded docs under `references/docs/`. An active or resumed Turn keeps the same directory; a new Turn can discover the updated version.

Loading the built-in Skill verifies its reference files on first use in that Turn. Missing or damaged references are restored from the archive of the same version. Regular file tools still use their normal path and authorization rules; browsing the Skill catalog does not scan the bundled references.

Start with `use_skill` to obtain the instructions and the real directory. Read reference files with `read_file`, or use `find_files` and `search_text` to locate them. You can read a known absolute path directly. Use the Skill directory to resolve relative scripts and resources; commands default to the Agent workspace. Bundled files are read-only for file-editing tools.
