# HTTP 服务接口

终端与脚本客户端共用 HTTP Session 契约。服务负责执行，并在服务端机器上解析工作区、模型选择和模型凭据。观察客户端断开后，服务可以继续执行，客户端随后仍可重连。[运行服务](../guides/run-the-server.md)

## 认证与版本

客户端访问接口时发送 `Authorization: Bearer TOKEN`，回环连接也需要认证。显式启动的服务使用其配置的访问令牌。服务的默认工具策略信任已认证用户，允许文件和命令工具。

公开的 `GET /health` 返回 `ok: true` 和服务端构建版本 `version`。客户端直接使用当前 HTTP 契约。缺少令牌或令牌无效时返回 `401` 和 `auth_required`。受管服务还会检查回环主机和请求提供的来源。

## 接口一览

| 方法 | 路径 | 用途 |
|---|---|---|
| `GET` | `/health` | 服务存活状态与构建版本 |
| `GET` | `/service/status` | 生效的服务身份与活动 |
| `GET` | `/service/model-default-plan` | 根据受管服务配置验证仅本地写入的模型默认计划 |
| `POST` | `/service/restart` | 请求受管服务释放 Session 后退出，以便正常替换 |
| `GET` | `/sessions` | 列出保留的 Session，可按 `workspace` 或 `search` 过滤 |
| `DELETE` | `/sessions/{id}` | 删除已关闭的 Session |
| `POST` | `/sessions/{id}/commands` | 提交持久命令 |
| `GET` | `/sessions/{id}/receipts/{command_id}` | 查找已提交的命令回执 |
| `GET` | `/sessions/{id}/agents` | 查看工作区内该 Session 的 Agent 摘要 |
| `GET` | `/sessions/{id}/snapshot` | 与已提交游标对应的 Agent 和队列状态 |
| `GET` | `/sessions/{id}/memory` | 查看选中 Agent 当前可编辑的 Memory 文档 |
| `GET` | `/sessions/{id}/history` | 读取游标之前或之后的对话条目 |
| `GET` | `/sessions/{id}/history/destinations` | 列出可以编辑消息或继续对话的轮次 |
| `GET` | `/sessions/{id}/history/destinations/{event_id}/files` | 预览已结束的轮次之后可核验的工作区改动 |
| `GET` | `/sessions/{id}/history/rewinds/{rewind_event_id}` | 只读查看一次已提交的消息回退，不改变活动历史 |
| `GET` | `/sessions/{id}/observe` | 观察游标之后的已提交条目和临时进度 |
| `GET` | `/sessions/{id}/events` | 分页读取原始已提交事实 |
| `GET` | `/sessions/{id}/outputs/{output_id}` | 有界读取保留的工具输出 |
| `GET` | `/sessions/{id}/jobs` | 列出会话的后台 Job 或按所属 Agent 筛选 |
| `GET` | `/sessions/{id}/jobs/{job_id}` | 查看 Job 及可用的结果 |
| `DELETE` | `/sessions/{id}/jobs/{job_id}` | 取消 Job 并返回其终态 |
| `GET` | `/sessions/{id}/values` | 列出所选 Agent 的命名值 |
| `PUT` | `/sessions/{id}/values/{name}` | 绑定命名值或显式替换来源 |
| `GET` | `/models` | 已配置的模型目录 |
| `GET` | `/models/resolve` | 解析候选 Agent 配置的生效设置 |
| `GET` | `/sessions/{id}/permissions` | 列出各 Agent 的审批类型 `kind`、待审批请求 `request`、可选的 `job_id` 和表示该轮是否在等待这次决定的 `blocks_turn` |
| `GET` / `PUT` | `/workspaces/permissions` | 读取或设定工作区权限模式 |
| `GET` | `/workspaces` | 列出工作区 |
| `GET` | `/workspaces/resolve`、`/workspaces/files`、`/workspaces/skills` | 解析服务端路径，或查找工作区文件与 Skill |

状态响应包含构建版本 `version`、`instance_id`、`pid`、生效的 `data_dir` 和 `config_path`、`draining` 以及 `busy`。使用配置文件时，`config_sha256` 标识服务已加载的文件版本，`config_default_model` 给出服务从该版本解析的默认连接与模型。受管服务重启返回 `202` 表示已释放 writer，进程正在停止。`409` 和 `service_busy` 在 `busy` 列出正在进行的工作，包括运行中的 Job。受管客户端会等旧进程释放服务租约后启动替代进程。

