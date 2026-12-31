# Agent preset format

An Agent preset defines defaults for creating a Session Agent. The preset name selects the definition; a Session-local address is used for subsequent deliveries. Multiple Agents can share a preset while keeping independent contexts.

## Location and shape

- Personal presets: `<data-dir>/agents/NAME.md` (default `~/.kuku/agents/`); project presets: `<workspace>/.kuku/agents/NAME.md` (project presets win on name collisions).
- See [discovery](config.md#discovery) for compatible external directories. Invalid native presets report an error; incompatible external presets are skipped without altering their tool restrictions; directory rules such as `AGENTS.md` stay out of the preset list.

```markdown
---
name: my-reviewer
description: Review tests and cite the relevant files
connection: work
model: your-model-id
tools: [find_files, read_file, search_text]
---

Identify one missing test case and explain the expected behavior.
```

## Fields

| Field | Meaning |
|---|---|
| Markdown body | Default Agent instructions |
| `name` | Preset name (defaults to the filename stem) |
| `description` | Optional catalog description |
| `connection`, `model` | Optional pair of a configured connection name and exact model ID; specify both together, or omit both to use the Session default |
| `tools` | Exact tool name list; `[]` disables all tools, while delegated results are still delivered automatically |

- When `tools` is omitted, the [preset loader](../../../crates/kuku/src/agent/loader.rs) selects `run_js`, `list_jobs`, `list_models`, `wait_job`, `cancel_job`, `stat_file`, `find_files`, `read_file`, `read_output`, `list_values`, `search_text`, and `fetch_url`. Inspect the tool list with `kuku agents show NAME`. Metadata is descriptive; [Session limits](sdk.md#limits-and-accounting) control execution budgets.
- Static validation limits: body ≤ 65,536 bytes; `name`, `connection`, and `model` ≤ 512 bytes each; `tools` ≤ 128 items, each nonblank and ≤ 200 bytes. The retired fields `tool_profile` and `allowedTools` cause a parse error directly.
- The built-in `explore` and `review` presets explicitly select `find_files`, `read_file`, `search_text`, `fetch_url`, and `read_output`. Custom presets that need to read fetched response bodies must include both `fetch_url` and [`read_output`](tools.md#retained-tool-output).

## Using a preset

The model calls `delegate` with `{"name":"reviewer","preset":"my-reviewer","task":"Review the new tests"}`. SDK callers set `AgentConfig.preset` and may pass an exact tool list (including `[]`). Explicit instructions, model pair, and tools all override preset defaults.
