# Agent preset format

An Agent preset defines defaults for creating a Session Agent. The preset name selects the definition; a Session-local address identifies the Agent for later messages. Multiple Agents can share a preset while keeping independent contexts.

## Location and shape

Put personal presets in `<data-dir>/agents/NAME.md` (default `~/.kuku/agents/`) and project presets in `<workspace>/.kuku/agents/NAME.md`. Project presets win. kuku also finds [compatible presets in other tools' directories](config.md#discovery).

An invalid native preset reports an error so you can fix it. An incompatible external preset is skipped without changing its tool restrictions. Directory rules such as `AGENTS.md` stay out of the preset list.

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
| `connection`, `model` | Optional pair of a configured connection name and exact model ID. Omit both to use the Session's default selection. |
| `tools` | Exact tool names. An empty list disables tools. The runtime delivers delegated replies automatically. |

If a preset omits `tools`, the [preset loader](../../../crates/kuku/src/agent/loader.rs) selects `run_js`, `list_jobs`, `list_models`, `wait_job`, `cancel_job`, `stat_file`, `find_files`, `read_file`, `read_output`, `list_values`, `search_text` and `fetch_url`. Use `kuku agents show NAME` to inspect a preset's tool list. Metadata is descriptive. [Session limits](sdk.md#limits-and-accounting) control execution budgets.

The built-in `explore` and `review` presets explicitly select `find_files`, `read_file`, `search_text`, `fetch_url` and `read_output`. To inspect a fetched response body in a custom preset, include both `fetch_url` and [`read_output`](tools.md#retained-tool-output).

## Using a preset

The model can call `delegate` with `{"name":"reviewer","preset":"my-reviewer","task":"Review the new tests"}`. Direct SDK callers set `AgentConfig.preset` and can select an exact tool list, including `[]`. Explicit instructions, model pair and tool selection override preset defaults.
