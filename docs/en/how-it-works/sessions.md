# Sessions

Use `/resume` to pick up a conversation and `/agents` to choose who receives your next message. Closing the terminal disconnects that client. Work can continue on the server. [Manage Sessions](../guides/manage-sessions.md)

To check on a review after reconnecting, replace `SESSION_ID` with your Session ID.

```bash
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer
```

The first command lists Agents, their status and queued inputs. The second shows the reviewer's last saved answer. To check a particular submission in Rust, [follow its receipt](../reference/sdk.md#follow-an-input). A later answer can already be on screen.

## Identity and ownership

Each Agent has a permanent address within its Session, such as `main` or `reviewer`. A new Agent starts with its own context, model settings and tools. Reopening an existing address preserves its history.

Each input records its recipient and [trusted source](../reference/events.md#input-sources). A message that quotes another Agent or a permission grant keeps its original author and grants no access.

## Delivery, scheduling, and observation

Suppose you ask an Agent to fix a test, then add “Keep the public API unchanged.”

- With `InputTiming::NextStep`, the Agent can take that instruction into the current Turn before its next model request. A request already in flight and its retries keep their original input. During a [batch approval](permissions.md#sdk-and-service), the message waits in the queue. If the Turn finishes first, the message stays queued.
- Use `InputTiming::NextTurn` for a separate task. Later `NextStep` messages can join the current Turn ahead of it.
- Withdraw a queued message by command ID. Once the Agent has admitted it, send a correction. Several messages admitted to one Turn share its outcome.

Before the next request, kuku delivers the ready messages for that Agent together, in queue order. User input, messages from different Agents, replies and completed Jobs can share a request. Each keeps its sender and receipt. The host sees every source in that batch when it authorizes a tool. A follow-up from you cannot hide the origin of another request. A new assignment or an image gets its own delivery. If the batch reaches the input budget, the rest stays queued. kuku never waits for more results to fill a batch. Background results do not interrupt foreground commands or scripts.

In the SDK, retry a lost acknowledgement with the same `command_id` and payload. Conflicting reuse fails. `Activation::Wake` wakes an eligible idle Agent. `Activation::Enqueue` leaves activation to the host. A running Agent can still accept queued input. Each Agent works on one Turn at a time. Different Agents can run concurrently.

Targeted cancellation pauses the queue. Resume explicitly or send a new waking input from the user or host. Targeted interruption lets eligible queued work continue after cleanup. Stopping a retry retires its old inputs. New messages keep their place in the queue. [Unconfirmed effects](permissions.md#recovery-and-side-effects) can block both paths.

Work continues without observers. If you lose live updates, resume from the last [committed cursor](../reference/events.md). If `session.needs_harness(address)?` is true, the Agent is available for inspection but cannot advance. [Supply its Harness](../reference/sdk.md#delegate-without-calling-a-model) when reopening. This also applies to a Harness first used after Agent creation.

## Delegated work

Each successful [delegation](../reference/tools.md#session-coordination-tools) gives the sender a request ID. The recipient works in its own Turn and can reply even with no tools. Rewinding the assignment cancels it. A later answer to unrelated work stays with the recipient. If the Harness cannot delegate, the sender's Turn is interrupted with the reason.

`WaitFor(request)` selects that request's result, even if several reviews went to the same Agent. A ready reply can be used immediately. Otherwise the sender waits without calling a model. The Harness can still respond to an ordinary `NextStep` message from a user, host or Agent, or to a question reply. The review remains outstanding. Withdrawing the message before admission preserves the wait.

An open request gets one [outcome](../reference/events.md#input-sources), even when the ordinary queue is full. Reopening restores pending requests and queued replies. If the coordinator receives a review and then fails, a retry gives it both the task and that review before it decides what to do. If a Harness delivers before an optional review finishes, the late result stays in the reviewer's history. It cannot wake the sender or join an unrelated Turn.

## Background Jobs

A long command or script can return a [Job handle](../reference/tools.md#session-jobs) while it runs. An incoming message can make the handle available sooner. A foreground script that detects steering stops before dispatching another operation. Earlier writes remain. A question reply alone leaves independent foreground work running.

The handle is the tool result. The owner gets the outcome separately, through its inbox, `wait_job` or `cancel_job`. No polling is needed. A Job keeps its original deadline across Turn completion and client disconnects.

- Stopping one execution leaves detached Jobs running. `Session::cancel(agent)` also cancels that Agent's Jobs. Closing the Session cancels all live Jobs.
- If the service stops during `wait_job` or `cancel_job`, reopening records the Job outcome before closing the interrupted call. A closed call does not prove that cancellation succeeded. Check the Job for its outcome and any required cleanup review.
- After a process crash, check any Job marked `interrupted` before retrying. A stop request or process signal alone cannot tell you what completed.
- If cleanup is unconfirmed, inspect the Job and review it explicitly before the Agent takes ordinary queued work or starts new side effects. Review preserves the cleanup record. A capture failure affects that Job. A failed journal commit stops new work across the Session.

## Storage and journal sealing

[To restore a conversation](../reference/file-layout.md#session-layout), copy the committed `events.jsonl` into an empty Session directory. It includes [Skill snapshots](../reference/skill-format.md#runtime-snapshotting) and the results the model saw. Copy `outputs/` too if you need the original bytes. Workspace files and credentials stay separate.

One writer holds the OS lock. Opening repairs a truncated final line. A sealed journal can load a checkpoint and replay only the tail, falling back to full replay if needed. [Reopen performance](performance.md#reopening-a-large-session)

### When the journal compacts

On a clean Session close, kuku can seal older entries to save disk space. The first seal requires **32 MiB** of committed data. Later seals require a new tail of at least **32 MiB** and at least the size of the sealed prefix. Kuku replaces the file atomically only when smaller. [`kuku events`](../reference/cli.md#kuku-events) still reads the full history.

## Model context and compaction

Use `/compact` when the Agent is idle to summarize completed work. It leaves an interrupted Turn intact and starts no new Turn or reply. Use `/compact undo` to restore the previous context and keep later messages. The SDK equivalents are `Session::compact_command` and `Session::restore_context_command`. A failed or cancelled attempt leaves the previous context in place.

Automatic compaction can start after all tool calls have results, by default at [95% of the input budget](../reference/config.md#handoff). The summary includes a bounded list of confirmed file changes. Active user constraints and inputs the task model has yet to see stay in context.

- **What the Agent sees next.** Kuku keeps the latest pending tool batch together and prefers the full results. Compaction can wait at the threshold. A hard limit may shorten result previews, preserving calls, exact arguments and IDs. The preview identifies the original `tool.result` and explains how to read saved output.
- **What the summarizer sees.** It reuses the existing prefix when it fits. If the prefix is too large or the provider rejected the request for size, it gets a separate transcript. Long text, arguments and results may be shortened there. If space is still tight, kuku omits intermediate Steps and keeps the beginning, recent evidence and the latest batch.
- **If the provider rejects the request for size before streaming.** Automatic compaction can try once to produce a smaller replacement. The rejected request counts against the budget. Kuku summarizes the input already sent. Incoming messages stay queued and leave that summary intact.

If automatic compaction fails, work can continue with the old context only if it still fits. Check the [compaction record](../reference/events.md#record-kinds) to see whether kuku can continue.

On reopen, the same route and capabilities preserve the [recorded request prefix](../architecture/prompt-assembly.md). Rotating a key can keep it intact. If a changed endpoint, model or protocol makes the old route unusable, select a working connection and model. Portable text and tool history carry over. Provider-specific continuation data requires a compatible route.

## Message rewind

Edit an earlier message to branch from just before it. Sending the edit preserves the old branch. You can also return to the end of a finished Turn. Switching can pause current work and keeps queued messages and existing Jobs. [History controls](../reference/cli.md#editing-messages-and-switching-branches)

Rewinding to a message leaves files unchanged. To restore files, preview the changes for a completed Turn on the current branch and confirm that plan. File restore covers only verifiable changes after the chosen Turn made directly with `write_file` or `edit_file`. It restores prior contents or removes files created by those calls. Shell and script changes stay on disk. Switching back to a saved branch restores only the conversation.

## Waiting and replies

[Answer the original question](../guides/manage-sessions.md#continue-a-session-or-reply-to-a-waiting-agent) using its Agent and request ID. A regular message adds context and leaves the question open. A required question stays open under the same ID if the Agent retries in a new Turn. The Agent can keep working on independent steps while it waits. The first option is a recommendation. kuku never selects it for you. If several clients reply, the first recorded answer wins. Tool approvals are separate.

| Question | What happens while you decide |
|---|---|
| Required | The Agent can do independent work. Delivery waits for your answer. |
| Optional | The task can finish without an answer. You can still reply later. |

A required reply received during generation reaches the Harness before delivery. It can answer without another model request. If you withdraw a follow-up before admission, the original wait remains. Waiting uses no model slot.

An optional answer keeps the original question and Turn ID. It can wake an eligible idle Agent, but cannot replace or duplicate a result owed to a delegator. Reopening restores outstanding questions. Stopping a task closes its questions and withdraws its queued replies. An optional question or queued reply from an earlier completed task stays available.

## Output and cleanup

When a preview is too short, use `read_output` with its reference. The Session saves command output in bounded frames and flags incomplete captures when the quota is exhausted. Keep important logs as [named values](../reference/tools.md#named-session-values). Ordinary captures may expire. Saving a new value under the same name leaves earlier shared references intact. Save deliverables as workspace files.

`Session::close().await` waits for cleanup and durable writes, reports unconfirmed cleanup and releases the writer lock. Reopening in the SDK leaves scheduling to the host. It never repeats an interrupted action simply because you opened the Session.
