# Agent 预设格式

Agent 预设定义新建 Session Agent 的默认配置：预设名选择定义，Session 内地址用于后续投递；多 Agent 可共用预设并保持独立上下文。

## 文件位置与格式

- 个人预设：`<data-dir>/agents/NAME.md`（默认 `~/.kuku/agents/`）；项目预设：`<workspace>/.kuku/agents/NAME.md`（同名优先）。
- 兼容外部目录见[自动发现](config.md#discovery)。原生预设无效时报错；不兼容的外部预设跳过且不改其工具限制；`AGENTS.md` 等目录规则不进入预设列表。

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

| 字段 | 说明 |
|---|---|
| Markdown 正文 | Agent 默认指令 |
| `name` | 预设名（默认不含扩展名的文件名） |
| `description` | 可选目录简介 |
| `connection`、`model` | 可选已配置连接名与精确模型 ID，须成对填写；同省则用 Session 默认值 |
| `tools` | 精确工具名列表；`[]` 禁用全部工具，委派结果仍自动回传 |

- 省略 `tools` 时，[预设加载器](../../../crates/kuku/src/agent/loader.rs)选中 `run_js`、`list_jobs`、`list_models`、`wait_job`、`cancel_job`、`stat_file`、`find_files`、`read_file`、`read_output`、`list_values`、`search_text`、`fetch_url`。用 `kuku agents show NAME` 检查工具列表。元数据仅作描述，执行预算由 [Session 限额](sdk.md#限额与用量)控制。
- 静态校验上限：正文 ≤ 65,536 字节，`name`、`connection`、`model` 各 ≤ 512 字节，`tools` ≤ 128 项且每项非空白、≤ 200 字节。已移除的旧字段 `tool_profile` 与 `allowedTools` 会直接触发解析错误。
- 内置 `explore`、`review` 显式选中 `find_files`、`read_file`、`search_text`、`fetch_url`、`read_output`。自定义预设若需读取抓取的响应正文，须同时包含 `fetch_url` 和 [`read_output`](tools.md#保留的工具输出)。

## 使用预设

模型调用 `delegate` 传入 `{"name":"reviewer","preset":"my-reviewer","task":"Review the new tests"}`；SDK 调用方设置 `AgentConfig.preset`，可指定精确工具列表（含 `[]`）。显式指令、模型组合与工具均覆盖预设默认值。
