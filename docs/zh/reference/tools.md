# Tools

本页描述 CLI 和 server 使用的公开 Session 默认工具面。Preset 或显式工具选择可以缩小范围。

## Built-In Tools

| Tool | Required args | Optional args | Risk |
|---|---|---|---|
| `find_files` | none | `path`, `pattern`, `max_depth` | `read` |
| `read_file` | `path` | `offset`, `limit`, `tail` | `read` |
| `view_image` | `path` | 无 | `read` |
| `stat_file` | `path` | `version` | `read` |
| `read_output` | `id` 或 `name` | `offset`, `limit`, `search` | `read` |
| `search_output` | `text` and either `id` or `name` | `stream`, `offset`, `limit` | `read` |
| `search_text` | `pattern` | `path`, `include`, `view`, `offset`, `limit`, `context` | `read` |
| `list_models` | 无 | 无 | `read` |
| `fetch_url` | `url` | none | `read` |
| `query_session` | none | `search`, `kind`, `conversation`, `after`, `from_turn`, `to_turn`, `limit`, `skip_rolled_back` | `read` |
| `edit_file` | `path`, `old_text`, `new_text` | `replace_all`, `expected_version`, `brief` | `edit` |
| `write_file` | `path`, `content` | `expected_version`, `brief` | `edit` |
| `remove_file` | `path` | `expected_version`, `brief` | `edit` |
| `update_memory` | `text`，再选 `quote` 或 `source` | `before`、`scope`、`heading`、`suggest` | `session` |
| `run_command` | `program` | `args`、`cwd`、`background`、`timeout`、`title` | `command` |
| `run_js` | `code` | `background`、`timeout`、`title` | `execute` |
| `list_jobs` | 无 | `before` | `session` |
| `wait_job` | `job_id` | 无 | `session` |
| `cancel_job` | `job_id` | 无 | `session` |
| `save_value` | `name`，再选 `output_id` 或 `value` | `replace` | `session` |
| `list_values` | 无 | `prefix`、`after`、`limit` | `read` |

工具指引按 Agent 实际可用的能力组装。只回复的 Agent 不加载工具流程。协作指引跟随可用工具。编辑和写入中的 `brief` 是可选的显示标签。

