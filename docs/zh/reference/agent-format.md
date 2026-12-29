# Agent 预设格式

Agent 预设为新建 Session Agent 提供默认配置。预设名用于选择定义，Session 内的地址用于后续消息投递。多个 Agent 可共用同一预设且各自保持独立上下文。

## 文件位置与格式

个人预设放在 `<data-dir>/agents/NAME.md`（默认目录为 `~/.kuku/agents/`），项目预设放在 `<workspace>/.kuku/agents/NAME.md`。同名时项目预设优先。kuku 还会[发现其他工具目录中兼容的预设](config.md#discovery)。

kuku 自己的预设有误时会报错，方便你修正。外部预设格式不兼容时会跳过，保留原有工具限制。`AGENTS.md` 等目录规则文件不会列为预设。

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

## 字段

| 字段 | 含义 |
|---|---|
| Markdown 正文 | Agent 默认行为指令 |
| `name` | 预设名，默认取不含扩展名的文件名 |
| `description` | 可选的目录简介 |
| `connection`、`model` | 可选的已配置连接名与精确模型 ID，须成对填写。都省略时使用 Session 默认值。 |
| `tools` | 精确的工具名列表。空列表禁用所有工具，委派结果仍会自动回传。 |

如果预设省略 `tools`，[预设加载器](../../../crates/kuku/src/agent/loader.rs)会选择 `run_js`、`list_jobs`、`list_models`、`wait_job`、`cancel_job`、`stat_file`、`find_files`、`read_file`、`read_output`、`list_values`、`search_text` 和 `fetch_url`。用 `kuku agents show NAME` 查看预设的工具列表。元数据仅用于描述预设。执行预算由 [Session 限额](sdk.md#限额与用量)控制。

内置的 `explore` 和 `review` 预设都明确列出 `find_files`、`read_file`、`search_text`、`fetch_url` 和 `read_output`。若要用自定义预设查看下载的响应正文，请同时列出 `fetch_url` 和 [`read_output`](tools.md#保留的工具输出)。

## 使用预设

模型可调用 `delegate`，参数为 `{"name":"reviewer","preset":"my-reviewer","task":"Review the new tests"}`。直接调用 SDK 时设置 `AgentConfig.preset`，可以指定精确的工具列表，包括 `[]`。显式传入的指令、模型选择和工具会覆盖预设默认值。
