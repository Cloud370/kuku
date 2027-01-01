# Agent Client Protocol

## 在编辑器里使用 kuku

先在本机[配置模型](../start/configuration.md)。在支持 [ACP v1](https://agentclientprotocol.com/protocol/v1/overview) 或 [v2](https://agentclientprotocol.com/protocol/v2/overview) 的客户端中，将可执行程序设为 `kuku`、参数设为 `["acp"]`。客户端启动进程、传入绝对工作目录，并通过 stdin/stdout 交换 JSON-RPC；TUI 与 Web 客户端继续使用 [HTTP 服务](server-api.md)。

- `--config FILE`、`--data-dir DIR` 指定本地配置与 Session 存储；`--workspace DIR` 固定仅接受该目录（每 Session 仅一个工作区）。单连接最多同时打开或建立 16 个 Session。
- 默认情况下，kuku 将每次写入或命令执行交给客户端审批。客户端可以自动放行、询问用户或拒绝。只有明确批准才会执行。工具反馈会区分拒绝、取消审批与未取得有效答复。每次批准仅对当前请求生效。`--read-only` 在本地禁止写入和执行命令。表单客户端可就地答复问题；纯文本客户端引导模型在回复中提问。
- **仅对可信客户端启用 `--allow-mcp`**：建连时可启动本地程序，只读模式亦然。`mcpServers` 最多传 8 个 stdio 服务（绝对可执行路径、参数数组 ≤ 256 项、环境变量 ≤ 128 项，列表序列化 ≤ 64 KiB，全部服务共用 30 秒发现总超时），不支持 HTTP/SSE；重开须重传列表。

## 控制 Session

1. 调用 `initialize`，以 `session/options` 预览选项，再调 `session/new` 创建 Session 并保存 `sessionId`。
2. 模型、思考等级、速度的配置键分别为 `model`、`reasoning_effort`、`service_tier`。思考等级或速度传空值时继承配置。调用 `session/set_config_option` 后按响应刷新选项。
3. 通过 `session/prompt` 发送文本、内嵌文本资源或资源链接（只传 URI）。支持图片的模型每次可接收最多 4 张 PNG 或 JPEG，每张不超过 1 MiB。整条 JSON 消息上限为 8 MiB。
4. 用 `session/list` 查找 Session（每页 50 条），用 `session/close` 释放写入权。同一时间仅允许一个进程写入同一 Session。恢复时沿用原来的绝对路径 `cwd`。

### ACP v2

初始化时发送 `protocolVersion: 2`、`info` 和 `capabilities`。修改选项时使用 `configId` 和 `type: "id"`。运行中变更配置会在下一个安全时机生效。

- **[消息与状态](https://agentclientprotocol.com/protocol/v2/prompt-lifecycle)**。消息插入后，提问响应返回对应的 `messageId`。通过 `state_update` 跟踪运行、等待用户操作和空闲状态。进入空闲时会报告停止原因。运行中再次发消息可在下一次模型调用前插话。若要另起一轮，请等空闲再发送。重试同一条消息时沿用 `idempotencyKey`。
- **后台任务**。前台空闲后仍要关注 `background` 清单。命令 Job 关联终端，退出时提供有长度限制的输出预览。脚本 Job 沿用工具调用 ID。仅在对应任务声明支持取消时使用 `terminal/cancel` 或 `tool_call/cancel`。`session/cancel` 停止前台任务并撤回此前尚未插入的消息。后台 Job 仍可申请权限或在结束后唤醒 Agent。
- **[恢复会话](https://agentclientprotocol.com/protocol/v2/session-setup)**。给 `session/resume` 传 `replayFrom: {"type":"start"}` 可在响应前收到可见历史、`replay_complete` 和当前状态。省略 `replayFrom` 时只同步状态。按消息和工具调用 ID 合并更新。若要更换正在使用的 MCP 服务或系统指引，请先关闭会话，再带上新配置重新打开。

### ACP v1

每个 Session 同时只发一个提问。停止时发送 `session/cancel` 并等待提问响应。提问间隙可修改选项。使用 `session/load` 回放可见历史，使用 `session/resume` 无回放续接。

- **输出上限**：触及输出限制时保留 `session/update` 已收文本，prompt 以 `stopReason` 为 `max_tokens` 结束。
- **加载、恢复与未决 Turn**：`session/load` 与 `session/resume` 均要求主 Agent 工作区（含未完成任务）匹配 `cwd`。若前序 Turn 待审批须先答复；若前序 Turn 在新提问启动前再次失败，kuku 返回错误并撤回排队提问；取消排队提问保留原待审批请求。

### 共享设置

- **客户端名与 `systemPrompt`**：客户端名仅标记输入渠道变化，不授权限。`systemPrompt` 支持 `append` 模式短文本指引且仅对本次打开生效（4096 字节额度含纯文本提问提示，下次省略即清除）；变更在模型下次需要时追加，保持已有请求前缀完整。

## 回答问题

当 `ask_user` 需要等待用户回答时，声明了 `capabilities.elicitation.form`（v2）或 `clientCapabilities.elicitation.form`（v1） 的客户端会收到 [`elicitation/create` 表单](https://agentclientprotocol.com/protocol/v1/elicitation)。用 `message` 展示问题。用户选择已有选项时用 `answer` 回传，自己填写时用 `answer_other` 回传。两个字段都可以单独填写。若客户端预选了某一项，用户填写的非空文本优先。关闭表单或未提交有效答案会取消正在等待的执行。

## 选择速度

先选择模型，再按当前模型返回的 `speed` 选项设置速度。Fast 对应模型声明的 `priority` 或 `fast`，Ultra Fast 仅在模型支持 `ultrafast` 时提供。速度和思考强度可独立设置。切换模型时会清除不支持的覆盖值，选择 Model default 可恢复配置中的默认档位。

## 查看工具活动

请连接可信客户端。实时更新与历史回放 会传递可见对话中的工具输入和结果，包括命令行、文件内容与 MCP 参数。kuku 在 ACP 层不做额外脱敏，客户端可能将这些内容保存在自己的历史记录中。实际执行仍受审批和只读设置约束。

每次工具调用都有稳定的 ID、说明性标题、类别与状态。客户端可通过结构化字段读取命令行、路径、变更与结果。`run_js` 展示脚本目的，并分别报告内部工具操作。只读子操作可能在脚本结束时才出现。转入后台的任务沿用原调用 ID 直到结束。每个脚本的附加回执共享最多 640 KiB，单个参数对象和结构化 MCP 结果各最多 8 KiB，输出预览最多 2 KiB。过大的工具更新会标明截断。旧 Session 只能回放当时已记录的详情。

只要脚本 Job 仍在运行，客户端就应继续处理 `session/request_permission`，即使 `session/prompt` 已经返回。脚本转入后台时，未决审批沿用原 JSON-RPC ID。按 ID 分别答复，收到 `$/cancel_request` 时关闭对应提示。迟到或重复的答复无法授权其他操作。

模型公开的思考内容由 `agent_thought_chunk` 传递。服务商返回用量时，v1 提问响应包含 token 计数，已知上下文窗口时通过 `usage_update` 报告占用。stdio MCP 握手首选 `2025-11-25`，也接受服务端选择 `2025-06-18`。

## 用 Rust 调用其他 Agent

对外调用的 Rust 客户端使用 ACP v1。在 Host 中引入 `kuku-acp`，传入绝对工作区与字面参数。下例通过 [SDK 选项](sdk.md)将远端评审 Agent 接入本地 Session：

```rust
use kuku_acp::client::StdioAgent;

let client = StdioAgent::new("reviewer", ["--acp"], &options.workspace)
    .spawn().await?;
let reviewer = client.new_session().await?;
options.tools.push(reviewer.tool("ask_reviewer", "team-review")?);
```

- **权限与输出边界**：选择公开 scope 标识账号与授权范围；`reviewer.tool(...)` 归属 `ToolAccess::Execute`，回复文本受 `min(limits.max_output_bytes, 8 MiB)` 限制。本地模型仅能向该 Session 发文本，不能自选程序或继承对端审批。
- **客户端配置与生命周期**：`StdioAgent` 支持 `.env(k, v)` 与 `.timeout(duration)`（默认 300 秒，范围 1 秒–1 天）；直接调用使用 `reviewer.prompt(text).await?`；如需观察或审批，在启动前注册 `on_update` 与 `on_permission`。未答复请求会被取消，格式错误或有歧义的选项在进入审批回调前即被拒绝。单客户端串行处理请求，用后调用 `client.close().await?`。
- **嵌入式 ACP 服务端**：如需在自有 Rust 进程中对外提供 ACP v1 和 v2 服务，使用 `kuku_acp::Agent` 配置数据目录、模型配置与权限模式，并交给 `kuku_acp::serve(agent, reader, writer).await` 在任意异步读写流上提供服务。
