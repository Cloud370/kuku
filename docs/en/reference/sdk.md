# SDK

Open a `kuku::Session`, send an `Input` and follow its `Receipt`. Use the built-in Agent loop or supply a `Harness` per Agent to [delegate without calling a model](#delegate-without-calling-a-model) or [review an entire tool batch](#review-an-entire-tool-batch). Both use the same Session operations as the [product server](server-api.md).

Use [ACP](acp.md) to connect an editor or call a separate Agent process from Rust.

## First request

With Rust and Cargo installed, create a project and add the SDK from the checkout that matches this guide. Replace `/path/to/kuku` with your checkout path.

```bash
cargo new kuku-first-request
cd kuku-first-request
cargo add --path /path/to/kuku/crates/kuku
cargo add tokio --features macros,rt-multi-thread
```

Save the [minimal one-model config](config.md#minimal-config) as `config.toml` in the new project directory. Supply your connection URL and model ID, and export the key referenced by that file. Put this program in `src/main.rs`.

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

Run `cargo run`. This Agent uses the Session's default model with no tools. It needs no event subscriber. For in-memory configuration pass `kuku::config::Config` to `SessionOptions::new`, using `ModelRef::new(connection, model)` for the default and the keys in `Config.models`. Set credentials in `Config.providers`. [Command-line embedding example](../../../crates/kuku/examples/session_task.rs)

## Follow an input

Set `Input.channel` to a short source label such as `kuku TUI`. Leave it unset if unknown. The label identifies where the user sent this message. It grants no permissions. Use `SessionOptions.host_guidance` for a short, trusted description of how the host handles replies during this open (up to 4096 bytes). Later opens can replace it or clear it with `None`. Both fields can reach the model and the Session log. Keep secrets out.

Keep the Session ID (`session.id().to_owned()`) and the input's `command_id`. To reconnect, set `options.session_id = Some(session_id)`, reopen with the same data directory and retrieve the original receipt with `session.receipt(command_id)?`. Use `input_receipt(&input)` to verify the payload too. A receipt contains `command_id`, `agent` and the commit cursor `event_id`.

`input_outcome(&receipt)?` reads the current state of that delivery. `wait_for_input(&receipt).await?` waits through `Queued` and `Accepted { turn }` until one of these outcomes or Session close. Closing returns the last known state. Neither call activates queued work. Dropping the future stops only the wait.

| `InputOutcome` | What the caller knows |
|---|---|
| `Withdrawn` | The queued input was withdrawn or replaced. |
| `Waiting { turn }` | The Turn is open. Check for a [question](../how-it-works/sessions.md#waiting-and-replies), [delegation](../how-it-works/sessions.md#delegated-work) or [pending approval](#resume-an-approval). |
| `Completed { turn, output }` | The Turn committed its answer. `output` is optional. |
| `Stopped { turn }` | The Turn was stopped. |
| `Interrupted { turn, error }` | The Turn failed or lost its execution. The error may be absent. |

For a Turn already in `Waiting`, `wait_for_input` returns immediately. Handle the request or await new evidence before calling again. Keep the input receipt. A creation or approval receipt is rejected.

A host that handles one conversation can call `session.foreground_wait("main")?` after a wait or a queued delivery. Handle the returned `ForegroundWait` once, then check again after a reply or new evidence. It follows only the active assignment and its matching delegations. `ForegroundWait::Permission` carries a boxed `PendingApproval` for a direct tool or a foreground script. Independent background Jobs stay outside this wait. `Blocked` means work needs attention before it can proceed. For example, after a crash, check whether a delegated Agent needs to resume before waiting for its next event. `None` means there is no decision to present right now.

The receipt follows the first Turn to admit the input. Several deliveries can share its outcome. A later successful Turn cannot replace an earlier interruption. [Receipt tests](../../../crates/kuku/tests/session_receipts.rs)

If you retry an interrupted Turn, the first Harness decision sees the inputs and replies already admitted together. It can use the review it received without asking the reviewer to do the work again. Newly queued messages keep their own delivery timing.

## Choose the next action

Implement `Harness` on a type that implements `Debug + Send + Sync`. Its `next(&self, turn: &Turn<'_>)` method returns `kuku::Result<Action>`. Keep callbacks short and free of side effects. They run outside the Session lock and can be entered again after a wait.

A borrowed `Turn` gives you the Agent address (`agent`), Turn ID (`id`) and an optional draft answer (`candidate`). Choose the evidence your policy needs.

- `turn.inputs()?` returns one `InputWithValues` per admitted input, in order. Read the message from `input` and the attached output references from `values`.
- `turn.first_pending_delegation()?` returns the oldest outstanding receipt without copying reply text.
- `turn.delegations()?` lists tasks in dispatch order. The request receipt identifies the recipient and the request. Once the reply is admitted, `reply` holds its status, text and retained output references.
- `turn.last_batch()?` lists the latest complete tool batch in proposal order. Check a call’s `status` or read its full journal result with `call.result()?`.
- `turn.events()?` reads the committed events for this Turn. Use this for detailed inspection. It fails if the journal span since admission exceeds 16 MiB, including other Agents’ work.

| Action | Request to the runtime |
|---|---|
| `Action::Model` | Prepare one model Step with eligible input. |
| `Action::Delegate { to, task, values }` | Assign work to an existing Agent and share selected output references. The `delegate` tool checks access. |
| `Action::WaitFor(request)` | Admit a ready result or wait for that outstanding delegation. |
| `Action::Deliver(text)` | Offer an answer for settlement, subject to required user decisions. |

### Delegate without calling a model

In the first program, replace `run` with the following code and change the open call to `Session::open(options.with_harness("main", Arc::new(Coordinator))).await?`. The coordinator accepts one task and makes at most one assignment. Only `reviewer` uses a model.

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

The coordinator checks for an existing request before assigning work. A user can [steer while it waits](../how-it-works/sessions.md#delegated-work). This policy keeps waiting for the same review. The example uses the trusted local policy and a single tool-free reviewer, so it can wait for that worker (up to 30 seconds) before checking the original receipt again. With a host that defers delegation, handle [approval](#resume-an-approval) before waiting for the reviewer.

An Agent created with an external Harness requires one on reopen. If `session.needs_harness("main")?` is true, the host can inspect receipts and pending inputs, but cannot advance that Agent. Close and reopen with `with_harness` for the same address. If the reply is already queued, call `session.advance("main")?` and follow the original receipt. The journal retains the requirement and Turn facts. The host supplies the Rust implementation.

### Review an entire tool batch

To change only the treatment of model proposals, start from the first program. Pass `options.with_harness("main", std::sync::Arc::new(ReadOnly))` to `Session::open`. Set `tools: Some(vec!["read_file".into(), "write_file".into()])` and ask for a file review.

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

Each `ProposedCall` exposes `id`, `name`, `arguments` and `read_only` (false for unknown tools). For a valid `call_tool`, review sees the target name, inner arguments and target access under the original ID. The [journal](events.md#trace-a-tool-call) preserves the model’s proposal.

For a read followed by a write, the example declines **both** before preparation, authorization or dispatch. Each proposal remains inspectable with its own `blocked` result. An all-read batch proceeds to [per-action authorization](../how-it-works/permissions.md), where the host can still deny a read. The default `review` submits the batch. [Public Harness tests](../../../crates/kuku/tests/session_harness.rs)

## Resume an approval

For a waiting input, inspect `session.pending_approvals()`. Each entry includes the prepared `request`, its `kind` (`ApprovalKind::Tool` or `ApprovalKind::Script`), an optional `job_id` and `blocks_turn`. An automatically promoted Job can still block its Turn. Use `blocks_turn` to distinguish it from independent background work. Match the original Agent (`conversation`), `turn` and the exact `id` chosen by the reviewer. Show `tool`, `arguments`, `workspace` and any `binding` before requesting the decision. Pass a fresh command ID for each decision and reuse it only to retry that same reply.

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

This works for a top-level request restored after reopening. For [actions inside a script](../how-it-works/permissions.md#run_js-and-background-jobs), check pending requests while the script or Job is running. The same Turn can ask more than once.

If the response was lost, check `reply_permission_receipt` first. Repeating a saved decision returns its receipt without starting a worker. If execution never resumed, check [recovery and side effects](../how-it-works/permissions.md#recovery-and-side-effects) and call `advance` when the Agent can continue.

## Operations

| Operation | Result |
|---|---|
| `Session::open(SessionOptions).await` | Acquire writer ownership and reconstruct facts without automatic activation |
| `SessionOptions::with_harness(address, harness)` / `session.needs_harness(address)` | Supply a Harness at open or detect a missing one |
| `Session::open_for_creation(options, &input, &config).await` | Claim an explicitly named Session for a first-send intent, or reopen that same claim after interrupted creation |
| `create_agent(command_id, address, AgentConfig)` | Durable idempotent creation receipt |
| `create_agent_with_title(command_id, address, config, title: Option<String>)` | Create an Agent with an optional conversation title |
| `rename_agent(command_id, address, title: &str)` | Change only the title and return a durable receipt without waking the Agent |
| `configure_agent(command_id, address, AgentConfig)` | Agent-local defaults for the next safe boundary |
| `send(Input)` / `advance(address)` | Durable delivery and explicit activation |
| `send_configured(Input, AgentConfig)` | Commit delivery and configuration together with a correlation that identifies the configuration intent |
| `agent(address)` / `agents()` | Read derived snapshots without consuming output |
| `agent_view(address)` | Selected Agent snapshot, queued inputs and a matching committed cursor |
| `agent_selection(address)` | Inspect effective model settings, capabilities and final tool schemas without dispatch |
| `wait_for_agent(address).await` | Wait up to 30 seconds for an Agent's current execution and read its settled snapshot |
| `receipt(command_id)` / `input_receipt(&Input)` | Retrieve or verify an earlier acknowledgement without resuming work |
| `input_status(address, input_command_id)` | Check whether an input is queued, accepted or withdrawn |
| `input_outcome(&receipt)` / `wait_for_input(&receipt).await` | [Follow an input](#follow-an-input) across waits and reopen |
| `withdraw_input(command_id, address, input_command_id)` | Withdraw a queued message or delegation and return its status. Committed question replies and runtime results cannot be withdrawn |
| `advance_command(command_id, address)` | Idempotent explicit advancement |
| `reply_permission_receipt(...)` / `reply_question_receipt(...)` | Verify an earlier reply acknowledgement without resuming work |
| `events(after, limit)` / `observe(after)` | Bounded pages and reconnectable observation |
| `history_points(address, before, limit)` / `jump_history(command_id, address, target_event_id)` | List Turns and continue an Agent from a settled point, keeping the current files |
| `read_output(output_id, &OutputRead)` | Read a byte range or continue at the previous page’s `next_offset` |
| `pending_approvals()` / `reply_permission(command_id, address, request_id, allow)` | Inspect pending approvals or reply to one prepared action |
| `reply_question(command_id, address, request_id, text)` | Exact question reply delivered as correlated input |
| `active_execution_groups()` | Read the Agent addresses in each delegation tree with a running worker. A task queued behind unrelated work does not join that work’s group. |
| `advance_needs_capacity(address)` | Check whether explicit advancement may start a worker. This hint does not authorize an operation. |
| `input_retry_needs_capacity(&receipt)` | After verifying the original input, check whether resending it may wake the Agent. If `false`, the Host can return the receipt directly. |
| `pending_wakes()` | Find queued inputs that can wake an Agent, including new user messages, question replies, matching delegation results and Job completions. Returns at most one `Receipt` per Agent. |
| `wake_input(&receipt)` | Recheck the queued delivery and activate its Agent. Returns `false` if the receipt is stale or the Agent cannot run |
| `manage_memory(command_id, address, action).await` | Submit a `kuku::memory::MemoryAction` and receive a durable receipt |
| `cancel(address).await` / `close().await` | Await owned cleanup and durable settlement |
| `cancel_execution(command_id, address, execution_id, requester).await` | Stop the particular observed execution, await owned cleanup, and pause its queue |
| `interrupt_execution(command_id, address, execution_id, requester).await` | Interrupt the observed execution, then continue existing eligible queued inputs after successful cleanup; do not retry the interrupted Turn |
| `Session::read_agents(events_path)` | Offline recovery snapshots without runtime resources |
| `Session::read_view(events_path, address)` / `Session::read_receipt(events_path, command_id)` | Read the selected Agent view or command receipt from a closed Session |

Read the conversation title from `AgentSnapshot.title`. Supply a nonblank single line of at most 120 Unicode characters without control characters. The title belongs to the Agent and survives configuration changes and reopens. To verify a creation receipt after a rename, call `create_agent_receipt_with_title(command_id, address, &config, title.as_deref())` with the original configuration and title. Retrying a committed command returns its receipt and leaves later renames intact.

`AgentSnapshot.assignment_task` previews the active delegation until it ends. Later inputs can change `admitted_task` or `queued_task` independently. Use the address and the matching request or execution ID for control actions.

Use `AgentSnapshot.questions` to find open requests. Check `required` to see [whether the task needs an answer](../how-it-works/sessions.md#waiting-and-replies). Reply using the original Agent and request ID. Each Agent has separate allowances for required questions, optional questions and queued submissions. Each allowance is `RuntimeLimits.max_pending_inputs`.

A process can exit after a reply arrives but before the Agent resumes. After opening the Session, inspect `AgentView.pending_wakes` or call `pending_wakes()`. Reserve capacity and call `wake_input(&receipt)` for each ready Agent. This rechecks the receipt, wait and permissions. It cannot start a stopped or interrupted Agent, bypass Job review or deliver an input twice.

By default, Agent messages that request a wake, matching delegation replies and completed Jobs can start an eligible Agent. If your host manages execution slots, set both `SessionOptions.message_activation` (Agent messages) and `SessionOptions.background_activation` (results) to `Activation::Enqueue`. Reserve a slot before calling `wake_input`. The server uses this mode. When sending a message or answering a question without reserving a new slot, use the handle returned by `session.with_deferred_input_wakes()`. If the recipient finishes a delegation before delivery, the new work stays eligible for `pending_wakes()` and waits for the host to grant capacity. An active Agent can still pick up messages at the next Step. A message sent with `wake: false` stays queued until the Agent runs for another reason.

Set `SessionOptions.allow_memory_writes = true` to make [`update_memory`](tools.md#update_memory) available to `main` when selected by its tool configuration. It defaults to `false`. Permission mode, host authorization and project policy apply to the tool. Read `AgentSnapshot.memory` for supplied documents, recent updates and project mode. Read `Session::read_memory_documents(data_dir, workspace, &agent)` for the current on-disk documents and `kuku::memory::MemoryMode::for_workspace(data_dir, workspace)` for the on-disk policy. For user-directed management through `manage_memory`, pass the workspace used to read the documents in both `Edit` and `SetMode`. Use `agent.config.workspace` from that snapshot or the canonical Session workspace when unset. Pass the document version in `Edit`. Use the stable change ID for `Accept`, `Reject` and `Undo`. [Wire fields](server-api.md#memory-actions)

`SessionOptions::new(workspace, data_dir, config)` accepts resolved configuration. Options add Prompt assets, resource limits, and a host `ToolAuthorizer`. Set both `AgentConfig.connection` and `AgentConfig.model` for an explicit selection. With neither set, kuku uses the preset's pair if one is configured, then the Session default. Read the retained starting pair with `Session::default_model()`.

When you supply an `AgentConfig.workspace`, kuku resolves it to an absolute path during configuration. Changing the target of a symbolic link later cannot redirect a pending approval.

`AgentConfig` can also set a preset, reasoning effort, service tier, output tokens, instructions, working directory, and Skill options. `AgentConfig.tools` overrides the preset's tool selection. The resolved preset instructions, model pair, and tools are stored when creating or configuring the Agent. Later file edits take effect when the preset is applied again. [Session lifecycle and receipts](../how-it-works/sessions.md)

`Input::new` defaults to `InputSource::User`. Set `Input.source` to `Host(name)`, `External(name)` or `Agent(address)` for host input, an external event or an ordinary Agent message. The runtime reserves `Job`, `Delegation`, `Result` and `QuestionReply` for its own deliveries. Hosts can create an Agent separately, send with `Activation::Enqueue` and choose when to advance it. [Input sources](events.md#input-sources) · [Delegated work](../how-it-works/sessions.md#delegated-work)

`Input.timing` distinguishes `InputTiming::NextStep`, the default, from `InputTiming::NextTurn`. `AgentSnapshot.execution_id` identifies the current execution. `Observation::Live` carries its source Agent, execution identity, Turn and latest committed cursor when the update was published. Use `agent_view` to start observation at the cursor that matches the selected Agent state.

`AgentSnapshot.config` is the requested configuration, and `active_config` records the configuration used by active or waiting execution. Model and reasoning settings can change at the next unprepared model request. Workspace, behavior and tool settings take effect on the next Turn.

`session.agent_selection(address)?.tools` lists `SelectedTool` entries. Check `deferred` to decide whether to use `call_tool`. Check `scriptable` to see whether this Agent can use the tool in `run_js`. The listed `input_schema` describes the top-level arguments. Inside a script use `tools.methods` or `tools.tool_search` for the installed methods.

Call `Session::save_input_image(agent, bytes).await` to retain a PNG or JPEG for the recipient, then add its returned reference to `Input.images`. The built-in Session transport accepts images when the selected route reports support in `AgentSelection.image_input`. The SDK validates the image content, bounds each image at 1 MiB and 32 Mi pixels, and allows up to four images per input. Unsaved inputs can be assembled from multiple saved images. Recently staged attachments stay available for one minute before the ordinary output retention policy applies. When a request reaches its byte limit, the runtime prioritizes the current attachments and includes earlier image groups as space permits. An Agent with queued attachments can switch to a text-only route after those inputs are admitted or withdrawn.

For a file in a known workspace subdirectory, use `image.with_source_dir("docs/screens")?` before submission. The Agent can then receive applicable [project instructions](config.md#prompt-files-and-project-instructions) with the image. Omit the directory for clipboard data. Switching workspaces invalidates the directory hint. The SDK keeps using the saved image bytes.

When exposing retryable creation over a transport, `open_for_creation` checks the initial input, configuration and optional Prompt directory against the persistent claim. The host still creates the Agent and submits its input using stable command identities. Use `verify_creation(&input, &config, prompts_dir)` if the claimed Session is already open.

`Session::read_agents` reconstructs offline recovery state from the journal and maps an unterminated `Running` state to `Interrupted`, even while another runtime is active. Use an open Session's `agent` or `agents` methods for its current live state.

Use `SessionHistory::read_with_turns(events_path)` to get history visibility, Turn numbering, and their committed cursor together. Use `page_before` for bounded event pages, `includes` to test active history, and `rewind_page` to page through a message rewind. Use `Session::agents_with_cursor` or `Session::read_agents_with_cursor` to read the roster and cursor together. `session_files` discovers journals from the filesystem. `SessionFile::workspace` returns the workspace without reading the journal. `SessionFile::listing` reads the title, status, and waiting Agents for a picker.

`Session::rewind_message(command_id, address, event_id, expected_text)` returns a `Receipt` and leaves files untouched. Its asynchronous counterpart `rewind_message_command` accepts optional text and can pause an active execution. Use `Session::jump_history` to switch to a finished Turn and keep current files. For a point in the current history, `Session::preview_file_rewind` returns workspace-relative paths, the proposed line additions and removals when available, skipped paths, and a fingerprint. After the user approves the preview, pass its fingerprint to `Session::jump_history_with_file_restore`. The SDK rejects a stale plan before applying it. File restoration uses only verified records from direct calls to the built-in `write_file` and `edit_file`. Script and shell changes are outside its scope. [Session behavior](../how-it-works/sessions.md#message-rewind)

## Host adapters

Set `SessionOptions.model_adapter` to an `Arc<dyn ModelAdapter>` to supply a model transport, and append `Arc<dyn ToolAdapter>` values to `SessionOptions.tools` for additional tools. The [external-caller tests](../../../crates/kuku/tests/adapter_runtime.rs) exercise both through the public SDK with real file actions, host denial, retained output and awaited cancellation cleanup.

A `ModelAdapter` receives the frozen `ModelRequest`: selected connection, protocol, endpoint, model, native settings, correlation and the exact prepared body, without authentication headers. It returns a `ModelStream` of `ModelEvent` values. Configuration selection and `agent_selection` do not resolve environment credentials; the built-in HTTP transport resolves them immediately before sending. Custom transports own authentication. The SDK retains the same preparation barrier, request quota, model capacity, response validation, usage and journal path. Dropping the adapter's pending future or returned stream must release its transport resources.

Treat raw request URLs and serialized selections as private. Debug output hides private endpoint paths and query parameters. The transport still receives the full URL.

Finish a text response with `StopReason { reason: ModelStopReason::EndTurn }` and then `StreamEnd`. For a tool request, finish every call before `StopReason { reason: ModelStopReason::ToolUse }`. Usage can follow the stop reason. Send `StreamEnd` last, then close the stream. An early disconnect leaves the response incomplete and no proposed actions run. A compaction request needs a nonempty text response ending in `EndTurn`.

Tool call IDs must be unique across all model steps within one Agent Turn, including after resumption. A separate Agent or Turn may reuse an ID.

### Register a tool

To try this in the [first program](#first-request), run `cargo add serde_json` and add this adapter at module scope.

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

Make `options` mutable and insert `options.tools.push(std::sync::Arc::new(AppVersion));` before `Session::open`. In `run`, set `tools: Some(vec!["app_version".into(), "run_js".into()])` and ask “What version of the host app is running?”

- `deferred(true)` lets the model look up the schema and call the tool without JavaScript. Names containing a dot or longer than 64 bytes always use discovery.
- `scriptable(true)` also lets a selected `run_js` call the tool. Both options default to false on `ToolSpec::new`. Select the target by exact name. The default selection includes both discovery helpers. In explicit selections, kuku adds `tool_search` for either option and `call_tool` for deferred tools. Leave those helpers out of `AgentConfig.tools`. Inspect `session.agent_selection("main")?.tools` for the full selection, including deferred definitions. [Model calls and script syntax](tools.md#find-and-call-a-tool)
- Keep `definition()` local and stable. Kuku checks it again before execution. Validate business rules and the full schema in your adapter. Kuku checks object arguments and common constraints, with limits of 32 nesting levels and 65,536 checks. It leaves references, patterns and composite schemas to the adapter.
- Declare actual effects. Top-level `ToolAccess::Read` calls can overlap other tools. `Write` and `Execute` run in order with the Agent’s workspace changes. For long operations, listen for `cancellation.cancelled()`, clean up owned work before returning and set `ToolOutput.cleanup_incomplete` if cleanup failed. Set `ToolOutput.outcome_unknown` separately if the effect could not be confirmed.

**Registration limits.** Supply up to 128 adapters per Session and up to 128 names in an explicit Agent selection. Names are case-sensitive. Host names use 1–128 ASCII letters, digits, underscores, hyphens or dots. Kuku rejects duplicates, built-in names, the `mcp__` prefix and the following reserved names.

```text
tool_search call_tool methods create_output append_output finish_output
__proto__ then constructor prototype
```

Descriptions allow 16 KiB and the JSON schema object allows 64 KiB. `ToolSpec.max_result_bytes` defaults to 16 KiB and accepts 1–64 KiB. The smaller of this and `max_preview_bytes` bounds the initial tool preview. Large structured results go into retained output. Select `read_output` to let the Agent follow the reference.

### Connect an MCP stdio server

Use a [trusted local server](../how-it-works/permissions.md#mcp-servers) that supports MCP tools over stdio (protocol `2025-11-25`). To try the [offline test server](../../../crates/kuku/tests/mcp_stdio/server.py), install Python 3 and replace the checkout path below. In the first program, make `options` mutable and insert this before `Session::open`.

```rust
let script = "/path/to/kuku/crates/kuku/tests/mcp_stdio/server.py";
let python = if cfg!(windows) { "python" } else { "python3" };
let server = kuku::mcp::StdioServer::new(
    "repo", "team-a", python, ["-I", "-u", script, "normal", "demo"], &options.workspace,
).env("MCP_FIXTURE", "test-env-secret");
options.mcp_servers.push(server.connect().await?);
```

In `run`, set `tools: Some(vec!["mcp__repo__Second.echo".into()])` and ask “Call Second.echo with operation structured.” The [test fixture](../../../crates/kuku/tests/mcp_stdio.rs) expects the literal value above and writes marker files in the working directory.

For your own server, substitute its key, account label, executable, arguments and environment. Call `tools()` on the connected server to inspect the exact names. All discovered tools default to deferred and scriptable. Add `run_js` to use them in scripts.

- `connect().await` starts the process and lists its tools. The working directory must match the Agent’s workspace. The child inherits only `PATH`, `HOME`, `USERPROFILE`, `SYSTEMROOT`, `TEMP`, `TMP`, `TMPDIR` and `LANG` when set. Add server-specific variables with `.env(key, value)`.
- One connection runs calls serially. Discovery allows 64 pages and 128 tools, with a 1 MiB limit per message. Invalid, duplicate or incomplete catalogs fail discovery. `.timeout(duration)` sets the discovery deadline and each call’s deadline including queue time. The default is 30 seconds. Choose a positive duration up to one day. Cleanup has a separate grace period.
- Text blocks become `ToolOutput.content`. Object-valued `structuredContent` becomes `ToolOutput.data`. Non-text blocks are marked as omitted. Tool errors and JSON-RPC errors return error status.
- For servers advertising `tools.listChanged`, `notifications/tools/list_changed` triggers a complete listing on the same connection. A change during listing restarts discovery within the same page and time limits. The current Turn keeps its tool list while awaiting approval. A pending call checks the live definition before dispatch. If a refreshed server would exceed the Session limit of 128 registered tools, its tools become unavailable together. Other servers and host tools remain available. Calls are never replayed. On reopen, only unchanged tools from that Turn can be called. A new or revised tool becomes available on the next Turn.
- Dropping the last server handle closes the connection. Reconnect on reopen after a disconnect, failed refresh or interrupted in-flight call. The host explicitly supplies new servers and changed launch settings.

For your own transport, `spec.mcp(server, tool, scope)` sets the public name to `mcp__<server>__<tool>`, stores a `kuku::McpBinding` and enables both options. Your adapter still implements execution. The server key allows 1–64 ASCII letters, digits, hyphens or underscores, with no `__` or trailing underscore. The original tool name allows 1–128 of those characters plus dots. Use distinct server keys for accounts exposing the same tool. The [account scope](../how-it-works/permissions.md#mcp-servers) must be nonblank, at most 256 bytes and free of control characters.

## Workspace execution

Models call [`run_command` or `run_js`](tools.md#run-a-native-program) using the Session's selected tools. An embedding host reads the `structured` field of `kuku::event::EventPayload::ToolResult` via `Session::events` or `Session::observe`. Decode a command outcome with `kuku::execution::CommandExecutionFacts::from_structured`. `invocation` holds `program` and the literal `args` array, including when the program is an interpreter. `started`, `termination`, `exit_code`, and `signal` describe the process outcome as observed by the host. `capture_complete`, `cleanup_incomplete`, and `output_ref` describe retained evidence and cleanup. As a trusted host, use `Session::read_output` with `output_ref.id` to inspect a bounded page and `OutputSegment::as_bytes()` to read the original bytes. `reported_tests` contains counts observed in program output. Arbitrary external file effects may remain unknown.

For execution stops and Job cancellation, pass `StopRequester::User` for direct user actions and `StopRequester::Host` for automation. Read `JobResult.stop_source` for attribution. The original operation can still succeed if it finishes as a stop is requested.

When the tool returns a [Session Job](tools.md#session-jobs), call `Session::jobs(agent)` to list recent and running Jobs or `Session::job(agent, job_id)` to inspect one. Use `Session::wait_job(agent, job_id).await` to await its terminal result or `Session::cancel_job(agent, job_id, requester).await` to request cancellation and await cleanup. Job states are `running`, `completed`, `failed`, `timed_out`, `cancelled`, and `interrupted`. The terminal `JobSnapshot.result` contains the action's structured outcome. Once the command's capture is finalized, its `output_id` uses the same output reader as other captures and its `output_ref` gives the captured byte range.

`RuntimeLimits.job_admission_timeout_ms` bounds time to start a process or script worker and defaults to 30 seconds. `RuntimeLimits.job_foreground_wait_ms` starts at admission and controls the foreground observation window. A top-level call has a 300-second total deadline by default, including admission. Its requested timeout is capped by `RuntimeLimits.max_job_seconds`, which defaults to 3600. `RuntimeLimits.max_command_seconds` optionally applies a separate limit to each process, including nested script commands.

Use `RuntimeLimits.max_command_memory_bytes` to set an OS memory ceiling for direct commands and commands started by `run_js`. The default is `None`. Unix applies an address-space limit to each process, which its descendants inherit. Windows applies a committed-memory limit to the existing process Job Object. The command result reports the requested ceiling in `memory_limit_bytes`.

A `run_js` result has `kind: "workspace_script_result"`. Decode it with `kuku::WorkspaceScriptFacts::from_structured`. The result contains the script's inline return `value` and its observed host `actions`. When the complete JSON is retained separately, `value` is null and `output_ref` locates it. Each action records its ID, tool, status, summary, truncation, and bounded result. An `unknown` action status means the host could not confirm its final outcome. At the script level, `timed_out`, `cleanup_incomplete`, and `not_dispatched` help reconcile partial work, including after a script fails. See [script methods](tools.md#javascript-tool-composition).

Decode [nested dispatch and outcome records](events.md#trace-a-tool-call) with `kuku::execution::WorkspaceActionReceipt::from_event`. Match `kuku::WorkspaceScriptOperation::External(name)` for host and MCP calls or `ToolSearch` for discovery in the script’s action list. Use `action.tool.tool_name()` for the exact spelling. The display label `action.tool.name()` groups all external actions under `external`.

`kuku::execution::FileMutationFacts` describes a write, exact edit, or removal. The facts include the path, observed before and after hashes where available, byte counts, and `commit_state`. A `published_unconfirmed` state means the file change occurred and final persistence could not be confirmed. Inspect the file before retrying.

`RuntimeLimits.workspace_script` bounds each invocation's memory, JavaScript execution time, host requests, operation queue, and result size. Time spent awaiting a host action does not spend the JavaScript execution budget. To share capacity across Sessions, set `SessionOptions.workspace_host` to clones of a `WorkspaceExecutionHost`. The process-wide default allows two script workers and eight concurrent workspace operations. Commands, file I/O, and retained output reads have separate operation pools shared by direct tools and script host actions. `WorkspaceExecutionHost::metrics` gives active, peak, and started worker counts without starting a worker.

## Named values

When you reopen with a smaller input limit, retrying the same command and payload returns its original receipt. If queued work no longer fits, `advance` reports the blocked input. Replace or withdraw it, or reopen with a larger limit.

Keep instructions in `Input.text`. A direct input over `RuntimeLimits.max_input_bytes` fails. For a large file, pass an authorized, readable `std::fs::File` to `Session::save_named_file` and send the snapshot by reference. In the first program, create `main` with `tools: Some(vec!["read_output".into()])` and replace the greeting submission with the following.

```rust
let file = std::fs::File::open("build.log")?;
let saved = session.save_named_file("main", "build_log", file, false).await?;
let input = Input::new("inspect-log", "main", "Find the first error in the attached log.");
let receipt = session.send_with_values(input, &[saved.reference])?;
```

`save_named_file` streams a regular file from byte zero, regardless of the handle’s current position. Keep it stable until the call returns. The snapshot and its framing must fit both `max_output_bytes` and the remaining `max_retained_output_bytes`. A failed read or reservation leaves the old binding intact. The Agent receives a reference without the source path or inline file contents.

For a long paste, use `session.save_named_value("main", "paste", kuku::NamedValueSource::Text(text), false).await?` and send its `reference` the same way. Other sources are `Json`, `Bytes` and `Output(id)`. The last binds an existing capture without copying it. Pass `true` as the last argument to replace a binding. [Naming and sharing](tools.md#named-session-values)

- Pass up to eight distinct, whole `OutputReference` values. Kuku checks the sending Agent’s access for `InputSource::Agent(address)`, otherwise the recipient’s. A recipient gets access by ID. Replacing the binding later cannot redirect the delivery.
- Use `send_configured_with_values(input, config, &values)` with a nonempty input correlation to commit configuration too. Verify a retry with `input_receipt_with_values(&input, &values)`.
- Use `named_value`, `named_values` or offline `Session::read_named_values(events_path, agent)` for metadata. Use `read_agent_output(agent, output_id, &OutputRead)` or offline `Session::read_saved_agent_output` for the bytes. [What survives a journal-only restore](events.md#input-sources)

Use `Session::send_edited(input, values, event_id)` to rewind to a visible user message and submit its replacement in one durable operation. Reusing the same command ID with the same replacement and original event returns the original receipt.

## Calling program

```bash
cargo run -p kuku --example session_task -- \
  --workspace /path/to/work --prompt-file /path/to/task.txt \
  --config /path/to/config.toml --data-dir /path/to/session-data \
  --connection work --model your-model-id \
  --output /path/to/result.json
```

Use `--session-id` to reopen. Repeat the same `--command-id`, Agent and prompt to recover a lost `receipt` and its `input_outcome` without advancing other queued work. The outcome reports the status, the first accepting Turn and its output or error when available. The `agent` snapshot can describe a later Turn. Use a new command ID to submit new work.

The program exits successfully with `runtime_completed: true` only when that input completed, the task stayed within its deadline and cleanup succeeded. Waiting, queued, stopped, interrupted and withdrawn inputs return a nonzero exit status. A benchmark still needs its actual judge.

Results also include durable model, tool, and Turn counts, the journal path and cursor, provider settings and reports, limits, duration, and cleanup. `--max-requests N` optionally caps attempts across this open runtime. The example reports `null` for `max_requests` when this option is omitted. `--max-agents` sets the retained Agent limit. `--max-context-tokens` caps the configured context window in tokens. `--max-request-bytes` independently caps serialized request bytes and inherits the SDK default when omitted.

## Limits and accounting

Registered `ToolAdapter` calls share the host operation capacity. Override `ToolAdapter::execute_with_limits` to use the Session's `RuntimeLimits` in your own executor. The SDK applies its retained-output quota to the returned content and streams large structured values into the capture. The adapter owns the allocations and processes inside that executor.

`RuntimeLimits.workspace_io` configures the file budgets used by direct tools and `run_js` host actions. Each operation gets its own budget. Clone a `WorkspaceExecutionHost` into the Sessions that should share worker and host operation capacity. Set that capacity for the execution host independently of its Session or Agent count.

Approval time does not count towards I/O deadlines. Direct and scripted file operations have 30 seconds of queue time across capacity and worker waits. A started operation has a separate 30-second cooperative deadline. After that the worker must still confirm its result. Retained output reads and searches have 10 seconds including queue time. Both pools are independent of command capacity.

| Workspace I/O limit | Default | Applies to |
| --- | ---: | --- |
| `scan_bytes` | 2 GiB | Source bytes read by a search or file scan |
| `scan_entries` | 1,000,000 | Entries examined by a workspace scan or Session journal query |
| `scan_timeout_ms` | 30,000 | Elapsed time for traversal, search, and Session journal queries, checked at read and directory entry boundaries. Set `None` for a host-managed deadline. |
| `search_path_bytes` | 64 MiB | Candidate paths held for sorting one search |
| `search_line_bytes` | 1 MiB | Source bytes buffered for one search line |
| `text_bytes` | 8 MiB | Edit source and replacement text or a full write payload |
| `context_file_bytes` | 256 KiB | Each memory or project instruction file |

The default limits allow 64 Agents, 128 pending inputs per Agent, 65,536 input bytes, four simultaneous model streams, eight simultaneous tool calls per Agent Step, 8 MiB per retained output, an 8 KiB first preview, and 128 transient observations. Set `RuntimeLimits::max_request_bytes` to cap serialized requests when the host needs a transport limit. Output previews require at least 1 KiB for a complete reference and flags.

`RuntimeLimits.max_read_file_bytes` sets the byte budget for [direct model-facing file reads](tools.md#files-and-skills), independently of `max_preview_bytes`, which still governs search pages and retained-output previews.

`RuntimeLimits.max_batch_evidence_bytes` sets a shared UTF-8 text budget for new tool results, Job deliveries and delegation replies entering model context together. It defaults to 64 KiB and accepts 1 KiB–16 MiB. Kuku reserves receipts and references first, then shares space among previews regardless of completion order. Required details can exceed the target. Explicit user instructions stay intact. The [admitted view](events.md#counting-large-tool-results) stays fixed across retries and reopen. Request limits still apply.

`RuntimeLimits.max_requests_per_open` optionally caps total attempts across all Agent Turns and resets on reopen. `RuntimeLimits.max_output_tokens_per_request` optionally sets a host-wide ceiling on each response. Both default to `None`. An explicit Agent output setting overrides the configured model setting. The host ceiling applies to every Agent. In Rust, `ModelConfig.max_output_tokens`, `AgentSelection.max_output_tokens`, and `ModelSelection.max_output_tokens` are `Option<u32>`. An absent effective value delegates to the provider on protocols that allow it. The preparation record contains the value used for that request. `session_task --max-output-tokens N` sets both the host ceiling and the primary Agent's setting. [Model settings](config.md#model-settings)

`RuntimeLimits.retry_transient_provider_errors` defaults to true. The SDK permits up to six total attempts (five retries), with one 2/4/8/16/32-second exponential schedule and 0–25% jitter for retryable provider failures. A valid `Retry-After` of at most 30 seconds can lengthen a wait; missing, invalid, and longer hints do not disable retry, and hints over 30 seconds are ignored. The transport treats explicit authentication, permission, quota, context, request, and invalid-response failures as terminal. The SDK may retry an error before the first stream content; once output has begun, a retryable failure ends the attempt to avoid repeating emitted or persisted effects. Each retry reuses the prepared request and counts only when dispatched toward the caller's request budget. Set the option to false or pass `session_task --no-provider-retry` to disable retries. The example reports five permitted retries under `limits.automatic_retries` (zero when disabled).

When provider retries are enabled, a Session can also request a fresh response after a complete tool-call response contains malformed JSON arguments. It discards the batch before dispatch and regenerates the response against the admitted context. The Session permits up to five argument regenerations per step, including after reopen. An admitted tool batch starts a new step. Each regeneration uses the caller's model request budget. The journal records the failure category, the tool-call index, the registered tool name when available, and the step attempt without storing the rejected arguments.

Journal records are capped at 1 MiB. Pages contain at most 256 records and stop at a 1 MiB target, with one-record overrun below 2 MiB. Output reads return at most 80,000 bytes. The retained-output quota includes capture framing and metadata. When capture hits its quota, the runtime continues draining the pipes and marks the retained result incomplete. The default Session budget is 128 MiB of retained data and 64 named bindings. Unreferenced ordinary outputs become eligible for reclamation after 24 hours. Set `max_retained_output_bytes`, `max_named_values`, and `output_retention_secs` in `RuntimeLimits` to change these bounds.

`UsageTotals` retains absent counters as `None`; `unreported_requests` identifies incomplete input/output reporting. Input totals include cached input, so cache counters are subsets. Raw optional provider reports remain separate facts. Known incomplete cleanup makes `cancel` or `close` fail.

## Controlled discussion and timer

[`session_orchestrate.rs`](../../../crates/kuku/examples/session_orchestrate.rs) is a small host for two independent Agents in one Session. It admits exactly three rounds: a writer draft, a reviewer response using the selected writer result, and a writer continuation after closing, reopening, and waiting for a host timer. The reviewer receives its own instructions and the selected result; the writer retains its own history across reopen.

Provide the task, reviewer instructions, and continuation instructions in three text files. For example, ask the writer to inspect and repair a small program and run its tests, ask the reviewer to inspect the shared files, then ask the writer to apply the selected review and check the result. Use named connections from your [configuration](config.md), with credentials supplied through environment references.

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

The host sends the first two inputs with `Activation::Enqueue`, explicitly advances each recipient, and delivers the timer input as `InputSource::External("timer")` with a correlation. Every delivery has a stable command ID and verifies an identical retry's receipt. The example owns two Agents, disables model-created Agents and Skills, and caps requests separately for each of its two opens. Reopening renews that host-selected request allowance. Output and context default to 32,768 and 131,072 tokens. Set `--max-request-bytes` to enforce a host request-size limit.

The host owns the timer lifetime and starts it after reopen; the Session persists the delivered input. Observers are drained after execution settles, so subscription consumption cannot drive the work. JSON results retain per-round receipts and snapshots, provider and tool facts, bounded retained command output, dormant request counters, and close/reopen evidence. `runtime_completed` requires all three rounds to settle idle with no pending input and a successful durable close; verify task artifacts separately. A waiting Agent is reported as incomplete.
