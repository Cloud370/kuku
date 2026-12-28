# Manage Sessions

In the TUI, use `/resume` to reopen a Session in the current workspace and `/agents` to pick which Agent receives your next message. Each window keeps its own draft. [Terminal interface](../reference/cli.md#terminal-interface)

In the picker, type to filter and press Enter to open the highlighted Session. Opening a Session does not send a model request.

## Rewind or branch from history

When an Agent is idle in the TUI, choose **Messages → Conversation branches** to open its conversation history. If you roll back from Turn 100 to Turn 90 and continue from there, opening the same list later still lets you jump back to the saved Turn 100 — both branches stay in the same Session. [History controls](../reference/cli.md#editing-messages-and-switching-branches)

## List Sessions and Agents

```bash
kuku list                                  # current workspace
kuku list --all                            # all workspaces
kuku list --workspace /path/to/workspace   # specific workspace
kuku list <session-id>                     # Agents in one Session (address, status, queued inputs)
```

## Continue a Session or reply to a waiting Agent

```bash
kuku run --session <session-id> "continue"
kuku run --continue "continue"
```

Pass `--agent reviewer` to create or address another Agent in the same Session. New Agents start with independent context; reopening an existing address keeps its own context and model settings.

In the terminal UI, a question appears without taking focus. Click the question or press **Tab** from the composer. If an approval is also pending, **Tab** opens approvals and **Shift+Tab** opens questions. Use **Tab** or **Shift+Tab** to switch between requests across Agents. Check the Agent and the [unanswered policy](../how-it-works/sessions.md#waiting-and-replies).

With the answer field empty, click an option or use **↑/↓** to select it. You can also type your own answer. Clicking an option leaves typed text intact. Click **Reply** or press **Enter** to submit. **Esc** keeps unsent text in this client under that request, separate from the ordinary message draft. Switching questions also keeps the text. Typing can extend a timed question once. If the first option takes effect or someone else answers first, the draft cannot replace that decision. Send a separate correction if needed.

In the CLI, use the exact request ID and Agent for a question or approval.

```bash
kuku reply <session-id> <request-id> --agent reviewer --answer "the requested information"
kuku reply <session-id> <request-id> --agent reviewer --allow
```

Pass `--deny` to reject authorization. A regular follow-up prompt never grants permission. Replies carry a command ID so retries are idempotent, and stale request IDs are rejected.

## Inspect Session data

```bash
kuku show <session-id>
kuku show <session-id> --agent review
kuku show <session-id> --agent review --json
kuku events <session-id>
kuku events <session-id> --agent review
```

- `kuku show` prints the latest durable response for an Agent.
- `kuku events` shows the latest 40 committed records. Filter with `--agent` or `--kind`, or pass `--all --json` to export the full ledger. [Event inspection](../reference/cli.md#kuku-events)
- Both accept `--workspace` and `--data-dir` for Sessions stored elsewhere.

## Save and reuse values

To keep a long paste before the first model request, run `/save` in the TUI, paste the text, and name it. To keep a command log, open its capture with `/tools` and press **S** in the viewer. After reopening with `/resume`, use `/values` to read a saved value or attach its reference to your next message. [Terminal interface](../reference/cli.md#terminal-interface)

## Delete a Session

```bash
kuku delete <session-id>
```

Add `--workspace` if the Session belongs to another workspace.

Closing a Session preserves its committed context and pending requests. You can withdraw a queued input until the Agent admits it to a Turn. [Sessions](../how-it-works/sessions.md) · [CLI](../reference/cli.md) · [File layout](../reference/file-layout.md) · [Events](../reference/events.md)
