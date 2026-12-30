# 工具

你可以直接对 kuku 说“跑一遍测试，给我看第一个失败的用例”。Agent 可以运行命令，在保存的日志里搜索，再只读出失败的那条断言。你也可以点名让它使用某个工具，或在 [Agent 预设](agent-format.md)里指定可用工具。

| 要做什么 | 选哪个工具 |
|---|---|
| [找文件或定位代码](#文件与-skill) | `find_files` 按名称查找，`search_text` 用正则表达式搜索文件内容，`read_file` 读取指定行。 |
| [查找外部工具](#查找和调用工具) | `tool_search` 查名称和参数，`call_tool` 调用延迟工具。 |
| [改文件](#修改文件) | `edit_file` 替换指定原文，`write_file` 写入整个文件，`remove_file` 删除单个文件。 |
| [运行程序](#运行本机程序)或[批量处理](#javascript-组合工具) | `run_command` 运行一个程序，`run_js` 组合多次调用并计算结果。两者都可能返回 [Job](#后台任务)。 |
| [查看大段输出](#保留的工具输出) | `search_output` 查找原文，`read_output` 读取命中的字节范围，`save_value` [保存引用](#命名会话值)供后续使用。 |
| [请人帮忙](#session-协作工具) | 需要用户做决定用 `ask_user`，需要其他 Agent 交付结果用 `delegate`，只想补充信息用 `send_message`。 |
| 回顾或记住信息 | `query_session` 查询[当前 Session 的历史](#查询会话历史)。`update_memory` 记录[长期要求或项目经验](#update_memory)。 |

`read_file({path: "README.md"})` 这样的示例展示的是工具名和参数。在脚本中，相应的写法是 `await tools.read_file({path: "README.md"})`。

## 内置工具

显式指定的 `tools` 列表会替换预设列表。使用 `tools: []` 时，Agent 仍能直接回答并交付委派结果。[CLI 参数](cli.md#kuku-run)也能限制工具范围。`--no-agents` 禁用 `delegate`、`send_message` 和 `list_agents`，仍可选择 `ask_user`。`--no-skills` 禁用 Skill 加载和三个 Skill 工具。显式选择被这些参数禁用的工具会导致校验失败。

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
| [`call_tool`](#查找和调用工具) | `name`、`arguments` | — | `execute`（按目标工具核验权限） |
| `list_jobs` | — | `before`、`limit` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text`，另选 `id` 或 `name` | `stream`、`offset`、`limit` | `read` |
| `read_output` | `id` 或 `name` | `offset`、`limit` | `read` |
| `save_value` | `name`，另选 `output_id` 或 `value` | `replace` | `session` |
| `list_values` | — | `prefix`、`after`、`limit` | `read` |
| `ask_user` | `question`、`options`、`required` | — | `session` |
| `delegate` | `task` | `to`、`values`、[创建选项](#新建-agent-时的选项) | `session` |
| `send_message` | `to`、`message` | `wake`、`values` | `session` |
| `list_agents` | — | `after`、`limit` | `session` |
| `list_models` | — | `offset`、`limit` | `read` |
| `list_skills` | — | `offset`、`limit` | `read` |
| `search_skills` | `query` | `offset`、`limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`、`kind`、`conversation`、`before`、`after`、`from_turn`、`to_turn`、`limit`、`skip_rolled_back` | `read` |
| `update_memory` | `text`，另选 `quote` 或 `source` | `before`、`scope`、`heading`、`suggest` | `session` |

### 查找和调用工具

直接调用、工具搜索和脚本都使用当前 Agent 选定的工具。常用工具直接列出参数。**延迟工具**先列名称和简短用途，数量多时按来源列出各有多少个。查询定义不会改写已有工具声明和消息。

默认工具集从第一轮就提供 `tool_search` 和 `call_tool`。如果宿主限制了工具范围，选中延迟工具会提供这两个入口，仅选中可供脚本调用的非延迟外部工具会提供搜索入口。空选集没有这两个入口。

新目录会替代旧目录。即使工具名没变，参数、权限或服务版本也可能变了。需要使用时再查最新定义，收到更新提示无需采取操作。

可以按关键词查找，例如 `tool_search({query: "echo", source: "repo"})`，也可以用 `names` 指定 1 到 16 个精确名称。可选的 `source` 是服务器标识、`host` 或 `builtin`。要浏览某个来源的工具，只传 `source` 和分页参数即可。每页默认返回 6 个定义，最多 16 个。 如果 MCP 服务器本身就叫 `host` 或 `builtin`，请用 `mcp:host` 或 `mcp:builtin` 指定来源。工具名仍照原样复制。

如果结果只列出名称，没给出参数定义，可以单独调用一次，传入 `names: [name], limit: 1`。单个定义允许超过整批预览的目标大小，仍需满足模型请求上限。拼错名称时，kuku 可以给出建议，执行前仍须传入准确名称。

脚本内的 `tools.tool_search` 只列出当前能调用的方法，说明脚本实际接受的参数和返回值。如果单个外部工具的定义已超出脚本回复上限，在脚本外用顶层 `tool_search` 按完整名称查询。

原样复制返回的 `name`，保留大小写和标点，按 `input_schema` 填参数。已声明的工具直接调用。脚本外只有标有 `deferred: true` 的工具才用 `call_tool` 调用。下面用注册为 `repo` 的 [MCP 测试服务器](../../../crates/kuku/tests/mcp_stdio/server.py)举例。它提供的 `Second.echo` 要求传入字符串 `operation`。[接入服务器](sdk.md#接入-mcp-stdio-服务)

```js
tool_search({names: ["mcp__repo__Second.echo"]})
call_tool({name: "mcp__repo__Second.echo", arguments: {operation: "structured"}})
```

在 [QuickJS](#javascript-组合工具) 里，标有 `scriptable: true` 的工具都用同一个精确名称调用，延迟工具也一样。名称中有标点时用方括号。下面的脚本与上面的直接调用二选一，可整段复制到 `run_js` 的 `code` 中。

```javascript
const name = "mcp__repo__Second.echo";
const found = await tools.tool_search({names: [name]});
const tool = found.tools.find(t => t.name === name);
if (!tool?.scriptable) return {name, error: "Unavailable in this script"};
const reply = await tools[name]({operation: "structured"});
return "data" in reply ? reply.data : reply;
```

外部工具把实际内联值放在 `data` 中，值可以是 `null`。未内联时省略 `data`。请检查 `capture_complete` 并保留完整的 `output_ref`，因为同一 ID 下还可能有其他内容。按[字节范围读取](#保留的工具输出)，从 `offset` 开始，到 `offset + bytes` 之前结束，每页最多读取剩余字节数。

工具允许时，用字符串传递长编号。超出 ±9,007,199,254,740,991 的整数在 JavaScript 中可能被舍入。遇到这类返回值，按指定范围读取文本，保留原始数字。脚本收到的 `hint` 会解释为何省略了 `data`。如果参数必须是大整数，直接调用工具并填入原始数字。

模型的工具参数和 MCP 结果支持 −9,223,372,036,854,775,808 到 18,446,744,073,709,551,615 之间的整数字面量。参数中有整数越界时，整批工具都不会执行。结果中有整数越界时，kuku 会拒绝这条结果。更长的编号请用 JSON 字符串传递。

### 哪些操作需要审批

风险类别说明工具的用途，具体能否执行由[权限](../how-it-works/permissions.md)决定。例如，`list_jobs` 和 `cancel_job` 都属于 `session`，但只有前者是只读操作。

- **全开放**模式允许执行符合宿主策略和内置保护规则的操作。**询问**模式要求对非只读操作逐项审批，包括写文件、执行命令和委派。**只读**模式会阻止这些操作。
- 宿主在任何模式下都可以拒绝操作或要求审批。在 TUI 输入框按 `Tab` [查看审批请求](../how-it-works/permissions.md#审批一次操作)，核对 Agent、目录和最终参数。回答 `ask_user` 不能批准操作。
- 查到工具不会自动获得权限。通过 `call_tool` 或脚本调用时，审批针对实际工具、最终参数、工作目录，以及适用的服务器和账户范围。绑定改变后，原审批失效。
- 宿主会检查 `run_js` 本身和它发起的每项操作。权限模式逐项生效，因此脚本可以先读文件，到写入时再暂停等候审批。后续操作失败或你中途停止脚本时，已经完成的写入仍然保留。

互不依赖的调用可以一起提交。文件读取可以并发，同一批中排在工作区修改之后的读取会等到修改完成。逐项检查结果。其他 Agent 和程序仍可能修改共享文件，需要核对版本时请传入 `expected_version`。

### 继续翻页

第一次调用省略翻页参数，后续保持筛选条件和视图不变。每页可能少于 `limit`，最后一页也可能刚好读满。

直接调用 `read_file`、`find_files`、`search_text` 或 `list_models` 翻页时，看文本末尾单独一行的 `<kuku_page>`。它会给出下一页的参数或说明已到末尾。带行号的内容里出现同名标签，仍是文件原文。带引号的路径是 JSON 字符串。脚本直接使用结构化结果里的路径或游标。扫描未完成时，先缩小搜索范围再下结论。

在 JSON 结果和 QuickJS 中，只要 `has_more` 为真，就把返回的值原样传入下一次调用。

| 工具 | 下一次怎么传 | 单位 |
|---|---|---|
| `read_file` | 把 `next_start_line` 传给 `start_line` | 要读的第一行，行号从 1 开始 |
| `find_files`、`list_agents`、`list_values` | 把 `next_after` 传给 `after` | 指定路径、Agent 地址或名称之后的条目 |
| `list_jobs`、`query_session` | 把 `next_before` 传给 `before` | 更早的 Job 或事件 |
| `list_models`、`list_skills`、`search_skills`、`tool_search` | 把 `next_offset` 传给 `offset` | 跳过的条目数，从 0 开始 |
| `search_text` | 把 `next_offset` 传给 `offset` | `lines` 按命中行数计，`files` 和 `count` 按命中文件数计 |
| `read_output`、`search_output` | 把 `next_offset` 传给 `offset` | 跳过的字节数。搜索时 `limit` 按匹配条数计。 |

## 文件与 Skill

### 查找和读取文件

相对路径从 Agent 的工作区算起。知道文件路径就直接打开。不知道时，先按名称或内容搜索，再用返回的路径读取。

- `find_files({path: "docs", limit: 10})` 在字符串数组 `paths` 中列出直接子项。用 `find_files({pattern: "docs/**/*.md"})` 这样的 glob 通配模式递归查找。`max_depth: 0` 只看直接子项，`1` 再深入一层。扫描会跳过常见的构建和依赖目录。把 `next_after` 传给 `after` 时，保留目录末尾的 `/`。`page_count` 是本页条目数，`entry_count` 是扫描得到的条目数。
- `stat_file({path: "README.md", version: true})` 检查路径是否存在、可用的大小和类型（`file`、`directory`、`other` 或 `missing`）。需要普通文件的 SHA-256 `content_hash` 时才加 `version: true`。

**按内容搜索。** `search_text({pattern: "timeout_ms", include: "**/*.rs", context: 2})` 用正则表达式搜索。可以用 `path` 指定文件或目录。同一行命中多次也只计一次。三种视图都按路径排列文件，文件内按行号排列命中。

`find_files.pattern` 和 `search_text.include` 都以 `path` 为起点。比如设置 `path: "src"`，`"*.rs"` 查找 `src` 下所有层级的 Rust 文件，`"./*.rs"` 只查第一层，`"api/*.rs"` 只查 `src/api` 这一层。返回的路径可以直接使用。

| `view` | 返回内容 | `offset` 和 `limit` 的单位 |
|---|---|---|
| `"lines"`（默认） | 从 `matches` 读取命中行。传入 `context: 2` 后，`context_lines` 还会给出前后各最多两行。看 `context_truncated` 判断是否有遗漏。只统计命中行。 | 命中行 |
| `"files"` | 每个命中文件只列一次路径 | 命中文件 |
| `"count"` | 每个命中文件一条 `{path, match_count}`，给出该文件的完整计数 | 命中文件 |

例如，`search_text({path: "app.log", pattern: "ERROR", view: "count"})` 可以直接查看总数，无需逐页累加。`match_count` 和 `file_count` 表示本页的命中行数和文件数，`total_match_count` 和 `total_file_count` 覆盖扫描中已核验的全部文件。

`find_files` 和 `search_text` 默认每页最多 100 条。扫描会继续检查本页之后的条目。`scan_complete: false` 时，即使结果为空，也只能说明已检查的部分。缩小搜索范围，查看 `scan_limit` 或 `unchecked_file`。搜索目录时会统计因 UTF-8 无效而跳过的文件。直接指定这类文件时，工具会标记搜索未完成。

**按行读取。** `read_file({path: "app.log"})` 直接显示小文件全文。大文件默认用约 4 KiB 预览开头最多 80 行，有时还会另附末尾片段。

- `read_file({path: "app.log", start_line: 41, limit: 20})` 读取第 41 至 60 行。指定其中任一参数即可使用较大的分页预算，默认 32 KiB，包含行号和提示。还有内容时，末尾会给出下一页的 `start_line`。如果首屏只能显示一行的开头，下一页会用更大的预算重读这一行。如果仍然放不下，结果会标明缺口，有后续行时从下一行继续。
- 空文件显示 `[Empty file]`。起始行超过文件末尾时，会提示请求的行号和文件总行数。在脚本中，两种情况的 `raw_text` 都为空，也都没有下一页。如果一页连首行都放不下，脚本会收到带行号的错误。单行不超过 128 KiB 时，可以改用 `tools.read_file({path, stream: true})` 配合 `.lines()`。
- `read_file({path: "app.log", tail: 20})` 预览最后 20 行，不带行号或版本。省略 `start_line` 和 `limit`。
- 如果当前 Agent 仍能看到同一版本中所需的原文，kuku 可以直接指出上次的读取记录（`cached: true`）。要再次显示原文，加上 `reread: true`。

带行号的各页无遗漏地覆盖当前版本，就算[修改文件](#修改文件)所需的完整读取。末尾附带的片段、过长行的开头、`tail` 预览和模型未看到的省略内容均不计入。批量计算时，可以[在脚本中流式读取](#javascript-组合工具)。

### 修改文件

| 目的 | 操作条件 |
|---|---|
| 只替换一处 | `old_text` 在当前文件中只出现一次时，`edit_file` 可以直接替换。若原文重复，可多提供一些上下文，或先读取能在当前版本中唯一定位目标的范围。 |
| 替换全部匹配 | `edit_file` 使用 `replace_all: true` 时，Agent 必须完整读过当前版本，或曾自行写入这个完整版本且写入已确认。 |
| 新建或覆盖 | `write_file` 新建文件时会在工作区内补齐缺失的父目录。覆盖已有文件的条件与 `replace_all` 相同。只做过局部修改还不够。 |
| 删除普通文件 | 提供 `expected_version`，或确保 Agent 已经看过或写入过这一版本的全文。对于二进制文件，用 `stat_file({path, version: true})` 获取并传入 `content_hash`。末级路径为符号链接时会拒绝删除。 |

末尾片段可以提示还有另一处匹配，但不能用来选定修改位置。被截断的行或已淘汰的页面也可能藏着另一处匹配。若目标不明确，请用 `start_line` 读取目标行，并在 `old_text` 中加入足以唯一定位的上下文。

例如，`edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` 会保留文件其他部分的改动。若文件任何位置发生变化都应停止修改，就把之前读取或确认写入时得到的版本传给 `expected_version`。可以使用返回的 `sha256:` 版本串或完整的 64 位十六进制摘要。编辑和覆盖时，这项附加检查不能代替上表的要求。

kuku 会在写入时再次校验版本。在 CRLF 文件中用 LF 文本匹配和替换时，会保留 CRLF 换行风格。`brief` 用于显示改动说明。编辑成功后会显示变更预览或首个变更行号。

查看[结果](#看懂工具结果)中的 `structured.reason_code`。遇到 `snapshot_required` 或 `full_snapshot_required` 时，补读缺失的内容。遇到 `snapshot_stale` 或 `old_text_not_visible` 时，重新读取当前文件并核对要修改的位置。编辑超出[资源限额](sdk.md#限额与用量)时，会在改动文件前返回 `resource_limit`。

### 图片、下载和 Skill

- `view_image` 用普通文件读取权限打开工作区内的 PNG 或 JPEG，原图最大 32 MiB、33,554,432 像素。1 MiB 以内直接使用原图。更大的图片会生成不超过 1 MiB 的预览，保留透明背景，结果会标出原图和预览的尺寸。原文件不变，会话只保存用于查看的那一份。用 `structured.preview` 判断是否生成了预览。`structured.source` 和 `structured.view` 分别给出原图和查看版本的宽、高、字节数及 MIME 类型。模型须支持图像输入，路由也须能接收工具图片（Chat Completions、Messages，以及 OpenAI 和 DeepSeek 的官方 Responses 接口，包括 ChatGPT 订阅）。有些路由只能接收用户附件。每次请求先放入附件，再按从新到旧的顺序选取最多四张不同的工具图片，受剩余字节数限制。如果只收到文件信息，Agent 就无法判断画面内容。
- `fetch_url` 接受不含用户名和密码、最长 8,192 字节的 HTTP(S) 网址。用 `structured.status` 检查 HTTP 状态码，包括错误响应。把 `structured.output_ref.id` 传给 [`read_output`](#保留的工具输出) 读取正文。正文既不能超过 50 MiB，也要符合可用的[输出配额](sdk.md#限额与用量)（默认每份输出 8 MiB，包含存储开销）。取消后丢弃未完成的下载。
- `list_skills` 浏览当前 Turn 的 Skill 目录，启用包发现后也包括[包内的 Skill](package-format.md)。`search_skills` 搜索名称、描述、标题和正文。`offset` 表示跳过的条目数，从零开始。列目录时 `limit` 默认 20、最多 50，搜索时默认 10、最多 25。`use_skill` 加载说明并给出目录，若同一版本已加载则只返回确认。如果和其他工具一起调用时放不下完整说明，在同一 Turn 单独调用一次 `use_skill` 即可重试。模型收到完整说明后，这个 Skill 才算已加载。读取 [Skill 资料](skill-format.md#skill-资料)仍需要相应的文件工具和权限。

## 运行本机程序

`run_command` 直接启动 `program`。`args` 数组中每个字符串都是一个独立参数，即使含有空格、引号或 shell 特殊字符，也会原样传给程序。没有参数时可省略 `args`。程序从标准输入立即读到 EOF。

```json
{"program":"git","args":["status","--short"],"title":"检查本地改动"}
```

- `cwd` 默认为 Agent 的工作区，也可指定绝对路径或工作区相对路径。在任何平台上，执行相对 `cwd` 的程序都用 `./` 开头。只给程序名时，服务通过自己的 `PATH` 查找。若本地服务尚未读到新的 `PATH`，可在它空闲时从更新后的环境运行 `kuku server restart`。
- 命令继承执行它的 kuku 进程的环境。`args` 中的 `$HOME` 会原样传给程序。要临时设置变量，可以调用目标平台的解释器，例如 `{"program":"bash","args":["-c","RUST_LOG=debug cargo test"]}`。下一次调用仍从宿主继承环境。Windows 安装了 PowerShell 7 时，可以用 `{"program":"pwsh","args":["-NoProfile","-NonInteractive","-Command","$env:RUST_LOG='debug'; cargo test; exit $LASTEXITCODE"]}`。
- 需要 shell 语法或运行脚本时，显式指定解释器，例如 `{"program":"sh","args":["./verify.sh"]}`。Windows 批处理文件也需要解释器，例如 `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`。
- **检查 `termination`、`exit_code` 和 `capture_complete`。** 即便工具状态为 `ok`，程序退出码也可能非零。shell 返回自身的退出码，组合多项检查时要保留各项失败状态。仅凭 stderr 有输出无法断定命令失败。保存输出失败时，先检查已记录的进程结果再决定是否重试。程序可能已经修改了文件。

Agent 有 `read_output` 时，超过 2 KiB 或 40 行的命令输出会以预览和输出 ID 的形式返回。预览默认最多 8 KiB，包含输出引用。预览被截短时，原始输出仍可能完整。

kuku 能从识别出的 Cargo 和 pytest 报告中挑出诊断和失败用例，也能汇总纯文本 `tsc`、`go test`、`node --test` 的 spec 报告，以及 Git 短格式或 porcelain v1 状态。`output_summary` 标出摘要依据的输出流和字节范围。其他格式会给出预览，可能包含示例行或 JSON 字段。命令失败且长输出保留完整时，通用预览会显示 stderr 末尾，若为空则显示 stdout 末尾。可以直接[读回相关范围](#保留的工具输出)，无需重跑命令。

## 后台任务

顶层 `run_command` 或 `run_js` 可能直接返回执行结果，也可能返回 **Job 句柄**。可用简短的 `title`（最多 80 个字符）标明用途，方便稍后辨认。

| 设置 | 作用 |
|---|---|
| 默认 | 程序或脚本启动后，kuku 默认最多等 10 秒获取直接结果。收到新输入时可能提前返回句柄。 |
| `background: true` | 将这段等待缩短为 1 秒。很快结束的命令仍会直接返回结果。 |
| `timeout` | 从排队等候启动开始计算的总时限，单位为秒，取正整数。默认 300 秒，受宿主上限约束（默认 3,600 秒）。[宿主](sdk.md#工作区执行)还可以单独限制每个进程的运行时间。 |

当 `structured.kind` 为 `"job"` 时，记下 `job_id`。句柄会记录原有时限 `timeout_ms`，也可能带有可用于查看进度的 `output_id`。Agent 可以继续做其他事。即使发起调用的 Turn 已经结束，kuku 也会自动投递结果。

- `list_jobs({limit: 5})` 列出当前 Agent 最新的五个 Job。每页默认列出 25 个，也是上限。
- 下一步依赖某个 Job 时，用 `wait_job({job_id: "job-7"})` 等待。新输入打断等待时，`wait_yielded` 的 `incoming_source` 标明来源。若来自另一个 Job，`identity` 就是它的 ID。收到追问后的第一次等待可能返回当前状态 `wait_snapshot`。先看对方说了什么，再决定回复还是继续等待。
- `cancel_job({job_id: "job-7"})` 请求取消并等待清理。目标结束时，等待和取消工具都会返回完成回执，包含状态、已知耗时和可用的结果详情。

断开客户端连接后，Job 会继续运行。关闭 Session 则会取消它们（`on_session_close: "cancel"`）。停止请求说明了谁要求停止，还要单独核对实际结果，包括是否超时（`timed_out`）、退出码或信号。若清理尚未确认，重试前请先复核 Job 及其影响。[Job 生命周期与投递](../how-it-works/sessions.md#后台-job)

## 保留的工具输出

命令、下载、脚本、外部工具和较长的委派答复都可以在 Session 中保留输出，无需重复执行就能查看。读取时传入 `id`（如 `out_42`）或[保存的名称 `name`](#命名会话值)，两者选其一。Agent 必须拥有该输出或收到共享引用。每次搜索和读取都由宿主单独授权。

| 直接调用 | 起点和限制 |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | 匹配 UTF-8 原文，可限定只查 `stdout` 或 `stderr`。每次最多扫描 8 MiB 的新字节。`limit` 按匹配条数计，默认 32，最多 128。 |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | 从字节偏移 4,096 处开始读取。`limit` 按原始字节数计，默认 8 KiB，最多 32 KiB。 |

两者默认都从字节偏移 **0** 开始。搜索串长度为 1 到 4,096 个 UTF-8 字节。偏移按捕获顺序合并计算 stdout 和 stderr。每个匹配都带有 `stream`、`offset` 和不含末尾的 `end_offset`。同一条流的匹配可能跨过几段，中间穿插另一条流的内容。读回时按 `stream` 区分各个 `segments`。

**按返回的偏移续读。** 只要 `has_more` 为真，即使本页结果为空，也要把返回的 `output_id` 作为 `id`、`next_offset` 作为 `offset` 继续查询。直接读取还有 64 KiB 的 JSON 上限，实际返回的页可能比请求的短。查看命中内容时，从命中的 `offset` 开始读 `end_offset - offset` 个字节。范围太大就分几页读。每个读取者自行指定偏移，在界面上查看日志不会改变 Agent 的读取位置。

**核实输出是否完整。** 读取结果中的 `complete` 表示写入已经结束。若 `has_more` 和 `complete` 都为假，可稍后用同一 `next_offset` 获取新增内容。`capture_truncated` 表示配额不足导致部分字节丢失，`cleanup_incomplete` 表示管道清理超时。搜索结果的 `capture_complete` 说明原始捕获是否完整，与是否还有下一页无关。

按字节翻页可能把一个 UTF-8 字符拆到两页。脚本里读文本用 `out.line_records()` 或 `await out.text()`。要拼回原始字节，优先取每个片段的 `raw_bytes`，没有这个字段时取 `text` 的 UTF-8 字节。

`segments` 保留顺序、偏移和字节长度。显示文本会移除 ANSI 颜色码。Windows 还可以用宿主的 OEM 代码页解码完整文本行。`lossy_utf8` 标明是否出现字符替换。

## 命名会话值

普通输出可能[过期](../how-it-works/sessions.md#输出与清理)。给构建日志起个名字，重开 Session 后也能继续使用。

```js
save_value({name: "build_log", output_id: "out_42"})
read_output({name: "build_log", limit: 1024})
delegate({task: "找出构建中第一个失败点", values: ["build_log"]})
```

- 用 `output_id` 为已有输出命名，无需复制原始字节。也可用 `value` 保存最多 16 KiB 的 JSON 值。字符串按 UTF-8 原文保存。名称区分大小写，以 ASCII 字母开头，最多 64 个 ASCII 字母、数字、下划线或连字符。
- `list_values({prefix: "build"})` 按名称顺序返回 `values`，每页最多 32 项。把 `next_after` 作为 `after` 传入可继续翻页。重复保存同一来源不会产生变化。要更换名称对应的内容，传入 `replace: true`。
- 名称归各自的 Agent 所有。给 `delegate` 或 `send_message` 传入 `values`，一次最多能分享八份不同的输出。每项可以是准确名称或完整引用（`id`、`offset: 0` 和 `bytes`）。接收方用共享 ID 读取。之后发送方即使替换了同名内容，已投递的引用仍然指向原来的输出。

## JavaScript 组合工具

需要先计算、合并或筛选数据，再把结果交给模型时，用 `run_js`。QuickJS 把每次调用的 `code` 当作全新的异步函数体执行。可用标准 JavaScript 和顶层 `await`。要运行 Node.js 或项目脚本，用 `run_command` 调用已安装的解释器。QuickJS 没有 `import`、`require`、Node.js 全局对象或 `fetch` 等浏览器 API。

例如，统计文件里 `TODO` 出现的次数，同一行出现多次也逐个计数。在有 `README.md` 的工作区，把下面的代码复制到 `code` 即可。

```javascript
const path = "README.md";
const file = await tools.read_file({path, stream: true});
let count = 0;
for await (const line of file.lines()) {
  count += (line.match(/TODO/g) || []).length;
}
return {path, count};
```

要分析新命令的输出，只需运行一次程序。下面统计 Git 仓库中受跟踪的路径数，并保留输出引用供后续查看。

```javascript
const run = await tools.run_command({program: "git", args: ["ls-files"]});
const {exit_code, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) return {exit_code, capture_complete, output_ref};
let tracked = 0;
for await (const line of run.stdout.lines()) tracked++;
return {tracked, output_ref};
```

### 逐项检查结果

`tools.methods` 列出内置方法和参数。若有 `tools.tool_search`，可用它[查找外部工具](#查找和调用工具)。少量独立读取可以用 `Promise.all` 并发执行。有依赖时，先等待并检查上一步的结果。

内置工具直接返回业务字段，例如 `(await tools.read_file({path})).raw_text`。操作失败时抛出 `Error`，包含 `message`、`status` 和 `tool`。重试前先核对可能附带的 `commit_state`、`output_ref` 或 `data`。用 `Promise.allSettled` 收集部分成功的结果时，失败项的 `reason` 保留错误详情，序列化为 JSON 后也能查看。捕获异常不会抹去已记录的动作和日志。

- `await tools.find_files({pattern: "**/*.rs"})` 返回字符串数组 `paths`，没有匹配时为空数组。模型预览放不下的长路径可以在脚本里单独占一页。只要 `page.has_more` 为真，就用 `after: page.next_after` [显式翻页](#继续翻页)。每次调用都可能重新扫描已经变化的目录树。报告总数前还要单独检查 `scan_complete`。
- 读取文件只可作为本次脚本内[修改文件](#修改文件)的依据。要锁定版本，把快照的 `content_hash` 传给 `expected_version`。无需核对时省略该参数。显式传入 `expected_version: undefined` 会在派发前被拒绝。
- `await tools.run_command({program, args, cwd, timeout})` 会等到程序退出。只有 `program` 必填。把 `background` 和 `title` 放在外层 `run_js` 上。只要程序有整数退出码，即使非零，也会返回 `exit_code`、`duration_ms`、`capture_complete`、`output_ref`、`stdout` 和 `stderr`。调用被拒绝、启动失败、超时或取消时会抛出异常。查看错误中的 `status` 以及可能附带的 `program`、`termination`、`signal` 或 `output_ref`。
- 短暂延时可用 `await new Promise(r => setTimeout(r, 250))`，单位为毫秒。`clearTimeout(id)` 可取消计时器。脚本结束时会清理计时器。单纯等待计时器的时间计入 JavaScript 时间预算（默认 30 秒）。等待宿主操作的时间计入总时限，不占用这份 JavaScript 时间预算。要等待 Job，请在脚本外用 `wait_job`。

### 读取和返回大结果

**读取完整数据**时，用 `await` 调用 `.text()` 或 `.json()`，或用 `for await` 遍历 `.lines()`。前两种最多读取 1 MiB。逐行读取时，每行最多 128 KiB，包含行尾的 LF 或 CRLF，返回的字符串会去掉它们。

| 来源 | 示例 |
|---|---|
| 文件快照 | `const file = await tools.read_file({path})` 返回完整的 `raw_text`、`content_hash` 和上述三种方法。快照超限时会抛出异常，提示改用 `stream: true`。 |
| 大文件 | `const file = await tools.read_file({path, stream: true})` 提供上述三种方法，不暴露首块内容或哈希。省略 `start_line`、`limit`、`tail` 和 `reread`。每页都要授权。流式读取不能作为修改依据。 |
| [保留的输出](#保留的工具输出) | `const out = await tools.read_output({id})`，再用 `await out.text()`、`await out.json()` 或 `out.lines("stderr")`。三种方法都默认读取 `stdout`，下载正文和保存的值也在这条流中。 |
| 命令 | `await run.stdout.text()`、`await run.stdout.json()` 或 `run.stderr.lines()`。两条流都支持三种方法。读取未随命令直接返回的数据需要 `read_output`。 |

从头读取，不加过滤条件。如果数据有缺口、捕获不完整、解码有损，或流式读取时检测到文件已变动，这些方法会抛出异常。让错误直接显示，或交代缺了什么。只读了一部分时，不能把统计结果当作总数。

**按范围读取**时，文件指定 `start_line`、`limit` 或 `tail`，输出指定 `offset` 或 `limit`。返回的页没有 `.text()`、`.json()` 和 `.lines()`。**排查原始输出**时，用 `const out = await tools.read_output({id})`，也可以传 `{name}`。用 `for await` 遍历 `out.chunks()` 或 `out.line_records()`。

| `run_js` 中的写法 | 返回内容 |
|---|---|
| `await tools.read_file({path, start_line: 41, limit: 20})` | 本页的 `raw_text` 和整个文件的 `content_hash`，有后续行时还会返回 `next_start_line`。拿到哈希不代表读完了全文。`tail` 预览不返回哈希。 |
| `await tools.read_output({id, offset, limit})` | 一页字节数据，片段在 `segments` 中。脚本每页默认读取 65,536 字节，最多 80,000 字节。 |
| `out.chunks()` | 逐页读取原始片段，捕获不完整时也可查看。`complete` 表示写入已结束，还要单独检查 `capture_truncated` 和 `cleanup_incomplete`。 |
| `out.line_records()` | 两条流的行记录，含 `text`、`stream`、字节偏移和截断标记。传入 `"stdout"` 或 `"stderr"` 可只看一条流。 |
| `await tools.search_output({id, text})` | 查看 `matches`，按[字节偏移翻页](#保留的工具输出)。 |

尽量返回小段 JSON。`return run.stdout` 始终返回 `{stream, bytes, capture_complete, output_ref}`。要返回正文，用 `return await run.stdout.text()`。`stderr` 的用法相同。如果 JSON 超过内联上限（默认 16 KiB），或数组与对象的嵌套深度超过 122 层，kuku 会在配额足够时保存完整值并返回 `output_ref`。

`console.log`、`info`、`debug`、`warn` 和 `error` 共用一份限长日志。记录错误不会抛出异常。脚本返回 `undefined` 时，模型看到日志。其他返回值优先，包括 `null`。要同时展示结论和调试信息，可以返回 `{answer, notes}`。脚本 Job 运行期间，写出首条日志后可从 `list_jobs` 取得 `output_id`，作为 `id` 传给 `read_output`。Job 结束后，结构化结果里的 `console_output_ref` 指向已保存的日志。

脚本报错时，如果已经保存了控制台日志，错误旁会给出日志 ID。启用了 `read_output` 时可按 ID 读取。当前微任务执行完后，未处理的 Promise 拒绝会让脚本失败，异步定时器回调也一样。可以用 `await` 配合 `try/catch`、`.catch()` 或 `Promise.allSettled()` 处理错误。

要分批生成大段输出，先用 `const {id} = await tools.create_output({})` 创建草稿，每批 UTF-8 文本调用一次 `await tools.append_output({id, text})`，最后在同一次脚本调用中用 `const saved = await tools.finish_output({id})` 收尾。检查 `saved.capture_complete` 后再使用 `saved.output_ref`。要保留某些结果，可用 `tools.save_value` 和 `tools.list_values`，参数与[直接调用](#命名会话值)相同。

## Session 协作工具

### 询问用户

`ask_user` 会立即返回 `id`、`status: "pending"`、`required` 和操作提示。传入一个非空问题和一到四个非空选项，推荐项放在第一位，总长度须在输入字节上限内。用户也可以自由输入答案。

```json
{"question":"报表用哪个时区？","options":["当地时间","UTC"],"required":true}
```

缺少答复就无法交付时，将 `required` 设为 `true`。允许交付后再答时，设为 `false`。等待期间可以继续做不依赖答案的事。任何选项都不会被自动选中。[等待与回复](../how-it-works/sessions.md#等待与回复)

### 委派任务或补充信息

```js
delegate({name: "reviewer", title: "Windows 启动器", task: "检查启动器在 Windows 上如何查找程序"})
send_message({to: "reviewer", message: "也要考虑 Windows 10"})
delegate({to: "reviewer", task: "复核修复结果"})
```

- **新建 Agent。** 省略 `to`。接收方有独立上下文，请用 `task` 和 `values` 提供目标、限制和相关材料。省略 `name` 时自动分配地址。若重名，调用会失败，已有 Agent 不会收到任务。
- **继续委派。** `to` 填返回的地址，只能另传 `task` 和可选的 `values`。省略 `title` 和其他创建选项。接收方在新 Turn 中沿用自己的上下文和设置。
- **单向通知。** `send_message` 返回投递回执，默认唤醒可运行的空闲接收方。`wake: false` 只把消息排到后续 Turn。需要回复时用 `delegate`。

`list_agents({})` 按地址顺序列出 Agent，每页最多 32 项。除 `status` 外，有标题时显示 `title`，有当前委派时显示 `assignment` 和任务摘录 `assignment_task`。委派回执包含接收方的状态、地址、请求 ID 以及刚投递的任务摘录 `task_preview`。此时接收方可能还在处理上一次委派。请按请求 ID 核对答复，Agent 空闲时刚完成的也可能是别的任务。

即使设置了 `tools: []`，接收方也能正常回答。[对应的结果](../how-it-works/sessions.md#委派的工作)会自动送达。需要等待时，Agent 可以简短说明进度，不再调用工具。`wait_job` 只接受 Job ID。较长的回答会提供预览，连同提示在内的上限取 `max_preview_bytes` 和 `max_input_bytes` 中较小的值，默认为 8 KiB。用附带的 ID 调用 `read_output` 查看其余部分。若无法获取全文，提示中也会说明。

### 新建 Agent 时的选项

| 选项 | 作用 |
|---|---|
| `title` | 可选的显示标题。用用户的语言概括主题，方便后续继续使用。[标题限制](sdk.md#操作) |
| `name`、`instructions`、`workspace` | 指定地址、长期指令和工作目录。目录默认为 Session 工作区。 |
| `preset`、`tools` | 省略 `tools` 时使用预设的工具列表，未指定预设时使用全部可用工具。 |
| `connection`、`model` | 同时指定连接和精确的模型 ID，或都省略以使用预设或 Session 默认值。创建时会校验选择。 |
| `reasoning_effort`、`service_tier` | 分别选择支持的思考等级和服务档位。仅在用户明确要求时设置服务档位。 |

`list_models({})` 读取当前配置，不访问供应商，也不会改动默认值。用 `offset` 和 `limit` 翻页，核对连接、模型 ID、思考选项、服务档位、声明的模态和实际图像输入能力。若某条配置过长而无法显示，可用 `kuku config models` 查看。委派回执会显示已知的模型选择和 `view_image` 可用性。结构化详情包含 `event_id`、`workspace` 及可用的 `effective_tools` 和模态信息。

## 查询会话历史

`query_session` 可查找早先的 [Session 事件](events.md)，包括上下文压缩时已汇总的工作。例如，`query_session({conversation: "reviewer", kind: "tool.result", limit: 5})` 查找该 Agent 最近五条工具结果。

- `search` 按文本搜索，不区分大小写。`kind` 指定事件类型。Skill 目录记录默认隐藏，指定 `"context.skills"` 即可查看。
- 要看更早的记录，把 `next_before` 传给 `before`，不含边界事件。`after` 只选择 ID 大于指定值的事件。`from_turn` 和 `to_turn` 从最近一轮 `0` 开始倒数，包含两端。`skip_rolled_back` 默认为 `true`。
- `limit` 默认为 20。优先保留最近的匹配结果，返回的 `events` 按 ID 升序排列。即使 `has_more` 为假，也要检查 `scan_complete` 和 `scan_limit` 判断有无遗漏。标记为 `abbreviated` 的事件保留 ID、类型和可用的 Turn 与工具调用标识。

## `update_memory`

宿主为 `main` 启用写入后，就能直接调用这个工具，每次修改一条 [Memory](../how-it-works/memory.md)。`text` 是不带 Markdown 列表标记的单行条目。下面两种依据必须且只能提供一种。

| 依据 | 适用场景 |
|---|---|
| `quote` | 当前 Turn 已接纳的用户输入或已记录答复中的原话。`scope` 默认为 `project`，只有用户明确要求跨项目生效时才用 `global`。 |
| `source` | 本轮用 `read_file` 核实过的项目相对路径。若同一工作区中受委派 Agent 的结果已被本轮接纳，也可以采用它的读取记录。文件版本必须仍与读取时一致。 |

`heading` 指定不带 Markdown 标记的小节标题。替换时，把之前看到的、可唯一定位条目的准确原文填入 `before`。删除时要传 `before`、用户的直接原话 `quote` 和显式的 `text: null`。修改手写条目需要用户明确提出。

设为 `suggest: true` 可提交建议供审阅。[策略](../how-it-works/permissions.md#memory)也可能要求先审阅。用 `structured.status` 区分 `saved`、`suggested` 和 `unchanged`。保存和提交建议还会返回 `id`、`scope`、`before` 和 `text`。

## 看懂工具结果

在同一 Agent 的 Turn 内，用 `tool_call_id` 把 [`tool.result` 记录](events.md#记录类型)和工具调用关联起来。被拒绝的调用仍有结果，但不会执行。Job 句柄就是原调用的结果，最终执行结果会另行送达。

| 字段 | 含义 |
|---|---|
| `status` | `ok`、`error`、`blocked` 或 `cancelled` |
| `summary` | 简短的结果说明 |
| `model_content` | 应用批次总量限制前的工具文本 |
| `truncated` | 结果是否缩短，或命令输出是否未能完整保留 |
| `structured` | 可选详情，例如退出码、输出引用或文件错误的 `reason_code` |

同一批结果进入模型时共用一份预算。结果缩短后仍能识别对应的调用和执行结果。要核对省略的细节，可以缩小文件读取范围，或通过输出 ID 读取原文。重试或重开时保留模型已看到的内容。
