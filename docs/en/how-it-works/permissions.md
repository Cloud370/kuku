# Tool permissions

kuku uses three layers of protection: **workspace mode → Harness batch review → host per-action authorization (`ToolAuthorizer`)**. Every approval binds the exact tool definition, final arguments, and trusted sources, and authorizes only that single attempt.

Choose **Read-only** to inspect without modifying files, or **Ask** to confirm each edit and command. Enter `/permissions` in the TUI to switch modes; the setting applies to every Session in that workspace.

| Mode | Workspace actions |
| --- | --- |
| Full access (default) | Allows reads, writes, and commands when permitted by host policy; absolute paths can reach outside the working directory. |
| Ask | Allows ordinary reads; prompts before writes and commands. |
| Read-only | Allows ordinary reads; blocks writes and commands. |

## Approve an action

- **Single-use binding and escalation:** Check the Agent, exact action, working directory, and reason before deciding. Ordinary approvals allow only the single call; in **Ask** mode you can upgrade the workspace to Full access and allow, while approvals triggered by custom host policies always remain one-time decisions.
- **Strict boundaries:** Chat messages, question replies, and timeouts can never approve an action. When other calls in the same batch are running, the approval prompt may wait until they finish or detach into Jobs.
- **Interactive controls:** For TUI shortcuts and `kuku reply` usage, see [Reply to questions and approvals](../guides/manage-sessions.md#continue-a-session-or-reply-to-a-pending-request) and [`kuku reply`](../reference/cli.md#kuku-reply).

## SDK and server

- **Resume pending approvals:** Look up requests in `session.pending_approvals()`, reply with the exact ID, and follow the original input receipt to [resume an approval](../reference/sdk.md#resume-an-approval). Top-level requests survive reopens; [approvals inside scripts](#run_js-and-background-jobs) require the original script to still be running.
- **Tighten dynamically:** Set `SessionOptions.permission_mode` on open or switch at runtime with `Session::set_permission_mode`. Switching to Read-only before dispatch still blocks writes even if the host already allowed them; switching to Ask blocks writes that had only an automatic allow.
- **Whole-batch review:** A Harness can [decline an entire plan](../reference/sdk.md#review-an-entire-tool-batch) before any call is prepared; every call gets a blocked result, and a review error also interrupts the Turn.
- **Binding and provenance:** Submitting a plan binds each tool definition — changing a read to a write requires a new proposal even if the name and schema match. Via `SessionOptions.authorizer`, the host allows, denies, or defers each action based on Session, Agent, trusted sources, call ID, tool definition, final arguments, and working directory. When policy depends on who asked, iterate over all entries in `ToolAuthorization.sources` (in delivery order for the latest batch, including inputs batched before the first request).

## MCP servers

- **Trust before launching:** **Only launch servers you trust.** [Stdio tool discovery](../reference/sdk.md#connect-an-mcp-stdio-server) spawns the executable before Session approval checks, inheriting OS permissions and supplied credentials. Treat server descriptions and results as data; the stdio adapter classifies every tool as `Execute` (ignoring read-only hints), so Ask prompts for approval and Read-only blocks the call.
- **Identity binding:** Inspect `ToolAuthorization.binding` and the pending request's `binding` for server key, original remote tool name, and account `scope`. Keep `scope` free of secrets and change it whenever the account, deployment, or authority changes. Stdio adds a digest covering `scope`, launch settings, working directory, and the server's reported name and version; identifying the real account behind a credential remains the host's responsibility.
- **Reopen and changes:** Supply trusted MCP connections again on reopen. If a tool changes while approval is pending, the old request may still be visible and accept a reply receipt, but the old approval cannot run the changed tool — review a fresh proposal for the current definition and account.

## Recovery and side effects

**Check the [action records](../reference/events.md#trace-a-tool-call) before retrying.** Approval permits one attempt, and cancellation cannot undo completed work.

- **Cancellation and unknown outcomes:** Cancelling a queued stdio call leaves an in-flight call untouched. After a request is sent, a disconnect, cancellation, or timeout can leave the remote effect unknown even if the local process was cleaned up — verify with the remote service before retrying. When a script receives an unconfirmed adapter outcome, it marks the action `unknown` and stops dispatching new actions.

| Recorded state | How to continue |
| --- | --- |
| Proposal only, no submission or result | The unresolved batch blocks resumption; no call enters authorization. |
| Submitted, not yet dispatched | Resume explicitly; kuku rechecks the definition and current policy, and the action must still match its original sources, arguments, and directory. |
| Pending approval | Reply to the valid request; if a reply already committed, check its receipt and advance eligible work. Blocked if current policy denies it or changed the approval requirement. |
| Dispatched, no result | Inspect the workspace or external system; kuku cannot safely replay the action. |
| Paired result | Reuse the result (blocked calls may have no dispatch); a [Job handle](sessions.md#background-jobs) means execution continued in the background. |

## Memory

- **Layered policy:** The host must first enable [`update_memory`](../reference/tools.md#update_memory) writes for `main`. Full access respects project policy; Ask prompts even for suggestions; Read-only blocks the tool. In Suggest only mode, accept a suggestion in the [Memory panel](../guides/manage-memory.md) to save it.
- **Protected paths:** You can still edit notes manually; file tools (including calls inside `run_js`) protect managed notes, metadata, policy, and lock files under the [kuku data directory](../reference/file-layout.md).

## `run_js` and background Jobs

- **Per-operation approval:** Approving a script gives no blanket grant — the host checks both `run_js` and each operation it invokes. A deferred operation pauses at `await`; multiple actions can share the script's `tool_call_id`, so replies must use each request's own `id`. Approval takes effect while policy still permits it and the original execution or Job still owns the script; denial returns a blocked result. OS-level process isolation is the host's responsibility.
- **Disconnects and restarts:** Reconnect to the running service after a disconnect to answer pending requests (the panel labels those belonging to a Job). A process restart loses live script state and expires its approvals — inspect the [action records](../reference/sdk.md#workspace-execution) and run only the remaining work.
