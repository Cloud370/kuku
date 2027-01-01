# Sessions

kuku models a Session as a durable multi-Agent state machine: deliveries, delegations, background Jobs, approvals, and branch history are all persisted to the journal so client disconnects and reopens lose nothing.

For TUI and CLI steps to resume, list, and inspect Sessions, see [Manage Sessions](../guides/manage-sessions.md). In the Rust SDK, [follow the receipt](../reference/sdk.md#follow-an-input) to check a specific submission (the screen may already show a later reply).

## Identity and ownership

- **Permanent address:** Each Agent has a fixed address inside its Session (such as `main` or `reviewer`). New Agents start with independent context, model settings, and tools; reopening an existing address preserves its history.
- **Trusted source:** Every input binds a recipient and a [trusted source](../reference/events.md#input-sources). Quoting another Agent or an approval inside message text never changes its author or grants permission.

## Delivery, scheduling, and observation

```mermaid
flowchart TD
    In["Input (user / Agent / delegation / Job / reply)"] --> Log["Single writer appends events.jsonl and returns receipt"]
    Log --> Obs["TUI / CLI / Web observe by cursor or reopen"]
    Log --> Route{"Schedule by timing"}
    Route -->|"NextStep follow-up"| Batch["Batch and admit before next model request"]
    Route -->|"NextTurn queued"| Queue["Wait for current Turn to finish"]
    Batch --> Run["Agents run concurrently (one Turn per Agent)"]
    Queue --> Run
```

Suppose you ask an Agent to fix a test, then follow up with “Keep the public API unchanged”:

- **`InputTiming::NextStep`:** Merges into the current Turn before the next model request. An in-flight request and its retries keep their original input; messages stay queued while a [batch awaits approval](permissions.md#sdk-and-server); if the Turn finishes first, the message waits for a later Turn.
- **`InputTiming::NextTurn`:** Starts a separate task; a later `NextStep` message can still join the current Turn ahead of it.
- **Withdraw and correct:** Withdraw by command ID before admission, or send a correction afterward. Multiple messages admitted to the same Turn share its outcome.

Batching, concurrency, and recovery contracts:

- **Batching and provenance:** Before the next request, kuku batches ready inputs in queue order — user messages, Agent messages, replies, and completed Jobs can share one request while keeping their senders and receipts. Host authorization sees the full batch of sources, so a follow-up from you cannot mask another sender in the same batch. New assignments and images are delivered separately; anything past budget remains queued; kuku never waits idle to fill a batch, and background results never interrupt foreground commands or scripts.
- **SDK idempotency and concurrency:** Retry a lost receipt with the same `command_id` and payload; conflicting reuse fails. `Activation::Wake` wakes an eligible idle Agent; `Activation::Enqueue` leaves activation to the host. Running Agents still accept queued input; each Agent executes one Turn at a time while multiple Agents run concurrently.
- **Cancellation, interruption, and retry:** Targeted cancellation pauses the queue and requires explicit resumption or a waking input from the user or host; targeted interruption lets eligible queued work continue after cleanup; stopping a retry retires the old inputs while new messages keep their queue order. [Unconfirmed side effects](permissions.md#recovery-and-side-effects) block both resumption paths.
- **Observer-free runs and reopened Harnesses:** Work proceeds normally with no attached clients; resume disconnected streams from the last [committed cursor](../reference/events.md). If `session.needs_harness(address)?` is true, the Agent can be inspected but cannot advance — [supply a Harness](../reference/sdk.md#delegate-without-calling-a-model) on reopen (the same applies to an external Harness bound for the first time after Agent creation).

## Delegated work

Explicit request IDs track causality so concurrent subtasks never get mixed up.

- **Dispatch and cancellation:** Every successful [delegation](../reference/tools.md#session-coordination-tools) returns a request ID. The recipient executes in its own Turn and can reply even without tools. Rewinding past the delegation cancels the task; unrelated later replies do not return to the sender. If a Harness cannot delegate, the sender's Turn is interrupted with the reason.
- **`WaitFor(request)`:** Matches only the specified request, even when multiple reviews were sent to the same Agent. A ready result is used immediately; otherwise the sender waits without calling a model. Ordinary `NextStep` messages (user, host, or Agent) and question replies can still trigger Harness decisions while the review remains open; withdrawing a follow-up before admission preserves the original wait.
- **Delivery and reopen:** Open requests are guaranteed one [outcome](../reference/events.md#input-sources) even if the ordinary queue is full. Reopening restores open requests and queued replies. If a coordinator fails after receiving a review, its retry sees both the task and the review before deciding. If a Harness delivers before an optional review finishes, the late result stays in the reviewer's history and never wakes the sender or enters an unrelated Turn.

## Background Jobs

Long-running commands and scripts can detach into the background without blocking conversation while preserving deadlines and cleanup boundaries.

- **Detaching and steering:** A long command or script can return a [Job handle](../reference/tools.md#session-jobs) and continue running; incoming messages can cause the handle to return sooner. A foreground script that detects a follow-up stops dispatching further operations (earlier writes remain). A question reply alone does not interrupt independent foreground work.
- **Outcomes and timeouts:** The handle is the tool result for that call; the final outcome arrives separately via the inbox, `wait_job`, or `cancel_job` with no polling required. A Job keeps its original deadline across Turn completion and client disconnects.
- **Cancellation scope:** Stopping a single execution keeps background Jobs running. `Session::cancel(agent)` also cancels that Agent's Jobs. Closing the Session cancels all live Jobs.
- **Interruptions and review:**
  - If the service exits during `wait_job` or `cancel_job`, reopening records the Job outcome before closing the interrupted call. A closed call does not prove cancellation succeeded — check the outcome and any required cleanup review.
  - After a process crash, inspect any Job marked `interrupted` before retrying; a stop request or signal alone cannot prove how far execution progressed.
  - When cleanup is unconfirmed, explicitly review that Job (preserving the original cleanup record) before the Agent can process ordinary queued work or new side effects. A capture failure affects only that Job, whereas a journal commit failure blocks new work across the entire Session.

## Storage and journal sealing

A Session journal is self-contained (including [Skill snapshots](../reference/skill-format.md#runtime-snapshotting) and results seen by the model), protected by a single-writer OS file lock, and repairs a truncated tail line on reopen. For directory copy migration and `outputs/` boundaries, see [File-native execution](file-native-model.md) and [Session layout](../reference/file-layout.md#session-layout). Sealed journals load from a checkpoint and replay only the tail, falling back to full replay if needed. [Reopen performance](performance.md#reopening-a-large-session)

### When the journal compacts

On a clean Session close, kuku can seal older records to save disk space: the first seal requires at least **32 MiB** of committed data; subsequent seals require a new tail of at least **32 MiB** and at least the size of the sealed prefix. The file is replaced atomically only when the result is smaller. [`kuku events`](../reference/cli.md#kuku-events) always reads the full history transparently.

## Model context and compaction

Compact history as you approach the context window limit while protecting pending tool batches, user constraints, and prefix caches.

- **Manual operations:** When the Agent is idle, `/compact` summarizes completed work (leaving interrupted Turns intact, opening no new Turn, and emitting no reply), and `/compact undo` restores the prior context while keeping later messages. The SDK equivalents are `Session::compact_command` and `Session::restore_context_command`. A failed or cancelled attempt leaves the original context untouched.
- **Automatic trigger:** Can trigger once all tool calls have results, by default at [95% of the input budget](../reference/config.md#handoff). The summary attaches a bounded list of confirmed file changes; active user constraints and inputs the model has not seen stay in context.
- **Next task request:** Keeps the latest pending tool batch grouped together and prefers full results; compaction can wait at the threshold; hitting a hard limit can shorten result previews while keeping calls, exact arguments, and IDs, noting the original `tool.result` and how to read it.
- **Summary request:** When space allows, the Agent appends the summary instruction to the existing history, including project rule notices. If a new input or pending tool batch makes that too large, it tries the last complete boundary and carries the pending work into the next request. If neither fits or the provider rejects the request for size, it uses a separate transcript with bounded excerpts. Current project rules, role, permissions and Host settings come from their own sources. A summary cannot reinstate older instructions.
- **Oversize rejection before streaming:** Automatic compaction tries once to produce a smaller replacement request (the rejected request counts against the budget). It summarizes only already-sent inputs; new messages stay queued without invalidating the summary.
- **Failure fallback and reopen routing:** If automatic compaction fails, work continues only if the original context still fits (see [compaction records](../reference/events.md#record-kinds)). Reopening with the same route and capabilities preserves the [recorded request prefix](../architecture/prompt-assembly.md) (including across key rotation). If endpoint, model, or protocol changes make the old route unusable, choose a working connection and model; portable text and tool history carry over, while provider-specific continuation data requires a compatible route.

## Message rewind

Rewind intentionally separates conversation branches from file restoration to prevent accidentally reverting manual or script edits. [History controls](../reference/cli.md#editing-messages-and-switching-branches)

- **Conversation branches:** Edit an earlier message to branch from before it (keeping the original branch intact), or return to the end of a completed Turn. Switching may pause active work while keeping queued messages and existing Jobs.
- **File restoration:** Rewinding messages leaves files on disk untouched. Restoring files requires previewing and confirming a plan for a completed Turn on the current branch, covering only verifiable changes made directly by `write_file` or `edit_file` after that Turn (restoring prior contents or deleting newly created files). Shell and script changes remain on disk; switching back to a saved branch restores only the conversation.

## Waiting and replies

Release worker slots while waiting for human decisions, distinguishing required blockers from optional input.

- **Reply rules:** [Answer the original question](../guides/manage-sessions.md#continue-a-session-or-reply-to-a-pending-request) using its Agent and request ID. A regular message only adds context without closing the question; required questions keep the same ID if the Agent retries in a new Turn; the Agent can continue independent work while waiting. The first option is only a recommendation — kuku never selects it for you. When multiple clients reply, the first committed answer wins. Tool approvals are handled separately.

| Question type | Behavior while waiting |
| --- | --- |
| Required | The Agent can perform independent work, but must wait for your answer before delivering. |
| Optional | The Agent can deliver without an answer, and you can still reply afterward. |

- **Concurrency, reopen, and stop:** A required reply received during generation reaches the Harness before delivery and can be answered without another model call. Withdrawing a follow-up before admission preserves the original wait. Waiting uses no model slot. Optional replies keep the original question and Turn ID and can wake an eligible idle Agent, but cannot replace or duplicate a result owed to a delegator. Reopening restores pending questions. Stopping a task closes its questions and withdraws its queued replies; optional questions and queued replies from earlier completed tasks remain available.

## Output and cleanup

- **Output retention:** When a preview is too short, call `read_output` with its reference. Sessions store output in bounded frames and flag incomplete captures when quota runs out. Ordinary captures may expire, so save important logs as [named Session values](../reference/tools.md#named-session-values) (overwriting the same name leaves earlier shared references intact) and lasting deliverables as workspace files.
- **Close and reopen:** `Session::close().await` waits for cleanup and durable writes, reports unconfirmed cleanup, and releases the writer lock. Reopening in the SDK leaves scheduling to the host; opening a Session alone never replays interrupted operations.
