# Manage Sessions

A Session records the full conversation context, branch history, pending requests, and saved values. In the TUI, use `/resume` to reopen a Session in the current workspace and `/agents` to choose which Agent receives your next message; each terminal window maintains its own draft. [Terminal interface](../reference/cli.md#terminal-interface)

In the `/resume` picker, type to filter and press `Enter` to open the highlighted entry. Opening a Session does not send a model request.

## Rewind or branch from history

When an Agent is idle in the TUI, select **Messages → Conversation branches** to browse conversation history points. For example, after rewinding from Turn 100 to Turn 90 and starting a new branch, you can reopen the list at any time to jump back to Turn 100 — both branches remain intact in the same Session. [Rewind and branch switching](../reference/cli.md#editing-messages-and-switching-branches)

## List Sessions and Agents

```bash
kuku list                                  # current workspace only
kuku list --all                            # all workspaces
kuku list --workspace /path/to/workspace   # specific workspace
kuku list <session-id>                     # Agent addresses, status, and queued counts in one Session
```

## Continue a Session or reply to a pending request

Continue an existing Session from the CLI:

```bash
kuku run --session <session-id> "continue"
kuku run --continue "continue"
```

Pass `--agent reviewer` to create or resume another Agent in the same Session: a new Agent starts with independent context, while an existing address preserves its own context and model settings.

### Reply to questions and approvals in the TUI

- **Focus a request:** Questions and approvals appear without stealing focus from the composer. Click the request or press `Tab` from the composer; when both an approval and a question are pending, `Tab` opens approvals and `Shift+Tab` opens questions. Press `Tab` / `Shift+Tab` again to cycle across requests from multiple Agents. Check who is asking and [whether an answer is required](../how-it-works/sessions.md#waiting-and-replies) before replying.
- **Approve an action:** Check the **Agent, action, working directory, and reason**, then press the corresponding key or select and confirm:
  - `y`: **Allow once** (allows only this single call)
  - `n`: **Deny**
  - `a`: **Trust this workspace and allow** (switches an Ask-mode workspace to Full access and allows; host-policy approvals remain one-time decisions)
- **Answer a question:** When the answer field is empty, click an option or use `↑` / `↓`, or type a custom reply (clicking an option never overwrites typed text). Click **Reply** or press `Enter` to submit; press `Esc` to collapse.
- **Isolated drafts:** Unsent text is cached locally in this client per request, separate from the main composer draft, and survives switching to other questions.

> **Note:** If another client submits a reply first, your unsent local draft cannot overwrite that decision; send a separate message if you need to correct it.

### Reply from the CLI

When replying to a question or approval from the CLI, pass both the exact request ID and the target Agent:

```bash
kuku reply <session-id> <request-id> --agent reviewer --answer "the requested information"
kuku reply <session-id> <request-id> --agent reviewer --allow
```

Pass `--deny` to deny authorization. A regular follow-up message never grants permission. Every reply carries a command ID for idempotent retries, and stale request IDs are rejected.

## Read Session data

```bash
kuku show <session-id>
kuku show <session-id> --agent review
kuku show <session-id> --agent review --json
kuku events <session-id>
kuku events <session-id> --agent review
```

- `kuku show`: Prints the latest durable reply from the specified Agent.
- `kuku events`: Shows the latest 40 committed records by default; filter with `--agent` or `--kind`, or pass `--all --json` to export the full ledger. [Event inspection](../reference/cli.md#kuku-events)
- Both commands accept `--workspace` and `--data-dir` for Sessions stored elsewhere.

## Save and reuse values

- **Save long text before the first model request:** Enter `/save` in the TUI, paste the text, and give it a name.
- **Keep command output logs:** Expand a command result in the transcript and choose **View output**, or open **Messages** (`/messages`) → select the tool entry → **Full output**, then press `S` in the output viewer to save.
- **Reuse after reopening:** After returning with `/resume`, use `/values` to inspect saved values or attach a reference to your next message. [Terminal interface](../reference/cli.md#terminal-interface)

## Delete a Session

```bash
kuku delete <session-id>
```

Add `--workspace` when deleting a Session belonging to another workspace.

> **Note:** Closing a Session preserves its committed context and pending requests; queued inputs can be withdrawn until the Agent admits them into a Turn. To inspect or manually adjust the context input budget for a Session or Agent, use [`kuku context`](../reference/cli.md#kuku-context). [Sessions](../how-it-works/sessions.md) · [CLI reference](../reference/cli.md) · [File layout](../reference/file-layout.md) · [Events](../reference/events.md)
