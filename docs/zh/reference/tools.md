# 工具

你可以直接对 kuku 说“跑一遍测试，给我看第一个失败的用例”。Agent 可以运行命令，在保存的日志里搜索，再只读出失败的那条断言。你也可以点名让它使用某个工具，或在 [Agent 预设](agent-format.md)里指定可用工具。

| 要做什么 | 选哪个工具 |
|---|---|
| [找文件或定位代码](#notes-by-tool) | `find_files` 按名称查找，`search_text` 用正则表达式搜索文件内容，`read_file` 读取指定行。 |
| [改文件](#修改文件) | `edit_file` 替换指定原文，`write_file` 写入整个文件，`remove_file` 删除单个文件。 |
| [运行程序](#运行本机程序)或[批量处理](#javascript-组合工具) | `run_command` 运行一个程序，`run_js` 组合多次调用并计算结果。两者都可能返回 [Job](#session-job)。 |
| [查看大段输出](#保留的工具输出) | `search_output` 查找原文，`read_output` 读取命中的字节范围，`save_value` [保存引用](#命名会话值)供后续使用。 |
| [请人帮忙](#session-协作工具) | 需要用户做决定用 `ask_user`，需要其他 Agent 交付结果用 `delegate`，只想补充信息用 `send_message`。 |
| 回顾或记住信息 | `query_session` 查询[当前 Session 的历史](#查询会话历史)。`update_memory` 记录[长期要求或项目经验](#update_memory)。 |

`read_file({path: "README.md"})` 这样的示例展示的是工具名和参数。在脚本中，相应的写法是 `await tools.read_file({path: "README.md"})`。

## 内置工具

显式指定的 `tools` 列表会替换预设列表。使用 `tools: []` 时，Agent 仍能直接回答并交付委派结果。[CLI 参数](cli.md#kuku-run)也能限制工具范围。`--no-agents` 禁用 `delegate`、`send_message` 和 `list_agents`，仍可选择 `ask_user`。`--no-skills` 禁用 Skill 加载和三个 Skill 工具。显式选择被这些参数禁用的工具会导致校验失败。

| 工具 | 必填参数 | 可选参数 | 风险类别 |
|---|---|---|---|
| `find_files` | — | `path`、`pattern`、`max_depth` | `read` |
| `search_text` | `pattern` | `path`、`include`、`view`、`offset`、`limit`、`context` | `read` |
| `read_file` | `path` | `offset`、`limit`、`tail` | `read` |
| `stat_file` | `path` | `version` | `read` |
| `view_image` | `path` | — | `read` |
| `edit_file` | `path`、`old_text`、`new_text` | `replace_all`、`expected_version`、`brief` | `edit` |
| `write_file` | `path`、`content` | `expected_version`、`brief` | `edit` |
| `remove_file` | `path` | `expected_version`、`brief` | `edit` |
| `run_command` | `program` | `args`、`cwd`、`background`、`timeout`、`title` | `command` |
| `run_js` | `code` | `background`、`timeout`、`title` | `execute` |
| `list_jobs` | — | `before` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text`，另选 `id` 或 `name` | `stream`、`offset`、`limit` | `read` |
| `read_output` | `id` 或 `name` | `offset`、`limit`、`search` | `read` |
| `save_value` | `name`，另选 `output_id` 或 `value` | `replace` | `session` |
| `list_values` | — | `prefix`、`after`、`limit` | `read` |
| `ask_user` | `question`、`options`、`if_unanswered` | — | `session` |
| `delegate` | `task` | `to`、`values`、[创建选项](#新建-agent-时的选项) | `session` |
| `send_message` | `to`、`message` | `wake`、`values` | `session` |
| `list_agents` | — | — | `session` |
| `list_models` | — | — | `read` |
| `list_skills` | — | `offset`、`limit` | `read` |
| `search_skills` | `query` | `offset`、`limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`、`kind`、`conversation`、`after`、`from_turn`、`to_turn`、`limit`、`skip_rolled_back` | `read` |
| `update_memory` | `text`，另选 `quote` 或 `source` | `before`、`scope`、`heading`、`suggest` | `session` |

### 哪些操作需要审批

风险类别说明工具的用途，具体能否执行由[权限](../how-it-works/permissions.md)决定。例如，`list_jobs` 和 `cancel_job` 都属于 `session`，但只有前者是只读操作。

- **全开放**模式允许执行符合宿主策略和内置保护规则的操作。**询问**模式要求对非只读操作逐项审批，包括写文件、执行命令和委派。**只读**模式会阻止这些操作。
- 宿主在任何模式下都可以拒绝操作或要求审批。在 TUI 中按 `F2` [查看审批请求](../how-it-works/permissions.md#审批一次操作)，核对 Agent、目录和最终参数。回答 `ask_user` 不能批准操作。
- 宿主会检查 `run_js` 本身和它发起的每项操作。权限模式逐项生效，因此脚本可以先读文件，到写入时再暂停等候审批。后续操作失败或你中途停止脚本时，已经完成的写入仍然保留。

## Notes By Tool

### 查找和读取文件

相对路径从 Agent 的工作区算起。例如，要找某个设置及其附近的代码，可以先用 `search_text({pattern: "timeout_ms", include: "**/*.rs"})` 搜索，再根据返回的路径和行号读取文件，如 `read_file({path: "src/config.rs", offset: 40, limit: 20})`。

| 工具 | 如何缩小范围 |
|---|---|
| `find_files` | 省略 `pattern` 时列出直接子项。传入 `"docs/**/*.md"` 这样的 glob 通配模式时递归搜索。`max_depth: 0` 只看直接子项，`1` 再深入一层。目录以 `/` 结尾。扫描会跳过常见的构建和依赖目录。 |
| `search_text` | `path` 可指定文件或目录。默认的 `view: "lines"` 显示路径、行号和摘录，`context` 指定前后各附带几行，空间不足时优先显示命中行。`"files"` 只列路径，`"count"` 按文件统计本页命中数。 |
| `read_file` | `offset` 是从 **1** 开始的行号，`limit` 限制行数。看日志时可用 `tail: 20` 预览末尾 20 行，不带行号或版本。使用 `tail` 时只需另传 `path`，不能同时指定范围。 |
| `stat_file` | 检查路径是否存在、可用的大小和类型（`file`、`directory`、`other` 或 `missing`）。加上 `version: true` 可以获取普通文件的 SHA-256 `content_hash`，无需返回文件内容。 |

**搜索翻页。** `search_text` 的 `offset` 表示跳过多少个命中行，从 **0** 开始。默认每页最多 100 条，预览上限为 8 KiB。继续搜索时传入 `next_offset`。列目录或搜索返回 `scan_complete: false` 时，计数或空结果只反映已检查的部分，请缩小路径或通配范围后再判断。文本搜索跳过无效 UTF-8 文件。若有文件无法读取或核验，`unchecked_file` 可给出一个例子。

**文件翻页。** 带行号的读取默认每页 32 KiB，包含行号和续读提示。按提示给出的行号继续读取。同一版本的各页无遗漏地覆盖了全文，就算完整读取。过长的行若只显示了开头，该行仍算未读完。`tail` 预览不能作为后续修改文件的依据。

### 修改文件

| 目的 | 操作条件 |
|---|---|
| 只替换一处 | `old_text` 在当前文件中只出现一次时，`edit_file` 可以直接替换。若原文重复，可多提供一些上下文，或先读取能在当前版本中唯一定位目标的范围。 |
| 替换全部匹配 | `edit_file` 使用 `replace_all: true` 时，Agent 必须完整读过当前版本，或曾自行写入这个完整版本且写入已确认。 |
| 新建或覆盖 | `write_file` 新建文件时会在工作区内补齐缺失的父目录。覆盖已有文件的条件与 `replace_all` 相同。只做过局部修改还不够。 |
| 删除普通文件 | 提供 `expected_version`，或先完整读取当前版本。对于二进制文件，用 `stat_file({path, version: true})` 获取并传入 `content_hash`。末级路径为符号链接时会拒绝删除。 |

例如，`edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` 会保留文件其他部分的改动。若文件任何位置发生变化都应停止修改，就把之前读取或确认写入时得到的版本传给 `expected_version`。可以使用返回的 `sha256:` 版本串或完整的 64 位十六进制摘要。编辑和覆盖时，这项附加检查不能代替上表的要求。

kuku 会在写入时再次校验版本。在 CRLF 文件中用 LF 文本匹配和替换时，会保留 CRLF 换行风格。`brief` 用于显示改动说明。编辑成功后会显示变更预览或首个变更行号。

查看[结果](#tool-result-envelope)中的 `structured.reason_code`。遇到 `snapshot_required` 或 `full_snapshot_required` 时，补读缺失的内容。遇到 `snapshot_stale` 或 `old_text_not_visible` 时，重新读取当前文件并核对要修改的位置。编辑超出[资源限额](sdk.md#限额与用量)时，会在改动文件前返回 `resource_limit`。

### 图片、下载和 Skill

- `view_image` 用普通文件读取权限打开工作区内的 PNG 或 JPEG，原图最大 32 MiB、33,554,432 像素。1 MiB 以内直接使用原图。更大的图片会生成不超过 1 MiB 的预览，保留透明背景，结果会标出原图和预览的尺寸。原文件不变，会话只保存用于查看的那一份。用 `structured.preview` 判断是否生成了预览。`structured.source` 和 `structured.view` 分别给出原图和查看版本的宽、高、字节数及 MIME 类型。模型须支持图像输入，路由也须能接收工具图片（Chat Completions、Messages 或 DeepSeek Responses）。有些路由只能接收用户附件。每次请求先放入附件，再按从新到旧的顺序选取最多四张不同的工具图片，受剩余字节数限制。如果只收到文件信息，Agent 就无法判断画面内容。
- `fetch_url` 接受不含用户名和密码、最长 8,192 字节的 HTTP(S) 网址。用 `structured.status` 检查 HTTP 状态码，包括错误响应。把 `structured.output_ref.id` 传给 [`read_output`](#保留的工具输出) 读取正文。正文既不能超过 50 MiB，也要符合可用的[输出配额](sdk.md#限额与用量)（默认每份输出 8 MiB，包含存储开销）。取消后丢弃未完成的下载。
- `list_skills` 浏览当前 Turn 的 Skill 目录，启用包发现后也包括[包内的 Skill](package-format.md)。`search_skills` 搜索名称、描述、标题和正文。`offset` 表示跳过的条目数，从零开始。列目录时 `limit` 默认 20、最多 50，搜索时默认 10、最多 25。`use_skill` 加载说明并给出目录，若同一版本已加载则只返回确认。读取 [Skill 资料](skill-format.md#skill-资料)仍需要相应的文件工具和权限。

## 运行本机程序

`run_command` 直接启动 `program`。`args` 数组中每个字符串都是一个独立参数，即使含有空格、引号或 shell 特殊字符，也会原样传给程序。没有参数时可省略 `args`。程序从标准输入立即读到 EOF。

```json
{"program":"git","args":["status","--short"],"title":"检查本地改动"}
```

- `cwd` 默认为 Agent 的工作区，也可指定绝对路径或工作区相对路径。在任何平台上，执行相对 `cwd` 的程序都用 `./` 开头。只给程序名时，服务通过自己的 `PATH` 查找。若本地服务尚未读到新的 `PATH`，可在它空闲时从更新后的环境运行 `kuku server restart`。
- 需要 shell 语法或运行脚本时，显式指定解释器，例如 `{"program":"sh","args":["./verify.sh"]}`。Windows 批处理文件也需要解释器，例如 `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`。
- **检查 `termination`、`exit_code` 和 `capture_complete`。** 即便工具状态为 `ok`，程序退出码也可能非零。shell 返回自身的退出码，组合多项检查时要保留各项失败状态。仅凭 stderr 有输出无法断定命令失败。

Agent 有 `read_output` 时，超过 2 KiB 或 40 行的命令输出会以预览和输出 ID 的形式返回。预览默认最多 8 KiB，包含输出引用。预览被截短时，原始输出仍可能完整。

kuku 能从识别出的 Cargo 和 pytest 报告中挑出诊断和失败用例，也能汇总纯文本 `tsc`、`go test`、`node --test` 的 spec 报告，以及 Git 短格式或 porcelain v1 状态。`output_summary` 标出摘要依据的输出流和字节范围。其他格式会给出预览，可能包含示例行或 JSON 字段。命令失败且长输出保留完整时，通用预览会显示 stderr 末尾，若为空则显示 stdout 末尾。可以直接[读回相关范围](#保留的工具输出)，无需重跑命令。

## Session Job

顶层 `run_command` 或 `run_js` 可能直接返回执行结果，也可能返回 **Job 句柄**。可用简短的 `title`（最多 80 个字符）标明用途，方便稍后辨认。

| 设置 | 作用 |
|---|---|
| 默认 | 程序或脚本启动后，kuku 默认最多等 10 秒获取直接结果。收到新输入时可能提前返回句柄。 |
| `background: true` | 将这段等待缩短为 1 秒。很快结束的命令仍会直接返回结果。 |
| `timeout` | 从排队等候启动开始计算的总时限，单位为秒，取正整数。默认 300 秒，受宿主上限约束（默认 3,600 秒）。[宿主](sdk.md#工作区执行)还可以单独限制每个进程的运行时间。 |

当 `structured.kind` 为 `"job"` 时，记下 `job_id`。句柄会记录原有时限 `timeout_ms`，也可能带有可用于查看进度的 `output_id`。Agent 可以继续做其他事。即使发起调用的 Turn 已经结束，kuku 也会自动投递结果。

- `list_jobs({})` 从新到旧列出当前 Agent 的 Job，每页最多 25 条。把 `next_before` 作为 `before` 传入可查看更早的记录。
- 下一步依赖某个 Job 时，用 `wait_job({job_id: "job-7"})` 等待。新消息或另一个 Job 的结果可能使等待提前返回 `wait_yielded`。若用户的追问还需要回复，第一次等待尚未结束的 Job 时可能返回 `wait_snapshot`。先查看目标状态并回复，必要时再继续等待。
- `cancel_job({job_id: "job-7"})` 请求取消并等待清理。目标结束时，等待和取消工具都会返回完成回执，包含状态、已知耗时和可用的结果详情。

断开客户端连接后，Job 会继续运行。关闭 Session 则会取消它们（`on_session_close: "cancel"`）。停止请求说明了谁要求停止，还要单独核对实际结果，包括是否超时（`timed_out`）、退出码或信号。若清理尚未确认，重试前请先复核 Job 及其影响。[Job 生命周期与投递](../how-it-works/sessions.md#后台-job)

## 保留的工具输出

命令、下载、脚本和较长的委派答复都可以在 Session 中保留完整结果。读取时从输出 ID（如 `out_42`）和当前 Agent [保存的名称](#命名会话值)中选择一种，`id` 与 `name` 必须二选一。Agent 必须拥有该输出或收到共享引用。每次搜索和读取都由宿主单独授权。

| 直接调用 | 起点和限制 |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | 匹配 UTF-8 原文，可限定只查 `stdout` 或 `stderr`。每次最多扫描 8 MiB 的新字节。`limit` 按匹配条数计，默认 32，最多 128。 |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | 从字节偏移 4,096 处开始读取。`limit` 按原始字节数计，默认 8 KiB，最多 32 KiB。可用 `search` 按原文过滤本页，搜索串长度须在 `limit` 以内。 |

两者默认都从字节偏移 **0** 开始。搜索串长度为 1 到 4,096 个 UTF-8 字节。偏移按捕获顺序合并计算 stdout 和 stderr。每个匹配都带有 `stream`、`offset` 和不含末尾的 `end_offset`。同一条流的匹配可能跨过几段，中间穿插另一条流的内容。读回时按 `stream` 区分各个 `segments`。

**按返回的偏移续读。** 只要 `has_more` 为真，即使本页结果为空，也要把返回的 `output_id` 作为 `id`、`next_offset` 作为 `offset` 继续查询。过滤后的相邻页可能重叠。直接读取还有 64 KiB 的 JSON 上限，实际返回的页可能比请求的短。如果过滤结果无法放入一页，请缩短搜索串。每个读取者自行指定偏移，在界面上查看日志不会改变 Agent 的读取位置。

**核实输出是否完整。** 读取结果中的 `complete` 表示写入已经结束。若 `has_more` 和 `complete` 都为假，可稍后用同一 `next_offset` 获取新增内容。`capture_truncated` 表示配额不足导致部分字节丢失，`cleanup_incomplete` 表示管道清理超时。搜索结果的 `capture_complete` 说明原始捕获是否完整，与是否还有下一页无关。

`segments` 保留顺序、偏移和字节长度。显示文本会移除 ANSI 颜色码。Windows 还可以用宿主的 OEM 代码页解码完整文本行。`lossy_utf8` 标明是否出现字符替换，`filtered` 标明是否经过过滤。显示文本与原始字节不同时，用 `raw_bytes` 获取原文，否则取 `text` 的 UTF-8 字节即可。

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

单个操作直接调用对应工具即可。要批量重复操作，或先把大段结果汇总后再交给模型，可以用 `run_js`。每次调用都把 `code` 当作全新的异步函数体执行。`tools.methods` 列出可用的宿主方法及参数。脚本支持顶层 `await` 和标准 JavaScript 内置对象。脚本中没有 `import`、`require`、Node.js 全局对象或 `fetch` 等浏览器 API。运行项目脚本时，用 `run_command` 调用已安装的解释器。

例如，下面的脚本在 `run_js` 中使用 `run_command` 和 `read_output`，分别统计两个目录里受 Git 跟踪的文件数，无需把文件清单放进对话。

```javascript
const rows = [];
for (const path of ["crates", "docs"]) {
  const run = await tools.run_command({program: "git", args: ["ls-files", "--", path]});
  const {exit_code, capture_complete, output_ref} = run;
  if (exit_code !== 0 || !capture_complete) {
    rows.push({path, exit_code, capture_complete, output_ref});
    continue;
  }
  let tracked = 0;
  for await (const line of run.stdout.lines()) {
    if (line) tracked++;
  }
  rows.push({path, tracked, output_ref});
}
return rows;
```

### 逐项检查结果

大多数方法返回 `{status, result, truncated}`。`status` 为 `"ok"` 时使用 `result`，失败时查看 `error`。把一页内容当作完整结果前先确认 `truncated`。即使脚本后来报错，先前已获批并完成的写入仍会保留。根据错误行列号、命令结果、文件改动和输出引用，只继续未完成的部分。

- `tools.read_file({path})` 返回 `result.raw_text`、`content_hash` 和从 `start_byte` 到 `end_byte` 的左闭右开字节范围。脚本可以编辑已经读过的原文，也能在同一次调用里继续修改自己已确认完整写入的版本。[文件修改条件](#修改文件)仍然适用。
- `await tools.run_command({program, args, cwd, timeout})` 会等到程序退出。只有 `program` 必填。把 `background` 和 `title` 放在外层 `run_js` 上。只要程序有整数退出码，即使非零，也会返回 `exit_code`、`duration_ms`、`capture_complete`、`output_ref`、`stdout` 和 `stderr`。调用被拒绝、启动失败、超时或取消时会抛出异常。查看错误中的 `status` 以及可能附带的 `program`、`termination`、`signal` 或 `output_ref`。
- 短暂延时可用 `await new Promise(r => setTimeout(r, 250))`，单位为毫秒。`clearTimeout(id)` 可取消计时器。脚本结束时会清理计时器。单纯等待计时器的时间计入 JavaScript 时间预算（默认 30 秒）。等待宿主操作的时间计入总时限，不占用这份 JavaScript 时间预算。要等待 Job，请在脚本外用 `wait_job`。

### 读取和返回大结果

| `run_js` 中的写法 | 用途 |
|---|---|
| `await run.stdout.text()` 或 `await run.stdout.json()` | 读取最多 1 MiB 的完整无损文本，或将其解析为 JSON。两条输出流都支持这些方法。 |
| `run.stderr.lines()` | 用 `for await` 逐行取字符串，去掉 LF 或 CRLF。每行最多 128 KiB。和 `.text()` 一样，遇到不完整或有损解码的输出会报错。 |
| `await tools.output_text({id})` | 读取一条完整的保留流，最多 1 MiB。`stream` 默认为 `stdout`，下载正文和保存的值也在这条流中。 |
| `tools.output_lines({id, stream, offset, limit})` | 逐行读取，附带流标识、字节偏移和完整性标记。省略 `stream` 时读取两条流。只接受未过滤的页。 |
| `tools.output_chunks({id, offset, limit, search})` | 逐页读取原始片段，适合查看不完整的输出或原始字节。脚本读取器每次默认扫描 65,536 字节，最多 80,000 字节。 |

选用 `read_output` 后，脚本可以使用三个 `tools.output_*` 辅助方法和 `tools.search_output`。这些方法都能用 `name` 代替 `id`。处理 JSON 时可以用 `JSON.parse(await tools.output_text({id}))`。迭代器会一直使用第一次解析得到的 ID。调用 `await tools.search_output({id, text})` 后，先检查 `status` 再读取 `result.matches`。

尽量返回小段 JSON。直接返回输出流时，只有完整空流或命令回执里已包含的完整无损文本会转成字符串。其他情况返回 `{stream, bytes, capture_complete, output_ref}`。JSON 超过内联上限（默认 16 KiB）且配额足够时，kuku 会保存完整值并返回 `output_ref`。脚本没有返回值时，使用 `console.log` 的限长文本。显式返回 `null` 也会优先采用返回值。脚本 Job 运行期间即可读取已写出的控制台日志，结果中包含 `console_output_ref`。

要分批生成大段输出，先从 `await tools.create_output({})` 取得 `result.id`，每批 UTF-8 文本调用一次 `await tools.append_output({id, text})`，最后用 `await tools.finish_output({id})` 收尾。检查每步状态及最终的 `result.capture_complete`，再使用 `result.output_ref`。草稿必须在同一次脚本调用内完成。要保留某些结果，可用 `tools.save_value` 和 `tools.list_values`，参数与[直接调用](#命名会话值)相同。

## Session 协作工具

### 询问用户

`ask_user` 会立即返回 `id`、`status: "pending"`、`if_unanswered`、`deadline_ms` 和操作提示。传入一个非空问题和一到四个非空选项，推荐项放在第一位，总长度须在输入字节上限内。用户也可以自由输入答案。

```json
{"question":"报表用哪个时区？","options":["当地时间","UTC"],"if_unanswered":"wait"}
```

必须等用户回答时选 `wait`。若允许在答复窗口结束后采用第一个选项，选 `use_first`。窗口初始为 30 秒，可延长一次。没有答复也能完成任务时选 `skip`。等待期间可以继续做不依赖答案的事。[等待与回复](../how-it-works/sessions.md#等待与回复)

### 委派任务或补充信息

```js
delegate({name: "reviewer", task: "检查启动器在 Windows 上如何查找程序"})
send_message({to: "reviewer", message: "也要考虑 Windows 10"})
delegate({to: "reviewer", task: "复核修复结果"})
```

- **新建 Agent。** 省略 `to`。接收方有独立上下文，请用 `task` 和 `values` 提供目标、限制和相关材料。省略 `name` 时自动分配地址。若重名，调用会失败，已有 Agent 不会收到任务。
- **继续委派。** 用 `list_agents()` 查看地址和状态。指定 `to` 时，只能另传 `task` 和可选的 `values`。接收方在新 Turn 中沿用自己的上下文和设置。
- **单向通知。** `send_message` 返回投递回执，默认唤醒可运行的空闲接收方。`wake: false` 只把消息排到后续 Turn。需要回复时用 `delegate`。

委派回执给出接收方和请求 ID。即使设置了 `tools: []`，接收方也能正常回答。[对应的结果](../how-it-works/sessions.md#委派的工作)会自动送达。需要等待时，Agent 可以简短说明进度，不再调用工具。`wait_job` 只接受 Job ID。较长的回答会提供预览，连同提示在内的上限取 `max_preview_bytes` 和 `max_input_bytes` 中较小的值，默认为 8 KiB。用附带的 ID 调用 `read_output` 查看其余部分。若无法获取全文，提示中也会说明。

### 新建 Agent 时的选项

| 选项 | 作用 |
|---|---|
| `name`、`instructions`、`workspace` | 指定地址、长期指令和工作目录。目录默认为 Session 工作区。 |
| `preset`、`tools` | 省略 `tools` 时使用预设的工具列表，未指定预设时使用全部可用工具。 |
| `connection`、`model` | 同时指定连接和精确的模型 ID，或都省略以使用预设或 Session 默认值。创建时会校验选择。 |
| `reasoning_effort`、`service_tier` | 分别选择支持的思考等级和服务档位。仅在用户明确要求时设置服务档位。 |

`list_models()` 无需参数。它读取当前配置，不访问供应商，也不会改动默认值。可以核对连接、模型 ID、思考选项、服务档位、声明的模态和实际图像输入能力。若目录太长而省略了部分条目，用 `kuku config models` 查看。委派回执会显示已知的模型选择和 `view_image` 可用性。结构化详情包含 `event_id`、`workspace` 及可用的 `effective_tools` 和模态信息。

## 查询会话历史

`query_session` 可查找早先的 [Session 事件](events.md)，包括上下文压缩时已汇总的工作。例如，`query_session({conversation: "reviewer", kind: "tool.result", limit: 5})` 查找该 Agent 最近五条工具结果。

- `search` 按文本搜索，不区分大小写。`kind` 指定事件类型。Skill 目录记录默认隐藏，指定 `"context.skills"` 即可查看。
- `after` 只选择 ID 大于指定值的事件。`from_turn` 和 `to_turn` 从最近一轮 `0` 开始倒数，包含两端。`skip_rolled_back` 默认为 `true`。
- `limit` 默认为 20。优先保留最近的匹配结果，返回的 `events` 按 ID 升序排列。查看 `omitted_events`、`scan_complete` 和 `scan_limit` 判断有无遗漏。标记为 `abbreviated` 的事件保留 ID、类型和可用的 Turn 与工具调用标识。

## `update_memory`

宿主为 `main` 启用写入后，就能直接调用这个工具，每次修改一条 [Memory](../how-it-works/memory.md)。`text` 是不带 Markdown 列表标记的单行条目。下面两种依据必须且只能提供一种。

| 依据 | 适用场景 |
|---|---|
| `quote` | 当前 Turn 已接纳的用户输入或已记录答复中的原话。`scope` 默认为 `project`，只有用户明确要求跨项目生效时才用 `global`。 |
| `source` | 本轮用 `read_file` 核实过的项目相对路径。若同一工作区中受委派 Agent 的结果已被本轮接纳，也可以采用它的读取记录。文件版本必须仍与读取时一致。 |

`heading` 指定不带 Markdown 标记的小节标题。替换时，把之前看到的、可唯一定位条目的准确原文填入 `before`。删除时要传 `before`、用户的直接原话 `quote` 和显式的 `text: null`。修改手写条目需要用户明确提出。

设为 `suggest: true` 可提交建议供审阅。[策略](../how-it-works/permissions.md#memory)也可能要求先审阅。用 `structured.status` 区分 `saved`、`suggested` 和 `unchanged`。保存和提交建议还会返回 `id`、`scope`、`before` 和 `text`。

## Tool Result Envelope

在同一 Agent 的 Turn 内，用 `tool_call_id` 把 [`tool.result` 记录](events.md#记录类型)和工具调用关联起来。被拒绝的调用仍有结果，但不会执行。Job 句柄就是原调用的结果，最终执行结果会另行送达。

| 字段 | 含义 |
|---|---|
| `status` | `ok`、`error`、`blocked` 或 `cancelled` |
| `summary` | 简短的结果说明 |
| `model_content` | 下一步模型看到的内容 |
| `truncated` | 结果是否缩短，或命令输出是否未能完整保留 |
| `structured` | 可选详情，例如退出码、输出引用或文件错误的 `reason_code` |

同一批次里的独立文件读取可以并发。排在文件修改之后的读取会等到该修改完成。其他 Agent 和外部程序仍可能修改共享文件。要发现其间的变化，请传入 `expected_version`。