内置 Chat Completions、Messages 和 DeepSeek Responses 路由在所选模型声明支持图像输入时，提供 `view_image` 和用户图片附件。该工具读取工作区中最大 1 MiB 的 PNG 或 JPEG，沿用文件读取的路径授权。模型请求优先发送用户附件，再按时间从近到远附带最多四张不同的工具图像，以剩余请求字节预算为限。Chat Completions 的工具结果仍是文本，图片标注对应的工具调用后紧跟在该批工具结果之后。Messages 把工具图片作为图像块放进对应的工具结果。任务需要判断视觉细节时，优先直接查看已有图像。省略图像时，工具结果仍保留快照的文件信息。每个 Agent 的提示会说明当前输入和输出模态，以及能否使用 `view_image`。无法发送图像的路由只发送文本并说明原因，Agent 不得猜测画面内容。 [Chat Completions 图像输入](https://api-docs.deepseek.com/zh-cn/guides/vision/) · [DeepSeek Responses 图像输入](https://api-docs.deepseek.com/zh-cn/guides/responses_api/#image-input)

条件 Skill 工具：

- `list_skills(offset?, limit?)`
- `search_skills(query, offset?, limit?)`
- `use_skill(skill_name)`

用 `list_skills` 或 `search_skills` 查找 Skill，通过 `use_skill` 加载说明并获取真实目录。资料使用普通文件工具读取。[Skill 资料](skill-format.md#skill-资料)

## `update_memory`

宿主可以为 `main` 启用这个直接调用的 Session 工具。每次修改一条 [Memory](../how-it-works/memory.md)。

| 参数 | 含义 |
|---|---|
| `text` | 不带 Markdown 列表标记的单行条目。删除时显式传 `null`，同时填写 `before` 和直接的用户原话 `quote`。 |
| `before` | 已经查看过的条目原文，用于替换或删除，必须能唯一定位。 |
| `scope` | 默认为 `project`。`global` 需要填写明确表达跨项目使用意图的 `quote`。 |
| `heading` | 可选的小节标题，无需 Markdown 标题标记。 |
| `quote` | 当前 Turn 已接纳的用户原话或已记录的答复摘录。 |
| `source` | 用于项目经验。本轮由 `read_file` 核实的项目相对文件路径，也可来自同一工作区的受委派 Agent，其委派结果须已被本轮接纳。文件版本必须与读取时一致。 |
| `suggest` | 设为 `true` 时提交建议供审阅。项目策略也可以要求只提交建议。 |

必须在 `quote` 和 `source` 中选填一项提供依据。运行时在变更前核对来源和适用范围。修改或删除手写条目需要用户直接提出。成功时，工具结果的 `structured.status` 为 `saved`、`suggested` 或 `unchanged`。保存或提交建议时还包含 `id`、`scope`、`before` 和 `text`。[权限](../how-it-works/permissions.md#memory)

## Session 协作工具

| Tool | Required args | Optional args | Risk |
|---|---|---|---|
| `ask_user` | `question`, `options`, `if_unanswered` | none | `session` |
| `delegate` | `task` | `to`, `values` 和下文的创建选项 | `session` |
| `send_message` | `to`, `message` | `wake`, `values` | `session` |
| `list_agents` | none | none | `session` |

```js
delegate({task: "Check PATH handling on Windows", name: "reviewer"})
send_message({to: "reviewer", message: "Include Windows 10"})
delegate({to: "reviewer", task: "Review the fix"})
list_agents()
```

- **新建 Agent** — 省略 `to` 即可创建独立上下文的 Agent 并投递首个 `task`。省略 `name` 则自动分配地址。重名时调用失败，已有 Agent 不会收到该任务。
- **复用 Agent** — 用 `to` 指定已有地址。此时仅能另传 `task` 和可选的 `values`。Agent 沿用自己的上下文和设置，在新 Turn 中处理任务。
- **普通消息** — `send_message` 返回投递回执，接收方空闲且可运行时默认唤醒。设为 `wake: false` 时只排到后续 Turn，不打断当前工作，也不唤醒接收方。运行时不会自动回传对方的回答。
- **查看状态** — `list_agents()` 返回当前 Session 内各 Agent 的精简状态快照。

`delegate` 的派发回执包含接收方和请求 ID。运行时会自动[交付匹配的结果](../how-it-works/sessions.md#委派的工作)。接收方正常回答即可。结果预览连同提示的总长度上限取 `max_preview_bytes` 与 `max_input_bytes` 中较小的值，默认为 8,192 字节。回答较长时，用返回的 ID 调用 [`read_output`](#保留的工具输出) 读取全文。若无法保留全文，结果会标明截断。

创建选项包括 `name`、`instructions`、`tools`、`preset`、`connection`、`model`、`reasoning_effort`、`service_tier` 和 `workspace`。用 `instructions` 表达长期指令，把本次任务及相关背景放入 `task`。[预设](agent-format.md)可以提供默认值。省略 `tools` 时使用预设工具，未选预设则使用全部可用工具。显式传入的工具列表与 [SDK](sdk.md#操作) 一样精确生效。传入 `tools: []` 时 Agent 无工具可用，普通回答仍会自动回传。

显式选择模型时同时提供 `connection` 和精确 `model` ID。都省略时使用预设选中的模型或 Session 默认值。模型不确定或配置刚变更时，调用 `list_models()`。它从当前运行配置列出已注册的路由、思考等级、服务档位、声明的模态和实际图像输入能力；不探测上游，也不更改 Session 默认值。不需要搜索条件或分页。极大目录超出输出预算时会标明省略数量，完整配置可用 `kuku config models` 查看。创建 Agent 时会再次校验精确的模型选择。模型可见已知的模型选择和 `view_image` 支持情况。结构化回执还记录 `event_id`、`workspace` 及可用的 `effective_tools` 和模态信息。

`ask_user` 必须提供非空问题、1 至 4 个非空选项字符串（推荐项排第一）和 `if_unanswered`（`wait`、`use_first` 或 `skip`）。问题和选项的总长度受输入字节上限约束。返回内容包含 `id`、`status: "pending"`、未答策略、`deadline_ms` 和指引。用户始终可以自由输入。参见[等待与回复](../how-it-works/sessions.md#等待与回复)。

```json
{"question":"报表用哪个时区？","options":["当地时间","UTC"],"if_unanswered":"wait"}
```

`--no-agents`（或 `AgentConfig.no_agents`）移除 `delegate`、`send_message` 和 `list_agents`，保留 `ask_user`。宿主参数见 [CLI](cli.md#kuku-run)。

## Conversation and Ledger Inspection

`query_session` 用于读取当前可见 conversation 上下文之外的历史 Session 事件。

重要过滤项：

- `conversation`：限制到某个 conversation address
- `kind`：限制到某个事件类型
- `after`：只返回 id 大于该值的事件
- `from_turn` 和 `to_turn`：相对 turn 窗口
- `skip_rolled_back`：默认是 `true`

`query_session` 用于历史回忆，不应用来重复读取当前消息中已经存在的数据。

## 运行本机程序

把可执行程序传入 `program`，在 `args` 中把每个参数写成一个字面字符串。程序无需参数时可省略 `args`。参数可以是空字符串，也可以包含空格、引号或 shell 元字符。工作目录默认为 Agent 的工作区。可用 `cwd` 指定相对工作区的目录或绝对目录。各个平台都用 `./` 指定相对 `cwd` 的可执行文件路径。程序从标准输入立即读到 EOF。

```json
{"program":"git","args":["status","--short"]}
```

仅在操作需要 shell 语法或用户明确要求时使用 shell。通过 `run_js` 启动命令时也遵循这条规则。将当前平台可用的解释器传入 `program`。服务进程通过自己的搜索路径查找 `node` 等程序。若本地服务在 PATH 更新前已启动，可在服务空闲时从新环境运行 `kuku server restart`。

Windows 批处理文件需要显式调用解释器。例如，用 `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}` 运行 `npm.cmd`。

```json
{"program":"sh","args":["./verify.sh"]}
```

[嵌入式宿主](sdk.md#工作区执行)可以设置进程截止时间。命令和脚本共用 [Session Job](#session-job) 行为。顶层调用可用 `title` 说明操作目的，卡片和运行中的 Job 会显示这段说明。

在 TUI 中，命令详情会显示实际调用：程序及其参数，或所选的 shell 和命令文本。

进程正常退出后，工具状态可以为 `ok`，同时 `exit_code` 为非零值。Shell 调用报告外层 Shell 的退出码。串接命令或使用管道时，保留每项必要检查的失败状态。命令卡片显示用时，并单独标记 stderr。检查结构化事实中的 `termination`、`exit_code` 和 `capture_complete`。

Agent 有 `read_output` 时，短命令输出直接显示。超过 2 KiB 或 40 行时返回有界视图和保留输出引用。视图展示识别到的构建／测试证据，或描述各条流已观察到的开头，对多行文本附上有界示例。对 JSON Lines，可以提示观察到的字段以及如何用可用的脚本处理。用 `read_output` 查看相关范围。TUI 可以独立显示输出片段。

原生调用 Cargo 构建、检查、Clippy、测试或执行常规 Pytest 时，识别到的长文本可以折叠进度和通过的测试，同时展示诊断和失败断言。摘要会标明规则，并给出一个可重新读取的字节范围。结构化的 `output_summary` 记录来源的流与合并后的左闭右开字节范围。可用 `read_output` 查看原始捕获。显式选择机器可读格式、仅收集测试或捕获不完整时，使用通用预览。

较长的 TypeScript 编译器纯文本报告可以按完全相同的错误代码和消息分组。每组包含次数和示例源码位置。彩色格式和多行诊断使用通用预览。

较长的 `go test` 纯文本报告可以统计各包的结果，并保留失败断言、编译诊断和对应的原文范围。JSON、详细模式和无法识别的报告使用通用预览。

较长的 `node --test` spec 报告可以汇总测试计数，并保留失败断言、TODO 诊断和对应的原文范围。其他报告器和无法识别的报告使用通用预览。

较长的 Git 短状态和按行输出的 porcelain v1 可以将记录按暂存、未暂存、冲突、未跟踪和忽略状态分组。视图保留数量、带 Git 引号的示例行，以及如何在 `run_js` 中筛选原始状态行的提示。其他 Git 状态格式使用通用预览。[Git 状态格式](https://git-scm.com/docs/git-status#_output)

Session 的默认预览上限为 8 KiB，包含摘要和保留输出引用。即使捕获完整，预览也可能截断。长命令失败且捕获完整时，通用预览包含 stderr 末尾。stderr 为空时，显示 stdout 末尾。片段可以同时附带识别到的测试统计和构建或测试摘要。程序缺失、启动失败、超时和取消有不同的终止原因。识别出的 Rust 测试和 pytest 摘要会提供程序报告的统计与有界证据。[SDK 执行事实](sdk.md#工作区执行)

## Session Job

顶层 `run_command` 或 `run_js` 在观察窗口内结束时直接返回结果。观察窗口从进程或脚本 worker 启动时开始。前台窗口默认为 10 秒，设置 `background: true` 时改为 1 秒。窗口结束时若仍在运行，工具返回 Job 句柄，其中 `structured.kind` 为 `"job"`，`structured.job_id` 是 Job 标识。回执包含 `on_session_close: "cancel"` 和原执行的 `timeout_ms`。可用以秒为单位的 `timeout` 在宿主限制内指定期限。超时且确认清理后记录为 `timed_out`。Agent 可以继续独立工作。

[Job 生命周期与结果投递](../how-it-works/sessions.md#后台-job) · [权限](../how-it-works/permissions.md)

- `list_jobs({})` 按从新到旧返回当前 Agent 的最多 25 条 Job 摘要。将返回的 `next_before` 作为 `before` 传入可继续翻页。
- `wait_job({job_id})` 等待当前 Agent 的指定 Job 结束。下一步依赖这一结果时使用。
- `cancel_job({job_id})` 请求取消当前 Agent 的指定 Job，并等待清理。

例如回执中出现 `Job job-7 (run_command): Cancelled` 和 `Stop source: user.`，表示宿主报告了用户的停止操作。若进程恰好结束，也可能出现相同的停止来源和不同的终态。请单独核对退出码或信号。清理未确认时，重试写入或命令前先检查实际影响。

目标结束时，两个控制工具都返回自动投递所用的有界完成回执，包含终态、已知耗时和可用的结果或失败细节。等待期间有下一步消息或所属的其他 Job 结果到达时，`wait_job` 也可以返回 `kind: "wait_yielded"`，说明输入来源和目标当前状态。新输入在接下来可接纳的 Step 单独投递。用户插话后，若模型还没有给出文字答复就开始等待，第一次尚未就绪的等待会返回当前状态 `wait_snapshot`，此后仍可继续订阅结果。SDK 的 `Session::wait_job` 等待指定 Job 进入终态。使用保留输出引用查看捕获内容。SDK 的 Job 查询提供完整执行事实。[嵌入宿主的 Job API](sdk.md#工作区执行)

## JavaScript 组合工具

`run_js({code})` 每次运行一个新的 JavaScript 异步函数体。支持顶层 `await`、标准 JavaScript 内置对象和 `tools.methods` 列出的方法。给外层调用传入 `background: true` 可启动 [Session Job](#session-job)。变量只在当次调用中存在。不能加载模块（`import`、`import()`、`require`），也没有 Node.js 全局对象或 `fetch` 等浏览器 API。用 `run_command` 调用已安装的解释器来运行项目脚本。

短暂延时可用 `await new Promise(resolve => setTimeout(resolve, 250))`，时间单位为毫秒。`clearTimeout(id)` 可取消待执行的回调。计时器随脚本返回或取消而清理，待执行数量受脚本排队上限约束。仅等待计时器的时间计入 JavaScript 执行预算。等待 Job 结束可依靠自动投递或 `wait_job`。

语法错误和运行错误在引擎能定位时会给出行号和列号，坐标对应提交的 `code`。能够定位到不可用的 `tools.name(...)` 调用时，错误会提示查看 `tools.methods`，或在 Agent 提供该顶层工具时单独调用。如果已有宿主动作执行，结果还会提供有界的已观察结果，包括命令终止状态和保留输出引用、已发布的文件变更及其提交状态，以及已保存的输出。可以根据这些事实从已完成的工作继续。`read_output` 可用时，按返回的 ID 和字节偏移读取保留内容，仍需经过正常授权。

大多数宿主方法返回 `{status, result, truncated}`。确认 `status: "ok"` 后，从 `result` 读取结构化数据。动作失败时会附带 `error`。将列表或分页当作完整结果之前，检查 `truncated`。例如，`tools.read_file({path})` 提供原始 `result.raw_text`、SHA-256 `content_hash`，以及从 `start_byte` 到 `end_byte` 的左闭右开字节范围。脚本可用已观察的范围继续编辑，无需把文件内容返回给模型。同一文件版本的读取覆盖全文后，还可以覆盖或移除该文件。在同一次调用中，脚本也可以编辑或覆盖由自身写入完整内容且已确认成功的确切版本。动作仍需经过宿主授权与版本检查。

脚本可以返回较小的 JSON 值，为模型提供所需的证据。脚本结束时若没有返回值，`console.log(...values)` 可交付有界文本。脚本 Job 运行中可按输出 ID 读取有界的控制台日志。脚本结果通过 `console_output_ref` 引用已发布的日志。显式返回值优先，包括 `null`。处理大输出时，用 `tools.output_lines({id, stream: "stdout"})` 逐行遍历，只保留计算所需的状态。原始字节可以通过[保留输出](#保留的工具输出)读取。可以把选中的结果存为[命名值](#命名会话值)，也可以按用户要求把交付物写入工作区。

`await tools.run_command({program, args?, cwd?, timeout?})` 等待命令结束。要让脚本在后台运行，在外层 `run_js` 调用上设置 `background: true`。进程退出时，只要有整数退出码，就返回 `{exit_code, duration_ms, capture_complete, output_ref, stdout, stderr}`，包括非零退出码。拒绝派发、启动失败、超时或取消等情况会抛出错误。错误提供 `status`，并在可用时附带 `termination`、`signal` 或 `output_ref`。原生程序启动失败时还会附带长度受限的 `program`，它可以与结束原因一起出现在脚本的恢复信息中。

两个流的方法相同。`await run.stdout.text()` 读取完整的解码文本，上限为 1 MiB，`await run.stdout.json()` 将同一文本解析为 JSON。用 `for await (const line of run.stderr.lines())` 逐行读取去掉 LF 或 CRLF 的解码文本，单行上限为 128 KiB。遇到捕获不完整或有损解码时，这些方法会报错。需要查看已保留的部分输出或原始字节时，使用 `tools.output_chunks({id: run.output_ref.id})`。保留输出的分页读取经过 `read_output` 授权。

把 `run.stdout` 或 `run.stderr` 作为 JSON 返回时，完整的空流返回空字符串，已随命令回执交付且能无损解码的完整文本返回字符串。其他情况返回 `{stream, bytes, capture_complete, output_ref}`。可使用该引用另行发起经过授权的读取。脚本的返回大小限制按序列化后的值计算。

以下示例检查 Git 工作树，从完整的状态输出中统计条目数。

```javascript
const run = await tools.run_command({program: "git", args: ["status", "--porcelain"]});
const {exit_code, duration_ms, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) {
  return {exit_code, duration_ms, capture_complete, output_ref};
}
const entries = (await run.stdout.text()).split("\n").filter(Boolean).length;
return {exit_code, duration_ms, entries, output_ref};
```

`output_chunks({id, offset?, limit?, search?})` 逐页读取有界输出页，其中包含原始流片段和字节。默认扫描窗口为 65,536 字节，每次请求最多 80,000 字节。`output_lines({id, stream?, offset?, limit?})` 从未过滤的输出页逐行读取去掉末尾换行符的解码文本。两个迭代器都可用 `name` 代替 `id`，解析名称后继续使用同一输出 ID。每行携带流标识、字节偏移和完整性标记。脚本宿主方法独立于脚本返回值报告拒绝、失败和取消。

`await tools.output_text({id, stream?})` 从一个保留流读取最多 1 MiB 的完整无损文本。它接受 `name` 代替 `id`，默认读取 `stdout`。下载正文和命名值也保存在这个流中。它与迭代器使用相同的 `read_output` 授权。处理 JSON 响应时，可用 `JSON.parse(await tools.output_text({id}))` 来解析正文，再返回模型下一步所需的字段。

可直接调用 `search_output({id, text, stream?, offset?, limit?})`，也可在 `run_js` 中使用 `await tools.search_output(...)`。它在保留输出中匹配 UTF-8 原始字节。可以用 `name` 代替 `id`，并沿用 `read_output` 授权。每次请求在 Rust 中扫描最多 8 MiB 的新保留字节，默认最多返回 32 条匹配，上限为 128 条。直调返回 JSON 搜索结果。在 `run_js` 中先检查 `status` 再使用 `result`。只要 `has_more` 为真，就传入返回的 `output_id` 和 `next_offset` 续查，空页也一样。用结果中的偏移量调用 `read_output({id, offset, limit})` 即可读回命中内容。

匹配按结束位置排列。每条匹配包含流标识 `stream`、起始偏移 `offset` 和不包含末尾的 `end_offset`，偏移采用合流字节坐标。同一流的匹配可以跨帧，回读交错范围时应按 `stream` 筛选。`capture_complete` 描述原始捕获是否完整，扫描是否还有下一页由 `has_more` 表示。

保存大型派生结果时，先从 `await tools.create_output({})` 取得 `result.id`，再用 `await tools.append_output({id, text})` 分批追加 UTF-8 文本。检查各操作的状态。调用 `await tools.finish_output({id})` 后，检查 `result.capture_complete` 再使用新的 `result.output_ref`。原始捕获仍可单独读取。

输出草稿只在当前脚本调用内有效。见[草稿动作的授权规则](../how-it-works/permissions.md)。

脚本返回的 JSON 超过内联额度时，只要会话还有足够的输出配额，kuku 就把完整值保留为输出。结果中的 `output_ref` 提供读取 ID。有 `read_output` 权限的 Agent 可以按 ID 读取，省去重跑脚本。

## 保留的工具输出

`read_output` 按输出 ID 或当前 Agent 的准确值名读取 Session 保留数据。使用运行中命令的输出 ID 时，返回读取时已经写完的捕获帧。每次调用都须经过宿主授权。下表是直接工具的限额，脚本读取器的参数定义见 `tools.methods`。

保留输出使用 Session 内的短 ID，例如 `out_42`。数字来自持久化的输出预留事件。同一份输出转为 Job、保存为命名值、交给其他 Agent 或在 Session 重开后，仍使用同一个 ID。

| Argument | Contract |
|---|---|
| `id` | 工具结果中的准确输出 ID，例如 `out_42`。`id` 和 `name` 二选一。 |
| `name` | Agent 持有的保存值的准确名称 |
| `offset` | 按捕获顺序跨 stdout 和 stderr 的非负原始字节偏移；默认 `0` |
| `limit` | 扫描的原始字节数预算，必须为正整数。默认 8 KiB（`8192` 字节），上限 32 KiB（`32768` 字节）。 |
| `search` | 可选的字面量过滤：`1`–`4096` 个 UTF-8 字节，且不得长于 `limit` |

`model_content` 返回完整 JSON，最多 64 KiB；`structured` 包含相同的值。编码开销或无效 UTF-8 的替换可能使返回页小于请求的扫描上限。工具保留读取器的原始字节偏移，不切割 JSON 文本。如果搜索在最小扫描窗口下仍无法满足结果上限，会返回错误并要求缩短字面量。

`segments` 保留流标识、捕获顺序、原始偏移和字节数。通过 `next_offset` 和 `has_more` 续读；下一次读取应传入 `next_offset`，不要自行加上 `limit`。字面量搜索的相邻扫描窗口可能保留重叠。匹配页为空但 `has_more: true` 时仍需继续。`filtered` 表示搜索结果，`lossy_utf8` 表示替换了无效或被窗口切开的 UTF-8 字节。

文本视图移除 ANSI 颜色码。Windows 优先按 UTF-8 读取；对于标准输出和标准错误中的完整文本行，也会尝试宿主的 OEM 代码页。二进制数据和不完整字符仍可能显示替换符。显示文本与捕获字节不同时，`raw_bytes` 保留原始字节。其他情况下，可由 UTF-8 文本直接得到原始字节。SDK 调用方可统一使用 `OutputSegment::as_bytes()`。

`complete` 表示写入器已完成收尾。当 `has_more` 和 `complete` 都为假时，读取已到达当前可用输出的末尾。检查后续输出时，继续使用 `next_offset`。`capture_truncated` 表示捕获配额导致输出丢弃。`cleanup_incomplete` 表示管道清理达到截止时间。`summary` 包含读取器选出的构建或测试结果行。捕获数据的生命周期和清理语义见 [输出与清理](../how-it-works/sessions.md#输出与清理)。

每个调用方自行提供偏移。重复读取已完成的输出不会消费数据，UI 读取也不会推进模型游标。无效 ID、参数类型、扫描上限或搜索长度会返回错误，不进行越界读取。

## 命名会话值

用 `save_value({name, output_id})` 给已有捕获命名，无需复制其字节，也可用 `save_value({name, value})` 保存最多 16 KiB 的字面 JSON 值。字符串按 UTF-8 文本保存。名称区分大小写，以 ASCII 字母开头，最多 64 个 ASCII 字母、数字、下划线或连字符。

用 `list_values({prefix?, after?, limit?})` 查询名称、类型及引用。结果包含 `values` 和 `next_after`，每页按名称顺序返回最多 32 项。将 `next_after` 作为 `after` 传入可继续翻页。用 `read_output({name})` 按需取内容。名称绑定归当前 Agent 所有，关闭并重开 Session 后仍可使用。重复保存同一来源是幂等操作。用 `replace: true` 把现有名称绑定到新的来源。

脚本可用这些工具时，通过 `await tools.save_value({name, value})` 保存计算结果，或传入 `output_id` 绑定保留输出。用 `await tools.list_values()` 查询当前 Agent 的名称。两种方法沿用对应直接工具的参数和授权。

用 `delegate({to, task, values: ["build_log"]})` 或 `send_message({to, message, values: ["build_log"]})` 分享固定引用。每条消息最多可分享八个准确名称或完整输出引用。以后替换 `build_log` 的绑定，已投递的引用仍然有效。接收方可以用共享的 ID 读取该引用。

## Tool Result Envelope

所有 Tool 都返回统一的顶层结构：

| Field | Meaning |
|---|---|
| `status` | `ok`、`error`、`blocked` 或 `cancelled` |
| `summary` | 简短结果摘要 |
| `model_content` | 供下一步使用的证据 |
| `truncated` | 证据是否截断，包括命令捕获不完整的情况 |
| `structured` | 可选的机器可读细节 |

文件变更中与快照有关的错误会保留 `structured.kind: "error"`，并增加用于恢复的 `reason_code`，例如 `snapshot_required`、`full_snapshot_required`、`snapshot_stale` 或 `old_text_not_visible`。

在单个推进中的 Agent 内，kuku 会让 `read_file`、`stat_file`、`edit_file`、`write_file`、`remove_file`、`run_command` 和 `run_js` 槽位彼此串行。其他只读工具仍可并发。同一 Session 中不同 Agent 可并发推进。快照哈希检查能发现读写之间的变化，包括外部进程造成的变更。

## Notes By Tool

- `find_files` 默认列出直接子项，给出 `pattern` glob 时递归搜索。`max_depth` 可覆盖默认值，`0` 列出直接子项，`1` 再深入一层目录。相对目录路径以 `/` 结尾，扫描跳过常见构建目录。长列表会说明总数和如何缩小查询。
- `read_file` 从 `offset` 指定的行开始返回带行号的分页内容，行号从 1 起算。可用 `limit` 限制行数。模型直接调用时每页有独立的字节预算，默认 32 KiB，包含行号和续读提示。达到字节上限时，结果会给出续读位置。如果起始行本身超出上限，结果会标明显示的是该行前缀，并在有后续行时给出下一行的位置。前缀不算已读取的完整行。同一文件版本的分页合计覆盖全文时，可作为后续写入所需的完整读取证据。
- `read_file({path, tail: 20})` 预览 UTF-8 文件末尾 20 行，不能同时传入 `offset` 或 `limit`。只读取有界的文件末尾，截断时保留最新内容。文本不带行号，脚本通过 `result.raw_text` 取得。预览省略全文哈希，不作为写入依据。需要版本校验时使用带行号的普通读取。
- `stat_file` 返回路径类型（`file`、`directory`、`other` 或 `missing`）、是否存在及可用的文件大小。设置 `version: true` 时会流式读取普通文件的字节并计算 SHA-256 `content_hash`，结果只提供哈希，不包含文件正文。
- `search_text` 基于正则。默认 `lines` 视图返回命中路径、行号和有长度上限的摘录。用 `files` 列出路径，或用 `count` 按文件汇总当前页的命中。`offset` 按命中行从 0 开始计数。直接调用的每页结果受运行时预览上限约束，默认 8 KiB。传入 `next_offset` 继续同一个搜索。在 `lines` 视图中，命中行优先于 `context` 请求的相邻行。结果会报告省略的相邻行和未完成的扫描。能确定具体文件时，`unchecked_file` 会给出一个未检查文件及原因。
- 列目录和文本搜索在额度用尽而提前停止时返回 `scan_complete: false`。文本搜索遇到无法读取或校验的候选文件时，也标记搜索未完成。此时计数只覆盖已验证部分，结果开头会提示缩小路径或限制文件类型。文本搜索跳过无效 UTF-8 文件。编辑超出输入或替换额度时，在发布修改前返回 `reason_code: resource_limit`。详见 [SDK 限额](sdk.md#限额与用量)。
- `fetch_url` 下载最大 50 MiB 的 HTTP(S) 响应正文。即使服务器返回错误响应，结果也会包含 HTTP 状态码。在 Session 内，完整正文必须能存入可用的输出配额。下载完成后，发起请求的 Agent 可将 `output_ref.id` 传给 `read_output` 读取正文。取消下载会丢弃已接收的部分。独立查询返回临时文件路径。工具会拒绝带内嵌密码的 URL。
- 网页转换对下载的 HTML、解析的标记数量和返回的摘要设有额度。响应超出转换额度时，可以用 `fetch_url` 保留原始响应，再通过 `read_output` 读取。
- `query_session` 返回含 `events`、`omitted_events`、`scan_complete` 和 `scan_limit` 的 JSON。事件按 ID 升序排列。省略内容的事件会标记 `abbreviated: true`，保留 ID、类型和可用的 Turn 与工具调用标识。达到响应上限时保留最新命中。
- `edit_file` 可直接替换已知的 `old_text`，只要它在当前文件中仅出现一次。文件其他部分的修改会保留。若原文出现多次，工具可接受在当前版本已观察范围内的唯一匹配。多个位置都符合时，提供更多相邻原文来定位。`replace_all=true` 需要掌握该版本的整文件内容。只有在匹配 CRLF 文件确有需要时，LF 输入才会映射为 CRLF，并保持替换文本的换行风格。写入时文件哈希仍须一致。修改确认提交后，结果给出有长度上限的变更预览，或在无法生成预览时给出首个变更行号。
- `write_file` 创建文件时会一并创建工作区内缺失的父目录。它可以覆盖 Agent 在有效历史中完整读取过的文件版本，或由它自身写入完整内容且已确认成功的版本。当前路径和哈希都必须与证据一致。局部编辑不足以确认变更后的整文件内容。
- `remove_file` 在 `expected_version` 与当前哈希一致时移除普通文件。省略该参数时，需要同一版本的整文件读取。移除二进制文件可用 `stat_file({path, version: true})` 获取哈希，再作为 `expected_version` 传入。末级路径为符号链接时会拒绝该请求。
- 文件工具的 `expected_version` 可使用返回的 `sha256:` 版本串，也可使用同一完整的 64 位十六进制 SHA-256 摘要。内容检查比较全部摘要位。
- `edit_file` 和 `write_file` 可传入先前读取或已确认写入的 `content_hash` 作为 `expected_version`，进行附加版本检查。如果观察之后文件任意位置发生变化都应拒绝操作，就传入该版本。
