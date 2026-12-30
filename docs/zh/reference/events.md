# Session 事件

用 `kuku show SESSION_ID` 查看最近保存的答复。要查某条消息归入了哪个 Turn，或某条命令是否执行，请检查该 Session 的 `events.jsonl`。

## 读取事件

```bash
kuku events SESSION_ID --limit 20 --json
kuku events SESSION_ID --kind tool.result --all --json
```

第一条命令输出最近 20 条记录。第二条列出已保存的工具结果。`stdout` 每行一条记录，包含 Session 内递增的 `id` 和类型 `kind`。若有 `ts`，它表示时间戳。翻页信息写到 `stderr`。

断开后，把最后一条已提交记录的 `id` 传给 `--after` 即可续读。用 `--before` 往前翻，`--agent` 限定 Agent，或用 `--file PATH --all --json` 读取包含已封存历史的本地日志。[CLI](cli.md#kuku-events) · [服务端 API](server-api.md)

## 跟踪输入回执

```bash
kuku events SESSION_ID --kind runtime.operation --all --json
```

1. 在 `inputs_accepted` 操作的 `record.receipt_ids` 中找到首次包含 `receipt.event_id` 的记录。若有 `record.turn`，按它查找 Turn。否则，接纳事件的 `id` 就是新 Turn 的编号。多张回执可对应同一 Turn。
2. 在 `turn_settled` 中匹配 `record.address` 和 Turn，读取 `status`、`output`、`error` 和 `usage`。成功结算时状态为 `idle`。最终交付的答复可能与最后一条 `model.response` 不同。执行被停止时，还要看 `agent_stopped` 和 `record.interruption.turn`。
3. 如果 Turn 尚未结束，查看 `delegation_waiting`、`question_waiting`、`permission_waiting` 或 `script_permission_waiting` 和对应的回复。也可用 [SDK 回执接口](sdk.md#跟踪一次输入)查询当前结果。

回执事件号指向输入入队或被替换时的事件。即使命令标识很长，整批输入也由一次操作按顺序接纳。`message_indices` 从零开始标出 `receipt_ids` 中本次仍需写入消息的位置。`message_rewind` 用 `removed_receipt_ids` 列出撤回的输入回执。

一次取消可以产生多条共用同一回执事件号的委派结果。`result_request_ids` 和 `removed_result_request_ids` 只列出结果对应的原委派回执事件号，顺序与各自的接纳或撤回列表一致。跟踪某一条结果时，还要核对原委派请求。

## 跟踪一次工具调用

用 Agent、Turn 和 `tool_call_id` 关联各条记录。例如，延迟工具的 `tool.call` 可能包含以下字段。

```json
{"tool":"call_tool","args":{"name":"mcp__repo__Second.echo","arguments":{"operation":"structured"}}}
```

模型历史保留这条原始提议。在已提交批次的 `definitions` 中查找 `mcp__repo__Second.echo`。准备后的 `args` 为 `{"operation":"structured"}`，授权和派发记录也使用目标工具名。用原调用 ID 找到唯一配对的 `tool.result`。派发前必须有匹配的准备和授权记录。记录不一致时，Session 会拒绝打开。

宿主工具的捕获结果中，`structured.tool` 是工具名，MCP 的 `structured.binding` 是实际目标，`structured.output_ref` 指向保存的内容。对于 `run_js`，按外层调用 ID 和 `action_id` 跟踪每项 `workspace.action`。即使外部工具声明为只读，也会记录精确名称。派发时查看 `facts.args_sha256`，MCP 调用还可查看 `facts.binding`。[SDK 解码方法](sdk.md#工作区执行)

分别检查 `structured` 或内层动作 `facts` 中的 `outcome_unknown`、`cleanup_incomplete` 和 `output_persistence_failed`。它们依次表示效果未确认、清理未完成和输出保存失败。派发后缺少对应结果，或无法确认实际影响时，请[先核实再重试](../how-it-works/permissions.md#恢复与副作用)。

## 记录类型

| 类型 | 记录内容 |
|---|---|
| `session.created` | Session 标识、创建时间和初始默认模型。 |
| `runtime.operation` | `record.operation` 指明 Session 的状态变更。`agent_created` 可以包含对话标题 `title`。`agent_renamed` 记录地址和新标题。`agent_created` 或 `execution_started` 可以带有 `external_harness: true`。见 [Session 记录定义](../../../crates/kuku/src/session/runtime/record.rs)。 |
| `turn.started`、`message.user` | 新 Turn 和逐条接纳的消息，含[可信来源](#输入来源)。没有请求模型的 Turn 也有这些记录。 |
| `turn.interrupted`、`turn.cancelled` | 中断原因和可选的限长 `partial_reply`，或取消时的 `stop_source` 和可选的 `stop_event_id`。 |
| `runtime.skill_catalog`、`context.skills` | 每份新 [Skill 快照](skill-format.md#运行时快照)按 `part` 从零开始分块，内容存入 `data`。接下来的 `context.skills` 把 `catalog_id` 与 Turn 关联。后续 Turn 可直接引用，无需重写分块。 |
| `runtime.context_segment`、`runtime.context_admitted`、`runtime.step_prepared` | 冻结的静态上下文、追加的消息和已准备的 Step 边界。`body_hash` 标识编码后的请求，`input_skills` 列出输入选中的 Skill。首次确认清单变更的 `runtime.step_prepared` 或 `runtime.compaction_finished` 带有 `catalog_changes`（`tools`、`skills`）。 |可选的 `tool_image_count` 记录去重后实际附在本次请求中的工具图片数量。
| `runtime.model_dispatched`、`model.response`、`model.error` | 内置 HTTP 连接完成本地鉴权并构造请求后才记录派发。仅凭此标记无法确认服务商已收到请求。按 Agent、`turn` 和 `request_id` 匹配响应或错误。 |
| `runtime.provider_report`、`runtime.model_usage`、`runtime.provider_replay` | Provider 元数据、用量与可用的协议原生续接数据。 |
| `runtime.model_retry`、`runtime.tool_arguments_rejected` | [重试阶段](#runtimemodel_retry-载荷)和执行前丢弃的无效工具参数。 |
| `runtime.model_rejected` | Provider 因上下文超限拒绝请求，随后[尝试压缩](../how-it-works/sessions.md#模型上下文与压缩)。 |
| `runtime.compaction_started`、`runtime.compaction_finished`、`runtime.checkpoint_file_changes` | 压缩的触发原因和结果。成功时包含新上下文段 `segment`、摘要 `summary` 和压缩前后的输入 token 估算值。文件变更与该上下文段关联。压缩失败时查看 `continues_with_previous_context`。 |
| `tool.call` | 调用提议，含 `tool`、原始 `args`、`request_id`、`index` 和 `tool_call_id`。 |
| `runtime.tool_batch_submitted` | `origin`（`model` 或 `harness`）、`request_id`、按顺序排列的 `tool_call_ids`，以及从目标工具名映射到定义指纹的 `definitions`。未知工具的指纹为 `null`。 |
| `runtime.tool_prepared` | 调用的最终参数 `args`、按投递顺序计算的输入来源指纹 `source_fingerprint` 和目标工作目录 `workspace`。MCP 调用还带有 `binding`。 |
| `permission.requested`、`permission.allow`、`permission.deny` | 与工具和调用 ID 对应的请求或决定。决定含 `source`，拒绝时还有 `reason`。 |
| `runtime.tool_dispatched`、`tool.result` | 执行前的派发标记与[配对结果](tools.md#看懂工具结果)。Harness 拒绝整批时，每项调用都有一条 `blocked` 结果，`structured.kind` 为 `not_dispatched`，`structured.source` 为 `harness`。 |
| `workspace.action` | `run_js` 内的操作。在 `tool_call_id` 内匹配 `action_id`，查看 `tool`、`target`、`status` 和 `facts`。 |

### 大批工具结果算几条消息

`tool_directory` 消息列出延迟工具，数量多时按来源分组。目录变动时，在当前上下文末尾追加新目录。

要核实模型实际看到了什么，查看已确认的 `runtime.context_admitted` 消息，找出 `origin: "tool_results"` 的记录。即使 `tool.result.truncated` 为 false，[整批额度](sdk.md#限额与用量)也可能缩短预览。原始 `tool.result` 保持不变。缩短后的 JSON 预览带有 `batch_truncated: true`。

已确认的 `runtime.context_admitted` 中，`origin: "project_instructions"` 表示目录规则。消息记录实际送达的文字，`instructions` 记录目录、状态和来源哈希。同一目录以当前可见的最新记录为准。确认事件还可携带 `recent_dirs`，便于下次复查近期访问过的目录，包括上次没有规则的目录。

同一批工具结果有时一行写不下。按 Agent、`segment` 和 `ordinal` 找到同一条消息的各部分，再按 `block_offset` 拼起来。凑齐 `block_count` 个内容块后，`context_head` 只算一条消息。如果再次看到偏移为零，从那里重新拼。只有后面匹配的 `runtime.step_prepared` 或成功的 `runtime.compaction_finished` 才能确认这条消息。用 SDK 重开 Session 时，kuku 会自动处理这些细节。

## 输入来源

在 `message.user` 中，`conversation` 是接收方。可选的 `delivery.channel` 记录用户输入和问题回复的客户端名称，不授予任何权限。`delivery.command_id` 关联原输入，`delivery.steering` 表示消息是否加入已有 Turn。输出引用存入 `delivery.values`，与正文 `text` 分开。Job 的预览即使被缩短，接收方仍能从这里找到结果和控制台输出的引用。Job 交还自己的输出不会新增授权或延长保留期。在正文里粘贴引用不能授予访问权。队列与[服务端历史](server-api.md#快照历史与观察)共用相同的来源结构。

只用 `events.jsonl` 可以恢复回执、[命名值](sdk.md#命名值)元数据、已授予的访问权和已接纳的消息。要读取原始字节，请保留 Session 的 `outputs/` 文件。捕获文件丢失时，SDK 仍可核对原投递的回执。读取该内容或把它附到新输入时会返回 `Error::OutputUnavailable`。

| `source.kind` | `source.identity` |
|---|---|
| `user` | 用户本人输入，省略该字段 |
| `question_reply` | 用户答复，包含 `request`、原 `turn`、`question` 和 `required` 的对象 |
| `host`、`external` | 宿主或外部来源名 |
| `agent` | 普通消息发送者的 Session 内地址 |
| `job` | 后台 Job ID |
| `delegation` | 包含委派者 `agent` 和请求 ID `request` 的对象 |
| `result` | 包含答复方 `agent`、匹配的请求 ID `request` 和 `status`（`completed`、`failed`、`cancelled` 或 `withdrawn`）的对象 |

例如，`{"kind":"result","identity":{"agent":"reviewer","request":"r1","status":"completed"}}` 表示对 `r1` 的答复。Turn 完成后仍需核对实际工作。

`runtime.operation` 中的提问操作包括 `question_requested`、`question_waiting` 和 `question_replied`。后续 `message.user` 接纳时保留来源。关联答复只展示一次。`memory_publishing` 和 `memory_mode_publishing` 记录写入意图。收到 `memory_updated` 或 `memory_mode` 时再刷新界面。从 `memory_updated` 操作的 `record.updates` 查看已保存的改动和建议，从 `update_memory` 的工具结果查看操作失败。

当 Turn 选中了 MCP 工具时，`mcp_tools_selected` 记录工具名称和定义指纹。重开后，该轮只能调用宿主提供的连接中名称和指纹都匹配的工具。

## `runtime.model_retry` 载荷

按 Agent、`turn`、`request_id` 和从 1 开始的 `attempt` 区分用量，每次尝试只计一次。即使重试成功，之前失败的尝试也可能上报用量或费用。TTFT 和 TPS 只采样成功的尝试。

令牌数或费用累计溢出时，`runtime.model_usage` 事件保留原始测量值，并将 `usage_error` 设为 `counter_overflow`。发生溢出的 Turn 或 Agent 总计会跳过该项，其他计数和后续尝试仍正常累计。

用下列字段跟踪已准备请求的 Provider 重试。

| 字段 | 类型 | 含义 |
|---|---|---|
| `kind` | 字符串 | 固定为 `runtime.model_retry`。 |
| `agent`、`request_id` | 字符串 | Agent 地址与已准备请求 ID。 |
| `turn` | 整数 | 所属 Turn。 |
| `failed_kind` | 枚举 | `authentication`、`permission_denied`、`quota_exhausted`、`context_too_large`、`invalid_request`、`rate_limited`、`timeout`、`provider_unavailable`、`transport`、`internal`、`unknown` 或 `invalid_response`。 |
| `phase` | 枚举 | `waiting`（休眠前写入）、`started`（重派发前写入）或 `stopped`。 |
| `failed_attempt`、`max_attempts`、`attempt` | 整数 | 从 1 开始的计数。`waiting`/`started` 中 `attempt` 为即将进行的尝试，`stopped` 中为最终失败的尝试。`failed_attempt` 重试时指前一次失败调用，停止时指当前失败调用。 |
| `delay_ms` | 整数 | `waiting` 中的退避时长，其他阶段为 `0`。 |
| `will_retry` | 布尔值 | `waiting`/`started` 为 `true`，`stopped` 为 `false`。 |
| `message` | 字符串 | 有界且已清理的失败说明（不含凭据或终端控制符）。 |
| `status` | HTTP `u16` 或 null | 已知时为 HTTP 状态码。 |
| `stop_reason` | 枚举或 null | `non_retryable`、`attempt_limit`、`request_budget`、`disabled` 或 `stream_started`。停止前为 `null`。 |
| `ts` | 时间戳字符串 | 事件时间戳。 |

出现 `started` 记录时才计入一次 Provider 重试。`waiting` 记录中的 `recovery: "regenerate_tool_arguments"` 标识 `runtime.tool_arguments_rejected` 后单独进行的重新生成，省略 `status` 和 `stop_reason`。`model.response` 的 `stop_reason` 为 `length` 时，Turn 会中断，响应中的调用不会派发。

## 实时增量与已提交记录

流式文本和进度通知是临时的，保存的答复和结果以日志为准。工具结果可包含 `structured.stop_source`，`job_finished` 操作可包含 `result.stop_source`。请分别核对[停止来源](server-api.md#后台-job)、实际结果和清理状态。[文件布局](file-layout.md#session-layout)
