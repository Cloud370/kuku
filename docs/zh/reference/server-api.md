# HTTP 服务接口

终端与脚本客户端共用同一套 HTTP Session 契约。服务端独占执行权，并在服务端主机上解析工作区、模型选择与 Provider 凭据；观察客户端断开后执行照常继续，重连即可续接。参见[运行服务](../guides/run-the-server.md)。

## 认证与版本

- **Bearer 鉴权**：受保护接口均须携带 `Authorization: Bearer TOKEN`（含回环连接）。显式启动的服务使用配置的访问令牌；默认服务端工具策略信任已认证用户，允许文件与命令工具。
- **公开探活与拒绝**：`GET /health` 无需鉴权，返回 `ok: true` 及服务端构建版本 `version`。客户端直接使用当前契约；缺少或无效凭据返回 `401` 与 `auth_required`。受管服务还会校验回环主机及请求提供的 Origin。

## 接口一览

| 方法 | 路径 | 用途 |
|---|---|---|
| `GET` | `/health` | 存活探测与构建版本 |
| `GET` | `/service/status` | 生效服务身份与运行状态 |
| `GET` | `/service/model-default-plan` | 按受管服务配置校验仅本地写入的默认模型变更计划 |
| `POST` | `/service/restart` | 请求受管服务释放 Session 并有序退出以便替换 |
| `POST` | `/service/browser-ticket` | 签发浏览器 Web 客户端一次性票据（需 Bearer 鉴权） |
| `POST` | `/service/browser-session` | 凭票据建立浏览器 Web 客户端会话（公开端点） |
| `GET` | `/sessions` | 列出保留的 Session（支持 `workspace` 或 `search` 筛选） |
| `DELETE` | `/sessions/{id}` | 删除已关闭的 Session |
| `POST` | `/sessions/{id}/commands` | 提交持久命令 |
| `GET` | `/sessions/{id}/receipts/{command_id}` | 查询已提交命令的回执 |
| `GET` | `/sessions/{id}/agents` | 获取工作区内该 Session 全部 Agent 摘要 |
| `GET` | `/sessions/{id}/snapshot` | 获取指定已提交游标处的 Agent 与队列快照 |
| `GET` | `/sessions/{id}/memory` | 按需读取所选 Agent 当前可编辑的 Memory 文档 |
| `GET` | `/sessions/{id}/history` | 读取游标之前或之后的对话条目 |
| `GET` | `/sessions/{id}/history/destinations` | 列出可编辑消息或续接对话的 Turn |
| `GET` | `/sessions/{id}/history/destinations/{event_id}/files` | 预览某已完成 Turn 之后可核验的工作区文件改动 |
| `GET` | `/sessions/{id}/history/rewinds/{rewind_event_id}` | 只读展开一次已提交的消息回退组（不影响活动历史） |
| `GET` | `/sessions/{id}/observe` | 订阅游标之后的已提交记录、工作区权限变更与实时临时进度（NDJSON） |
| `GET` | `/sessions/{id}/events` | 分页审计原始已提交事实 |
| `GET` | `/sessions/{id}/events/{event_id}/draft` | 读取已提交用户消息的原始文本与图片附件 |
| `GET` | `/sessions/{id}/queued/{input_id}/draft` | 读取排队中用户消息的原始文本与图片附件（`input_id` 按原 `command_id` 匹配） |
| `GET` | `/sessions/{id}/outputs/{output_id}` | 有界读取保留的工具输出 |
| `GET` | `/sessions/{id}/jobs` | 列出 Session 后台 Job（可按归属 Agent 筛选） |
| `GET` | `/sessions/{id}/jobs/{job_id}` | 查询单个 Job 快照及可用结果 |
| `DELETE` | `/sessions/{id}/jobs/{job_id}` | 取消 Job 并返回其终态快照 |
| `GET` | `/sessions/{id}/values` | 列出所选 Agent 的命名值 |
| `PUT` | `/sessions/{id}/values/{name}` | 绑定命名值或显式替换其来源 |
| `GET` | `/models` | 获取已配置的模型目录 |
| `GET` | `/models/resolve` | 解析候选 Agent 配置的生效设置 |
| `GET` | `/sessions/{id}/permissions` | 列出待审批项（含 `kind`、`request`、可选 `job_id` 与指示该轮是否阻塞的 `blocks_turn`） |
| `GET` / `PUT` | `/workspaces/permissions` | 读取或设置工作区权限模式 |
| `GET` | `/workspaces/permissions/observe` | 订阅工作区权限模式变更（NDJSON，推送 `workspace_permission` 与 `heartbeat`） |
| `GET` | `/workspaces` | 列出工作区 |
| `GET` | `/workspaces/resolve`、`/workspaces/files`、`/workspaces/skills` | 解析服务端路径，或检索工作区文件与 Skill |

