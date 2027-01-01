# Agent Client Protocol

## Run kuku from an editor

[Configure a model](../start/configuration.md) locally. In a client that supports [ACP v1](https://agentclientprotocol.com/protocol/v1/overview), set the executable to `kuku` and the arguments to `["acp"]`. The client starts the process, sends an absolute working directory, and exchanges JSON-RPC over stdin and stdout. The TUI and Web client continue to use the [HTTP service](server-api.md).

- Use `--config FILE` and `--data-dir DIR` to select the local configuration and Session store. Pin `--workspace DIR` to accept only that directory (one workspace per Session). A single connection can open or create at most 16 Sessions concurrently.
- By default, kuku sends each write or command to the client for approval. The client can allow it automatically, ask the user, or deny it. Only an explicit grant allows execution. A rejection, a dismissed prompt, and an unavailable decision produce distinct tool feedback. Each approval covers one request. `--read-only` blocks writes and commands locally. Form-capable clients can answer questions in place; text-only clients guide the model to ask in its reply.
- **Only enable `--allow-mcp` for trusted clients.** It can start local programs during connection setup, even in read-only mode. Supply up to 8 stdio servers in `mcpServers` (absolute executable path, argument array ≤ 256 items, environment entries ≤ 128 items, serialized list ≤ 64 KiB, shared 30-second discovery timeout across all servers). HTTP/SSE servers are unsupported. Resupply the list when reopening.

## Work with a Session

1. Call `initialize`, preview available choices with `session/options`, then call `session/new` to create a Session and save `sessionId`.
2. Display the [configuration options](https://agentclientprotocol.com/protocol/v1/session-config-options) returned for the active model: the UI grouping `category` values are `model`, `thought_level`, and `speed`, while the corresponding configuration keys (`configId`) are `model`, `reasoning_effort`, and `service_tier`. Between prompts, call `session/set_config_option` with the exact `configId` and value, then refresh choices from the response. An empty `reasoning_effort` or `service_tier` value inherits the configured setting.
3. Send one `session/prompt` at a time per Session and receive text and tool activity via `session/update`. Prompts accept text, embedded text resources and resource links (URI only). Models with image input accept up to four PNG or JPEG images of 1 MiB each. The entire JSON line must fit within 8 MiB. To stop, send `session/cancel` and wait for the original prompt response to return.
4. Call `session/close` to release writer ownership, `session/list` to find Sessions (50 per page), `session/load` to replay visible history, and `session/resume` to continue without replay. Only one process may write to a given Session at a time.

- **Output limit**: When the output limit is reached, keep the text already received via `session/update`; the prompt ends with `stopReason` set to `max_tokens`.
- **Load, resume, and open Turns**: Both `session/load` and `session/resume` require the main Agent's workspace (including any unfinished work) to match `cwd`. If a previous Turn awaits approval, answer it first. If that Turn fails again before the new prompt starts, kuku returns an error and withdraws the queued prompt. Cancelling a queued prompt leaves the original pending approval intact.
- **Client name and `systemPrompt`**: The client name only marks an input channel change and grants no permissions. `systemPrompt` supports short text guidance in `append` mode for this open only (the 4096-byte allowance includes the text-only question hint; omitting it on the next open clears it). Changes are appended when the model next needs them, leaving the existing request prefix intact.

## Answer a question

Clients that advertise `clientCapabilities.elicitation.form` receive an [`elicitation/create` form](https://agentclientprotocol.com/protocol/v1/elicitation) when a required `ask_user` question blocks progress. Show `message` as the question. Return a listed choice in `answer` or free text in `answer_other`. Both fields are individually optional so either can be used. Nonblank free text takes precedence over a preselected choice. Dismissing the form or submitting no valid answer cancels the waiting execution.

## Choose a speed

Choose the model first. The `speed` selector lists the service tiers advertised by that model, independently of reasoning effort. Fast sends the advertised `priority` or `fast` value. Ultra Fast sends `ultrafast` only where available. Switching models clears unsupported overrides. Choose Model default to inherit the configured tier.

## Inspect tool activity

Connect a trusted client. Live updates and `session/load` expose tool inputs and results from the visible conversation, including command lines, file contents and MCP arguments. kuku applies no additional ACP redaction. The client may retain this information in its own history. Approval and read-only settings still govern execution.

Each tool call has a stable ID, a descriptive title, a kind and a status. Use the structured fields for command lines, paths, changes and results. A `run_js` call describes the script's purpose and reports its individual tool actions separately. Read-only script actions may first appear when the script finishes. Background jobs keep the same call ID through completion. The SDK records bounded previews. Script receipts share up to 640 KiB per script. Individual arguments and structured MCP results can use up to 8 KiB each, and output previews up to 2 KiB. Older Sessions can only show details already recorded. Large updates may carry a truncation flag instead of the full result.

Keep handling `session/request_permission` while a script Job runs, even after `session/prompt` returns. A pending request keeps its JSON-RPC ID when the script moves to the background. Answer each request by ID. On `$/cancel_request`, dismiss the matching prompt. Late or duplicate decisions cannot authorize another operation.

Public model reasoning arrives in `agent_thought_chunk` updates. When the provider reports usage, the prompt response includes token counts and `usage_update` reports context use for known windows. Stdio MCP clients propose `2025-11-25` and also accept a server-selected `2025-06-18`.

## Call another Agent from Rust

Add `kuku-acp` to the embedding host and pass an absolute workspace and literal arguments. The example below attaches a remote reviewer Agent to a local Session through [SDK options](sdk.md):

```rust
use kuku_acp::client::StdioAgent;

let client = StdioAgent::new("reviewer", ["--acp"], &options.workspace)
    .spawn().await?;
let reviewer = client.new_session().await?;
options.tools.push(reviewer.tool("ask_reviewer", "team-review")?);
```

- **Permissions and output bounds**: Choose a public scope identifying the account and its authorization boundary. `reviewer.tool(...)` runs under `ToolAccess::Execute`, and reply text is capped at `min(limits.max_output_bytes, 8 MiB)`. The local model can only send text to that Session; it cannot pick a program or inherit approvals on the remote side.
- **Client options and lifecycle**: `StdioAgent` supports `.env(k, v)` and `.timeout(duration)` (default 300 seconds, range 1 second–1 day). For direct calls, use `reviewer.prompt(text).await?`. Register `on_update` and `on_permission` before spawning to observe or approve actions. Unanswered requests are cancelled, and malformed or ambiguous choices are rejected before entering the approval callback. A single client processes requests serially; call `client.close().await?` when done.
- **Embedded ACP server**: To serve ACP v1 from your own Rust process, configure `kuku_acp::Agent` with the data directory, model configuration, and permission mode, then pass it to `kuku_acp::serve(agent, reader, writer).await` over any async reader/writer stream.
