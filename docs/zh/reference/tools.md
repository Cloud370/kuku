# 工具

向 kuku 发出任务（如“跑一遍测试，只看第一个失败用例”）时，Agent 会自动组合调用工具；也可在对话中直接点名，或在 [Agent 预设](agent-format.md)中指定可用工具。

| 使用场景 | 对应工具 |
|---|---|
| [找文件或定位代码](#文件与-skill) | `find_files` 按名称匹配，`search_text` 用正则搜内容，`read_file` 按行读取。 |
| [查找外部工具](#查找和调用工具) | `tool_search` 查询名称与参数，`call_tool` 调用延迟工具。 |
| [修改文件](#修改文件) | `edit_file` 精确替换原文，`write_file` 整文件写入，`remove_file` 删除单文件。 |
| [运行程序](#运行本机程序)或[批量编排](#javascript-组合工具) | `run_command` 运行单个程序，`run_js` 组合调用并计算结果；两者均可返回 [Job](#后台任务)。 |
| [查看大段输出](#保留的工具输出) | `search_output` 检索原文，`read_output` 按字节读取，`save_value` [保存命名引用](#命名会话值)供后续复用。 |
| [人机与多 Agent 协作](#session-协作工具) | `ask_user` 请用户决策，`delegate` 委派任务并取回结果，`send_message` 发送补充信息。 |
| 回顾历史与持久记忆 | `query_session` 检索[当前 Session 历史](#查询会话历史)，`update_memory` 记录[长期要求或项目事实](#update_memory)。 |

文中 `read_file({path: "README.md"})` 表示工具名及参数；在脚本中对应 `await tools.read_file({path: "README.md"})`。

## 内置工具

- **显式覆盖**：配置 `tools` 会替换预设的工具列表；设为空列表 `tools: []` 时，Agent 仍可直接回答并交付委派结果。
- **[CLI 裁剪](cli.md#kuku-run)**：`--no-agents` 禁用 `delegate`、`send_message` 和 `list_agents`（保留 `ask_user`）；`--no-skills` 禁用 Skill 加载及全部三个 Skill 工具。显式选用已被禁用的工具会导致校验失败。

| 工具 | 必填参数 | 可选参数 | 风险类别 |
|---|---|---|---|
| `find_files` | — | `path`、`pattern`、`max_depth`、`after`、`limit` | `read` |
| `search_text` | `pattern` | `path`、`include`、`view`、`offset`、`limit`、`context` | `read` |
| `read_file` | `path` | `start_line`、`limit`、`tail`、`reread` | `read` |
| `stat_file` | `path` | `version` | `read` |
| `view_image` | `path` | — | `read` |
| `edit_file` | `path`、`old_text`、`new_text` | `replace_all`、`expected_version`、`brief` | `edit` |
| `write_file` | `path`、`content` | `expected_version`、`brief` | `edit` |
| `remove_file` | `path` | `expected_version`、`brief` | `edit` |
| `run_command` | `program` | `args`、`cwd`、`background`、`timeout`、`title` | `command` |
| `run_js` | `code` | `background`、`timeout`、`title` | `execute` |
| [`tool_search`](#查找和调用工具) | `query`、`names` 或 `source` | `source` 筛选、`offset`、`limit` | `read` |
| [`call_tool`](#查找和调用工具) | `name`、`arguments` | — | `execute`（按目标工具校验权限） |
| `list_jobs` | — | `before`、`limit` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text`，以及 `id` 或 `name` | `stream`、`offset`、`limit` | `read` |
| `read_output` | `id` 或 `name` | `offset`、`limit` | `read` |
| `save_value` | `name`，以及 `output_id` 或 `value` | `replace` | `session` |
| `list_values` | — | `prefix`、`after`、`limit` | `read` |
| `ask_user` | `question`、`options`、`required` | — | `session` |
| `delegate` | `task` | `to`、`values`、[创建选项](#新建-agent-时的选项) | `session` |
| `send_message` | `to`、`message` | `wake`、`values` | `session` |
| `list_agents` | — | `after`、`limit` | `session` |
| `list_models` | — | `offset`、`limit` | `read` |
| `list_skills` | — | `offset`、`limit` | `read` |
| `search_skills` | `query` | `offset`、`limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`、`view`、`kind`、`conversation`、`event_id`、`offset`、`before`、`after`、`limit`、`skip_rolled_back` | `read` |
| `update_memory` | `text`，以及 `quote` 或 `source` | `before`、`scope`、`heading`、`suggest` | `session` |

### 查找和调用工具

- **共享选集与前缀稳定**：直接调用、工具发现与脚本共用当前 Agent 的工具选集。常用工具随请求附带完整定义；**延迟工具**首轮仅暴露名称与简述，目录过大时改为按来源给出数量。查询定义不会改写已有工具列表与历史消息。
- **入口暴露规则**：默认工具集从首轮即提供 `tool_search` 和 `call_tool`。若 Host 限制了工具范围：选中延迟工具会同时提供两者；仅选中可脚本化的非延迟外部工具时仅提供 `tool_search`；空选集两者均不提供。
- **目录刷新**：新目录会替换旧目录；即使名称不变，参数、权限或服务端版本也可能已变更。使用时按需重查当前定义，收到更新提示无需额外操作。
- **检索参数与分页**：
  - 关键词查询：`tool_search({query: "echo", source: "repo"})`；精确查询：`names` 传 1–16 个完整名称；浏览单个来源：仅传 `source` 与分页参数。
  - `source` 取值为 MCP 服务键名、`host` 或 `builtin`。若 MCP 服务自身名为 `host` 或 `builtin`，传 `mcp:host` 或 `mcp:builtin`（工具名仍原样复制）。
  - 每页默认返回 6 条、最多 16 条定义。若结果仅含名称而省略 schema，用 `names: [name], limit: 1` 单独查询（单条定义可超出整批预览目标，但仍须符合模型请求上限）。拼写建议不会代为执行工具。
  - 脚本内 `tools.tool_search` 仅列出当前脚本可调用的方法及其 JS 入参与返回语义；单条外部 schema 超出脚本回复上限时，改用顶层 `tool_search` 按精确名称查询。

调用时原样复制 `name`（保留大小写与标点）并遵循 `input_schema`。已声明工具直接调用；顶层仅对 `deferred: true` 工具使用 `call_tool`。以下以注册为 `repo` 的 [MCP 测试服务器](../../../crates/kuku/tests/mcp_stdio/server.py)为例（其 `Second.echo` 要求字符串 `operation`，参见[接入服务器](sdk.md#接入-mcp-stdio-服务)）：

```js
tool_search({names: ["mcp__repo__Second.echo"]})
call_tool({name: "mcp__repo__Second.echo", arguments: {operation: "structured"}})
```

在 [QuickJS](#javascript-组合工具) 中，标有 `scriptable: true` 的工具均以相同精确名称调用（包括延迟工具），含标点时使用方括号。下面代码可直接作为 `run_js` 的 `code`：

```javascript
const name = "mcp__repo__Second.echo";
const found = await tools.tool_search({names: [name]});
const tool = found.tools.find(t => t.name === name);
if (!tool?.scriptable) return {name, error: "Unavailable in this script"};
const reply = await tools[name]({operation: "structured"});
return "data" in reply ? reply.data : reply;
```

- **外部返回值与大输出**：外部工具将内联结果放在 `data`（可为 `null`）。未内联时省略 `data`，此时检查 `capture_complete` 并保留完整 `output_ref`（同一 ID 可能包含更大捕获），[按字节范围读取](#保留的工具输出) `[offset, offset + bytes)`，每页不超过剩余字节数。
- **JS 整数精度**：工具支持时优先用字符串传递大 ID。超出 ±9,007,199,254,740,991 的整数在 JavaScript 中可能被舍入；遇此响应须按指示范围以文本读取原始数字，脚本也会收到解释省略 `data` 的 `hint`。若必须发送更大的数值 ID，改用顶层直接调用并传入原始数字。
- **协议整数字面量范围**：模型工具参数与 MCP 结果仅支持 −9,223,372,036,854,775,808 至 18,446,744,073,709,551,615 之间的整数。参数越界会阻止整批执行，结果越界会被 kuku 拒绝；更长的编号统一使用 JSON 字符串。

### 哪些操作需要审批

风险类别仅描述工具用途，不代表只读属性（例如 `list_jobs` 与 `cancel_job` 同为 `session`，仅前者只读），实际能否执行由[工具权限](../how-it-works/permissions.md)裁决。

- **审批范围与边界**：三种工作区模式（全开放 / 询问 / 只读）、Host 覆盖、TUI 按 `Tab` [审批一次操作](../how-it-works/permissions.md#审批一次操作)、发现不授权、精确绑定（`call_tool` 与脚本绑定实际目标、账号范围、最终参数与目录）以及 `run_js` 逐项校验（中断或失败不回滚已写入内容）均遵循[工具权限](../how-it-works/permissions.md)。回答 `ask_user` 不具备审批效力。
- **批处理并发**：互不依赖的调用可同批提交，文件读取可并发，工作区写入之后的同批读取会等待写入完成。逐项核查结果；共享文件仍可能被其他 Agent 或程序修改，对版本敏感时传入 `expected_version`。

### 继续翻页

首次调用省略游标，翻页时保持筛选条件与视图不变。单页条目数可少于 `limit`，最后一页也可能恰好填满。

- **文本分页结果**（`read_file`、`find_files`、`search_text`、`list_models`）：查看末尾单独一行的 `<kuku_page>` 获取下一页参数或结束标记。带行号正文内出现的同名标签属于文件原文；带引号的路径为 JSON 字符串。直接复制结构化路径或游标。若扫描未完成，先缩小范围再下结论。
- **JSON 与 QuickJS 结果**：检查 `has_more`（`query_session` 使用 `page`），将返回游标原样传入下一次调用。

| 工具 | 续页传参 | 计数单位 |
|---|---|---|
| `read_file` | `next_start_line` → `start_line` | 起始行号（从 1 开始） |
| `find_files`、`list_agents`、`list_values` | `next_after` → `after` | 指定路径、Agent 地址或名称之后的条目 |
| `list_jobs`、`query_session` | `next_before` → `before` | 更早的 Job 或事件 |
| `list_models`、`list_skills`、`search_skills`、`tool_search` | `next_offset` → `offset` | 跳过的条目数（从 0 开始） |
| `search_text` | `next_offset` → `offset` | `lines` 按命中行数；`files` 和 `count` 按命中文件数 |
| `read_output`、`search_output` | `next_offset` → `offset` | 跳过的字节数（`search_output` 的 `limit` 按匹配条数计） |

## 文件与 Skill

### 查找和读取文件

相对路径以 Agent 工作区为根目录。已知路径直接打开，未知时先按名或按内容检索，再使用返回路径。

| 工具 | 核心用途 | 默认页限 / 预算 |
|---|---|---|
| `find_files` | 列目录或按 glob 递归查文件名 | 默认 100 条/页，跳过常见构建与依赖目录 |
| `stat_file` | 查存在性、大小、类型与可选 SHA-256 | 仅 `version: true` 时计算 `content_hash` |
| `search_text` | 按正则检索文件内容（`lines` / `files` / `count`） | 默认 100 条/页；同文件按行号排命中 |
| `read_file` | 按行读取或末尾预览 | 首屏约 4 KiB / 80 行；指定范围默认 32 KiB |

#### `find_files` 与 `stat_file`

- **`find_files`**：`find_files({path: "docs", limit: 10})` 在字符串数组 `paths` 中列出直接子项；传 glob（如 `find_files({pattern: "docs/**/*.md"})`）递归查找。`max_depth: 0` 仅查直接子项，`1` 再深入一层；自动跳过常见构建与依赖目录。传入 `after` 时保留目录末尾的 `/`；`page_count` 为本页条目数，`entry_count` 为扫描条目数。
- **`stat_file`**：`stat_file({path: "README.md", version: true})` 返回存在性、可用大小与类型（`file`、`directory`、`other` 或 `missing`）。仅在需要普通文件的 SHA-256 `content_hash` 时开启 `version: true`。

#### `search_text`

用正则搜索指定文件或目录，如 `search_text({pattern: "timeout_ms", include: "**/*.rs", context: 2})`。同一行多次命中只计一次；三种视图均按路径排文件、文件内按行号排命中。

`find_files.pattern` 与 `search_text.include` 均以 `path` 为起点：例如设 `path: "src"` 时，`"*.rs"` 匹配 `src` 下任意深度的 Rust 文件，`"./*.rs"` 仅匹配直接子文件，`"api/*.rs"` 仅匹配 `src/api` 下的直接子文件。返回路径可直接使用。

| `view` | 返回内容 | `offset` / `limit` 单位 |
|---|---|---|
| `"lines"`（默认） | 命中行位于 `matches`；传 `context: 2` 时 `context_lines` 附带前后各最多两行（用 `context_truncated` 判断缺口）。仅统计命中行。 | 命中行 |
| `"files"` | 每个命中文件返回一条路径 | 命中文件 |
| `"count"` | 每个命中文件返回 `{path, match_count}`（完整命中数） | 命中文件 |

- **汇总与扫描完整性**：例如 `search_text({path: "app.log", pattern: "ERROR", view: "count"})` 可直接取得总数而无需逐页累加。`match_count` / `file_count` 为本页计数，`total_match_count` / `total_file_count` 覆盖本次扫描全部已核验文件。
- **扫描上限**：`find_files` 与 `search_text` 默认每页 100 条，扫描可继续超过页限。若 `scan_complete: false`，即使结果为空也仅代表局部结果，须缩小范围并检查 `scan_limit` 或 `unchecked_file`。目录搜索会统计因无效 UTF-8 跳过的数量；直接指定此类文件会标记搜索未完成。

#### `read_file`

`read_file({path: "app.log"})` 对小文件直接显示全文；大文件首屏默认在约 4 KiB 内预览最多 80 行，并可能另附末尾采样。

- **范围读取**：`read_file({path: "app.log", start_line: 41, limit: 20})` 读取第 41–60 行。传入 `start_line` 或 `limit` 任一项即启用大页预算（默认 32 KiB，含行号与提示），后续有内容时在页脚给出下一 `start_line`。若首屏只显示了某行开头，下一页会用大预算重读该行；若整页仍放不下，则标出缺口并从下一可用行继续。
- **边界情况**：空文件返回 `[Empty file]`，起始行越界时报告请求行号与总行数。在脚本中两种情况均返回空 `raw_text` 且无下一页；若首行即超页限，脚本收到带行号的错误，可改用 `tools.read_file({path, stream: true})` 配合 `.lines()`（支持单行最高 128 KiB）。
- **末尾预览与缓存**：`read_file({path: "app.log", tail: 20})` 预览最后 20 行（无行号与版本，须省略 `start_line` 和 `limit`）。若当前 Agent 上下文中仍可见同一版本的所请求行，kuku 可直接引用上次读取（`cached: true`），传 `reread: true` 强制重显。
- **完整读取判定**：无缺口地读完当前版本全部带行号页面，才满足[修改文件](#修改文件)所需的完整读取条件；末尾采样、截断行前缀、`tail` 预览及模型未看到的省略内容均不计入。大文件计算请改用[脚本流式读取](#javascript-组合工具)。

### 修改文件

| 修改意图 | 前置条件 |
|---|---|
| 替换单处匹配 | `old_text` 在当前文件中唯一出现时，`edit_file` 可直接替换；存在重复时补充上下文，或先读取能唯一定位当前版本中该处的行范围。 |
| 替换全部匹配 | `edit_file` 传 `replace_all: true` 前，Agent 必须完整读过当前版本，或自行完成过该完整版本的已确认写入。 |
| 新建或覆写文件 | `write_file` 会自动创建工作区内缺失的父目录；覆写已有文件需满足与 `replace_all` 相同的完整版本前置条件（仅做过局部编辑不算）。 |
| 删除普通文件 | 传入 `expected_version`，或当前版本已被 Agent 完整读过/写过；删除二进制文件可先用 `stat_file({path, version: true})` 取 `content_hash`。末级路径为符号链接时会拒绝删除。 |

- **消除歧义**：末尾采样可提示存在第二处匹配，但不能作为选定编辑位置的依据；截断行或已淘汰页面也可能隐藏匹配项。目标不明确时，先用 `start_line` 读取目标行并在 `old_text` 中补充足够上下文。
- **版本锁定与格式**：例如 `edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` 会保留文件其他变更。需确保文件未改动时，传入读取或确认写入返回的 `expected_version`（`sha256:` 前缀串或 64 位十六进制摘要）；该校验为上表条件的附加约束。
- **写入校验与展示**：kuku 在写入时再次校验版本；在 CRLF 文件中用 LF 匹配替换时自动保留 CRLF 换行；`brief` 用于展示改动说明；成功后返回变更预览或首个变更行号。
- **错误码处理**：检查[工具结果](#看懂工具结果)中的 `structured.reason_code`：`snapshot_required` / `full_snapshot_required` 需补读缺失内容；`snapshot_stale` / `old_text_not_visible` 需重读当前文件并核对目标；超出[资源限额](sdk.md#限额与用量)时会在改动文件前返回 `resource_limit`。

### 图片、下载与 Skill

- **`view_image`**：按普通文件读取权限打开工作区内的 PNG 或 JPEG。
  - **尺寸与预览**：原图上限 32 MiB 且不超过 33,554,432 像素；1 MiB 以内保留原字节，更大图片生成不超过 1 MiB 的透明背景预览并同时报告原图与预览尺寸（原文件不变，Session 保留视图字节）。`structured.preview` 标识是否经转换，`structured.source` 与 `structured.view` 报告宽高、字节数与 MIME 类型。
  - **路由与配额**：需模型支持图像且路由接受工具图片（Chat Completions、Messages，以及 OpenAI 和 DeepSeek 官方 Responses 端点，含 ChatGPT 订阅；部分路由仅接受用户附件）。每次请求先计入用户附件，再按从新到旧附带最多 4 张不同工具图片（受字节预算约束）；若仅收到元数据，Agent 无法判断画面内容。单纯增加文字回合不会移除工具图片。只要保留的图片字节仍可读取且请求预算允许，就继续回放。
- **`fetch_url`**：接受不含用户名和密码、最长 8,192 字节的 HTTP(S) URL。通过 `structured.status` 检查 HTTP 状态码（含错误码），用 `structured.output_ref.id` 配合 [`read_output`](#保留的工具输出) 读取正文。正文同时受 50 MiB 下载上限与可用[输出配额](sdk.md#限额与用量)约束（默认每份输出 8 MiB，含存储开销）；取消操作会丢弃未完成的下载。
- **Skill 工具**：
  - `list_skills` 浏览当前 Turn 目录（启用包发现时含[包内 Skill](package-format.md)），`limit` 默认 20、上限 50；`search_skills` 检索名称、描述、标题与正文，`limit` 默认 10、上限 25；两者 `offset` 均从 0 起计。
  - `use_skill` 加载说明与目录，若同版本已加载则直接确认。若与其他结果同批放不下完整说明，可在同一 Turn 单独重试 `use_skill`。仅当完整说明送达模型后才视为已加载；读取 [Skill 资料](skill-format.md#skill-资料)仍需对应文件工具与权限。

## 运行本机程序

`run_command` 直接拉起 `program`，不经 shell 解析。`args` 每项均为字面参数（含空格、引号或 shell 元字符也原样传递），无参数时省略；标准输入立即返回 EOF。

```json
{"program":"git","args":["status","--short"],"title":"检查本地改动"}
```

- **工作目录与查找路径**：`cwd` 默认为 Agent 工作区，支持绝对路径或工作区相对路径。跨平台执行相对 `cwd` 的可执行文件统一以 `./` 开头；裸名称按服务进程 `PATH` 查找（若本地服务漏掉 `PATH` 更新，空闲后在更新环境执行 `kuku server restart`）。
- **环境变量与解释器**：命令继承当前 kuku 进程环境，`args` 中的 `$HOME` 按字面量传递。需临时注入变量或使用 shell 语法/脚本时显式调用解释器，例如：
  - Linux / macOS：`{"program":"bash","args":["-c","RUST_LOG=debug cargo test"]}` 或 `{"program":"sh","args":["./verify.sh"]}`
  - Windows：`{"program":"pwsh","args":["-NoProfile","-NonInteractive","-Command","$env:RUST_LOG='debug'; cargo test; exit $LASTEXITCODE"]}` 或批处理 `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`
  - 后续调用会恢复宿主默认环境。
- **结果核验**：务必同时检查 `termination`、`exit_code` 和 `capture_complete`。工具状态 `ok` 可伴随非零退出码；shell 返回自身退出码，串联检查须保留失败码；stderr 有输出不代表失败。若保存输出失败，重试前先核对已记录进程结果，避免重复引发副作用。
- **输出预览与自动摘要**：启用 `read_output` 时，超过 2 KiB 或 40 行的输出返回预览与输出 ID（默认预览预算 8 KiB，含引用；预览缩短不代表捕获不完整）。kuku 可为 Cargo、pytest 提取诊断与失败用例，并汇总纯文本 `tsc`、`go test`、`node --test` spec 及 Git short / porcelain v1 状态（`output_summary` 标明对应流与字节范围）；其余格式提供示例行或 JSON 键预览。长输出失败命令且捕获完整时，通用预览自动附带 stderr（为空则取 stdout）末尾。无需重跑即可[按范围读回](#保留的工具输出)。

## 后台任务

顶层 `run_command` 或 `run_js` 可直接返回完成结果，或返回 **Job 句柄**。建议设置简短 `title`（最多 80 字符）便于后续识别。

| 参数 | 行为说明 |
|---|---|
| 默认 | 程序或脚本启动后默认最多等待 10 秒以获取直接结果；收到新输入时可能提前返回句柄。 |
| `background: true` | 将上述等待缩短为 1 秒；极快结束的命令仍可直接返回结果。 |
| `timeout` | 含排队等待启动在内的总时限（正整数秒），默认 300 秒，受 Host 上限约束（默认 3,600 秒）；[Host](sdk.md#工作区执行)也可单独限制进程时长。 |

当 `structured.kind` 为 `"job"` 时保留 `job_id`；句柄记录原始 `timeout_ms`，并可能携带用于查看进度的 `output_id`。Agent 可继续处理其他任务，即便发起该调用的 Turn 已结束，kuku 也会自动投递最终结果。

- **`list_jobs({limit: 5})`**：按从新到旧列出当前 Agent 的 Job，每页默认及上限均为 25 条。
- **`wait_job({job_id: "job-7"})`**：下一步依赖该 Job 时阻塞等待。若被新输入打断，`wait_yielded` 的 `incoming_source` 标明来源（来自另一 Job 时 `identity` 为其 ID）；收到追问后的首次等待可能返回 `wait_snapshot` 展示当前状态，先查看消息再决定回复或继续等待。
- **`cancel_job({job_id: "job-7"})`**：请求取消并等待清理。Job 终结后，`wait_job` 与 `cancel_job` 均返回含状态、可用耗时与结果详情的完成回执。
- **生命周期与核查**：客户端断开不会终止 Job，关闭 Session 会取消它们（`on_session_close: "cancel"`）。停止请求仅说明发起方，须单独核对 `timed_out`、退出码或信号；若清理未确认，重试前先核查 Job 及其副作用。参见 [Job 生命周期与投递](../how-it-works/sessions.md#后台-job)。

## 保留的工具输出

命令、下载、脚本、外部工具及较长委派答复均可在 Session 中留存输出，无需重复执行即可检索。通过 `id`（如 `out_42`）或[保存的名称 `name`](#命名会话值)访问；Agent 须持有所有权或共享引用，Host 对每次搜索与读取独立鉴权。

| 直接调用 | 起点与限额 |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | 查找 UTF-8 字面量，可限定 `stdout` 或 `stderr`；单次最多扫描 8 MiB 新字节；`limit` 按匹配数计（默认 32、上限 128）。 |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | 从字节偏移 4,096 起读取；`limit` 按原始字节计（默认 8 KiB、上限 32 KiB）。 |

- **偏移与跨流匹配**：两者默认起点均为字节 **0**；搜索字面量限 1–4,096 UTF-8 字节。偏移按捕获顺序合并统计 stdout 与 stderr。每条匹配给出 `stream`、`offset` 与排他的 `end_offset`；同一流的匹配可能跨越夹杂另一流的分段，读回时须核对各 `segments` 的 `stream`。
- **游标续读**：只要 `has_more` 为 `true`（即使本页为空），均以返回的 `output_id` 作 `id`、`next_offset` 作 `offset` 继续。直接读取另受 64 KiB JSON 上限约束，实际页长可能短于请求。读取单条命中时从 `offset` 起读 `end_offset - offset` 字节（超长时分页）。偏移按读取者独立维护，UI 浏览日志不影响 Agent 位置。
- **完整性标记**：读取结果中 `complete` 表示写入已结束；若 `has_more` 与 `complete` 均为 `false`，稍后可用同一 `next_offset` 读取新增数据。`capture_truncated` 表示配额已丢弃部分字节，`cleanup_incomplete` 表示管道清理超时。搜索结果的 `capture_complete` 独立于分页反映捕获完整性。
- **编码与分段**：按字节翻页可能切分 UTF-8 字符，脚本中读文本改用 `out.line_records()` 或 `await out.text()`；还原原始字节时优先取 `raw_bytes`，缺失时取 `text` 的 UTF-8 字节。`segments` 保留顺序、偏移与字节长度；显示文本已剥离 ANSI 颜色码，Windows 上还可能用宿主 OEM 代码页解码完整行；`lossy_utf8` 标明存在替换字符。

## 命名会话值

普通输出可能[过期](../how-it-works/sessions.md#输出与清理)；命名保存后，重开 Session 仍可读取与共享。

```js
save_value({name: "build_log", output_id: "out_42"})
read_output({name: "build_log", limit: 1024})
delegate({task: "找出构建中第一个失败点", values: ["build_log"]})
```

- **保存与命名**：`output_id` 为已有输出起别名而不复制字节；也可用 `value` 保存最多 16 KiB 的 JSON（字符串保留 UTF-8 原文）。名称区分大小写，以 ASCII 字母开头，最长 64 字符（允许 ASCII 字母、数字、`_`、`-`）。
- **列举与替换**：`list_values({prefix: "build"})` 按名称排序返回 `values`（每页最多 32 项，用 `next_after` → `after` 翻页）。重复绑定同一来源无副作用；更换绑定目标须显式传 `replace: true`。
- **归属与分享**：名称归单个 Agent 所有。`delegate` 或 `send_message` 的 `values` 最多携带 8 份不同输出（填精确名称或完整引用 `id`、`offset: 0`、`bytes`）。接收方通过共享 ID 读取；发送方事后替换同名绑定不影响已投递的引用。

## JavaScript 组合工具

使用 `run_js` 在数据进入模型前完成计算、合并或过滤。每次调用的 `code` 在 QuickJS 中作为独立异步函数体执行，支持标准 JavaScript 与顶层 `await`；不包含 `import`、`require`、Node.js 全局对象或 `fetch` 等浏览器 API（运行 Node.js 或项目脚本请用 `run_command`）。

示例 1：流式统计文件中所有 `TODO` 出现次数（含单行多次出现）：

```javascript
const path = "README.md";
const file = await tools.read_file({path, stream: true});
let count = 0;
for await (const line of file.lines()) {
  count += (line.match(/TODO/g) || []).length;
}
return {path, count};
```

示例 2：运行一次 Git 命令统计受跟踪路径数，并保留输出引用供后续查看：

```javascript
const run = await tools.run_command({program: "git", args: ["ls-files"]});
const {exit_code, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) return {exit_code, capture_complete, output_ref};
let tracked = 0;
for await (const line of run.stdout.lines()) tracked++;
return {tracked, output_ref};
```

### 逐项检查结果

- **发现与并发**：`tools.methods` 列出内置方法与参数，`tools.tool_search` 可用时用于[查找外部工具](#查找和调用工具)。少量独立读取可用 `Promise.all` 并发，存在依赖时先 `await` 并核对上一步结果。
- **返回与异常**：内置工具直接返回业务字段（如 `(await tools.read_file({path})).raw_text`）；失败时抛出含 `message`、`status`、`tool` 的 `Error`，重试前检查可能附带的 `commit_state`、`output_ref` 或 `data`。需部分成功时用 `Promise.allSettled`，其 `reason` 在序列化为 JSON 后仍保留错误详情；捕获异常不会抹去已记录的动作与日志。
- **`tools.find_files`**：`await tools.find_files({pattern: "**/*.rs"})` 返回字符串数组 `paths`（空数组合法）；超出模型预览长度的路径可在脚本中独占一页。`page.has_more` 为真时用 `after: page.next_after` [显式翻页](#继续翻页)。每次调用可能重扫变动中的目录树，汇报总数前须单独检查 `scan_complete`。
- **编辑版本依据**：脚本内读取的文件仅作为本次脚本中[修改文件](#修改文件)的依据。锁定版本传快照 `content_hash` 给 `expected_version`，不需校验时省略该键（显式传 `expected_version: undefined` 会在派发前失败）。
- **`tools.run_command`**：`await tools.run_command({program, args, cwd, timeout})` 等待退出，仅 `program` 必填（`background` 与 `title` 设在外层 `run_js`）。返回整数退出码（含非零）时产出 `exit_code`、`duration_ms`、`capture_complete`、`output_ref`、`stdout`、`stderr`；被拒、启动失败、超时或取消时抛异常，检查错误对象的 `status` 及 `program`、`termination`、`signal`、`output_ref`。
- **计时器与预算**：短延时用 `await new Promise(r => setTimeout(r, 250))`（毫秒），`clearTimeout(id)` 取消，脚本结束时自动清理。纯计时器等待计入 JS 时间预算（默认 30 秒）；等待宿主操作仅计入总时限，不消耗 JS 预算。等待 Job 请在脚本外调用 `wait_job`。

### 读取和返回大结果

**完整数据读取**：用 `await .text()` / `await .json()`（上限 1 MiB）或 `for await` 遍历 `.lines()`（单行上限 128 KiB，含自动剥离的 LF / CRLF）。

| 来源 | 用法与约束 |
|---|---|
| 文件快照 | `const file = await tools.read_file({path})` 返回完整 `raw_text`、`content_hash` 及三种读取方法；快照超限时抛错并提示改用 `stream: true`。 |
| 大文件流 | `const file = await tools.read_file({path, stream: true})` 提供三种方法，不暴露首块或哈希；须省略 `start_line`、`limit`、`tail`、`reread`。每页均需授权，且流式读取不提供修改依据。 |
| [保留输出](#保留的工具输出) | `const out = await tools.read_output({id})` 后调 `await out.text()`、`await out.json()` 或 `out.lines("stderr")`；默认读 `stdout`（下载正文与保存值亦在此流）。 |
| 命令流 | `await run.stdout.text()`、`await run.stdout.json()` 或 `run.stderr.lines()`；两条流均支持三种方法，读取超出内联的数据需要 `read_output` 权限。 |

上述完整读取均须从头且无过滤条件；遇到缺口、捕获不完整、有损解码或流式读取期间文件变更会直接抛错。应让错误暴露或明示缺失，勿将局部扫描当作总数。

**范围读取与原始诊断**：文件指定 `start_line`、`limit`、`tail`，或输出指定 `offset`、`limit` 时，返回页不含 `.text()`、`.json()`、`.lines()`。诊断原始输出时用 `const out = await tools.read_output({id})`（或传 `{name}`）并通过 `for await` 遍历 `out.chunks()` 或 `out.line_records()`。

| `run_js` 调用 | 返回行为 |
|---|---|
| `await tools.read_file({path, start_line: 41, limit: 20})` | 本页 `raw_text`、整文件 `content_hash` 及有后续行时的 `next_start_line`。拿到哈希不等于完整读取；`tail` 预览无哈希。 |
| `await tools.read_output({id, offset, limit})` | 返回含 `segments` 的单页字节；脚本每页默认 65,536 字节、上限 80,000 字节。 |
| `out.chunks()` | 逐页返回原始分段（捕获不完整时亦可用）；`complete` 仅表写入结束，须另查 `capture_truncated` 与 `cleanup_incomplete`。 |
| `out.line_records()` | 返回双流的行记录（含 `text`、`stream`、字节偏移与截断标记）；可传 `"stdout"` 或 `"stderr"` 筛选单流。 |
| `await tools.search_output({id, text})` | 检查 `matches`，按[字节偏移翻页](#保留的工具输出)。 |

- **返回值精简**：`return run.stdout`（或 `stderr`）始终返回 `{stream, bytes, capture_complete, output_ref}`；返回正文须写 `return await run.stdout.text()`。若返回 JSON 超过内联上限（默认 16 KiB）或数组/对象嵌套超 122 层，配额允许时自动存为 `output_ref`。
- **控制台与未处理拒绝**：`console.log` / `info` / `debug` / `warn` / `error` 共用一份有界日志（`console.error` 不抛错）。脚本返回 `undefined` 时模型收到日志；其余返回值（含 `null`）优先，同时展示请返回 `{answer, notes}`。脚本 Job 运行中写出首条日志后可由 `list_jobs` 取 `output_id` 供 `read_output` 读取；结束后结构化结果以 `console_output_ref` 指向日志，报错后若已落盘亦会附带该 ID。微任务结束后仍未处理的 Promise 拒绝（含异步定时器回调）会导致脚本失败，须用 `await`、`.catch()` 或 `Promise.allSettled()` 显式捕获。
- **分批构造大输出**：同一脚本内依次调用 `const {id} = await tools.create_output({})`、`await tools.append_output({id, text})`（UTF-8 分批写入）与 `const saved = await tools.finish_output({id})`，检查 `saved.capture_complete` 后再使用 `saved.output_ref`。保留结果可调用 `tools.save_value` 与 `tools.list_values`，参数同[直接工具](#命名会话值)。

## Session 协作工具

### 询问用户

`ask_user` 立即返回 `id`、`status: "pending"`、`required` 及引导提示。传入非空 `question` 与 1–4 个非空 `options`（推荐项置顶），总长不超过输入字节上限；用户亦可自由输入答复。

```json
{"question":"报表用哪个时区？","options":["当地时间","UTC"],"required":true}
```

交付前必须拿到答复时设 `required: true`，允许交付后再答时设 `false`。等待期间可继续独立工作；不会自动选中任何选项。参见[等待与回复](../how-it-works/sessions.md#等待与回复)。

### 委派任务或补充信息

```js
delegate({name: "reviewer", title: "Windows 启动器", task: "检查启动器在 Windows 上如何查找程序"})
send_message({to: "reviewer", message: "也要考虑 Windows 10"})
delegate({to: "reviewer", task: "复核修复结果"})
```

- **新建 Agent**：省略 `to`。接收方拥有独立上下文，须在 `task` 或 `values` 中给足目标、约束与材料。省略 `name` 自动分配地址；重名直接失败，不会派给已有 Agent。
- **继续委派**：`to` 填返回地址，仅可附带 `task` 与可选 `values`（省略 `title` 及一切创建选项）。接收方沿用自身上下文与配置开启新 Turn。
- **单向通知**：`send_message` 返回投递回执，默认唤醒可运行的空闲接收方；设 `wake: false` 仅入队等后续 Turn。需要回信请用 `delegate`。
- **查询与匹配**：`list_agents({})` 按地址顺序返回 Agent（每页最多 32 项），含 `status` 及可用的 `title`、当前 `assignment` 与 `assignment_task` 摘录。委派回执含接收方状态、地址、请求 ID 及 `task_preview`；接收方可能仍在处理早先任务，务必按请求 ID 核对答复（空闲 Agent 刚完成的可能是其他任务）。
- **交付与大答复预览**：即便配置 `tools: []`，接收方也可正常回复，[委派结果](../how-it-works/sessions.md#委派的工作)会自动送达。需等待时简短汇报进度且不再调工具（`wait_job` 仅接受 Job ID）。长答复预览上限为 `max_preview_bytes` 与 `max_input_bytes` 的较小值（默认 8 KiB，含提示），用附带 ID 调 `read_output` 读全文；若全文不可用，提示会明示。

### 新建 Agent 时的选项

| 选项 | 说明 |
|---|---|
| `title` | 可选显示标题（使用用户语言），选跨后续追问仍适用的主题。见[标题限制](sdk.md#操作)。 |
| `name`、`instructions`、`workspace` | 指定地址、常驻指令与工作目录（默认为 Session 工作区）。 |
| `preset`、`tools` | 省略 `tools` 时沿用预设列表；无预设时启用全部可用工具。 |
| `connection`、`model` | 成对指定连接与精确模型 ID，或同时省略以沿用预设/Session 默认值；创建时校验。 |
| `reasoning_effort`、`service_tier` | 各自按支持项独立选择；仅在用户明确要求时指定 `service_tier`。 |

`list_models({})` 仅读取本地配置（不连网、不改默认值），用 `offset` / `limit` 翻页核对连接、模型 ID、思考选项、服务档位、媒体能力与实际图像输入支持；单条路由过长无法显示时改用 `kuku config models`。委派回执包含已知模型选择与 `view_image` 可用性，结构化详情含 `event_id`、`workspace` 及可用的 `effective_tools` 与模态信息。

## 查询会话历史

需要核实历史信息时，用 `query_session` 查当前 Agent 的可见记录，包括压缩前的消息。指定 `conversation` 可查其他 Agent 的历史。当前批次不参与检索。默认排除已回退的事件，显式设置 `skip_rolled_back: false` 可包含这些事件。

- **搜索**单个字面短语或最多八个短语，例如 `{"search":["重试","超时"],"view":"user"}`。忽略大小写，每个短语最多 160 个 JSON 编码字节（不含两端引号）。当前用户输入中的命中单列为 `current_input_match`，不占历史名额。为各词分配展示机会，相邻命中可合并。默认 `dialogue` 查用户和助手的正文。可选 `user`、`assistant`、`agent`（其他 Agent 发来的消息）或 `tools`（调用及回执）。助手历史包括调用工具时附带的正文和 Harness 最终交付的答案。诊断时可用 `kind` 代替 `view` 精确查询事件类型，例如 `model.response` 可能包含未交付的草稿。
- **浏览**时省略搜索词，优先取最近的记录，页内按时间正序展示。核实后续更正时可用 `{"view":"user","after":29}`，去掉旧关键词。两个 ID 边界均排他，默认最多 20 项。
- **精读**时传入返回的 `event_id`，省略搜索词。`text` 表示全文，`excerpt` 表示摘录。从头读或用摘录的 `offset` 定位，下一页用 `next_offset` 续读同一条原文。偏移按 UTF-8 字节计算。保留原对话和显式指定的事件类型。`metadata_truncated` 为真时，预览省略了部分元数据以留出正文空间。仍可按工具调用 ID 检索并用 `event_id` 展开。
- **完整性**仅针对所选范围。`page: "end"` 表示匹配记录已返回完，摘录仍可展开。`more` 时把 `next_before` 作为 `before`。多个词进度不同时分别使用 `resume` 中的条件，其他筛选不变。`incomplete` 表示扫描存在缺口，有续查位置时先继续查，不能据此断言没有记录。

## `update_memory`

Host 为 `main` 启用写入后，可直接调用此工具修改一条 [Memory](../how-it-works/memory.md)。`text` 须为不带 Markdown 列表标记的单行文本，且**必须且只能**提供下表中的一种依据：

| 依据字段 | 适用条件 |
|---|---|
| `quote` | 当前 Turn 已接纳的用户输入或已记录答复中的精确原话。`scope` 默认 `project`，仅在用户明确要求跨项目生效时用 `global`。 |
| `source` | 本 Turn 经 `read_file` 核实的项目相对路径；同工作区受委派 Agent 的读取记录在结果送达本 Turn 后亦可复用。文件版本须仍一致。 |

- **编辑与删除**：`heading` 填不带 Markdown 标记的小节标题。替换时将观察到的可唯一定位原文填入 `before`；删除时须同时提供 `before`、用户直接 `quote` 与显式 `text: null`。修改手写条目必须有用户明确要求。
- **审阅与结果**：设 `suggest: true` 提交建议待审（[策略](../how-it-works/permissions.md#memory)也可强制要求）。检查 `structured.status`（`saved`、`suggested` 或 `unchanged`）；保存与建议还会返回 `id`、`scope`、`before`、`text`。

## 看懂工具结果

在同一 Agent 的 Turn 内，用 `tool_call_id` 将 [`tool.result` 记录](events.md#记录类型)与原调用配对。被拒调用无派发记录但仍有结果；Job 句柄即原调用结果，最终执行结果另行送达。

| 字段 | 含义 |
|---|---|
| `status` | `ok`、`error`、`blocked` 或 `cancelled` |
| `summary` | 简短结果摘要 |
| `model_content` | 应用整批预算限制前的工具文本 |
| `truncated` | 结果是否被截短，或命令捕获是否不完整 |
| `structured` | 可选结构化详情（退出码、输出引用、文件错误 `reason_code` 等） |

同批结果共享进入模型的预算，截短后仍保留调用标识与结论。缺失细节请缩小文件读取范围，或凭保留输出 ID 查阅原文；重试与重开均保持模型已见视图不变。