- **服务状态与有序重启**：`/service/status` 返回 `version`、`instance_id`、`pid`、生效的 `data_dir` 与 `config_path`、`draining` 及 `busy`；文件配置服务还返回 `config_sha256`（已加载文件版本）与 `config_default_model`（据此解析的默认连接与模型）。`POST /service/restart` 返回 `202` 表示已释放 writer 并正在退出；返回 `409` 与 `service_busy` 时在 `busy` 中列出未完成工作（含运行中 Job）。受管客户端须等旧进程释放服务租约后再启动新进程。
- **默认模型变更校验**：`GET /service/model-default-plan` 仅对加载了配置文件的受管服务开放（需 Bearer 鉴权），接受查询参数 `connection`、`model`、`config_sha256`。服务端在其自身环境中核对连接与精确模型 ID，返回 `config_sha256` 及需要显式保留原默认模型时的 `register_previous_default`，供客户端执行带并发保护的本地配置修改。该接口仅检查文件，响应带 `Cache-Control: no-store`。
- **权限与待审批列表**：
  - `/sessions/{id}/permissions` 汇总 Session 下跨 Agent 的待审批项（含脚本与后台 Job）。Web 客户端展示请求归属并向 `request.conversation` 提交回复；重连或其他客户端审批后应刷新列表。
  - `/sessions/{id}/permissions` 与 `/workspaces/permissions` 均通过查询参数传 `workspace`。工作区权限模式为 JSON 字符串（`"full"`、`"ask"`、`"read-only"`），未保存时 `GET` 返回 `null`；`PUT` 接受模式字符串并立即应用到该工作区已打开的 Session。
  - `approvals` 中 `kind` 取 `tool`（直接工具调用）或 `script`（脚本内操作）；请求 ID 视为不透明字符串。等待期间所属 `job_id` 与 `blocks_turn` 可能变化。回复时发送对应 Agent 与请求 ID 的 `reply_permission` 命令。

## 命令与回执

首次发送前由客户端选定唯一的 Session ID 与 `command_id`。请求体须含服务端工作区绝对路径 `workspace`、目标 `agent` 地址与 `command_id`；向新 Session 发送时附带 `create` 配置初始 Agent。

```json
{
  "workspace": "/code/my-project",
  "agent": "main",
  "command_id": "input-389cd599",
  "type": "send",
  "text": "Summarize this directory",
  "timing": "steer",
  "create": {}
}
```

