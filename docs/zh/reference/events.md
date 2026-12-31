# Session 事件

查看最近保存的答复直接运行 `kuku show SESSION_ID`；排查某条消息进入哪个 Turn 或某条命令是否执行，则检视 Session 目录下的 `events.jsonl`。

## 读取事件

```bash
kuku events SESSION_ID --limit 20 --json
kuku events SESSION_ID --kind tool.result --all --json
```

第一条输出最近 20 条记录，第二条列出全部已保存的工具结果。`stdout` 每行一条记录，包含 Session 内递增的 `id`、类型 `kind` 及可选时间戳 `ts`；分页信息输出至 `stderr`。

- **续读与筛选**：断线后将最后已提交记录的 `id` 传给 `--after`；用 `--before` 向前翻页、`--agent` 限定 Agent，或用 `--file PATH --all --json` 读取含已封存历史的本地日志。参见 [CLI](cli.md#kuku-events) · [服务端 API](server-api.md)。

## 跟踪输入回执

```bash
kuku events SESSION_ID --kind runtime.operation --all --json
```

1. **定位 Turn**：在 `inputs_accepted` 中找到首次在 `record.receipt_ids` 包含 `receipt.event_id` 的记录。若存在 `record.turn` 即为 Turn 编号，否则取该接纳事件的 `id`（多张回执可共用同一 Turn）。
2. **核对结算**：在 `turn_settled` 中按 `record.address` 与 Turn 匹配，读取 `status`（成功为 `idle`）、`output`、`error` 与 `usage`（最终交付答复可能不同于最后一条 `model.response`）。若执行被停止，另查 `agent_stopped` 与 `record.interruption.turn`。
3. **跟踪未结 Turn**：检查 `delegation_waiting`、`question_waiting`、`permission_waiting`、`script_permission_waiting` 及对应回复，或直接用 [SDK 回执接口](sdk.md#跟踪一次输入)查询当前结果。

- **批接纳与回退**：回执 ID 指向输入入队或被替换时的事件。即使命令 ID 很长，单次操作仍按顺序接纳整批输入；`message_indices` 以 0 起下标标出 `receipt_ids` 中本次仍需写入消息的项；`message_rewind` 在 `removed_receipt_ids` 中列出被撤回的回执。
- **共享回执的委派结果**：单次取消可能产出多条共用同一回执 ID 的委派结果。仅针对这些结果项，`result_request_ids` 与 `removed_result_request_ids` 按相同顺序列出原委派回执 ID；追踪特定结果时须按请求匹配。

## 跟踪一次工具调用

按 Agent、Turn 与 `tool_call_id` 串联一条调用的完整轨迹。例如，延迟工具的 `tool.call` 如下：

```json
{"tool":"call_tool","args":{"name":"mcp__repo__Second.echo","arguments":{"operation":"structured"}}}
```

- **调用链校验**：模型历史保留原始提议；在已提交批次的 `definitions` 中查找 `mcp__repo__Second.echo`，准备阶段 `args` 为 `{"operation":"structured"}`，权限与派发记录均使用目标工具名，原调用 ID 配对唯一 `tool.result`。派发前须存在匹配的准备与授权记录，记录不一致将阻止重开 Session。
- **宿主结果与 `run_js`**：宿主捕获结果查看 `structured.tool`、MCP 的 `structured.binding` 与 `structured.output_ref`。`run_js` 内按父调用 ID 与 `action_id` 追踪每条 `workspace.action`（外部工具含只读声明均记精确名称），派发时查看 `facts.args_sha256` 及 MCP 的 `facts.binding`。参见 [SDK 解码方法](sdk.md#工作区执行)。
- **异常标记核查**：在 `structured` 或嵌套动作 `facts` 中分别检查 `outcome_unknown`（效果未确认）、`cleanup_incomplete`（清理未完成）与 `output_persistence_failed`（输出保存失败）。派发后无对应结果或效果未知时，务必[先核实再重试](../how-it-works/permissions.md#恢复与副作用)。

## 记录类型

| 类型 | 记录内容 |
|---|---|
| `session.created` | Session 标识、创建时间与初始默认模型。 |
| `runtime.operation` | `record.operation` 标明 Session 状态变更：`agent_created` 可含对话 `title`；`agent_renamed` 记录地址与新标题；`agent_created` 或 `execution_started` 可带 `external_harness: true`。详见 [Session 记录定义](../../../crates/kuku/src/session/runtime/record.rs)。 |
| `turn.started`、`message.user` | 新 Turn 及逐条接纳的消息（含[可信来源](#输入来源)）；无模型请求的 Turn 同样存在。 |
| `turn.interrupted`、`turn.cancelled` | 中断原因与可选有界 `partial_reply`；或取消时的 `stop_source` 与可选 `stop_event_id`。 |
| `runtime.skill_catalog`、`context.skills` | 每份新 [Skill 快照](skill-format.md#运行时快照)按从 0 编号的 `part` 切分为 `data` 分块；紧随的 `context.skills` 将 `catalog_id` 绑定到 Turn，后续 Turn 直接引用而无需重存分块。 |
| `runtime.context_segment`、`runtime.context_admitted`、`runtime.step_prepared` | 冻结静态上下文、追加消息与已准备的 Step 边界。`body_hash` 标识编码请求，`input_skills` 列出输入选中的 Skill；首次确认目录更新的 `runtime.step_prepared` 或 `runtime.compaction_finished` 含 `catalog_changes`（`tools`、`skills`）；存在时 `tool_image_count` 记录去重后附于本次请求的工具图片数。 |
| `runtime.model_dispatched`、`model.response`、`model.error` | 内置 HTTP Provider 在完成本地鉴权与请求构造后记录派发（仅凭标记不能确认服务端已收到）；按 Agent、`turn` 与 `request_id` 配对响应或错误。`model.error` 以 `error_kind` 记录错误类别、`message` 记录诊断（在 `/history` 中分别投影为 `code` 与 `text`）。 |
| `runtime.provider_report`、`runtime.model_usage`、`runtime.provider_replay` | Provider 元数据、用量统计与可用的协议原生续接数据。 |
| `runtime.model_retry`、`runtime.tool_arguments_rejected` | [重试阶段](#runtimemodel_retry-载荷)与执行前丢弃的无效工具参数。 |
| `runtime.model_rejected` | Provider 因上下文超限拒绝请求（随后触发[压缩尝试](../how-it-works/sessions.md#模型上下文与压缩)）。 |
| `runtime.compaction_started`、`runtime.compaction_finished`、`runtime.checkpoint_file_changes` | 压缩触发原因与结果：成功时含新 `segment`、`summary` 及压缩前后估算输入 token，文件变更关联到该段；失败时检查 `continues_with_previous_context`。 |
| `tool.call` | 调用提议，含 `tool`、原始 `args`、`request_id`、`index`、`tool_call_id`。 |
| `runtime.tool_batch_submitted` | `origin`（`model` / `harness`）、`request_id`、有序 `tool_call_ids`，以及目标工具名到定义指纹的映射 `definitions`（未知工具为 `null`）。 |
| `runtime.tool_prepared` | 最终参数 `args`、绑定有序输入来源与目标 `workspace` 的 `source_fingerprint`，MCP 调用另含 `binding`。 |
| `permission.requested`、`permission.allow`、`permission.deny` | 工具与调用 ID 对应的授权请求或决定（决定含 `source`，拒绝含 `reason`）。 |
| `runtime.tool_dispatched`、`tool.result` | 执行前派发标记与[配对结果](tools.md#看懂工具结果)。Harness 拒批时为每条调用生成 `blocked` 结果（`structured.kind: "not_dispatched"`、`structured.source: "harness"`）。 |
| `workspace.action` | `run_js` 内部操作；在 `tool_call_id` 内按 `action_id` 匹配，检查 `tool`、`target`、`status` 与 `facts`。 |

### 大批工具结果算几条消息

本节覆盖 `runtime.context_admitted` 的各类上下文注入记录（延迟工具目录、工具结果批裁剪、项目指令）及跨行分块重组规则。

- **`tool_directory`**：列出延迟工具或按来源分组；目录变更时追加到当前活动上下文末尾。
- **核对模型实见内容（`origin: "tool_results"`）**：查看已确认的 `runtime.context_admitted`。即使 `tool.result.truncated` 为 `false`，[整批额度](sdk.md#限额与用量)仍可缩短预览（原始 `tool.result` 保持不变，缩短的 JSON 预览带 `batch_truncated: true`）。
- **项目指令记录（`origin: "project_instructions"`）**：已确认的 `runtime.context_admitted` 记录渲染正文及 `instructions`（目录、状态、来源哈希），同目录以最新可见记录为准；确认记录还可附带 `recent_dirs`（含先前无规则目录）供后续复查。
- **跨行分块重组**：单步工具结果超出单行日志上限时，按同一 Agent、`segment` 与 `ordinal` 顺序读取各 `block_offset` 分片；凑齐 `block_count` 个内容块后在 `context_head` 中仅计为 **1 条消息**。再次遇到偏移 0 即重启该消息；仅由后续匹配的 `runtime.step_prepared` 或成功的 `runtime.compaction_finished` 确认。重开 Session 时 SDK 自动处理重组。

## 输入来源

- **投递元数据（`message.user`）**：`conversation` 为接收方；可选 `delivery.channel` 记录用户输入与问题回复的客户端标签（不授予权限）；`delivery.command_id` 关联原输入；`delivery.steering` 标明是否插入已有 Turn；`delivery.values` 独立于 `text` 传递输出引用（Job 预览缩短时仍借此交还输出与控制台引用，不新增授权、不延长保留期；在正文粘贴引用不授予访问权）。队列与[服务端历史](server-api.md#快照历史与观察)复用同一来源结构。
- **持久恢复边界**：仅凭 `events.jsonl` 可恢复回执、[命名值](sdk.md#命名值)元数据、已授权限与已接纳消息；读取原始字节须保留 `outputs/` 目录（捕获缺失时 SDK 仍可核验投递回执，但读取或附加到新输入会报 `Error::OutputUnavailable`）。

| `source.kind` | `source.identity` |
|---|---|
| `user` | 人类用户输入，省略该字段 |
| `question_reply` | 对象，含 `request`、原 `turn`、`question`、`required` |
| `host`、`external` | 宿主或外部来源名称 |
| `agent` | 普通消息发送方的 Session 地址 |
| `job` | 后台 Job ID |
| `delegation` | 对象，含委派方 `agent` 与请求 ID `request` |
| `result` | 对象，含答复方 `agent`、匹配请求 ID `request` 与 `status`（`completed`、`failed`、`cancelled` 或 `withdrawn`） |

例如 `{"kind":"result","identity":{"agent":"reviewer","request":"r1","status":"completed"}}` 标识对 `r1` 的答复（实际交付内容须单独核验）。

- **提问、Memory 与 MCP 绑定记录**：
  - **提问**：`runtime.operation` 包含 `question_requested`、`question_waiting`、`question_replied`；后续 `message.user` 保留该来源，关联答复仅渲染一次。
  - **Memory**：`memory_publishing` 与 `memory_mode_publishing` 仅记意图，收到 `memory_updated` 或 `memory_mode` 时刷新界面；在 `memory_updated` 的 `record.updates` 中查已保存变更与建议，工具失败见 `update_memory` 工具结果。
  - **MCP 工具锁定**：选中 MCP 工具的 Turn 会记录 `mcp_tools_selected`（名称与定义指纹）；重开后该 Turn 仅允许调用 Host 所提供连接中名称与指纹均匹配的工具。

## `runtime.model_retry` 载荷

- **用量去重与溢出保护**：按 Agent、`turn`、`request_id` 与从 1 起的 `attempt` 去重统计（重试成功前的失败尝试仍可能上报 token 或费用；TTFT 与 TPS 仅统计成功尝试）。若 token 或费用累计溢出，`runtime.model_usage` 保留原始测量并设 `usage_error: "counter_overflow"`，受影响的 Turn/Agent 总计跳过该项，其余计数与后续尝试照常计入。

| 字段 | 类型 | 含义 |
|---|---|---|
| `kind` | string | 固定为 `runtime.model_retry`。 |
| `agent`、`request_id` | string | Agent 地址与已准备请求 ID。 |
| `turn` | integer | 所属 Turn。 |
| `failed_kind` | enum | `authentication`、`permission_denied`、`quota_exhausted`、`context_too_large`、`invalid_request`、`rate_limited`、`timeout`、`provider_unavailable`、`transport`、`internal`、`unknown` 或 `invalid_response`。 |
| `phase` | enum | `waiting`（休眠前记录）、`started`（重派发前记录）或 `stopped`。 |
| `failed_attempt`、`max_attempts`、`attempt` | integer | 从 1 起计。`waiting`/`started` 中 `attempt` 为即将执行的尝试、`failed_attempt` 为前一次失败；`stopped` 中两者分别为最终失败与当前失败调用。 |
| `delay_ms` | integer | `waiting` 阶段为退避毫秒数，其余阶段为 `0`。 |
| `will_retry` | boolean | `waiting`/`started` 为 `true`，`stopped` 为 `false`。 |
| `message` | string | 有界且脱敏的错误信息（不含凭据或终端控制符）。 |
| `status` | HTTP `u16` 或 null | 已知时的 HTTP 状态码。 |
| `stop_reason` | enum 或 null | `non_retryable`、`attempt_limit`、`request_budget`、`disabled` 或 `stream_started`；停止前为 `null`。 |
| `ts` | timestamp string | 事件时间戳。 |

- **重试计数与特殊情形**：出现 `started` 记录才计为一次 Provider 重试。`waiting` 带 `recovery: "regenerate_tool_arguments"` 表示 `runtime.tool_arguments_rejected` 后的独立参数重生成，省略 `status` 与 `stop_reason`。`model.response` 的 `stop_reason` 为 `length` 时直接中断 Turn，不派发其中的工具调用。

## 实时增量与已提交记录

文本增量与进度通知均为临时态，已保存答复与结果一律以日志为准。工具结果可带 `structured.stop_source`，`job_finished` 操作可带 `result.stop_source`，须将[停止来源](server-api.md#后台-job)与实际结果及清理状态分开核对。参见[文件布局](file-layout.md#session-目录布局)。