`GET /service/model-default-plan` 适用于已加载配置文件的受管服务。它要求 Bearer 认证，接受 `connection`、`model` 和 `config_sha256` 查询字段。服务在自身环境中核对活动配置里的连接和精确模型 ID。响应含 `config_sha256`，需要显式保留原默认模型时也含 `register_previous_default`。客户端可依据响应执行带并发保护的本地配置编辑。这个接口只检查文件，返回 `Cache-Control: no-store`。

要集中显示各 Agent 的审批，包括脚本和后台 Job，请使用会话的待审批列表。Web 客户端会显示请求所属的 Agent，并把答复发给 `request.conversation`。重连或在其他客户端完成审批后，应刷新列表。

两个权限接口都通过查询参数接收 `workspace`。工作区权限模式为 JSON 字符串（`"full"`、`"ask"` 或 `"read-only"`）。尚未保存时 GET 返回 `null`。PUT 接收模式字符串并更新该工作区已打开的 Session。返回的 `approvals` 中，`kind` 为 `tool` 表示直接工具调用，`script` 表示脚本内的操作。请求 ID 只用于匹配。等待同一请求期间，所属 Job 和是否阻塞 Turn 都可能变化。发送包含请求 Agent 和 ID 的 `reply_permission` 命令来回复。

## 命令与回执

首次发送前选定唯一的 Session ID 和命令 ID。请求体包含服务端工作区的绝对路径、目标 Agent 地址和命令标识。向新 Session 发送时，在 `create` 中写入 Agent 初始配置。

`send`、`replace_queued` 和 `reply_question` 可带 `channel` 渠道名称，未知时省略。名称最多 64 个 UTF-8 字节，至少含一个字母或数字，也允许内部空格和 `.-_+`。模型可以看到名称，请勿填入凭据或用它判断权限。

`send` 可携带 `images` 数组。每个元素包含 `label`、`offset` 和 `data`。`label` 必须出现在 `text` 的指定 UTF-8 字节偏移处，`data` 是 PNG 或 JPEG 的 Base64 数据。每条消息最多四张，编码前每张最多 1 MiB。图片保存在 Session 下，归接收 Agent 所有，只允许有图像输入能力的路由接纳。命令身份校验同时覆盖文本和图片内容。