- **初始配置与切换**：`create: {}` 使用 Session 默认值，服务端默认向 `main` 开放 [Agent Memory 写入](../how-it-works/memory.md)。显式指定模型须在 `create` 中同时传 `connection` 与精确 `model` ID（如 `{"connection":"work","model":"your-model-id"}`）；已有 Agent 用 `configure` 切换。Agent 上下文与设置跨客户端持久保留。参见 [SDK 模型选择](sdk.md#操作)。
- **输入附件与渠道标签**：
  - `channel`（`send`、`replace_queued`、`reply_question` 可选）：最多 64 UTF-8 字节，至少含一个字母或数字，允许内部空格与 `.-_+`；未知时省略。模型可见该值，严禁填入凭据或用于鉴权。
  - `images`（`send` 可选）：元素为 `{label, offset, data}`，其中 `label` 须与 `text` 在 UTF-8 字节偏移 `offset` 处匹配，`data` 为 Base64 编码的 PNG/JPEG。每条消息最多 4 张、编码前单张不超过 1 MiB；归属接收 Agent，仅支持图像的路由接纳。命令身份校验覆盖文本与图片内容。
  - `source_dir`（图片可选，如 `"docs/screens"`）：正斜杠分隔的工作区相对目录，最多 4,096 UTF-8 字节（根目录或未知来源省略）。参与命令身份校验并用于提交时匹配工作区[项目指令](config.md#prompt-文件与项目指令)；图片字节始终取自 `data`。

| 命令 `type` | 附加字段 | 行为 |
|---|---|---|
| `send` | `text`，可选 `timing`、`create`、`values`、`original_message` | 持久投递。默认 `steer` 允许在安全边界插入当前 Turn，`next_turn` 等待下一 Turn。`original_message` 为可见用户消息事件 ID，单次回执同时确认历史回退与修改版投递。 |
| `create_agent` | 可选 `config`（默认 `{}`）、`title` | 按指定地址创建拥有独立上下文的 Agent。 |
| `rename_agent` | `title` | 修改指定 Agent 的对话标题，不触发执行。 |
| `configure` | `config` | 在安全边界修改模型或默认设置。 |
| `set_context_limit` | `session`（布尔）、`tokens`（正整数或 `null`） | 设定或重置上下文输入上限；`session: true` 修改继承该设置的 Agent 共用上限，`agent` 仍填已有地址以关联回执。 |
| `reply_question` | `request_id`、`text` | 回复精确匹配的待决提问。 |
| `memory` | `action` | 审核记忆变更、编辑条目或设置项目 Memory 模式。 |
| `reply_permission` | `request_id`、`allow` | 裁决精确匹配的待决授权。 |
| `withdraw` | `input_command_id` | 撤回排队输入，或返回其当前状态。 |
| `replace_queued` | `input_command_id`、`text`，可选 `image_markers` | 替换排队输入的文本与附件，保留队列位置与投递时机。 |
| `rewind_message` | `target_event_id`，可选 `text` | 回退到指定用户消息之前，工作区文件不变；传入 `text` 时须与已存原文一致。 |
| `history_jump` | `target_event_id`，可选 `file_restore` | 从该结算游标对应的已完成 Turn 续接所选 Agent 对话。 |
| `compact` | — | 压缩所选空闲或已中断 Agent 的较早上下文；通过 `compaction` 历史条目跟踪进度与结果，失败重试须用新 `command_id`。 |
| `restore_context` | — | 撤销所选 Agent 最近一次仍生效的压缩，保留可见消息。 |
| `advance` | — | 显式恢复推进 Agent 执行。 |
| `review_job_cleanup` | `job_id` | 确认已复核待查 Job 的清理终态，解除 `job_cleanup_reviews` 阻塞并保留原 Job 与排队回执。 |
| `cancel` | `execution_id`，可选 `requester`（默认 `host`） | 停止所观察到的执行，等待清理并暂停排队输入。 |
| `interrupt` | `execution_id`，可选 `requester`（默认 `host`） | 打断所观察到的执行，清理成功后继续处理符合条件的排队输入，不重试被打断的 Turn。 |

- **回执结构**：成功响应顶层含 `ok`、`receipt`（`command_id`、`event_id`、`agent`）、`replayed`；输入命令另在顶层返回 `status`（`queued` / `accepted` / `withdrawn`）。持久回执仅确认投递，Turn 接纳与结算由运行时另行记录。
- **Rust 客户端与扩展字段**：Rust 客户端用 `Action::CreateAgent { config, title }` / `Action::RenameAgent { title }`（遵循[标题规则](sdk.md#操作)；创建时 `title` 与 `config` 同级，改名后 `agent` 仍传地址）。给已有 Agent 发输入同时改配置用 `config_patch`；脚本需在已有 Session 中自动创建缺失 Agent 时加 `create_agent_if_missing: true`；新 Session 可传 `prompts_dir`（服务端自定义 Prompt 绝对路径）；`send` 上可用 `bootstrap_skill` 在接纳边界挂载 Skill。
- **替换排队附件**：`replace_queued` 的 `image_markers` 每项指定原附件 `label` 与新 UTF-8 字节 `offset`，未列出者移除；同次提交落盘新回执并撤回原输入。若原输入已接纳或不在队列，返回 `409` 与 `input_not_queued`。
- **幂等重放与丢包恢复**：未收到响应时带 `workspace` 查 `/receipts/{command_id}`（未找到返回 `404` + `receipt_not_found`）。重发须保持原 Session、Agent、`command_id` 与载荷（含原 `channel`）；已提交命令重放返回原回执，同 `command_id` 提交冲突意图返回 `409`。加 `?replay_only=true` 仅校验重放，未提交时返回 `receipt_not_found`。
- **停机恢复与错误码**：重放已保存审批不会自动恢复执行（服务端在落盘决定后退出的，容量恢复后调 `advance`）；Agent 停止期间重发此前排队输入仍保持排队。错误体统一为 `{"ok":false,"code":"...","message":"..."}`（部分错误另带 `parameters`）：`400` 参数无效、`403` 权限拒绝（`permission_denied`）、`404` 资源缺失、`409` 操作冲突（含过期执行 ID 或不匹配回复）、`413` 历史页或单条超过 1 MiB 响应预算（`history_page_too_large` / `history_entry_too_large`）、`429` 执行名额耗尽、`503` 服务排空停机中（`service_draining`）、`507` 输出配额耗尽（`output_quota_exceeded`）。投递状态不明时保留原 `command_id` 重试。

### Memory 操作

- **快照视图（`agent.memory`）**：包含已提供文档 `supplied`、跳过范围 `unavailable`、近期变更 `updates` 与项目模式 `mode`。每份文档含 `scope`、`version`、过滤后进入上下文的 `content`（展示给用户以此为准）及可检视的 `entries`（即便标为 `stale` 仍保留原文、`origin` 与文件 `reference`）。每条变更含 `id`、`status`（`saved` / `suggested` / `rejected` / `undone`）、`change` 与观察到的文档 `version`。工具报错见工具结果。
- **按需读取**：`GET /sessions/{id}/memory?workspace=...&agent=...`（两参数均必填）返回 `{"ok":true,"workspace":"...","documents":[...]}`。响应中的 `workspace` 为所选 Agent 的项目路径，可能不同于外层 Session 工作区；`main` 返回全局与项目文档，其他 Agent 仅返回项目文档。编辑须携带对应文档 `version`。
- **提交变更**：常规命令中设 `type: "memory"` 并传 `action`。`edit` 与 `set_mode` 须将文档响应中的 `workspace` 原样填入 `action.workspace`；若 Agent 已切换项目，即使文档版本相同也会被拒，须重载确认后再用新命令提交。重用 `command_id` 重试仅限完全相同的动作与目标。

| `action.kind` | 必填字段与规则 |
|---|---|
| `set_mode` | `workspace` 与 `mode`（`auto`、`suggest` 或 `off`）。 |
| `accept`、`reject`、`undo` | 该 Agent 近期匹配变更的 `id`。 |
| `edit` | `workspace`、`scope`（`project` / `global`）、`version`，以及不带列表标记的单行 `before` 和 `after`（`before: null` 新增、`after: null` 删除；新增时 `version` 可为 `""`）。仅 `main` 可管理 `global`。 |

## 快照、历史与观察

客户端按以下四步建立并维持一致视图：

### 1. 读取快照（`/snapshot` 与 `/agents`）

请求 `GET /sessions/{id}/snapshot?workspace=...&agent=...`（缺失 Agent 返回 `404` + `agent_not_found`）；仅需全部摘要与游标时用 `/agents?workspace=...`。

- **基础字段**：`session_id`、`session_default_model`、`workspace`、已提交 `cursor`、所选 `agent` 快照、`agents` 摘要列表、`pending` 输入（每项含 `receipt` 与 `input`）、生效模型 `selection`（解析失败返回 `selection_error`）。若执行中存在尚未生效的配置变更，另返回 `pending_selection` 或 `pending_selection_error`；打开的 Session 中 Agent 处于 `stopped` 且执行器仍在清理时返回 `cleaning_up: true`。
- **Agent 身份与路由**：每个快照与摘要均含持久 `creation_event_id`（独立于名称与活动排序）与可空 `title`（`agent_renamed` 设 `state_changed: true` 且不新增对话条目，刷新摘要即可更新）。摘要 `model` 为当前生效模型 ID（未知时为 `null`，执行中已绑定配置优先于待生效修改）。`last_model_route` 含端点摘要与 `service_tier`（Provider 默认时为 `null`）。快照同时携带执行标识、待答 `questions` 与待决 `permission`。
- **实时阶段（`progress=true`）**：
  - `progress.phase` 取值：`waiting_for_model`、`thinking`、`streaming`、`tool_arguments`、`running_tools`、`waiting_for_job`（含自动转后台并阻塞下一模型步的 `job_id`）、`retrying_model`、`retry_stopped`、`retry_decision_unknown`。
  - **重试信息**：重试阶段附带 `retry` 对象（尝试次数、失败类型、请求 ID 与策略元数据；停止重试时 `will_retry: false`），数据源自持久 [`runtime.model_retry` 记录](events.md#runtimemodel_retry-载荷)（含 `phase` 与 `will_retry`；`phase: "waiting"` 时可用 `delay_ms` 与 `ts` 计算剩余倒计时）。
  - **回复预览（`reply_preview`）**：含 `execution_id`、`turn`、可选 `turn_number`、`phase`（`thinking` / `streaming` / `tool_arguments`）、上限 64 KiB UTF-8 的 `text`、`truncated`、总可见字节数 `output_bytes` 及可选累计 `output_tokens`（实时 `model_output_usage` 更新同一计数，新请求或重试归零）。可选 `preparing_file_contents: true`（亦见于实时 `tool_arguments` / `reply_preview`）仅表示 Provider 已识别文件写入工具，不代表写入已开始。
  - **思考预览（`reasoning_preview`）**：可选，存 Provider 公开的思考正文或摘要有界前缀（Responses 通过流或终态带类型字段提供；不透明思考仅计入活动并保留于 Provider 重放；实时 `reasoning_preview` 追加文本，已提交 `assistant` 条目亦可携带）。
  - **原生 I/O 阶段（`tool_io`）**：以工具调用 ID 为键，阶段取 `waiting_for_capacity`、`waiting_for_worker`、`executing`、`confirming_after_timeout`（实时 `tool_io` 事件携带阶段与 `id`；派发记录不证明 worker 已启动）。
  - **同会话其他 Agent**：`agents` 中其他条目在同游标处可含 `progress.phase`；`streaming` 另含最多 512 UTF-8 字节的 `progress.preview`，`thinking` 与 `tool_arguments` 仅表活动。
- **用量、费用与轮次耗时**：
  - `agent.usage`：累计 token 及报告输入/输出的请求数；`cache_measured_input_tokens` / `cache_measured_read_tokens` 汇总具成对有效计数的请求；`latest_request` 给单次请求的输入/输出、上下文窗口、`input_limit_tokens`、耗时及有测量时的 `latest_request.ttft_us`（微秒）；`latest_context` 保留当前上下文最近输入测量及已知上限；`measured_output_tokens` / `measured_elapsed_us` 汇总同时报告两者的请求；`ttft_total_us` / `ttft_requests` 统计首字延迟。快照 `context` 投影下一次新请求的设置与上限。参见[终端用量字段](cli.md#终端界面)。
  - `session_costs`：同游标下全部保留 Agent 的汇总，含 `reported_nanodollars`、`estimated_nanodollars`（十亿分之一美元）与 `unknown_requests`。
  - **Turn 耗时**：`agent.turn_started_at_ms` 为最近 Turn 首次接纳的 Unix 毫秒时间戳，`agent.turn_elapsed_ms` 为结算后最终耗时（毫秒）；新 Turn 的已提交 `inputs_accepted` 帧亦可携带 `turn_started_at_ms`。
- **委派、待决与恢复状态**：
  - **委派关联**：`agent.pending_delegations` 将请求 ID 映射到接收方直至委派者接纳结果；`waiting_for_delegation`（Agent 与摘要均可选）标明当前阻塞进度的请求（等待期间状态为 `waiting`，其余结果可先到排队）。接收方 `assignment` 标明当前 `sender` 与 `request`，排查阻塞问题或审批时仅追踪匹配委派。调度与执行名额规则见[委派的工作](../how-it-works/sessions.md#委派的工作)。
  - **任务摘录与待决项**：`assignment_task`（委派结束清空）、`admitted_task`、`queued_task` 为有界可空摘录，均不含问题回复；队列与待决状态以 `pending_inputs`、`questions`（按创建顺序，含 `id`、`agent`、`turn`、`tool_call_id`、`text`、`options`、`required`；必答题阻断最终交付但不阻断独立工作；重连时刷新快照并采用其游标）与 `permission` 为准。
  - **受阻与清理复核**：`resume_blocked: true` 表示存在未确认工具结果阻塞推进（见 `last_error`）；已提交 `interrupt` / `cancel` 即使后续清理失败仍返回回执，失败由快照另报。`job_cleanup_reviews` 按复核顺序列出待查 Job ID，查完终态后发 `review_job_cleanup`（绑定 `job_id`）解除阻塞。答复 `ask_user` 或待决授权须用快照请求 ID，并发答复逐一校验；重开 Session 保留待决请求与排队输入，未确认派发可能已改工作区，继续前先核查。参见 [Session](../how-it-works/sessions.md)。

### 2. 分页读取历史（`/history`）

请求 `GET /sessions/{id}/history?workspace=...&agent=...&before=CURSOR_PLUS_ONE&limit=...` 按升序获取截至快照的最新一页。`limit` 有效范围为 `1..=256`（默认 `40`），单页响应体上限 1 MiB（超出返回 `413`）。向更早翻页传 `next_before` → `before`（排他），向更新翻页传 `next_after` → `after`（排他；有界扫描触顶时可能返回空页并附带续页游标）。

- **活动历史与回退组**：`entries` 仅含活动对话；`rewind_groups`（默认空）为摘要列表，每项含 `rewind_event_id`、原始位置 `target_event_id`、`agent` 及可选 `turn_number`。组标题在目标原始时间线位置与活动条目共享页预算，双向翻页均将同位置标题保持在一起；若标题本身超出 `limit`，则单独占一页（受字节上限约束）。
- **通用字段与条目类型**：每条记录含持久 `id`、`agent`、可选 `turn` / `turn_number` / `ts`（RFC 3339）/ `turn_started_at_ms` 及 `type`：

| `entry.type` | 关键字段与投影说明 |
|---|---|
| `user` | `agent` 为接收方，`source` 为[输入来源](events.md#输入来源)（与 `pending[].input` 同结构；仅 `source.kind: "user"` 为人类输入，委派任务与结果按 `source.identity.request` 匹配）；附带输出引用时含 `values`，含附件时带 `has_images: true`。 |
| `assistant` | 模型可见答复文本；Provider 公开思考时可含 `reasoning_preview`。 |
| `tool_call` / `tool_result` | 工具调用与结果；`tool_result` 可含摘要、结构化详情与 `output_id`。 |
| `question` / `question_reply` | 提问与答复；`question_reply` 含原 `turn`、`request_id`、`question_text`、`command_id`、`text`，后续接纳不再新增 `user` 条目（用户另发同文消息仍为独立事件）。参见[等待与回复](../how-it-works/sessions.md#等待与回复)。 |
| `permission` / `permission_reply` | 授权请求与裁决；`permission` 含 `approval_kind`（`tool` / `script`）及原始 `request`。 |
| `status` | 取消或中断状态（`status: "interrupted"` / `"cancelled"`）。显式打断含 `execution_id`、`stop_source`、上限 64 KiB 或 `null` 的 `text` 与 `truncated`（原始日志以 `stop_event_id` 关联 `turn.cancelled`），并在该条目冻结 `turn_summary`；原始 `turn.interrupted`（流输出文字后失败）同样投影为 `type: "status"`（`status: "interrupted"`），以 `text` 存原因并附带上限 64 KiB UTF-8 `partial_reply` 与 `truncated`（用于渲染中断输出并替换预览）。 |
| `error` | 原始 `model.error` 投影，含 `code`（对应原始日志 `error_kind`）、`text`（Provider 诊断）与 `request_id`。 |
| `retry` | 重试决策条目，含结构化 `retry` 对象（当前活动以快照为准）。 |
| `catalog_changed` / `compaction` | 目录变更或上下文压缩记录；若压缩先提交，变更并入 `compaction`。两者 `catalog_changes` 均只列变动类别（`tools` 和/或 `skills`）。 |
| `turn_summary` | 已结算 Turn 汇总：`tool_calls`（含待授权调用）、可用 `elapsed_ms`、所有模型请求均报告时的 `input_tokens` / `output_tokens` 及成对计数算得的 `cache_hit_percent`（显式打断后追加的入账只更新 Agent 总量，不改写已冻结条目）。 |
| `job_finished` | 后台 Job 终态条目，字段见[后台 Job](#后台-job)。 |

- **用户消息选择器与草稿读取**：`/history?user_only=true` 返回最多 512 字符预览及空 `rewind_groups`（触及字节预算时页可能不满但仍带 `next_before`）。按需取原始全文与图片：已提交消息用 `GET /sessions/{id}/events/{event_id}/draft?workspace=...&agent=...`，排队中消息用 `GET /sessions/{id}/queued/{input_id}/draft?workspace=...&agent=...`（`input_id` 填原命令 ID），两者均返回 `{text, images}`。

### 3. 展开回退组与历史跳转

- **展开回退组**：`GET /sessions/{id}/history/rewinds/{rewind_event_id}?workspace=...&agent=...&before=...&limit=...`（`agent` 必填且须匹配该组，`before` 排他，`limit` 同 `/history`，有效范围 `1..=256`、默认 `40`），返回与普通历史同投影的 `entries` 与 `next_before`。重叠区间内每条记录仅归属同一 Agent 首个适用回退；只读展开不改动活动历史或模型上下文，后续回退亦不删除早期组页面。
- **跳转目的地**：`GET /sessions/{id}/history/destinations`（`workspace`、`agent`，可选 `before`、`limit` 范围 `1..=256`、默认 `40`）返回从新到旧的 `points` 与排他 `next_before`。每项含 `event_id`、`turn`、显示 `number`、可选 `preview`、`current_branch`、`can_continue`（为真时可将 `event_id` 作 `history_jump` 目标）及可选 `prompt_event_id`（可调草稿接口取完整文本与图片，含已保存 Turn）。纯对话切换按需暂停活动执行并保留排队输入。
- **文件恢复预览**：`GET /sessions/{id}/history/destinations/{event_id}/files`（`workspace`、`agent`）返回 `changes`（`path`、`remove`、增删行数或 `null` 的 `lines`）、`skipped` 与 `fingerprint`。将确认后的 `fingerprint` 传入 `history_jump.file_restore` 即可恢复文件，省略则保持文件不变。

### 4. 订阅实时观察流（`/observe`）

连接 `GET /sessions/{id}/observe?workspace=...&agent=...&after=CURSOR` 接收快照之后的 NDJSON 流（省略 `agent` 观察整个 Session）。仅从已提交记录推进续读游标，断开或落后时从最后已提交游标重连。

| 帧 `type` | 关键字段与处理方式 |
|---|---|
| `committed` | 含 `id`、`kind`，及适用的 `agent`、对话 `entry`、`state_changed`、`operation`、`settlement`。`live_commit` 标记接入日志头之后的新提交（区分新事件与追赶回放）。`delivery` 报告队列变更：`accepted`（按接纳顺序排列各输入 `receipt.event_id` 的 `receipt_ids` 及含 steering 的 `turn`）、`withdrawn`（`input_id`）、`replaced`（`input_id`、`replacement_id`）；`message_rewind` / `history_jump` 含 `rewind_command_id` 恢复草稿；多条委派结果共用回执 ID 时刷新队列快照。 |
| `live` | 含 `agent`、`execution_id`、`turn`、`cursor`、可选 `turn_number` 与临时 `event`（核对标识并在已提交结果到达后替换预览）。设 `include_agent_activity=true` 订阅单 Agent 时可接收同会话其他 Agent 动态（增量文本与结算预览上限 512 字节，工具输出省略，重连后由摘要给末条预览）。 |
| `workspace_permission` | 含 `mode`（`"full"` / `"ask"` / `"read-only"` / `null`）；流接入及工作区权限模式变化时推送。 |
| `lagged` | 含跳过的临时观察数 `skipped`；持久状态仍可完整读取。 |
| `heartbeat` / `error` | 保活心跳或流级错误。 |

`live` 帧中常见 `event.type` 说明：

| `event.type` | 关键字段与语义 |
|---|---|
| `text` | `content`：可见回复增量文本（同会话其他 Agent 截断至 512 字节）。 |
| `reasoning_preview` | `content`：单 Agent 订阅模式下追加的思考正文或摘要增量。 |
| `reply_preview` | `event.phase`、`event.content`、`event.truncated`、`output_bytes`、`output_tokens` 及可选 `preparing_file_contents`；原地替换内存预览再接后续增量（前缀捕获与新增量订阅共享同一接入边界）。 |
| `model_output_usage` | `output_tokens`：更新所选 Agent 当前请求的累计输出 token 计数。 |
| `tool_io` | `id`、`phase`：原生文件或保留输出 I/O 实时阶段。 |
| `thinking` / `tool_arguments` | 仅表活动阶段（`tool_arguments` 可带 `preparing_file_contents: true`）；工具执行仍以已提交派发为准。 |

## 原始事件与工具输出

- **原始日志审计**：`GET /sessions/{id}/events?workspace=...&after=0&limit=100` 返回 `events`（每条含 `id` 与 `payload`）与 `next_after`；`limit` 有效范围 `1..=256`（默认 `100`）。可选 `agent` 在扫描页内过滤，无匹配时 `next_after` 仍前进。日志结构见 [Session 事件](events.md)。
- **反向分页**：传 `reverse=true` 取最新页，或 `before=<id>` 取严格小于该 ID 的记录；页内保持 ID 升序，最旧已扫描 ID 位于 `next_before`。只要游标推进（即使过滤后页为空）就继续翻页。Rust 客户端 `events` 与 `events_before` 均支持可选 Agent；审批记录随所属 Turn 的 Agent 归档。
- **保留输出读取**：`GET /sessions/{id}/outputs/{output_id}` 传 `workspace` 及可选 `agent`（默认 `main`）、`offset`、`max_bytes`（Agent 须持有或获分享该输出）。数据块位于 `output`，当 `output.has_more` 为 `true` 时传 `output.next_offset` 续读。参见[保留输出](tools.md)。

## 后台 Job

所有 Job 路由均须传 `workspace`。

- **列表与查询**：
  - `GET /sessions/{id}/jobs`：已认证 Host 可查全 Session 或加 `agent` 限定归属。首页 `jobs` 先列全部运行中 Job，再列最近最多 64 条已结算 Job；非空 `next_before` → `before` 翻查更早已结算项；组内新到旧排序，刷新首页获取变化。
  - `GET /sessions/{id}/jobs/{job_id}` 与 `DELETE /sessions/{id}/jobs/{job_id}` 均须传归属 `agent`（模型工具仅限调用者自身）。单项查询直接返回快照（含可用终态 `result`；存在 `output_id` 时可通过输出端点读取保留的命令输出）；未知 ID 或跨 Agent 访问返回 `404` + `job_not_found`。两个 `GET` 接口均可直接读取已关闭 Session 而无需打开它。
- **取消与终态**：`DELETE` 等待目标结算后返回结果快照；对已终结 Job 重复请求返回原结果；对当前服务未打开 Session 中未终结的 Job 发起 `DELETE` 返回 `409` + `job_not_active`。
- **请求来源与停止归因**：
  - 取消查询参数与停止执行命令接受 `requester`：`user`（用户直接操作）或 `host`（默认，自动化操作），仅作归因不授予权限。
  - 停止记录、工具事实与 Job `result.stop_source` 区分 `user`、`host`、`agent`、`new_input`（脚本在下步操作前暂停以处理新消息，非用户取消）、`timeout`、`session_closed`、`unknown`（正常结束无需该字段）。须分别核对终态、退出码或信号及 `cleanup_incomplete`。
- **快照字段与观察事件**：
  - 观察帧报告 `job_started`、`job_output_published`、`job_finished`，供 Host 刷新列表而无需接收其他 Agent 的工具正文。错误 `job_not_found` 与 `job_not_active` 在可选字符串映射 `parameters` 中返回请求的 `agent` 与 `job_id`（按 `code` 选文案，保留 `message` 供诊断）。
  - 快照保留原始 `title`（跨状态不变）与当前/终态 `summary`。Host 快照可含受限 `command`（`CommandInvocation`，含 `program` 与字面 `args`，可见范围同归属 Agent 工具输入，脚本与超长命令省略，仅作数据展示严禁拼接执行；模型回执与 Agent 列表不含此字段）。`elapsed_ms` 自派发起算（运行中为观察时刻耗时，终态为至结算耗时）；`started_at` / `finished_at` 为事件游标；`timeout_ms` 为原始总期限；超时且清理确认者状态为 `timed_out`。
  - 归属 Agent 的历史与观察流包含 `job_finished` 条目（含 `job_id`、`status`、`summary`、`stop_source`、`cleanup_incomplete`、原 `turn`、可用 `elapsed_ms`、可选 `output_id`，命令类另含结构化 `command` 耗时与终止事实），可在原 Turn 结束后送达。

## 命名值

- **列出**：`GET /sessions/{id}/values?workspace=...&agent=...` 返回 `{ "values": [...] }`，每项含 `name`、`kind` 与 `reference`（`id`、`offset`、`bytes`）；用同一 Agent 调输出端点读正文。
- **保存与替换**：`PUT /sessions/{id}/values/{name}` 接收 `{workspace, agent, source, replace?}`（`replace` 默认 `false`）。`source` 含 `kind` 与 `value`，支持四种类型：`text`（UTF-8 字符串）、`json`（JSON 值）、`bytes`（字节数值数组）、`output`（已有输出 ID）。新 Session 可附带 `create` 配置初始 `main` Agent 以便首条输入前写入；响应返回已保存元数据。
- **绑定输入**：向已有 Agent 发送 `send` 时，可在 `values` 中传入所选 `reference` 对象绑定到本次输入。参见[命名会话值](tools.md#命名会话值)。

## 查找模型和工作区

- **`/models`**：返回 `default_model`（连接与模型对）、`connections`（订阅连接可用时含带账号别名与脱敏邮箱的 `subscription_label`）与 `models`（`connection`、`model`、`purpose` 及解析后的请求 URL、设置、能力、输出或解析错误）。
- **`/models/resolve`**：同时传 `connection` 与 `model` 显式选中模型，支持覆盖 `reasoning_effort`、`service_tier`、`output`、`max_output_tokens`；返回的 `selection` 区分模型声明与适配器实际媒体支持。
- **工作区发现**：`/workspaces` 返回 `workspaces`；`/workspaces/resolve` 将已有绝对目录作为 `workspace` 解析为规范路径；`/workspaces/files` 与 `/workspaces/skills` 支持 `query` 筛选，分别返回工作区相对路径 `paths` 与含名称和描述的 `skills`。
- **匹配排序规则**：Session `search` 与两项工作区 `query` 均不区分大小写按序匹配字符，完整匹配与前缀匹配优先；查询含超过 16 个不同词时按整段字面匹配；留空保持原序。`/workspaces/skills` 将名称匹配排在描述匹配之前，最多返回前 40 条。
