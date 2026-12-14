# Sessions

A `Session` owns the persistent journal, Agents, shared writer, retained command outputs, and live execution state for one workspace group. Embed the Rust SDK directly without a daemon or CLI subprocess. See [SDK reference](../reference/sdk.md) for the exact API.

## Identity and ownership

Agents have flat, stable Session-local addresses (`main`, `reviewer`, `agent-3`). Once created, an address is never reassigned. Every new Agent starts with a clean context. A preset can supply its instructions, exact model pair, and tools. Explicit overrides apply only to that Agent.

Every input has a [trusted source](../reference/events.md#input-sources) and a recipient. The Session uses that source in the queue, transcript and model context, including after reopen. A provider's `user` role can carry several kinds of input. Labels inside message text cannot change the author or grant permissions.

## Delivery, scheduling, and observation

Creation, configuration, input delivery, replies, and targeted cancellation all take a caller-supplied `command_id`. Repeating the same ID and payload returns the original durable receipt; reusing an ID with different payload fails. Delivery, model admission, and Turn completion are recorded as separate facts.

- **Activation**: `Activation::Wake` wakes an eligible idle Agent. `Activation::Enqueue` lets the host schedule advancement. A running Agent can still admit eligible input at the selected boundary.
- **Timing**: Running Agents admit eligible inputs in receipt order at safe boundaries. `InputTiming::NextStep` can enter before the next model request in the current Turn (once the in-flight response and dispatched tools settle), or in the next Turn if the current Turn finishes first. `InputTiming::NextTurn` always waits for the next Turn, even if a later `NextStep` input gets admitted earlier.
- **Retries**: Technical retries reuse the prepared request and apply only to recognized transient provider errors *before* stream output starts. Once output begins, no automatic retry happens.
- **Turn progression**: By default a Turn runs tool Steps until the model finishes, pauses/stops, or hits a configured resource limit.
- **Concurrency & cancellation**: Each Agent has at most one active execution chain, while distinct Agents run concurrently. Targeted cancellation references the observed execution ID and pauses queued inputs. Resume by advancing explicitly or sending a new waking input from the user or host. Targeted interruption instead requests continuation of the existing queue after successful cleanup, without retrying the interrupted Turn. Queued inputs can be withdrawn by receipt ID; if withdrawal races with admission, it reports what actually happened. Cancelling a native output lookup records a cancelled result. An unresolved call that may have side effects blocks advancement on its active branch.
- **Observation**: Execution is decoupled from observers. `agent_view` returns a snapshot, queued inputs, and committed cursor; `events(after, limit)` pages through committed records; `observe(after)` combines a resumable durable cursor with bounded live deltas keyed by Agent and execution ID. Slow observers get a lag notice and can always fall back to durable reads.

## Delegated work

Each [`delegate`](../reference/tools.md#session-coordination-tools) call starts a separate request within the Session. The delegating Agent can keep working. If it finishes its own steps first, the runtime keeps that Turn open and waits without polling the model or holding a model slot. Ordinary messages and independent background Jobs add no such dependency.

The recipient answers normally. The runtime delivers one terminal result per request to its delegating Agent, even when different Agents reuse the same recipient. It matches the request ID across nested work and reopen. Failure, cancellation and withdrawal have distinct outcomes. A required decision or pending approval keeps the request open. The matching answer has its own place even when the ordinary queue is full. Once committed, it cannot be withdrawn or replaced as a queued message. On recovery, the Agent resumes the admitted work before taking another assignment. Retrying a failed execution does not send another result for the settled request. Abandoning interrupted work by switching history cancels its assignment.

The result enters the delegator's inbox for admission at a safe boundary and wakes an eligible idle Agent. An explicit stop, a pending decision or host-controlled scheduling still applies. Reopening restores saved results and leaves activation to the host.

## Background Jobs

Long-running commands or workspace scripts can detach into a **Session Job** after the process or script worker starts. The Job belongs to the initiating Agent and keeps the original execution deadline after a Turn finishes or a client disconnects. The foreground observation window decides when to return its handle. [Tool arguments and Job handles](../reference/tools.md#session-jobs)

Eligible next-step messages can expose an already-started foreground command or script before its observation window expires. An Agent observing a Job can handle incoming work at the next safe boundary. Elapsed Job time, the age of the latest available output frame and its byte count are sampled when a model request is already needed. Console output and command output use the same retained range reader.

The runtime records the first stop request separately from the observed outcome and cleanup. The Agent sees a Turn interruption at its next normal request without triggering a retry. Automatic delivery, waiting and cancellation use the same Job result. An exit code or signal describes how a process ended. It cannot identify who sent a signal.

Hitting the observation window does not trigger a model request by itself. When the Job ends, the Session records its terminal state and delivers a bounded result plus any retained output ID to the owning Agent's inbox. An explicit `wait_job` or `cancel_job` can deliver that result instead. Deadline expiry cancels the owned work and records a timeout when cleanup is confirmed. The Agent picks it up at the next safe boundary without polling; clients render it as runtime feedback (not as a human rewind target) and can inspect or cancel live Jobs while the Session is open. [Terminal controls](../reference/cli.md#terminal-interface) · [SDK methods](../reference/sdk.md#workspace-execution)

- A targeted stop of an Agent's current execution leaves detached Jobs running.
- `Session::cancel(agent)` stops that Agent **and** cancels its Jobs.
- Closing a Session cancels all live Jobs and waits for cleanup and durable writes.
- If the process dies before a Job settles, reopening marks it `interrupted` — check actual side effects before re-running.
A Job's durable completion separates its execution outcome, cleanup uncertainty, and retained output. Cancelling a Job returns its own terminal snapshot. Waiting for another Job continues independently. If cleanup is unconfirmed, its owning Agent can inspect the Job and wait for work already dispatched. New side effects and ordinary queued inputs for that Agent wait for an explicit Job review. The review is durable and preserves the original cleanup facts. A capture or output-file failure alone stays with its Job. A failure to commit the Session journal stops new execution in that Session.

## Storage and journal sealing

Each [Session directory](../reference/file-layout.md#session-layout) holds one authoritative `events.jsonl` and its retained outputs. A single shared writer holds an OS file lock and appends synchronized records. Opening repairs any truncated tail line. Sealed prefixes carry an inline runtime checkpoint so reopening restores state directly and replays only the uncompressed tail; changing the model request byte limit keeps the checkpoint usable (startup context rebuilds lazily at the active limit when needed). If a checkpoint is unusable, kuku falls back to full replay. Packed frames are integrity-checked on read. [Measured reopen time and memory](performance.md#reopening-a-large-session)

### When the journal compacts

kuku checks whether to seal `events.jsonl` on a clean Session close after all work and writes settle (`Session::close()` in the SDK, or when the server closes an idle Session — exiting a TUI only disconnects the client).

- First seal triggers at **32 MiB** of committed journal data.
- Subsequent seals require the uncompressed tail to reach **both** **32 MiB** and the current on-disk size of the sealed prefix (e.g. a 65 MiB prefix waits for at least 65 MiB of new tail).
- The compressed file replaces the journal atomically only if it is smaller. Full logical history remains readable via [kuku events](../reference/cli.md#kuku-events).

## Model context and compaction

Provider-visible system text, prelude, tools, and admitted canonical messages are frozen into a **context segment**. Messages are admitted once per segment; each prepared Step records segment/message boundaries, resolved route/settings, correlation, and request hash without duplicating full wire requests. Reopening on the same route and capabilities keeps the committed prefix intact.

- **Automatic compaction** starts when the next prompt reaches the configured share of the model’s input budget. The [default threshold](../reference/config.md#handoff) is 95% after reserving output space. At a settled tool boundary, compaction replaces completed work in model context with a handoff and keeps the still-active user input. The handoff ends with confirmed changed paths. Retrieve original tool results from the Session when needed.
- **Overflow fallback**: If a provider rejects a request for context size *before* streaming starts and auto-compaction is enabled, the Agent can make one compaction attempt and issue a smaller replacement request in the same Turn (the rejected call still counts against request budgets).
- **Manual compaction & undo**: When idle, run `Session::compact_command` or `/compact` to create the same handoff without starting a new Turn or reply. Failed or canceled attempts leave existing context untouched. `Session::restore_context_command` or `/compact undo` restores the context from before the latest active checkpoint while keeping later visible messages.
- **Route and capability snapshots.** Each Agent segment records its connection and exact model ID, effective settings, and provider capabilities. API-key rotation can leave the segment intact. A passive change to the endpoint, protocol, model, profile, or capabilities stops projection or dispatch when the recorded route can no longer be used. Select a pair with `configure_agent` or a configured input to open a successor segment that carries portable text and tool history. New Sessions take their default from the running service's config.

Behavioral Prompt assets stay separate from context selection and provider translation. Protocol-native continuation data stays tied to its assistant response and never silently crosses incompatible protocols.

## Message rewind

Each submitted message has its own history position, including when several inputs are admitted at one model step. Editing a message prepares a local draft. Sending it records the history rewind and replacement delivery together and retains the old branch. A model request already prepared for a branch keeps its original input.

Rewinding to a finished Turn restores the conversation up to the end of that Turn. Rewinding before a message selects the history preceding it. The switch can pause the current Turn and keeps queued inputs, existing background Jobs and the original branch in the same Session. The original branch retains any unconfirmed tool's evidence. The next request reuses the frozen provider prefix and compaction state from that Turn; actual cache TTL depends on the provider.

Optional file restore reverts only verifiable edits made *after* the chosen Turn in the current branch, using versions logged by direct built-in `write_file` and `edit_file` calls (restoring prior contents or removing files created by those calls). Shell and script changes stay on disk, and files whose logged or current content cannot be verified are skipped. Switching back to a previously saved branch restores conversation only. [Terminal controls](../reference/cli.md#editing-messages-and-switching-branches) · [History API](../reference/server-api.md#snapshot-history-and-observation)

## Waiting and replies

[`ask_user`](../reference/tools.md#session-coordination-tools) records a question and returns immediately. The asking Agent can continue independent work. At a response without tool calls, an unresolved required choice keeps the original Turn and delegation open. If there is no eligible input to process, the Agent waits without polling the model or holding a model slot. Other Agents can keep working.

| `if_unanswered` | Effect on the task |
|---|---|
| `wait` | Wait for the user's decision. No timeout can choose on their behalf. |
| `use_first` | After 30 seconds the host can commit the first option as an assumption. Starting a free-text answer in the TUI requests one extra 30 seconds before expiry. |
| `skip` | The task can finish with the question still open. No deadline, automatic choice or wakeup. |

Reply with the original Agent and request ID. The first committed answer or assumption wins, even across clients. Retry a lost acknowledgement with the same command ID. A separate ordinary message remains independent even when its text matches the answer. Only a matching `reply_permission` decides a [tool approval](permissions.md).

An answer enters the asking Agent's context once at a safe boundary. A required answer continues the open Turn. A late optional reply retains the original question and Turn identity even if the Agent is handling a new assignment. It can wake an eligible idle Agent without sending another result for a completed delegation. Explicit stops still apply. Reopening restores outstanding questions. The server restores eligible deadlines when it reattaches. [Answer in the terminal](../guides/manage-sessions.md) · [SDK timers](../reference/sdk.md)

## Output and cleanup

Command `stdout`/`stderr` stream from the first byte into bounded frames in a Session-owned file. The model first sees a bounded preview (or recognized build/test summary) with a retained output reference and explicit truncation/filtering flags, and can inspect further via `read_output`. Retained output reads have their own bounded capacity, so long-running commands do not occupy their permits. If output exceeds quota, kuku keeps draining the pipes and marks the capture incomplete.

Agents can bind captures to [named Session values](../reference/tools.md#named-session-values). Plain captures may age out, whereas named values and references attached to delivered inputs retain their bytes across reopens (updating a name leaves already-delivered references intact). Write long-lived deliverables as normal workspace files.

Cancellation cleans up process trees via Unix process groups and Windows Job objects (deliberate sandbox escape is outside the trusted local boundary; inherited pipes have a cleanup deadline). Incomplete cleanup is persisted. Job cancellation returns the affected Job. Session close reports Jobs whose cleanup could not be confirmed while closing.

`Session::close().await` cancels live Jobs, waits for cleanup, and releases the writer lock. Opening the SDK Session alone neither advances an Agent nor repeats interrupted side effects. Provider traces are optional diagnostic logs stored separately from Session facts.
