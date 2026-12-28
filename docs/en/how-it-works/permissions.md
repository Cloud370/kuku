# Tool permissions

To review a project without changing files, choose **Read-only**. To approve each edit or command, choose **Ask**. Press `F3` or enter `/permissions` in the TUI. One mode applies to every Agent in the Session.

| Mode | Workspace actions |
|---|---|
| Full access (default) | Allow reads, writes and commands subject to host policy. Absolute paths can reach outside the Agent's working directory. |
| Ask | Allow ordinary reads. Ask before writes and commands. |
| Read-only | Allow ordinary reads. Block writes and commands. |

## Review a request

Press `F2` to see the Agent, action, working directory and reason. Use `Tab` to switch requests. `Y` allows once and `N` denies. For an Ask-mode request, `A` trusts the workspace and switches to Full access before approval. Host requests offer only one-time decisions.

For example, to deny a command requested by `reviewer`, use its Session and request IDs.

```bash
kuku reply SESSION_ID REQUEST_ID --agent reviewer --deny
```

Use `--allow` to approve that action once. A chat message, question reply or timeout cannot approve it. A second action can prompt again. If other calls in the batch are running, the prompt can wait until they finish or become Jobs. [CLI replies](../reference/cli.md#kuku-reply)

## SDK and service

To [resume an approval](../reference/sdk.md#resume-an-approval), find it in `session.pending_permissions()`, reply to its exact ID and follow the original input receipt. Opening the Session leaves the request pending.

- Set `SessionOptions.permission_mode` on open or `Session::set_permission_mode` while working. Switching to Read-only before dispatch blocks a write even if the host has already allowed it. Changing to Ask blocks a write that only had an automatic allow.
- A Harness can [decline a whole plan](../reference/sdk.md#review-an-entire-tool-batch) before any call is prepared. Every call gets a blocked result. A review error also interrupts the Turn.
- Submitting the plan binds each tool definition. Changing a read to a write requires a new proposal even if the name and schema match. The host's `SessionOptions.authorizer` can allow, deny or defer each prepared action based on its Session, Agent, trusted source, call ID, definition, final arguments and working directory.

## Recovery and side effects

**An approval does not tell you whether the command ran.** Before retrying, check the [last record for the call](../reference/events.md#record-kinds). Cancellation cannot undo completed writes.

| What you find | How to continue |
|---|---|
| Proposal without submission or result | The unresolved batch blocks resumption. No call enters authorization. |
| Submitted, no dispatch | Resume explicitly. Kuku rechecks the definition and current policy. A prepared action must still match its source, arguments and directory. |
| Pending approval | Answer the live request. If the reply already committed, verify its receipt and advance eligible work. A new denial or a different approval requirement blocks the action. |
| Dispatched action with unknown side effects | Inspect the workspace or external system. Effects are unknown, so kuku blocks replay and dependent work. |
| Paired result | Reuse the result. A blocked call may have no dispatch. A [Job handle](sessions.md#background-jobs) means the work continued separately. |

## Memory

The host must enable [`update_memory`](../reference/tools.md#update_memory) writes for `main`. Full access respects project policy. Ask requires approval even for a suggestion. Read-only blocks the tool. In Suggest only mode, accept the suggestion in the [Memory panel](../guides/manage-memory.md) to save it.

You can still edit notes yourself. File tools protect managed notes, metadata, policy and lock files in the [kuku data directory](../reference/file-layout.md), including inside `run_js`.

## `run_js` and background Jobs

Approving a script gives it no blanket permission. The host checks `run_js` and each operation it requests. A deferred operation pauses at `await`. Approval lets the same script continue if the policy still permits it and the execution or Job still owns it. Denial returns a blocked result. The host provides any OS-level isolation for processes.

If you disconnect, reconnect to the running service and answer the request. The panel identifies the Job when applicable. A process restart loses the script's live state and expires its approvals. Inspect the [action records](../reference/sdk.md#workspace-execution) before running only the remaining work.
