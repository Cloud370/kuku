# Agent Client Protocol

## Run kuku from an editor

[Configure a model](../start/configuration.md) locally. In a client that supports [ACP v1](https://agentclientprotocol.com/protocol/v1/overview), set the executable to `kuku` and the arguments to `["acp"]`. The client starts the process, sends an absolute working directory and exchanges JSON-RPC over stdin and stdout. The TUI and Web client continue to use the [HTTP service](server-api.md).

- Use `--config FILE` and `--data-dir DIR` to select a local configuration and Session store. Pin `--workspace DIR` to accept only that directory. kuku supports one workspace per Session.
- By default the client reviews writes and commands. `--read-only` blocks them. A permission choice applies to one request. Form-capable clients can answer questions in place. On text-only clients the model is guided to ask in its reply.
- **Only enable `--allow-mcp` for a trusted client.** It can start local programs during setup, even in read-only mode. Supply up to eight stdio servers in `mcpServers` with absolute executable paths, argument arrays and environment entries. HTTP and SSE servers are unsupported. Resupply the list when reopening.

## Work with a Session

1. Call `initialize`. Preview available choices with `session/options` and open a Session with `session/new`. Keep the returned `sessionId`.
2. Use the [configuration options](https://agentclientprotocol.com/protocol/v1/session-config-options) returned for this model. The categories are `model`, `thought_level` and `speed` where available. Pass the exact option ID and value to `session/set_config_option` between prompts. Refresh choices from the response. An empty effort or tier value inherits the configured setting.
3. Send one `session/prompt` at a time per Session. Watch `session/update` for text and tool activity. Text and resource links are accepted. A link contributes its URI as text. Use `session/cancel` to stop a prompt and wait for the prompt response.
4. Call `session/close` to release the writer. Find Sessions with `session/list`. Use `session/load` to replay visible history or `session/resume` to continue without replay. Only one process may write a Session at a time.

When the model reaches its output limit, keep the text already received through `session/update`. The prompt ends with `stopReason` set to `max_tokens`.

Both `session/load` and `session/resume` require the saved main Agent's workspace to match `cwd`, including the workspace of any unfinished work. If an earlier Turn needs approval when you resume, answer that request first. If the earlier Turn fails again before your prompt starts, kuku returns an error and withdraws the queued prompt. Cancelling a queued prompt leaves the earlier approval pending.

The client name can label a change of input channel. It grants no permissions. A short text `systemPrompt` in `append` mode guides this open only. The 4096-byte allowance includes the text-only question hint. Omit the guidance on a later open to clear it. Changes are appended when the model next needs them, leaving the existing request prefix intact.

## Call another Agent from Rust

Use `kuku-acp` in the embedding host. Pass an absolute workspace and literal arguments. The following example makes a remote reviewer available to a local Session through its [SDK options](sdk.md).

```rust
use kuku_acp::client::StdioAgent;

let client = StdioAgent::new("reviewer", ["--acp"], &options.workspace)
    .spawn().await?;
let reviewer = client.new_session().await?;
options.tools.push(reviewer.tool("ask_reviewer", "team-review")?);
```

Choose a public scope that identifies the account and its authority. The local model can send text to that Session. It cannot choose a program or inherit approval on the remote side. For direct calls use `reviewer.prompt(text).await?`. Register `on_update` and `on_permission` before spawning if needed. The client cancels unanswered requests and rejects malformed or ambiguous choices before calling the approval handler. Requests on one client run serially. Call `client.close().await?` after the last use.
