# Agent Client Protocol

## 在编辑器里使用 kuku

先在本机[配置模型](../start/configuration.md)。在支持 [ACP v1](https://agentclientprotocol.com/protocol/v1/overview) 的客户端里，把可执行程序设为 `kuku`，参数设为 `["acp"]`。客户端启动进程，传入工作目录的绝对路径，通过标准输入输出交换 JSON-RPC 消息。TUI 和 Web 客户端继续使用 [HTTP 服务](server-api.md)。

- 用 `--config FILE` 和 `--data-dir DIR` 选择本地配置和会话目录。加上 `--workspace DIR` 后，只接受这个目录。每个会话使用一个工作区。
- 默认由客户端确认写入和命令执行，每次批准只对当前请求有效。加上 `--read-only` 可以直接禁止这些操作。支持表单的客户端可以就地回答问题。客户端只能显示文本时，kuku 会引导模型在回复中提问。
- **只为可信客户端启用 `--allow-mcp`。** 这个选项允许客户端在建立会话时启动本地程序，只读模式下也能启动。`mcpServers` 最多接受八个 stdio 服务。每个服务提供可执行文件的绝对路径、参数数组和环境变量列表。暂不支持 HTTP 和 SSE。重开会话时需要再次提供服务列表。

## 控制会话

1. 先调用 `initialize`，用 `session/options` 预览可选项，再用 `session/new` 创建会话。保存返回的 `sessionId`。
2. 按当前模型返回的[配置选项](https://agentclientprotocol.com/protocol/v1/session-config-options)展示模型、思考等级和服务等级，对应类别为 `model`、`thought_level` 和 `speed`。两次提问之间可调用 `session/set_config_option`，原样传入选项 ID 和值，并按返回结果刷新可选项。思考等级和服务等级传空字符串表示沿用配置。
3. 同一会话一次处理一个 `session/prompt`。通过 `session/update` 接收文字和工具进度。输入支持文本和资源链接，链接只把 URI 作为文本传给模型。需要停止时，发送 `session/cancel` 并等原请求返回。
4. 用 `session/close` 释放会话的写入权。用 `session/list` 查找会话。需要回放可见历史时用 `session/load`，只想继续对话时用 `session/resume`。同一时间只能有一个进程写入该会话。

模型达到输出上限时，提问以 `stopReason` 为 `max_tokens` 结束。请保留已通过 `session/update` 收到的文字。

`session/load` 和 `session/resume` 都要求会话中主 Agent 的工作区与 `cwd` 一致，包括未完成任务正在使用的工作区。如果上一轮还在等审批，请先处理那条请求。如果上一轮再次失败，新提问还没开始执行，kuku 会返回错误并撤回这条排队消息。取消排队中的提问会保留上一轮的待审批请求。

客户端名称用来提示输入渠道变化，不授予任何权限。`systemPrompt` 支持 `append` 模式的短文本指引，仅在本次打开期间生效。4096 字节的总额度包含纯文本客户端的提问提示。下次打开时省略这段指引即可清除。kuku 会在模型需要时追加变化，保留先前请求的前缀。

## 用 Rust 调用其他 Agent

宿主引入 `kuku-acp`，传入工作区绝对路径和独立的命令行参数。下面的示例通过 [SDK 的会话选项](sdk.md)，让本地模型能请另一个 Agent 做评审。

```rust
use kuku_acp::client::StdioAgent;

let client = StdioAgent::new("reviewer", ["--acp"], &options.workspace)
    .spawn().await?;
let reviewer = client.new_session().await?;
options.tools.push(reviewer.tool("ask_reviewer", "team-review")?);
```

用一个可公开的名字标识账号和授权范围。模型只能向选定的会话发送文本，不能自行选择程序。本地批准不会传给对端。宿主也可以直接调用 `reviewer.prompt(text).await?`。如需观察进度或处理权限，在启动前注册 `on_update` 和 `on_permission`。无人处理的权限请求会取消。选项缺少名称、类型或唯一标识时，客户端直接取消请求，不交给审批回调。一个客户端串行处理请求。用完后调用 `client.close().await?`。
