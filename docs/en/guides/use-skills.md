# Use Skills

Skills load reusable task workflows and instructions on demand into the current Session's context.

## Ask about kuku

Once a model is configured, ask the Agent directly, for example: `How do I resume my last Session?` The built-in `kuku-docs` Skill covers model configuration, Session recovery, Skills, CLI commands, and the Rust SDK: the Agent loads the Skill for its guidance and real directory, then reads the docs bundled with the running service using normal file tools. Press `Ctrl+P` or enter `/help` anytime to find this entry again.

To invoke it explicitly:

- **In the TUI:** Open the `/` menu, select `kuku-docs`, type your question after the editable `/skill:kuku-docs` prefix, and send it.
- **In a terminal or script:** Pass the same prefix in the positional prompt:

```bash
kuku run "/skill:kuku-docs How do I check which config my service loaded?"
```

Skills supply instructions and references only; any actual operation you ask the Agent to perform remains subject to the current runtime's tools and permission mode. [Built-in resources](../reference/skill-format.md#skill-resources) · [Tool permissions](../how-it-works/permissions.md)

## Add a Skill

Create a directory containing a `SKILL.md` file under either location:

- `~/.kuku/skills/<name>/`: Personal reusable workflows
- `<workspace>/.kuku/skills/<name>/`: Repository-specific workflows

With auto-discovery enabled, kuku also scans other user and project dot-directories for `skills/` (such as `.claude/skills/`). To package and distribute multiple Skills together, place them under `skills/` in a [package](../reference/package-format.md) with a `kuku.toml` manifest at the package root. [Skill format](../reference/skill-format.md)

## Check discovery

```bash
kuku skills list
kuku skills show <name>
```

If a Skill is missing: check [directory discovery](../reference/config.md#discovery) for standalone Skills, or [`plugin.enabled`](../reference/config.md#plugin) for packaged Skills.

## Use Skills during a run

The model browses available names and descriptions with `list_skills` / `search_skills`, then loads a Skill's body with `use_skill`. Skill instructions enter model context only when the Agent loads one or you invoke it explicitly.

In `kuku run`, you can also invoke a Skill directly with a slash prefix — kuku loads it first and passes the remaining text as your prompt:

```bash
kuku run "/skill:tdd implement login"
```

To disable all Skill tools and slash loading for a single run:

```bash
kuku run --no-skills "task"
```

> **Note:** Skills only guide how the model works. They never expand permissions or bypass tool approval rules.
