# Tool permissions

To review a project without changing files, choose **Read-only**. To approve each edit or command, choose **Ask**. Enter `/permissions` in the TUI. The mode applies to every Session in this workspace.

| Mode | Workspace actions |
|---|---|
| Full access (default) | Allow reads, writes and commands subject to host policy. Absolute paths can reach outside the Agent's working directory. |
| Ask | Allow ordinary reads. Ask before writes and commands. |
| Read-only | Allow ordinary reads. Block writes and commands. |

## Review a request

Click the request or press `Tab` from the composer. Check the Agent, action, working directory and reason. In the approval panel, switch requests with `Tab` or `Shift+Tab`. Click a choice and then **Apply**, or use ↑/↓ and `Enter`.

The panel also accepts direct decisions. `y` allows once and `n` denies. For an Ask-mode request, `a` trusts the workspace and switches to Full access before approval. Host requests offer only one-time decisions.

For example, to deny a command requested by `reviewer`, use its Session and request IDs.

```bash
kuku reply SESSION_ID REQUEST_ID --agent reviewer --deny
```

Use `--allow` to approve that action once. A chat message, question reply or timeout cannot approve it. A second action can prompt again. If other calls in the batch are running, the prompt can wait until they finish or become Jobs. [CLI replies](../reference/cli.md#kuku-reply)

## SDK and service

To [resume an approval](../reference/sdk.md#resume-an-approval), find it in `session.pending_approvals()`, reply to its exact ID and follow the original input receipt. Top-level requests stay pending on reopen. [Script approvals](#run_js-and-background-jobs) require the live script.

- Set `SessionOptions.permission_mode` on open or `Session::set_permission_mode` while working. Switching to Read-only before dispatch blocks a write even if the host has already allowed it. Changing to Ask blocks a write that only had an automatic allow.
- A Harness can [decline a whole plan](../reference/sdk.md#review-an-entire-tool-batch) before any call is prepared. Every call gets a blocked result. A review error also interrupts the Turn.
- Submitting the plan binds each tool definition. Changing a read to a write requires a new proposal even if the name and schema match. The host's `SessionOptions.authorizer` can allow, deny or defer each prepared action based on its Session, Agent, trusted input sources, call ID, definition, final arguments and working directory. Check all entries in `ToolAuthorization.sources` when your policy depends on who asked. They follow delivery order for the latest batch, including inputs that arrived together before the first request.

## MCP servers

**Only launch a server you trust.** [Stdio discovery](../reference/sdk.md#connect-an-mcp-stdio-server) starts the executable before Session approval checks. It can use its OS permissions and any credentials you give it. Treat server descriptions and results as data. The stdio adapter classifies every tool as `Execute`, even with a read-only hint. Ask requires approval and Read-only blocks the call.

Check `ToolAuthorization.binding` and the pending request’s `binding` for the server key, original tool name and account `scope`. Choose a non-secret scope and change it whenever the account, deployment or authority changes. Stdio adds a digest covering the scope, launch settings, working directory and reported server name and version. The host still has to identify the account behind a credential.

When reopening a Session, supply the trusted MCP connections again. If a tool changes while approval is pending, you may still see the request and receive a receipt for your reply. The old approval cannot run the changed tool. Review a fresh proposal for the current definition and account.

## Recovery and side effects

**Check the [action records](../reference/events.md#trace-a-tool-call) before retrying.** Approval permits an attempt. Cancellation cannot undo completed work.

Cancelling a queued stdio call leaves the active call alone. After a request is sent, a disconnect, cancellation or timeout can leave the remote effect unknown even if the local process was cleaned up. Check the service before you repeat the operation. If a script receives an unconfirmed adapter outcome, it marks the action `unknown` and stops issuing new actions.

| What you find | How to continue |
|---|---|
| Proposal without submission or result | The unresolved batch blocks resumption. No call enters authorization. |
| Submitted, no dispatch | Resume explicitly. Kuku rechecks the definition and current policy. A prepared action must still match its source, arguments and directory. |
| Pending approval | Answer the live request. If the reply already committed, verify its receipt and advance eligible work. A new denial or a different approval requirement blocks the action. |
| Dispatch without a result | Inspect the workspace or external system. Kuku cannot safely replay the action. |
| Paired result | Reuse the result. A blocked call may have no dispatch. A [Job handle](sessions.md#background-jobs) means the work continued separately. |

## Memory

The host must enable [`update_memory`](../reference/tools.md#update_memory) writes for `main`. Full access respects project policy. Ask requires approval even for a suggestion. Read-only blocks the tool. In Suggest only mode, accept the suggestion in the [Memory panel](../guides/manage-memory.md) to save it.

You can still edit notes yourself. File tools protect managed notes, metadata, policy and lock files in the [kuku data directory](../reference/file-layout.md), including inside `run_js`.

## `run_js` and background Jobs

Approving a script gives it no blanket permission. The host checks `run_js` and each operation it requests. A deferred operation pauses at `await`. Multiple actions can share the script’s `tool_call_id`. Use each request’s own `id` when replying. Approval lets the same script continue if the policy still permits it and the execution or Job still owns it. Denial returns a blocked result. The host provides any OS-level isolation for processes.

If you disconnect, reconnect to the running service and answer the request. The panel identifies the Job when applicable. A process restart loses the script's live state and expires its approvals. Inspect the [action records](../reference/sdk.md#workspace-execution) before running only the remaining work.
