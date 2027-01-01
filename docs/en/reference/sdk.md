# SDK

Open a `kuku::Session`, send an `Input`, and track execution state through its `Receipt`. Use the built-in Agent loop, or supply a `Harness` per Agent to [delegate without calling a model](#delegate-without-calling-a-model) or [review an entire tool batch](#review-an-entire-tool-batch); both share the same Session interface as the [product server](server-api.md).

To connect an editor or call a separate Agent process from Rust, see [ACP](acp.md).

## First request

With Rust and Cargo installed, create a project and add the SDK from your matching checkout (replace `/path/to/kuku` with your local path):

```bash
cargo new kuku-first-request
cd kuku-first-request
cargo add --path /path/to/kuku/crates/kuku
cargo add tokio --features macros,rt-multi-thread
```

Save the [minimal one-model config](config.md#minimal-config) as `config.toml` in the project root, fill in your connection URL and model ID, and export the key referenced by that file. Write the following program to `src/main.rs`:

```rust
use std::{env, path::Path};

use kuku::{AgentConfig, Input, InputOutcome, Receipt, Session, SessionOptions};

async fn run(session: &Session) -> kuku::Result<InputOutcome> {
    let config = AgentConfig { tools: Some(vec![]), ..Default::default() };
    session.create_agent("create-main", "main", config)?;
    let receipt: Receipt = session.send(Input::new("greet", "main", "Say hello."))?;
    session.wait_for_input(&receipt).await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = env::current_dir()?;
    let data_dir = workspace.join(".kuku-sdk-data");
    let config = kuku::config::load_config(Path::new("config.toml"))?.resolve()?;
    let options = SessionOptions::new(workspace, data_dir, config);
    let session = Session::open(options).await?;
    let result = run(&session).await;
    session.close().await?;

    match result? {
        InputOutcome::Completed { output: Some(text), .. } => println!("{text}"),
        other => return Err(format!("Expected a text answer, got {other:?}").into()),
    }
    Ok(())
}
```

Run `cargo run`. This Agent uses the Session default model with no tools and requires no event subscriber. For in-memory configuration, pass `kuku::config::Config` directly to `SessionOptions::new`: specify the default model and `Config.models` keys with `ModelRef::new(connection, model)`, and configure credentials in `Config.providers`. [Command-line embedding example](../../../crates/kuku/examples/session_task.rs)

## Follow an input

Track a single input from queueing through waiting to settlement via receipts and outcome queries, valid across reconnections and interruption recovery.

- **Source label and host guidance**: `Input.channel` labels the user channel (such as `kuku TUI`); leave it unset when unknown. It grants no permissions. `SessionOptions.host_guidance` describes how the host handles replies during this open (up to 4096 bytes); later opens can replace it or clear it with `None`. Both fields can reach model context and the Session journal—never put secrets in them.
- **Client approvals**. If your host forwards pending approvals to a client, set `SessionOptions.client_handles_approvals = true` to describe that flow to the model in Ask mode. This hint defaults to `false`. The host still has to resolve each pending approval.
- **Reconnection and receipt verification**: Save `session.id().to_owned()` and the input's `command_id`. To reconnect, set `options.session_id = Some(session_id)` and open with the same data directory, then retrieve the original receipt via `session.receipt(command_id)?`. Call `input_receipt(&input)` to verify the input payload as well. A receipt contains `command_id`, `agent`, and the commit cursor `event_id`.
- **Query and wait**: `input_outcome(&receipt)?` reads the current delivery state. `wait_for_input(&receipt).await?` skips `Queued` and `Accepted { turn }`, waiting until one of the outcomes below or Session close (closing returns the last known state). Neither call activates queued work, and dropping the future cancels only the wait.

| `InputOutcome` | Caller-confirmed state |
|---|---|
| `Withdrawn` | The queued input was withdrawn or replaced. |
| `Waiting { turn }` | The current Turn is still waiting; inspect [questions](../how-it-works/sessions.md#waiting-and-replies), [delegations](../how-it-works/sessions.md#delegated-work), or [pending approvals](#resume-an-approval). |
| `Completed { turn, output }` | The Turn committed its answer; `output` is optional. |
| `Stopped { turn }` | The Turn was stopped. |
| `Interrupted { turn, error }` | The Turn failed or execution was interrupted; `error` may be absent. |

- **Re-entering wait and receipt types**: If the Turn is already in `Waiting`, `wait_for_input` returns immediately; handle the request or await new evidence before calling again. Only input receipts are accepted—creation or approval receipts are rejected.
- **Single-conversation foreground wait (`foreground_wait`)**: A host handling a single conversation may call `session.foreground_wait("main")?` after waiting or queueing, handling one `ForegroundWait` at a time and rechecking after replying or receiving new evidence. This tracks only the active assignment and its matching delegations; independent background Jobs stay outside this wait. `Option<ForegroundWait>` returns `None` when no decision is needed right now, and `Some` has 4 variants: `Permission(Box<PendingApproval>)` (pending approval for a direct tool or foreground script), `Question { request, execution_id }` (required question blocking current execution), `Wake(Receipt)` (matching delivery that can be woken after reserving a slot), and `Blocked` (a blocker that needs attention first, such as checking after a crash whether a delegated Agent must resume before waiting for its next event).
- **Attribution and interruption retry**: A receipt stays bound to the first Turn that admitted the input; multiple deliveries can share one outcome, and a later successful Turn cannot overwrite a prior `Interrupted`. [Receipt tests](../../../crates/kuku/tests/session_receipts.rs) When retrying an interrupted Turn, the Harness's first decision sees the already-admitted inputs and replies (so it can reuse an existing review without delegating again), while newly queued messages retain their own delivery timing.

## Choose the next action

Implement `Harness` on a `Debug + Send + Sync` type and control execution policy via `next(&self, turn: &Turn<'_>) -> kuku::Result<Action>`. Callbacks run outside the Session lock and may be re-entered after a wait, so keep them brief and side-effect-free.

`Turn` exposes the Agent address (`agent`), Turn ID (`id`), and optional candidate reply (`candidate`). Read evidence as needed:

- `turn.inputs()?`: returns `InputWithValues` in admission order (message `input` and attached output references `values`).
- `turn.first_pending_delegation()?`: returns the oldest open delegation receipt without copying reply text.
- `turn.delegations()?`: lists tasks in dispatch order; the request receipt identifies the recipient and request ID, and once the reply is admitted, `reply` holds its status, text, and retained output references.
- `turn.last_batch()?`: lists the latest completed tool batch in proposal order; inspect `status` or call `call.result()?` for the full journal result.
- `turn.events()?`: reads committed events for this Turn for detailed inspection; fails if the journal span since admission (including writes by other Agents) exceeds 16 MiB.

| Action | Action requested from the runtime |
|---|---|
| `Action::Model` | Prepare one model Step using eligible input. |
| `Action::Delegate { to, task, values }` | Assign work to an existing Agent and share selected output references; `delegate` checks access. |
| `Action::WaitFor(request)` | Admit a ready result or wait for the specified open delegation. |
| `Action::Deliver(text)` | Submit a candidate reply for settlement (subject to required user decisions). |

### Delegate without calling a model

In the first program, replace `run` with the code below and change the open call to `Session::open(options.with_harness("main", Arc::new(Coordinator))).await?`. This coordinator accepts only one task at a time and delegates at most once; only `reviewer` calls the model:

```rust
use std::sync::Arc;
use kuku::{Action, DelegationStatus, Harness, Turn};

#[derive(Debug)]
struct Coordinator;

impl Harness for Coordinator {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        if let Some(review) = turn.delegations()?.pop() {
            let Some(reply) = review.reply else {
                return Ok(Action::WaitFor(review.request.command_id));
            };
            return Ok(Action::Deliver(match reply.status {
                DelegationStatus::Completed => reply.text,
                other => format!("Review {other}. {}", reply.text),
            }));
        }
        let inputs = turn.inputs()?;
        let [task] = inputs.as_slice() else {
            return Ok(Action::Deliver("Send one task at a time.".into()));
        };
        Ok(Action::Delegate {
            to: "reviewer".into(),
            task: task.input.text.clone(),
            values: task.values.clone(),
        })
    }
}

async fn run(session: &Session) -> kuku::Result<InputOutcome> {
    let main = AgentConfig { tools: Some(vec!["delegate".into()]), ..Default::default() };
    let reviewer = AgentConfig { tools: Some(vec![]), ..Default::default() };
    session.create_agent("create-main", "main", main)?;
    session.create_agent("create-reviewer", "reviewer", reviewer)?;
    let input = Input::new("review", "main", "Review 10 / n in Rust when n is zero.");
    let receipt: Receipt = session.send(input)?;
    let outcome = session.wait_for_input(&receipt).await?;
    if matches!(outcome, InputOutcome::Waiting { .. }) {
        session.wait_for_agent("reviewer").await?;
        return session.wait_for_input(&receipt).await;
    }
    Ok(outcome)
}
```

- **Steering and wait strategy**: The coordinator checks for an existing delegation before dispatching. Users can [steer while waiting](../how-it-works/sessions.md#delegated-work), and this policy keeps waiting for the same review. The example uses the trusted local policy and a tool-free `reviewer`, so it can call `wait_for_agent` directly (up to 30 seconds) before rechecking the original receipt. If the host requires approval for delegation, handle [approval](#resume-an-approval) first.
- **External Harness reopen contract**: An Agent created with an external Harness must have one reattached on reopen. If `session.needs_harness("main")?` is `true`, the host can still inspect receipts and queued inputs, but cannot advance that Agent; close and reopen with `with_harness` for the same address. If a reply is already queued, call `session.advance("main")?` and track the original receipt. The journal persists the requirement and Turn facts; the host supplies the Rust implementation.

### Review an entire tool batch

To customize only how model tool proposals are reviewed, start from the first program, pass `options.with_harness("main", std::sync::Arc::new(ReadOnly))`, set `tools: Some(vec!["read_file".into(), "write_file".into()])`, and ask for a file review:

```rust
use kuku::{Action, BatchDecision, DefaultHarness, Harness, ProposedCall, Turn};

#[derive(Debug)]
struct ReadOnly;

impl Harness for ReadOnly {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        DefaultHarness.next(turn)
    }

    fn review(
        &self,
        _turn: &Turn<'_>,
        calls: &[ProposedCall<'_>],
    ) -> kuku::Result<BatchDecision> {
        Ok(if calls.iter().all(|call| call.read_only) {
            BatchDecision::Submit
        } else {
            BatchDecision::Decline("Review permits only read-only plans.".into())
        })
    }
}
```

- **Proposal view**: Each `ProposedCall` exposes `id`, `name`, `arguments`, and `read_only` (`false` for unknown tools). For a valid `call_tool`, `review` sees the unwrapped target tool name, inner arguments, and target read/write access under the original ID; the [journal](events.md#trace-a-tool-call) preserves the model's raw proposal.
- **Whole-batch decline and subsequent authorization**: A batch mixing reads and writes is **declined as a whole** before preparation, authorization, and dispatch, keeping each proposal's `blocked` result for inspection. An all-read batch proceeds to [per-action authorization](../how-it-works/permissions.md), where the host may still deny individual reads. The default `review` submits the batch. [Public Harness tests](../../../crates/kuku/tests/session_harness.rs)

## Resume an approval

When an input enters waiting, inspect pending requests with `session.pending_approvals()`. Each entry contains the prepared `request`, `kind` (`ApprovalKind::Tool` or `ApprovalKind::Script`), optional `job_id`, and `blocks_turn` (distinguishing automatically promoted Jobs that still block the current Turn from independent background Jobs).

Display `tool`, `arguments`, `workspace`, and `binding` (when present) to the approver, match the original Agent (`conversation`), `turn`, and exact chosen `id`, then submit the decision. Use a fresh command ID per decision and reuse it only to retry that exact reply:

```rust
async fn respond(
    session: &Session,
    input: &Receipt,
    decision_id: &str,
    request_id: &str,
    allow: bool,
) -> kuku::Result<InputOutcome> {
    session.reply_permission(decision_id, &input.agent, request_id, allow)?;
    session.wait_for_input(input).await
}
```

- **Scope**: The same flow applies to top-level pending approvals recovered after reopen. For [in-script operations](../how-it-works/permissions.md#run_js-and-background-jobs), inspect pending requests while the script or Job is running; a single Turn may ask for approval multiple times.
- **Lost-response recovery**: If no response arrives, check `reply_permission_receipt` first (replaying a saved decision returns only the original receipt without starting a worker). If execution did not resume automatically, verify [recovery and side effects](../how-it-works/permissions.md#recovery-and-side-effects) and call `advance` when safe to continue.

## Operations

The table below summarizes core public `Session` methods and their durability/concurrency contracts:

| Operation | Result |
|---|---|
| `Session::open(SessionOptions).await` | Acquire writer ownership and reconstruct facts without automatic activation |
| `SessionOptions::with_harness(address, harness)` / `session.needs_harness(address)` | Attach a Harness at open, or detect a missing required Harness |
| `Session::open_for_creation(options, &input, &config).await` | Claim an explicitly named Session for a first-send intent, or reopen that same claim after interrupted creation |
| `permission_mode()` / `set_permission_mode(mode)` | Read or switch the Session's `PermissionMode` (`SessionOptions::new` defaults to `PermissionMode::Full`) |
| `create_agent(command_id, address, AgentConfig)` | Durable idempotent creation receipt |
| `create_agent_with_title(command_id, address, config, title: Option<String>)` | Create an Agent with an optional conversation title |
| `rename_agent(command_id, address, title: &str)` | Change only the title and return a durable receipt without waking the Agent |
| `configure_agent(command_id, address, AgentConfig)` | Set Agent-local defaults that take effect at the next safe boundary |
| `send(Input)` / `advance(address)` | Durable delivery and explicit activation |
| `send_configured(Input, AgentConfig)` | Commit delivery and configuration together; requires nonempty `Input.correlation` identifying configuration intent, or returns `Error::InvalidArgument` |
| `agent(address)` / `agents()` | Read derived snapshots without consuming output |
| `agent_view(address)` | Return the selected Agent snapshot, queued inputs, and matching committed cursor |
| `agent_selection(address)` | Inspect effective model settings, capabilities, and final tool schemas without dispatch |
| `wait_for_agent(address).await` | Wait up to 30 seconds for the current execution and read its settled snapshot |
| `receipt(command_id)` / `input_receipt(&Input)` | Retrieve or verify an existing receipt without resuming work |
| `input_status(address, input_command_id)` | Check whether an input is queued, accepted, or withdrawn |
| `input_outcome(&receipt)` / `wait_for_input(&receipt).await` | [Follow an input](#follow-an-input) across waits and reopen |
| `withdraw_input(command_id, address, input_command_id)` | Withdraw a queued message or delegation and return its status; committed question replies and runtime results cannot be withdrawn |
| `replace_queued(...)` / `replace_queued_input(...)` | Replace queued input contents and return a new receipt |
| `advance_command(command_id, address)` | Idempotent explicit advancement |
| `compact_command(command_id, address)` / `restore_context_command(command_id, address)` | Manually trigger context compaction, or restore the pre-compaction context view |
| `reply_permission_receipt(...)` / `reply_question_receipt(...)` | Verify an existing reply receipt without resuming work |
| `events(after, limit)` / `events_before(before, limit)` | Bounded forward or backward pagination over committed events |
| `observe(after)` / `observe_agent(after, address)` | Resumable Session-wide or single-Agent event observation stream |
| `history_points(address, before, limit)` / `jump_history(command_id, address, target_event_id)` | List Turns and continue from a settled point while keeping current files |
| `read_output(output_id, &OutputRead)` | Read a byte range, or continue from the previous page's `next_offset` |
| `pending_approvals()` / `reply_permission(command_id, address, request_id, allow)` | Inspect pending approvals or reply to one prepared operation |
| `reply_question(command_id, address, request_id, text)` | Deliver an exact question reply as correlated input |
| `active_execution_groups()` | List Agent addresses in each delegation tree with a running worker; tasks queued behind unrelated work do not join that group |
| `advance_needs_capacity(address)` | Probe whether explicit advancement may start a worker; hint only, does not authorize an operation |
| `input_retry_needs_capacity(&receipt)` | After verifying the original input, check whether resending may wake the Agent; if `false`, the host can return the receipt directly |
| `pending_wakes()` | Find queued inputs eligible to wake an Agent (new user messages, question replies, matching delegation results, Job completions); returns at most one `Receipt` per Agent |
| `wake_input(&receipt)` | Recheck the queued delivery and activate its Agent; returns `false` if the receipt is stale or the Agent cannot run |
| `manage_memory(command_id, address, action).await` | Submit a `kuku::memory::MemoryAction` and return a durable receipt |
| `cancel(address).await` / `close().await` | Await owned cleanup and durable settlement |
| `cancel_execution(command_id, address, execution_id, requester).await` | Stop the specifically observed execution, await owned cleanup, and pause the queue |
| `interrupt_execution(command_id, address, execution_id, requester).await` | Interrupt the specifically observed execution and continue existing eligible queued inputs after successful cleanup without retrying the interrupted Turn |
| `Session::read_agents(events_path)` | Reconstruct recovery snapshots offline without runtime resources |
| `Session::read_view(events_path, address)` / `Session::read_receipt(events_path, command_id)` | Read the selected Agent view or command receipt from a closed Session |
| `kuku::list_sessions(kuku_home, workspace)` / `kuku::delete_session(kuku_home, workspace, session_id)` | List Session summaries under a data directory, or safely delete an inactive Session while holding the writer lock |

### Titles, tasks, and questions

- **Conversation title**: Read from `AgentSnapshot.title`; must be nonblank single-line text, at most 120 Unicode characters with no control characters, persisted across config changes and reopens. To verify a creation receipt after a rename, call `create_agent_receipt_with_title(command_id, address, &config, title.as_deref())` with the original config and title; retrying a committed command returns the original receipt without overwriting later renames.
- **Task fields**: `AgentSnapshot.assignment_task` previews the task summary until the current delegation ends; subsequent inputs may independently update `admitted_task` or `queued_task`. Control operations require the Agent address plus the matching request ID or execution ID.
- **Pending questions**: Read from `AgentSnapshot.questions` and check `required` to see [whether an answer is mandatory](../how-it-works/sessions.md#waiting-and-replies); reply with the original Agent and request ID. Required questions, optional questions, and queued submissions are counted independently per Agent, each capped at `RuntimeLimits.max_pending_inputs`.

### Wakes and concurrency control

- **Post-crash wake recovery**: A process may exit after a reply arrives but before the Agent resumes. On reopen, inspect `AgentView.pending_wakes` or `pending_wakes()`, reserve capacity, and call `wake_input(&receipt)`. This rechecks the receipt, wait state, and permissions; it will not start a stopped or interrupted Agent, bypass Job review, or double-deliver.
- **Explicit slot scheduling**: By default, Agent messages requesting a wake, matching delegation replies, and completed Jobs may automatically wake an eligible Agent. When the host manages concurrency slots (as the server does), set both `SessionOptions.message_activation` (Agent messages) and `SessionOptions.background_activation` (result notifications) to `Activation::Enqueue`, reserve a slot, then call `wake_input`.
- **Deferred wake handle**: When sending a message or replying to a question without reserving a new slot, use the handle returned by `session.with_deferred_input_wakes()`. Even if the recipient finishes its delegation just before delivery, the new work stays in `pending_wakes()` waiting for the host. Active Agents still pick up messages at the next Step; messages with `wake: false` remain queued until the Agent runs for another reason.

### Memory management

- **Write switch and read APIs**: When `SessionOptions.allow_memory_writes = true` (default `false`) and selected in its tools list, `main` can use [`update_memory`](tools.md#update_memory), still subject to permission mode, host authorization, and project policy. Read supplied documents, recent updates, and project mode from `AgentSnapshot.memory`. Read live on-disk state with `Session::read_memory_documents(data_dir, workspace, &agent)` and `kuku::memory::MemoryMode::for_workspace(data_dir, workspace)`.
- **User-directed management**: For `Edit` and `SetMode` via `manage_memory`, pass the workspace used to read the documents (`agent.config.workspace` from the snapshot, or the canonical Session workspace when unset). `Edit` also requires the document version; `Accept`, `Reject`, and `Undo` take the stable change ID. [Wire fields](server-api.md#memory-actions)

### Configuration, presets, and input semantics

- **Initialization, default permissions, and model resolution**: `SessionOptions::new(workspace, data_dir, config)` takes resolved config and optionally adds Prompt assets, limits, and a host `ToolAuthorizer`. **By default, `permission_mode` is `PermissionMode::Full` and `authorizer` is `TrustedLocal`** (to intercept writes or require command approval, explicitly set `PermissionMode::Ask` or `ReadOnly` before opening, or call `set_permission_mode` at runtime). Explicit model selection requires both `AgentConfig.connection` and `AgentConfig.model`; when neither is set, kuku falls back to the preset configuration, then the Session default (read via `Session::default_model()`).
- **Workspace pinning and preset snapshots**: `AgentConfig.workspace` is resolved to an absolute path when configured, so changing a symlink target later cannot redirect pending approvals. `AgentConfig` can also set a preset, reasoning effort, service tier, output tokens, instructions, working directory, and Skill options (`AgentConfig.tools` overrides preset tools). Preset instructions, model pair, and tools are resolved and frozen when creating or configuring the Agent; disk edits take effect only when the preset is reapplied. [Session lifecycle and receipts](../how-it-works/sessions.md)
- **Effective boundaries and tool view**: `AgentSnapshot.config` is the requested config, while `active_config` is the config actually used by running or waiting execution. Model and reasoning settings may take effect at the next unprepared model request; workspace, behavior, and tool settings take effect on the next Turn. `session.agent_selection(address)?.tools` returns `SelectedTool` entries: `deferred` means invoked via `call_tool` at top level, `scriptable` means callable inside `run_js`, and `input_schema` describes top-level arguments (inside scripts, inspect `tools.methods` or `tools.tool_search`).
- **Input source, timing, and cursors**: `Input::new` defaults to `InputSource::User`; `Input.source` may be set to `Host(name)`, `External(name)`, or `Agent(address)`. `Job`, `Delegation`, `Result`, and `QuestionReply` are reserved for the runtime. Hosts can create Agents separately, deliver with `Activation::Enqueue`, and advance on demand. [Input sources](events.md#input-sources) · [Delegated work](../how-it-works/sessions.md#delegated-work) `Input.timing` distinguishes `InputTiming::NextStep` (default) from `InputTiming::NextTurn`. `AgentSnapshot.execution_id` identifies the current execution; `Observation::Live` carries the source Agent, execution ID, Turn, and latest committed cursor when published—use `agent_view` to obtain the aligned cursor when starting observation.

### Image attachments

- **Storage and limits**: Call `Session::save_input_image(agent, bytes).await` to store a PNG or JPEG and add the returned reference to `Input.images`; the built-in transport accepts images when the selected route reports support in `AgentSelection.image_input`. The SDK validates content, caps each image at 1 MiB and 32 Mi pixels, and allows up to 4 images per input. Unsubmitted inputs can combine multiple saved images; newly staged attachments are retained for 1 minute before falling under standard output retention policy. When a request hits its byte limit, current attachments are prioritized and earlier image groups are included as space permits. Once queued attachments are admitted or withdrawn, the Agent may switch to a text-only route.
- **Directory hint**: When an image is known to come from a workspace subdirectory, call `image.with_source_dir("docs/screens")?` before submitting so applicable [project instructions](config.md#prompt-files-and-project-instructions) can be attached; omit for clipboard images. Switching workspaces invalidates the directory hint, while the SDK keeps using the saved image bytes.

### Retryable creation, offline reads, and history rewind

- **Claim verification**: When exposing retryable creation over a transport, `open_for_creation` verifies initial input, config, and optional Prompt directory against the persistent claim (the host still creates the Agent and submits input with stable command IDs); if the Session is already open, call `verify_creation(&input, &config, prompts_dir)`.
- **Offline queries and discovery**: `Session::read_agents` reconstructs offline state from the journal, mapping unterminated `Running` to `Interrupted` (even if another runtime is still active); use `agent`/`agents` on an open Session for live state. `SessionHistory::read_with_turns(events_path)` returns history visibility, Turn numbering, and committed cursor together, for use with `page_before` (bounded paging), `includes` (active-history check), and `rewind_page` (rewind paging). `Session::agents_with_cursor` and `Session::read_agents_with_cursor` return the roster and cursor together. `session_files` discovers journals; `SessionFile::workspace` returns the workspace without reading the journal; `SessionFile::read_summary()` reads a lightweight summary; `SessionFile::listing(&self, open: Option<&Session>)` reads title, status, and waiting Agents for pickers.
- **Message rewind and file restore**: `Session::rewind_message(command_id, address, event_id, expected_text)` returns a `Receipt` without modifying files; its async counterpart `rewind_message_command` allows omitting the original text and can pause active execution. `Session::jump_history` switches to a finished Turn while keeping current files. For a node in current history, call the associated function `Session::preview_file_rewind(events_path, workspace, address, target_event_id)` (no open Session required) to obtain relative paths, available line additions/removals, skipped paths, and a fingerprint; after user confirmation, pass that fingerprint as `file_restore: Option<&str>` to `Session::jump_history_with_file_restore(command_id, address, target_event_id, file_restore)` or async `Session::jump_history_command(...)` (stale plans are rejected before applying). File restore uses only directly verifiable records from built-in `write_file` and `edit_file`, excluding script and shell modifications. [Session behavior](../how-it-works/sessions.md#message-rewind)

## Host adapters

Inject a custom model transport via `SessionOptions.model_adapter` (`Arc<dyn ModelAdapter>`), and register extension tools by appending `Arc<dyn ToolAdapter>` to `SessionOptions.tools`. [External-caller tests](../../../crates/kuku/tests/adapter_runtime.rs) cover real file actions, host denials, retained output, and cancellation cleanup through the public SDK.

- **`ModelAdapter` contract**: Receives a frozen `ModelRequest` (connection, protocol, endpoint, model, native settings, correlation, and exact request body without auth headers) and returns a `ModelStream` of `ModelEvent` values. Config selection and `agent_selection` do not resolve environment credentials; the built-in HTTP transport resolves them only right before sending, while custom transports own authentication. The SDK preserves the same preparation barrier, request quota, model concurrency, response validation, usage accounting, and journal path. Dropping a pending future or returned stream must release underlying transport resources.
- **Privacy redaction**: Raw request URLs and serialized selections are private data; `Debug` output hides private endpoint paths and query parameters, while the transport still receives the full URL.
- **Stream end sequence**: Text-only responses send `StopReason { reason: ModelStopReason::EndTurn }`, then `StreamEnd`. Tool requests must close every call before sending `StopReason { reason: ModelStopReason::ToolUse }`. Usage events may follow the stop reason; send `StreamEnd` last and close the stream. Early disconnects leave responses incomplete without executing proposed actions. Compaction requests must return nonempty text ending in `EndTurn`.
- **Tool call ID uniqueness**: Tool call IDs must be globally unique across all model steps within a single Agent Turn (including after recovery); separate Agents or Turns may reuse IDs.

### Register a tool

In the [first program](#first-request), run `cargo add serde_json` and add the following adapter at module scope:

```rust
use kuku::{AdapterFuture, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec};
use kuku::permission::ToolAuthorization;

#[derive(Debug)]
struct AppVersion;

impl ToolAdapter for AppVersion {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            "app_version", "Read the host application version",
            serde_json::json!({"type":"object","additionalProperties":false}),
            ToolAccess::Read,
        ).deferred(true).scriptable(true)
    }

    fn execute(&self, _: ToolAuthorization, _: ToolCancellation) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async { Ok(ToolOutput::success(env!("CARGO_PKG_VERSION"))) })
    }
}
```

Make `options` mutable, add `options.tools.push(std::sync::Arc::new(AppVersion));` before `Session::open`, set `tools: Some(vec!["app_version".into(), "run_js".into()])` in `run`, and ask “What version of the host application is running?”

- **Discovery and script toggles**: `deferred(true)` lets the model fetch the schema and call the tool on demand without JavaScript (names containing `.` or exceeding 64 bytes always require deferred discovery). `scriptable(true)` allows Agents with `run_js` enabled to call it from scripts. `ToolSpec::new` defaults both to `false`. When explicitly selecting the target tool by exact name, enabling either option automatically adds `tool_search`, and enabling deferred discovery also adds `call_tool` (do not add them manually to `AgentConfig.tools`); the default tool set already includes both. Inspect `session.agent_selection("main")?.tools` for the full selection including deferred definitions. [Model calls and script syntax](tools.md#find-and-call-a-tool)
- **Definition stability and validation boundary**: Keep `definition()` local and stable; kuku revalidates it before execution. Kuku checks object arguments and common constraints (up to 32 nesting levels and 65,536 checks); references, regex patterns, composite schemas, and business rules are validated by the adapter.
- **Concurrency and cancellation**: Declare `ToolAccess` accurately—top-level `ToolAccess::Read` calls can run concurrently, while `Write` and `Execute` serialize with workspace mutations. Long-running operations must listen to `cancellation.cancelled()` and finish cleanup before returning; if cleanup fails, set `ToolOutput.cleanup_incomplete`, and if the outcome cannot be confirmed, also set `ToolOutput.outcome_unknown`.
- **Registration limits and reserved names**: Up to 128 adapters per Session and up to 128 names in an explicit selection. Names are case-sensitive. Ordinary host tool names use 1–128 ASCII letters, digits, `_`, `-`, or `.`; duplicates, built-in names, the `mcp__` prefix, and these reserved names are rejected:

```text
tool_search call_tool methods create_output append_output finish_output
__proto__ then constructor prototype
```

- **Size limits**: Descriptions are capped at 16 KiB and JSON schemas at 64 KiB. `ToolSpec.max_result_bytes` defaults to 16 KiB (range 1–64 KiB); the smaller of this and `max_preview_bytes` limits the initial preview. Larger structured results are stored in retained output, which the Agent can read sequentially by reference when `read_output` is selected.

### Connect an MCP stdio server

Use a [trusted local server](../how-it-works/permissions.md#mcp-servers) supporting MCP tools over stdio. During initialization kuku requests `2025-11-25` and also accepts `2025-06-18` if the server selects it. Other protocol versions fail discovery.

To try the repository's [offline test server](../../../crates/kuku/tests/mcp_stdio/server.py), install Python 3, replace the checkout path below, and insert the snippet before `Session::open` (with `options` declared mutable):

```rust
let script = "/path/to/kuku/crates/kuku/tests/mcp_stdio/server.py";
let python = if cfg!(windows) { "python" } else { "python3" };
let server = kuku::mcp::StdioServer::new(
    "repo", "team-a", python, ["-I", "-u", script, "normal", "demo"], &options.workspace,
).env("MCP_FIXTURE", "test-env-secret");
options.mcp_servers.push(server.connect().await?);
```

Set `tools: Some(vec!["mcp__repo__Second.echo".into()])` in `run` and ask “Please call Second.echo with operation set to structured.” The [test fixture](../../../crates/kuku/tests/mcp_stdio.rs) requires that exact environment variable value and writes marker files in the working directory. When connecting your own server, replace the key, account label, executable, arguments, and environment variables, and call `tools()` for exact tool names; all discovered tools default to deferred and scriptable (also add `run_js` to call them from scripts).

- **Process and environment**: `connect().await` launches the process and fetches its tool catalog; the working directory must match the Agent workspace. The child inherits only `PATH`, `HOME`, `USERPROFILE`, `SYSTEMROOT`, `TEMP`, `TMP`, `TMPDIR`, and `LANG` when set; pass all other variables explicitly with `.env(key, value)`.
- **Serial execution and timeout**: Calls execute serially on a single connection. Discovery allows up to 64 pages and 128 tools, with a 1 MiB limit per message; invalid, duplicate, or incomplete catalogs fail discovery. `.timeout(duration)` bounds both the entire discovery phase and each individual call (including queue time), defaulting to 30 seconds (must be > 0 and ≤ 1 day); cleanup gets a separate grace period.
- **Output mapping**: Text blocks populate `ToolOutput.content`, object-valued `structuredContent` populates `ToolOutput.data`, and non-text blocks are marked omitted. Tool errors and JSON-RPC errors both return error status.
- **Dynamic refresh (`tools.listChanged`)**: When the server advertises this capability, receiving `notifications/tools/list_changed` re-fetches the full catalog on the same connection (further notifications during discovery restart it within the same page and time limits). A Turn waiting for approval keeps its original catalog, checking live definitions before dispatch. If a refresh would push total registered Session tools past 128, all tools from that server are disabled together without affecting other servers or host tools. Executed calls are never replayed; after reopen, only tools unchanged in the current Turn may be called, while new or revised tools take effect on the next Turn.
- **Close and reconnect**: Dropping the last server handle closes the connection. After a disconnect, failed refresh, or interrupted in-flight call, the host must explicitly reconnect or supply updated launch configuration on reopen.
- **Custom transport binding**: `spec.mcp(server, tool, scope)` sets the public name to `mcp__<server>__<tool>`, records `kuku::McpBinding`, and enables deferred and scriptable options while the adapter still executes calls. `server` allows 1–64 ASCII letters, digits, `-`, or `_` (no `__` or trailing `_`); `tool` allows 1–128 of those characters plus `.`; distinct accounts exposing the same tool name must use distinct `server` keys; [account scope](../how-it-works/permissions.md#mcp-servers) must be nonblank, ≤ 256 bytes, and free of control characters.

## Workspace execution

Models invoke [`run_command` or `run_js`](tools.md#run-a-native-program) via selected tools; the host reads structured facts from the `structured` field of `kuku::event::EventPayload::ToolResult` through `Session::events` or `Session::observe`.

- **Command execution decoding**: Decode with `kuku::execution::CommandExecutionFacts::from_structured`. `invocation` records `program` and the literal `args` array (including when invoking an interpreter); `started`, `termination`, `exit_code`, and `signal` describe the host-observed process outcome; `capture_complete`, `cleanup_incomplete`, and `output_ref` describe evidence retention and cleanup; `reported_tests` records test counts observed in output. Trusted hosts can paginate via `Session::read_output` with `output_ref.id` and read raw bytes with `OutputSegment::as_bytes()`; file side effects of arbitrary external programs may remain unknown.
- **Stop attribution and Session Jobs**: For execution stops or Job cancellation, pass `StopRequester::User` for user actions and `StopRequester::Host` for automation; results are recorded in `JobResult.stop_source` (an operation may still succeed if it finishes right as the stop arrives). When a [Session Job](tools.md#session-jobs) is returned, use `Session::jobs(agent: Option<&str>, before: Option<u64>) -> Result<JobPage>` to paginate recent and running Jobs, `Session::job(agent, job_id)` to inspect one (offline counterparts: `Session::read_jobs` / `Session::read_job`), `Session::wait_job(agent, job_id).await` to await terminal state, and `Session::cancel_job(agent, job_id, requester).await` to cancel and await cleanup. States are `running`, `completed`, `failed`, `timed_out`, `cancelled`, and `interrupted`; terminal `JobSnapshot.result` contains the structured outcome, and once capture completes, bytes can be read via `output_id` and `output_ref` using the same reader.
- **Timeout and memory limits**: `RuntimeLimits.job_admission_timeout_ms` bounds startup waiting for a process or script worker (default 30 seconds); `RuntimeLimits.job_foreground_wait_ms` measures the foreground observation window from admission (default `10,000 ms`); top-level calls default to a 300-second total deadline (including admission), with requested timeouts capped by `RuntimeLimits.max_job_seconds` (default 3600); `RuntimeLimits.max_command_seconds` optionally bounds each individual process (including nested script commands). `RuntimeLimits.max_command_memory_bytes` (default `None`) sets an OS memory cap for direct commands and commands launched by `run_js`: Unix limits address space (inherited by descendants), Windows limits committed memory on the existing process Job Object, and command results record the requested cap in `memory_limit_bytes`.
- **Script result decoding (`run_js`)**: Results have `kind: "workspace_script_result"`, decoded with `kuku::WorkspaceScriptFacts::from_structured`, containing inline return `value` (`null` when full JSON is retained separately and located by `output_ref`) and observed host `actions` (each with ID, tool, status, summary, truncation, and bounded result; `unknown` means final outcome could not be confirmed). Script-level `timed_out`, `cleanup_incomplete`, and `not_dispatched` help reconcile partial work, including after failure. See [script methods](tools.md#javascript-tool-composition).
- **Nested actions and file mutation facts**: Decode [nested dispatch and outcome records](events.md#trace-a-tool-call) with `kuku::execution::WorkspaceActionReceipt::from_event`. In action lists, `kuku::WorkspaceScriptOperation::External(name)` corresponds to host/MCP calls and `ToolSearch` to discovery; get the exact tool name from `action.tool.tool_name()`, while the display label `action.tool.name()` groups all external calls under `external`. `kuku::execution::FileMutationFacts` describes writes, exact edits, or deletions (path, available before/after hashes, byte counts, `commit_state`); `published_unconfirmed` means the change occurred but final persistence was not confirmed—inspect the file before retrying.
- **Script quotas and shared execution host**: `RuntimeLimits.workspace_script` bounds each invocation's memory, JavaScript execution time, host requests, operation queue, and result size (awaiting host actions does not consume JS execution time). To share capacity across Sessions, pass clones of a single `WorkspaceExecutionHost` to `SessionOptions.workspace_host`. The process default allows 2 script workers and 8 concurrent workspace operations; commands, file I/O, and retained output reads each have independent pools shared by direct tools and script host actions. `WorkspaceExecutionHost::metrics` reports active, peak, and total started workers without spawning a worker.

## Named values

When reopening with a lower input limit, retrying with the same command ID and payload still returns the original receipt; if queued work exceeds the limit, `advance` reports the blocked input, which can be replaced, withdrawn, or reopened with a higher limit.

Keep instructions in `Input.text` (direct inputs exceeding `RuntimeLimits.max_input_bytes` fail). For large files, pass an authorized, readable `std::fs::File` to `Session::save_named_file`, then send by reference. In the first program, configure `main` with `tools: Some(vec!["read_output".into()])` and replace the greeting submission:

```rust
let file = std::fs::File::open("build.log")?;
let saved = session.save_named_file("main", "build_log", file, false).await?;
let input = Input::new("inspect-log", "main", "Find the first error in the attached log.");
let receipt = session.send_with_values(input, &[saved.reference])?;
```

- **File snapshot rules**: `save_named_file` ignores the handle's current offset and streams a regular file from byte 0; keep the file stable until it returns. The snapshot plus framing must fit both `max_output_bytes` and remaining `max_retained_output_bytes`; read or reservation failure leaves the existing binding unchanged. The Agent receives only the reference—never the original path or inline contents.
- **In-memory and reuse sources**: For large pastes, call `session.save_named_value("main", "paste", kuku::NamedValueSource::Text(text), false).await?` and send the `reference`; `Json`, `Bytes`, and `Output(id)` (binding an existing capture without copying) are also supported. Pass `true` as the last argument to overwrite an existing binding. [Naming and sharing](tools.md#named-session-values)
- **Attachment and verification**: Attach up to 8 distinct, whole `OutputReference` values per input. For `InputSource::Agent(address)` kuku checks sender access, otherwise recipient access; recipients access by ID, and replacing the binding later does not affect delivered content. Commit configuration alongside values with `send_configured_with_values(input, config, &values)` (requires nonempty correlation); verify retries with `input_receipt_with_values(&input, &values)`.
- **Metadata and payload reads**: Read metadata via `named_value`, `named_values`, or offline `Session::read_named_values(events_path, agent)`. Read bytes via `read_agent_output(agent, output_id, &OutputRead)` or offline `Session::read_saved_agent_output`. [What survives a journal-only restore](events.md#input-sources)
- **Atomic edit and resend**: `Session::send_edited(input, values, event_id)` rewinds to a visible user message and submits the replacement in one durable operation; retrying with the same command ID, replacement, and original event returns the original receipt.

## Limits and accounting

Registered `ToolAdapter` calls share host operation capacity and may override `ToolAdapter::execute_with_limits` to read `RuntimeLimits` in their own executor. The SDK enforces retained-output quotas on returned content and streams large structured values into captures; internal allocations and processes in that executor remain owned by the adapter.

`RuntimeLimits.workspace_io` configures file budgets for direct tools and `run_js` host actions (each operation gets its own budget); pass clones of `WorkspaceExecutionHost` to share worker and operation capacity across Sessions (capacity is configured independently of Session or Agent count). Approval waits do not count toward I/O deadlines; file operations and retained output reads each have pools independent of command capacity.

| Workspace I/O limit (`WorkspaceIoLimits`) | Default | Applies to |
| --- | ---: | --- |
| `queue_timeout_ms` | 30,000 | Queue wait cap for direct and scripted file operations to acquire capacity and a worker (ms) |
| `file_timeout_ms` | 30,000 | Cooperative cancellation deadline once a file operation starts (ms); worker must still confirm result after timeout |
| `output_timeout_ms` | 10,000 | Total deadline for retained output reads and searches including queue time (ms) |
| `scan_bytes` | 2 GiB | Source bytes read by one search or file scan |
| `scan_entries` | 1,000,000 | Entries examined by one workspace scan or Session journal query |
| `scan_timeout_ms` | 30,000 | Elapsed time cap for traversal, search, and Session journal queries (checked at read and directory-entry boundaries); set `None` for host-managed deadlines |
| `search_path_bytes` | 64 MiB | Candidate path bytes buffered for sorting one search |
| `search_line_bytes` | 1 MiB | Source bytes buffered for one search line |
| `text_bytes` | 8 MiB | Source and replacement text of one edit, or full write payload |
| `context_file_bytes` | 256 KiB | Single Memory or project instruction file |

- **Default runtime limits**: 64 Agents, 128 pending inputs per Agent, 65,536 input bytes, 4 simultaneous model streams, 8 simultaneous tool calls per Agent Step, 8 MiB per retained output, 8 KiB first preview (minimum 1 KiB to preserve complete references and flags), and 128 transient observations. Set `RuntimeLimits::max_request_bytes` when transport-level size capping is needed.
- **Direct-read and batch-evidence budgets**: `RuntimeLimits.max_read_file_bytes` (default `32 KiB`) independently controls the byte budget for [direct model-facing file reads](tools.md#files-and-skills) (`max_preview_bytes` still governs search pages and retained-output previews). `RuntimeLimits.max_batch_evidence_bytes` sets a shared UTF-8 text budget for new tool results, Job deliveries, and delegation replies entering context together (default 64 KiB, range 1 KiB–16 MiB): receipts and references are reserved first, then preview space is allocated independently of completion order; required information may exceed the target, while explicit user instructions stay intact; the [admitted view](events.md#counting-large-tool-results) stays fixed across retries and reopens; request-level limits still apply.
- **Request count and output tokens**: `RuntimeLimits.max_requests_per_open` (across all Agent Turns, reset on reopen) and `RuntimeLimits.max_output_tokens_per_request` (host-wide response ceiling) both default to `None`. Explicit Agent output settings override model config, and the host ceiling applies to every Agent. `ModelConfig.max_output_tokens`, `AgentSelection.max_output_tokens`, and `ModelSelection.max_output_tokens` are all `Option<u32>`; when the effective value is absent and the protocol permits it, the provider default is used; the preparation record preserves the value adopted. `session_task --max-output-tokens N` sets both the host ceiling and the main Agent setting. [Model settings](config.md#model-settings)
- **Transient provider retries**: `RuntimeLimits.retry_transient_provider_errors` defaults to `true`. Up to 6 total attempts (5 retries), sharing a 2/4/8/16/32-second exponential backoff plus 0–25% jitter across retryable failures; a valid `Retry-After` ≤ 30 seconds can extend the wait (missing, invalid, or > 30s hints do not disable retries; hints over 30s are ignored). Explicit auth, permission, quota, context, request, and invalid-response errors are terminal. Only errors before the first stream content are retryable; failures after output starts end the attempt to avoid duplicate side effects. Each retry reuses the prepared request and counts toward the request budget only when actually dispatched; set `false` or pass `session_task --no-provider-retry` to disable (`limits.automatic_retries` reports 5 or 0).
- **Malformed tool-argument regeneration**: When provider retries are enabled and a complete tool-call response contains invalid JSON arguments, the Session discards the batch before dispatch and regenerates against admitted context. Up to 5 regenerations per Step (counted across reopens); each admitted tool batch starts a new Step, and each regeneration counts against the model request budget. The journal logs only the failure category, tool-call index, registered tool name when available, and Step attempt count—never the rejected argument text.
- **Journal and retained-output quotas**: Single journal records are capped at 1 MiB; pages cap at 256 records and stop at a 1 MiB target (one-record overrun stays under 2 MiB); single output reads cap at 80,000 bytes. The retained-output quota includes capture framing and metadata; hitting the cap drains pipes and marks the result incomplete. Defaults per Session are 128 MiB of retained data and 64 named bindings; unreferenced ordinary outputs become eligible for reclamation after 24 hours. Tune via `max_retained_output_bytes`, `max_named_values`, and `output_retention_secs` on `RuntimeLimits`.
- **Usage accounting and cleanup failure**: `UsageTotals` preserves missing counts as `None`, and `unreported_requests` flags incomplete input/output reporting; input totals include cached input (cache counters are subsets), and raw optional provider reports are stored separately. Known incomplete cleanup causes `cancel` or `close` to fail.

## Calling program

```bash
cargo run -p kuku --example session_task -- \
  --workspace /path/to/work --prompt-file /path/to/task.txt \
  --config /path/to/config.toml --data-dir /path/to/session-data \
  --connection work --model your-model-id \
  --output /path/to/result.json
```

- **Reopen and idempotent recovery**: Pass `--session-id` to reopen. Repeat the same `--command-id`, Agent, and prompt to retrieve a lost `receipt` and `input_outcome` without advancing other queued work. `input_outcome` reports the status, first admitting Turn, and available output/error; the `agent` snapshot may reflect a later Turn. Use a new command ID for new tasks.
- **Exit code**: Exits 0 with `runtime_completed: true` only when the input completed, stayed within its deadline, and cleanup succeeded; waiting, queued, stopped, interrupted, or withdrawn inputs exit nonzero. Benchmarks still require an independent judge.
- **Result fields and options**: Output includes durable model/tool/Turn counts, journal path and cursor, provider settings and reports, limits, duration, and cleanup status. `--max-requests N` caps total attempts for this open (`max_requests` reports `null` when omitted); `--max-agents` caps retained Agents; `--max-context-tokens` caps the configured context window in tokens; `--max-request-bytes` independently caps serialized request bytes (inheriting the SDK default when omitted).

## Controlled discussion and timer

[`session_orchestrate.rs`](../../../crates/kuku/examples/session_orchestrate.rs) demonstrates orchestrating two independent Agents in one Session across three fixed rounds: writer drafts → reviewer critiques selected results → close, reopen, and await a host timer before writer continues. The reviewer receives only its own instructions and the selected result; the writer keeps full history across reopen.

Supply the task, review instructions, and continuation instructions via three text files (e.g., asking the writer to fix a small program and run tests, the reviewer to inspect shared files, and the writer to apply review feedback and verify), using named connections with environment-variable credential references from your [config](config.md):

```bash
cargo run -p kuku --example session_orchestrate -- \
  --workspace /path/to/work --config /path/to/config.toml \
  --prompt-file /path/to/draft.txt \
  --review-prompt-file /path/to/review.txt \
  --continue-prompt-file /path/to/continue.txt \
  --writer-connection direct --writer-model writer-model-id \
  --reviewer-connection openrouter-openai-responses --reviewer-model reviewer-model-id \
  --max-requests 16 --timer-ms 250 \
  --max-output-tokens 32768 --max-context-tokens 131072 \
  --data-dir /path/to/session-data --output /path/to/result.json
```

- **Delivery and quota boundaries**: The first two inputs use `Activation::Enqueue` with explicit advance; the timer event is delivered as correlated `InputSource::External("timer")`. Every delivery uses a stable command ID and verifies identical retry receipts. The example holds two fixed Agents, disables model-created Agents and Skills, explicitly disables automatic provider retries (`retry_transient_provider_errors = false`), and applies separate request caps to each open (reopening renews the quota); default output and context limits are 32,768 and 131,072 tokens, and `--max-request-bytes` caps request byte size.
- **Timer, observation, and completion**: The host owns the timer lifetime and starts it after reopen; the Session persists the delivered input. Observers drain after execution settles, so subscription consumption does not drive work. JSON results preserve per-round receipts and snapshots, provider and tool facts, bounded retained command output, dormant request counters, and close/reopen evidence. `runtime_completed` requires all three rounds to settle idle with no pending inputs and a successful durable close (verify task artifacts separately; waiting Agents count as incomplete).