图片可以带上 `source_dir`，例如 `"source_dir": "docs/screens"`。使用相对工作区的目录路径，以正斜杠分隔，UTF-8 编码后最多 4,096 字节。图片位于根目录或来源不明时，省略此字段。该目录参与命令身份校验，用于查找提交时工作区中的[项目指令](config.md#prompt-文件与项目指令)。图片内容始终取自 `data`。

`set_context_limit` 使用同一个命令与回执接口。`tokens` 为正整数时设置上限，为 null 时恢复默认。`session: true` 修改跟随会话的 Agent 共用的设置。`agent` 仍应指向已有 Agent，用来关联回执。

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

设置 `create: {}` 使用 Session 默认值。服务端默认给 `main` 开启 [Agent 记忆写入](../how-it-works/memory.md)。要显式选择，在 `create` 中同时填写 `connection` 和精确 `model` ID，例如 `{"connection":"work","model":"your-model-id"}`。已有 Agent 可通过 `configure` 切换。Agent 的上下文和设置会跨客户端保留。[SDK 模型选择](sdk.md#操作)

| 命令 `type` | 其他字段 | 行为 |
|---|---|---|
| `send` | `text`，可选 `timing`、`create`、`values` 和 `original_message` | 持久投递。默认的 `steer` 允许输入在安全边界加入当前 Turn，`next_turn` 等待下一轮。向已有 Agent 发送修改时，`original_message` 指向可见用户消息的事件 ID。一次回执同时确认对话回退和新版投递。 |
| `create_agent` | `config`、可选的 `title` | 按地址创建拥有独立上下文的 Agent。 |
| `rename_agent` | `title` | 修改指定 Agent 的对话标题，不启动工作。 |
| `configure` | `config` | 在安全边界修改模型或默认值。 |
| `reply_question` | `request_id`、`text` | 回答精确的待决问题。 |
| `memory` | `action` | 审核变更、编辑笔记或设置项目记忆模式。 |
| `reply_permission` | `request_id`、`allow` | 决定精确的待决授权。 |
| `withdraw` | `input_command_id` | 撤回排队输入或返回其当前状态。 |
| `replace_queued` | `input_command_id`、`text`、可选 `image_markers` | 替换排队消息的文本和附件，保留队列位置和投递时机。 |
| `rewind_message` | `target_event_id`，可选 `text` 和 `restore_files` | 回到指定用户消息之前。传入的原文须与记录一致。 |
| `history_jump` | `target_event_id`，可选 `file_restore` | 从该结算游标对应的已结束 Turn 续接所选 Agent 的对话。 |
| `compact` | | 压缩所选空闲或已中断的 Agent 的较早上下文。通过 `compaction` 历史条目观察进度和结果。重试失败的压缩时使用新的命令 ID。 |
| `restore_context` | | 撤销所选 Agent 最近一次仍生效的压缩，保留可见消息。 |
| `advance` | | 显式继续 Agent 的工作。 |
| `cancel` | `execution_id`, `requester` | 停止观察到的那次执行，等待清理并暂停排队输入。 |
| `interrupt` | `execution_id`, `requester` | 打断观察到的执行，在成功清理后继续处理符合条件的排队输入，不重试被打断的 Turn。 |

命令成功时返回含 `ok`、`receipt` 和 `replayed` 的 JSON。回执包含 `command_id`、`event_id` 和 `agent`。输入命令可以报告 `status` 为 `queued`、`accepted` 或 `withdrawn`。持久回执表示已经投递。运行时分别记录输入被哪个 Turn 接纳以及该 Turn 的结算结果。

Rust 客户端使用 `Action::CreateAgent { config, title }` 或 `Action::RenameAgent { title }`，两者遵循相同的[标题规则](sdk.md#操作)。创建时 `title` 和 `config` 同级。改名后，`agent` 字段仍填写 Agent 地址。

在给已有 Agent 发送输入的同时修改模型选择时，传入 `config_patch`。若脚本需要在已有 Session 中创建缺失的 Agent，还要传入 `create_agent_if_missing: true`。新 Session 使用 `create` 设置初始 Agent，也可以用 `prompts_dir` 指定服务端自定义 Prompt 资源的绝对路径。

通过 `send` 的 `bootstrap_skill` 为该条输入指定 Skill，在接纳时应用。

`image_markers` 中的每个元素使用原附件的 `label` 和编辑后的 UTF-8 字节偏移 `offset`。替换时会移除未列出的附件。

`replace_queued` 在同一次提交中记录新回执，并将原输入标为已撤回。若原输入已经接纳或因其他原因离开队列，命令返回 `409` 和 `input_not_queued`。

如果没有收到响应，带上 `workspace` 查询回执接口。缺失的回执返回 HTTP `404` 和 `receipt_not_found`。重发时，保持原 Session、Agent、命令标识和请求内容。原请求带了 `channel`，重发时也要带上相同的值。重放已提交命令会返回原回执。以相同的命令标识提交冲突内容会返回 HTTP `409`。`?replay_only=true` 用于校验重放请求，命令尚未提交时返回 `receipt_not_found`。

重发已保存的审批决定不会启动执行。如果服务端保存决定后就退出了，等有执行名额时用 `advance` 继续。Agent 仍处于停止状态时，重发停止前已排队的输入不会唤醒它。

客户端错误返回 `{"ok":false,"code":"...","message":"..."}`。无效请求返回 `400`，不存在的资源返回 `404`，冲突操作返回 `409`，执行名额耗尽返回 `429`。过期的执行标识或不匹配的回复会触发冲突。投递结果不确定时，保留原命令标识用于重试。

### Memory 操作

读取所选 Agent 快照里的 `agent.memory`。它包含已提供的文档 `supplied`、跳过的范围 `unavailable`、近期变更 `updates` 和项目模式 `mode`。每份文档包含 `scope`、`version`、过滤后的 `content` 和可检查的 `entries`。即使标为 `stale`，条目仍可保留原文、`origin` 和文件 `reference`。用 `content` 展示实际进入上下文的内容。每项变更含 `id`、`status`（`saved`、`suggested`、`rejected` 或 `undone`）、`change` 以及观察到的文档 `version`。工具操作错误见工具结果。

通过 `GET /sessions/{id}/memory?workspace=...&agent=...` 按需读取当前可编辑文档。两个查询参数均为必填。响应为 `{"ok":true,"workspace":"...","documents":[...]}`。返回的 `workspace` 指向所选 Agent 的项目，可能与查询参数和命令外层的 Session 工作区不同。`main` 可查看全局和项目文档，其他 Agent 可查看各自的项目文档。编辑时使用对应文档的 `version`。

使用常规命令结构，指定 `type` 为 `memory` 并提供一个 `action` 对象。执行 `edit` 或 `set_mode` 时，将文档响应中的 `workspace` 原样填入 `action.workspace`。若 Agent 已切换项目，即使文档版本相同，服务端也会拒绝改动。请重新加载文档并核对目标，再提交新命令。重用命令 ID 重试时，动作和目标都必须保持一致。

| `action.kind` | 字段 |
|---|---|
| `set_mode` | `workspace` 和 `mode`，其中 `mode` 取 `auto`、`suggest` 或 `off` |
| `accept`、`reject`、`undo` | 此 Agent 近期匹配变更的 `id` |
| `edit` | `workspace`、`scope`（`project` 或 `global`）、`version`，以及不带列表标记的单行 `before` 和 `after`。`before: null` 表示新增，`after: null` 表示删除。新增时 `version` 可为 `""`。只有 `main` 能管理全局条目。 |

## 快照、历史与观察

1. 请求 `/snapshot?workspace=...&agent=...`。JSON 响应包含 `session_id`、`workspace`、已提交 `cursor`、所选 `agent` 快照、`agents` 摘要、`pending` 输入和模型 `selection`。模型设置解析失败时返回 `selection_error`。Agent 快照可包含从已记录请求得到的 `last_model_route`。其中的端点以摘要表示。请求的服务档位已知时，`service_tier` 包含档位名称，由供应商使用默认档位时为 null。Agent 状态包含相应的执行标识、待答问题列表和待决授权。每个 Agent 快照及摘要均包含持久 `creation_event_id`，客户端可以据此按创建顺序展示，不受名称和当前活动影响。每个待接纳条目都含有 `receipt` 和 `input`。Agent 不存在时返回 `404` 和 `agent_not_found`。`/agents?workspace=...` 可直接取得所有 Agent 摘要及游标。加上 `progress=true` 可请求快照游标处已观察到的执行阶段。`progress.phase` 可以是 `waiting_for_model`、`thinking`、`streaming`、`tool_arguments`、`running_tools`、`waiting_for_job`、`retrying_model`、`retry_stopped` 或 `retry_decision_unknown`。`waiting_for_job` 阶段带有 `job_id`，标明自动转入后台并影响下一次模型请求的前台工具。快照的 `reply_preview` 以及实时 `tool_arguments` 或 `reply_preview` 事件中的可选 `preparing_file_contents: true` 表示 provider 已识别文件写入工具，并不代表写入已开始。重试阶段会带有 `retry` 对象，包含尝试编号、失败类型、请求标识和可用策略元数据。停止重试时 `will_retry` 为 `false`。

对于原生文件 I/O 和保留输出读取，快照可带有以工具调用 ID 为键的 `tool_io`。阶段包括 `waiting_for_capacity`、`waiting_for_worker`、`executing` 和 `confirming_after_timeout`。实时 `tool_io` 事件携带同样的阶段及调用 `id`。派发记录本身只表明调用已经交给执行器。

2. 请求 `/history?workspace=...&agent=...&before=CURSOR_PLUS_ONE&limit=...`，取得截至该快照、按升序排列的最新一页。用返回的 `next_before` 读取上一页。`before` 为排他游标。`entries` 只包含活动对话历史；单独的 `rewind_groups` 默认是空数组，包含 `rewind_event_id`、原始时间线位置 `target_event_id`、`agent`、以及可选的显示轮次 `turn_number`。组标题按目标消息的原始位置与活动条目共同分页。两个方向翻页都保留同一位置的全部组标题。仅这些标题就超过 `limit` 时，它们单独占一页，仍受字节上限约束。重试决定以 `type:"retry"` 条目及结构化 `retry` 对象呈现。当前进度请查看快照。事件提供记录时间时，`ts` 为 RFC 3339 时间戳。
3. 展开某组时按需请求 `/history/rewinds/{rewind_event_id}?workspace=...&agent=...&before=...&limit=...`。必须提供与该组匹配的 `agent`。`before` 是可选的排他游标，`limit` 与 `/history` 一样有界。响应包含 `entries` 和 `next_before`，并复用普通历史条目的显示投影。重叠范围中的每个条目只归属于同一 Agent 的第一个适用回退。只读分页不会把隐藏条目放回活动历史或模型上下文；后续回退也不会使早期回退组无法查看。

向较新的历史翻页时，传入排他游标 `after`，用返回的 `next_after` 继续。扫描触及上限时，响应可能没有条目但仍包含续页游标。轮次的首次接纳时间可用时，历史条目包含 `turn_started_at_ms`，客户端可在任意页显示本轮累计用时。

可用清单变化时，当前 Agent 的历史会有一条 `catalog_changed`。如果同一次请求先完成了压缩，变化信息会并入 `compaction`。两种记录的 `catalog_changes` 都只列出变化类别（`tools`、`skills`）。

活动用户消息选择器可用 `/history?user_only=true`。该模式返回每条最多 512 个字符的消息预览，`rewind_groups` 为空数组。扫描达到字节预算时，页面可能没有填满，但仍有 `next_before` 可继续。用 `GET /sessions/{id}/events/{event_id}/draft?workspace=...&agent=...` 读取原始用户文本及附件。响应包含 `text` 和 `images`。对于仍在队列中的输入，`GET /sessions/{id}/queued/{input_command_id}/draft?workspace=...&agent=...` 返回同样的结构。带附件的历史条目会携带 `has_images: true`，客户端可按需读取图片。
4. 连接 `/observe?workspace=...&agent=...&after=CURSOR`，接收包含快照之后提交记录的 NDJSON。省略 `agent` 可以观察整个 Session。从已提交的条目更新续读游标。断开或落后时，从最后的已提交游标重连。对所选 Agent 设置 `include_agent_activity=true`，同一订阅即可收到其他 Agent 的活动。其增量文本及结算预览有长度上限，工具输出仅在切换到对应 Agent 后提供。重连后，Agent 摘要提供最近的输出或错误预览。

观察流接入时记录日志头。之后提交的事件会标记 `live_commit`，客户端可用它区分新事件和追赶回放，再决定是否提醒。

所选 Agent 的 `agent.usage` 包含累计 token 数，以及报告输入或输出量的请求数。`cache_measured_input_tokens` 和 `cache_measured_read_tokens` 分别汇总同一批提供有效成对计数的请求中的输入与缓存读取量。有测量时，`latest_request` 提供同一次请求的输入输出用量、已知总窗口、生效输入上限（`input_limit_tokens`）和耗时。`latest_context` 保留当前上下文中最近一次输入量测量，有已知上限时一并提供。`measured_output_tokens` 和 `measured_elapsed_us` 汇总同一批同时测得输出量和耗时的请求。`ttft_total_us` 是等到首次输出的总微秒数，`ttft_requests` 是对应的请求数。有测量时，`latest_request.ttft_us` 给出该次请求等到首次输出的微秒数。快照的 `context` 字段显示下一次新请求的上下文设置和上限。[终端用量字段](cli.md#终端界面)

快照的 `session_costs` 汇总同一游标下所有保留的 Agent。`reported_nanodollars` 和 `estimated_nanodollars` 的单位是十亿分之一美元。`unknown_requests` 是金额未知的请求尝试数。

有记录时，`agent.turn_started_at_ms` 是最近轮次首次接纳输入的时间，单位为自 Unix 纪元起的毫秒数。轮次结算后，`agent.turn_elapsed_ms` 提供该轮最终耗时，单位为毫秒。新轮次的已提交 `inputs_accepted` 帧也可带有 `turn_started_at_ms`。

`committed` 行包含 `id` 和 `kind`，适用时还包含 Agent 地址、对话条目或状态变更标记。`live` 行包含 `agent`、`execution_id`、`turn`、`cursor` 和临时 `event`。核对它们与当前视图的标识，收到正式结果后替换临时预览。`lagged` 行包含跳过的临时观察数 `skipped`。观察流还可以发送 `heartbeat` 或 `error` 行。观察落后后仍可读取持久状态。

`GET /sessions/{id}/history/destinations` 接受 `workspace`、`agent` 和可选的 `before`、`limit`。响应包含从新到旧排序的 `points` 和排他的 `next_before` 游标。每个位置包含 `event_id`、持久 `turn`、显示轮次 `number`、可用的输入 `preview` 以及 `current_branch`。`can_continue` 为真时，可用 `event_id` 作为 `history_jump` 的目标。可用时，`prompt_event_id` 指向原始用户消息。用该事件 ID 调用草稿接口，可读取完整文本和图片，包括已保存的轮次。只切换对话时会按需暂停当前执行，并保留排队输入。

`GET /sessions/{id}/history/destinations/{event_id}/files` 接受 `workspace` 和 `agent`，返回 `changes`、`skipped` 和方案 `fingerprint`。每项改动包含 `path`、`remove` 和 `lines`（增加、删除的行数，或 null）。将确认过的指纹传给 `history_jump.file_restore` 即可应用预览，省略该字段则保留文件。

已提交帧通过 `delivery` 报告队列变化。`accepted` 的 `receipt_ids` 按接纳顺序列出各输入的 `receipt.event_id`，帧的 `turn` 指明接纳它们的轮次，包括运行中接纳的 steering 输入。`withdrawn` 带有 `input_id`，`replaced` 带有 `input_id` 和 `replacement_id`。`message_rewind` 和 `history_jump` 帧带有 `rewind_command_id`，发起回退的客户端可在提交时恢复未发送的草稿。若多条委派结果共用同一回执事件号，请刷新队列快照，确认哪些请求仍在排队。

带 `progress=true` 的快照可以包含所选 Agent 的 `reply_preview`，其中有 `execution_id`、`turn`、可选的 `turn_number`、`phase`、`text` 和 `truncated`。阶段为 `thinking`、`streaming` 或 `tool_arguments`。文本是活动请求的可见回复 UTF-8 前缀，最多 64 KiB。`truncated` 表示回复已经超过保留前缀的上限。所选 Agent 的可选字段 `reasoning_preview` 保存服务方公开的思考文字或摘要的有界前缀。Responses 可通过流或最终输出中带类型的思考和摘要文本提供这些内容。不透明思考状态仅用于报告活动，并留在 provider 重放记录中。实时 `reasoning_preview` 事件追加文本，已提交的助手条目也可包含此字段。

重试进度来自持久化的 [`runtime.model_retry` 记录](events.md#runtimemodel_retry-载荷)。`phase` 标识重试阶段，`will_retry` 表示运行时是否计划再次尝试。在 `phase:"waiting"` 阶段，可用 `delay_ms` 和事件时间戳 `ts` 计算剩余等待时间。

在同一快照游标处，`agents` 中其他 Agent 的条目也可包含 `progress.phase`。`streaming` 条目的 `progress.preview` 包含该 Agent 当前回复开头的 UTF-8 文本，最多 512 字节。`thinking` 与 `tool_arguments` 仅报告活动。

所选 Agent 的回复预览和对应的 `reply_preview` 事件包含 `output_bytes`，统计已观察到的可见回复字节，包括超出保留前缀的部分。如果有 `output_tokens`，它是上游为当前请求报告的最新累计输出量。实时 `model_output_usage` 事件更新所选 Agent 的同一个计数。每次新请求或重试从自己的计数开始。

指定 Agent 且设置 `include_agent_activity=true` 时，观察流也可以发送 `event.type` 为 `reply_preview` 的 `live` 行。阶段放在 `event.phase`，前缀放在 `event.content`，截断标志放在 `event.truncated`。用该前缀替换对应的内存预览，再应用后续增量。取得前缀与开始接收新增量共用同一接入边界。在此订阅范围内，实时 `thinking` 与 `tool_arguments` 事件仅报告活动。工具从已提交的派发开始执行。续读游标只随已提交记录推进。

历史条目包含持久的 `id`、Agent 地址、可选的 Turn 标识、在该 Agent 内的显示序号（已知时提供 `turn_number`），以及 `user`、`assistant`、`tool_call`、`tool_result`、`question`、`permission`、`question_reply`、`permission_reply`、`status` 或 `error` 等 `type`。`permission` 条目同时提供原始 `request` 和 `approval_kind`（`tool` 或 `script`）。工具结果可以包含摘要、结构化详情以及保留的 `output_id`。已提交条目也可以带有运行时 `operation` 或记录该轮结果的 `settlement`。

在 `user` 条目中，`agent` 标识接收者，`source` 记录[输入来源](events.md#输入来源)。`pending[].input` 与实时提交条目使用同一字段。只有 `source.kind: "user"` 表示用户本人输入。用 `source.identity.request` 关联两边对话中的委派任务和结果。

若有 `agent.pending_delegations`，其中的请求 ID 映射到接收方地址，直到委派者接纳对应结果。Agent 和摘要中的可选字段 `waiting_for_delegation` 给出当前实际等待的请求 ID。其他委派的结果可以先到，留在队列中。已接纳输入附带输出引用时，历史和实时观察条目的 `values` 保留这些引用。接收方的 `assignment` 标明当前正在处理的委派者 `sender` 和请求 `request`。查找阻塞本轮的提问或授权时，只跟踪匹配的委派。上一项结果被接纳前，接收方可能已经开始另一项任务。委派者停下来等某项结果时，状态变为 `waiting`。

接收任务的 Agent 和委派者共享一个服务端执行名额。即使委派者出错，只要接收方还在执行，它就保留这个名额。整组都暂停或结束后，其他任务才能使用这个名额。收到答复或委派结果返回后，服务端先取得名额再继续执行。

显式打断可以产生 `status` 为 `"interrupted"` 的 `status` 条目，包含 `execution_id` 和 `stop_source`，也会提供已知的轮次标识和序号。`text` 保留最多 64 KiB 的中断回复，未保留可见正文时为 `null`。`truncated` 表示中断回复超过上限。原始日志可用 `stop_event_id` 将 `turn.cancelled` 对应到停止记录。

如果 provider 流在输出文字后失败，`turn.interrupted` 历史条目会包含最多 64 KiB UTF-8 正文的 `partial_reply` 和 `truncated` 标志。将其显示为中断的回复并替换临时预览。独立的 `model.error` 条目保留 provider 诊断。

已结算的轮次可以有 `turn_summary` 条目。显式打断轮次时，`status` 条目中的摘要保留停止时已收到的计数。后续结算只更新 Agent 累计用量，不改写该条目。`turn_summary` 对象的 `tool_calls` 是已提交的工具调用数，包括等待授权的调用。可用测量包括从接纳到结算的 `elapsed_ms`、所有模型请求均报告相应计数时的 `input_tokens` 或 `output_tokens`，以及按成对输入与缓存读取计数计算的 `cache_hit_percent`。

Agent 快照和摘要中都有可为空的 `title`。提交 `agent_renamed` 操作时，`state_changed` 为 `true`，不会新增对话条目。刷新 Agent 摘要即可显示新标题。摘要的 `model` 是当前生效的模型 ID，未知时为 `null`。执行已绑定配置时，使用该配置中的模型，待生效的改动不会提前显示。

`assignment_task` 摘录当前 `assignment` 的任务，委派结束时清空。`admitted_task` 和 `queued_task` 分别摘录最近接纳的任务输入和仍在排队的最新任务输入。这些摘录长度有限，可为空，均不含问题回复。排队数量和待决事项分别读取 `pending_inputs`、`questions` 和 `permission`。

`questions` 按创建顺序列出待答问题。每项包含 `id`、`agent`、原 `turn`、`tool_call_id`、`text`、`options` 和布尔值 `required`。必答问题会阻止最终交付，Agent 仍可继续做不依赖答复的工作。重连时刷新快照并使用它的游标。

`question_reply` 历史条目带有原 `turn`、`request_id`、`question_text`、`command_id` 和 `text`。后续接纳不会再添加一条 `user` 记录。用户另发的同文消息仍是独立事件。[等待与回复](../how-it-works/sessions.md#等待与回复)

所选 Agent 的 `resume_blocked:true` 表示有工具结果未确认，无法正常继续；具体原因见 `last_error`。已提交的 `interrupt` 或 `cancel` 即使后续清理失败，也返回命令回执；清理失败由快照单独报告。

所选 Agent 可以通过 `job_cleanup_reviews` 给出有待复核的 Job ID（按复核顺序排列）。读取对应 Job 查看终态。显式的 `review_job_cleanup` 命令用 `job_id` 指定已检查的 Job。确认后解除该项复核，原 Job 和待发输入的回执继续可查。

回复 `ask_user` 或待决工具授权时，使用快照里的请求标识。并发的回复逐一核对同一待决请求。重开 Session 会保留待决请求和排队输入。已派发但没有确认结果的工具可能已经修改文件或触发副作用。继续中断的工作前检查工作区。[Session](../how-it-works/sessions.md)

## 原始事件与工具输出

`/events?workspace=...&after=0&limit=100` 返回 `events` 和 `next_after`，供核查原始事实。每条记录含 `id` 和 `payload`。可用 `agent` 过滤扫描页，即使没有匹配条目，`next_after` 也会前移。日志结构见 [Session 事件](events.md)。

用 `reverse=true` 读取最近一页，或用 `before=<id>` 读取 ID 小于指定值的事件。页内仍按事件 ID 升序排列，`next_before` 给出已扫描的最旧 ID，用于向更早的记录续页。只要游标还在前进，即使过滤后这一页为空，也应继续翻页。Rust 客户端的 `events` 和 `events_before` 都可指定 Agent。审批记录归属于该轮的 Agent。

通过 `/outputs/{output_id}` 读取已知工具输出，传入 `workspace` 及可选的 `agent`（默认 `main`）、`offset` 和 `max_bytes`。Agent 必须持有或收到过该输出。响应将数据块放在 `output` 中。当 `output.has_more` 为 true 时，传入 `output.next_offset` 续读。[保留输出](tools.md)

## 后台 Job

Job 路由均要求 `workspace`。已认证的宿主通过 `GET /sessions/{id}/jobs` 浏览整个会话，或增加 `agent` 限定所属 Agent。第一页先展示全部运行中任务，再展示最近最多 64 条已结算任务。将非空的 `next_before` 作为 `before` 读取更早的已结算任务。每页的 `jobs` 在组内按新到旧排列，刷新第一页可查看变化。单项查询和取消必须指定所属 `agent`。模型工具仍只操作调用者自己的任务。单个 Job 查询直接返回快照，终态 `result` 可用时一并返回。若快照包含 `output_id`，可通过输出端点读取保留的命令输出。查询未知 Job 或其他 Agent 的 Job 会返回 `404` 和 `job_not_found`。

取消 Job 的查询参数和停止执行的命令接受 `requester`。用户直接操作传 `user`，宿主自动操作传 `host`（默认）。该字段仅说明请求来源，不授予权限。停止记录、工具事实和 Job 的 `result.stop_source` 区分 `user`、`host`、`agent`、`new_input`、`timeout`、`session_closed` 和 `unknown`。`new_input` 表示脚本在下一次操作前停下，让 Agent 处理新消息。它不代表用户主动取消。正常结束无需此字段。应分别检查终态、退出码或信号和 `cleanup_incomplete`。

观察帧通过 `job_started`、`job_output_published`、`job_finished` 标记任务变化。订阅 Agent 动态的宿主可以据此刷新可见列表，无需接收其他 Agent 的工具正文。`job_not_found` 和 `job_not_active` 在可选的字符串映射 `parameters` 中返回请求的 `agent` 和 `job_id`。宿主按错误码选择解释，保留 `message` 用于诊断。

快照中的 `title` 在状态变化后仍保留原始显示标题。`summary` 描述当前执行状态或终态结果。

Host 的 Job 快照可包含 `command`，结构沿用 `CommandInvocation`，保留原始的 `program` 和逐项参数 `args`。它与所属 Agent 的工具输入具有相同的可见范围。脚本和过长的命令省略此字段。仅用于展示，不可拼接后执行。模型回执和 Agent 的任务清单不增加该字段。

`elapsed_ms` 从派发开始计时。查询运行中的任务会返回观察时的用时，查询终态任务会在有测量记录时返回截至结束的用时。`started_at` 和 `finished_at` 是事件游标。`timeout_ms` 给出已记录的原执行总期限。到期且确认清理的 Job 状态为 `timed_out`。

`DELETE /sessions/{id}/jobs/{job_id}` 等待指定执行结束并返回结果快照。对已终结的 Job 重复请求会返回已有结果。两个 GET 路由可以直接读取已关闭的 Session。若本服务尚未打开 Session，取消其中未终结的 Job 会返回 `409` 和 `job_not_active`。

归属 Agent 的历史和观察流包含 `job_finished` 条目，带有 `job_id`、`status`、`summary`、`stop_source`、`cleanup_incomplete`、原始 `turn`、可用的 `elapsed_ms`、`output_id`，命令结果还携带结构化 `command` 耗时和终止事实。此条目可能在对应的 Turn 结束后到达。

## 命名值

`GET /sessions/{id}/values?workspace=...&agent=...` 返回 `{ "values": [...] }`。每项含 `name`、`kind` 和 `reference`（`id`、`offset`、`bytes`）。使用同一 Agent 的输出端点可读取正文。

`PUT /sessions/{id}/values/{name}` 接受包含 `workspace`、`agent`、`source` 和可选 `replace`（默认 `false`）的 JSON 对象。`source` 包含 `kind` 和 `value`。`kind` 可取 `text` 表示 UTF-8 字符串、`json` 表示 JSON 值、`bytes` 表示字节数值数组，或 `output` 表示已有输出 ID。对于新 Session，可以用 `create` 传入初始 `main` Agent 的配置，在首次输入前保存。响应返回保存的值元信息。

对已有 Agent 使用 `send` 时，可在 `values` 中传入所选的 `reference` 对象。命令将这些精确引用绑定到提交的输入。见[命名会话值](tools.md#命名会话值)。

## 查找模型和工作区

`/models` 返回由连接和模型组成的 `default_model`，以及 `connections` 和 `models`。订阅连接通过 `subscription_label` 提供可用的账号别名和脱敏邮箱。模型包含 `connection`、`model`、`purpose` 以及解析出的请求 URL、设置、能力和输出，或解析错误。`/models/resolve` 可同时接收 `connection` 和 `model` 以显式选中模型，并支持覆盖 `reasoning_effort`、`service_tier`、`output` 和 `max_output_tokens`。返回的 `selection` 分别给出模型声明和适配器的媒体支持。

`/workspaces` 返回 `workspaces`。向 `/workspaces/resolve` 将已有目录的绝对路径作为 `workspace` 传入，可取得规范路径。`/workspaces/files` 和 `/workspaces/skills` 还接受 `query` 过滤参数，分别返回 `paths` 和 `skills`。匹配的文件是工作区相对路径，匹配的 Skill 包含名称和描述。

会话的 `search` 和这两个工作区接口的 `query` 都支持按顺序输入几个字母来查找，不区分大小写。完整匹配和前缀匹配优先。查询包含超过 16 个不同的词时，按整段原文查找。留空时保留各列表原有顺序。`/workspaces/skills` 优先展示名称匹配的 Skill，其次是描述匹配的，最多返回前 40 条。
