# SDK

`kuku::Session` is the embedding entry point. The product server uses the same SDK and exposes it to terminal and script clients. [Server API](server-api.md)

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

use kuku::{AgentConfig, AgentStatus, Input, Session, SessionOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = env::current_dir()?;
    let data_dir = workspace.join(".kuku-sdk-data");
    let config = kuku::config::load_config(Path::new("config.toml"))?.resolve()?;
    let session = Session::open(SessionOptions::new(workspace, data_dir, config)).await?;

    session.create_agent("create-main", "main", AgentConfig::default())?;
    session.send(Input::new("first-input", "main", "Reply with a short greeting."))?;
    let result = session.wait_for_agent("main").await;
    session.close().await?;

    let agent = result?;
    if let Some(error) = agent.last_error {
        return Err(error.into());
    }
    if agent.status != AgentStatus::Idle {
        return Err(format!("Agent settled as {:?}", agent.status).into());
    }
    println!("{}", agent.last_output.ok_or("Agent returned no text")?);
    Ok(())
}
```

Run `cargo run` to print the model's reply. An Agent without an explicit selection starts with the Session's default connection and model. A host can also build `kuku::config::Config` in memory and pass it to the same `SessionOptions::new`. Use `ModelRef::new(connection, model)` for the default and as the key of each `Config.models` entry, and set credentials in `Config.providers`. The SDK's `ApiKey::Plaintext` accepts the value directly. [Complete command-line embedding example](../../../crates/kuku/examples/session_task.rs)

## Operations

| Operation | Result |
|---|---|
| `Session::open(SessionOptions).await` | Acquire writer ownership and reconstruct facts without automatic activation |
| `Session::open_for_creation(options, &input, &config).await` | Claim an explicitly named Session for a first-send intent, or reopen that same claim after interrupted creation |
| `create_agent(command_id, address, AgentConfig)` | Durable idempotent creation receipt |
| `configure_agent(command_id, address, AgentConfig)` | Agent-local defaults for the next safe boundary |
| `send(Input)` / `advance(address)` | Durable delivery and explicit activation |
| `send_configured(Input, AgentConfig)` | Commit delivery and configuration together with a correlation that identifies the configuration intent |
| `agent(address)` / `agents()` | Query derived snapshots without consuming output |
| `agent_view(address)` | Selected Agent snapshot, queued inputs and a matching committed cursor |
| `agent_selection(address)` | Inspect effective model settings, capabilities and final tool schemas without dispatch |
| `wait_for_agent(address).await` | Wait up to 30 seconds for an Agent's current execution and read its settled snapshot |
| `receipt(command_id)` / `input_receipt(&Input)` | Query and verify an earlier acknowledgement without resuming work |
| `input_status(address, input_command_id)` | Query whether an input is queued, accepted or withdrawn |
| `withdraw_input(command_id, address, input_command_id)` | Withdraw a queued message or delegation and return its status. Committed question replies and runtime results cannot be withdrawn |
| `advance_command(command_id, address)` | Idempotent explicit advancement |
| `reply_permission_receipt(...)` / `reply_question_receipt(...)` | Verify an earlier reply acknowledgement without resuming work |
| `events(after, limit)` / `observe(after)` | Bounded pages and reconnectable observation |
| `history_points(address, before, limit)` / `jump_history(command_id, address, target_event_id)` | List Turns and continue an Agent from a settled point, keeping the current files |
| `read_output(output_id, &OutputRead)` | Bounded range, literal search, or incremental output |
| `reply_permission(command_id, address, request_id, allow)` | Exact pending-action reply |
| `reply_question(command_id, address, request_id, text)` | Exact question reply delivered as correlated input |
| `question_deadlines()` | Read host timers as (Agent address, request ID, Unix deadline in milliseconds) |
| `extend_question(command_id, address, request_id, now_ms)` | Extend a pending timed question once before its deadline |
| `expire_question(address, request_id, now_ms)` | Commit a due first-option assumption. Early or stale callbacks return `false` |
| `pending_question_wakes()` | Find queued replies or first-option assumptions ready to run after reopen. Returns at most one `Receipt` per Agent |
| `wake_question_reply(&receipt)` | Recheck the queued delivery and activate its Agent. Returns `false` if the receipt is stale or the Agent cannot run |
| `manage_memory(command_id, address, action).await` | Submit a `kuku::memory::MemoryAction` and receive a durable receipt |
| `cancel(address).await` / `close().await` | Await owned cleanup and durable settlement |
| `cancel_execution(command_id, address, execution_id, requester).await` | Stop the particular observed execution, await owned cleanup, and pause its queue |
| `interrupt_execution(command_id, address, execution_id, requester).await` | Interrupt the observed execution, then continue existing eligible queued inputs after successful cleanup; do not retry the interrupted Turn |
| `Session::read_agents(events_path)` | Offline recovery snapshots without runtime resources |
| `Session::read_view(events_path, address)` / `Session::read_receipt(events_path, command_id)` | Read the selected Agent view or command receipt from a closed Session |

Use `AgentSnapshot.questions` to find open requests. An embedded host schedules [question timers](../how-it-works/sessions.md#waiting-and-replies), including after reopen. Read deadlines again after extensions and pass Unix milliseconds from the host clock. A reply uses the original Agent and request ID.

A crash can leave a reply or timeout decision in the inbox before its worker starts. `AgentView.pending_question_wakes` lists these receipts across the Session. Opening the Session leaves scheduling to the host. After reopening, call `pending_question_wakes()`, reserve execution capacity for each eligible Agent and call `wake_question_reply(&receipt)` without sending the input again. This cannot bypass a pending permission or Job review, restart stopped or interrupted work, or deliver a reply twice. The server handles this recovery when it reopens the Session.

Set `SessionOptions.allow_memory_writes = true` to make [`update_memory`](tools.md#update_memory) available to `main` when selected by its tool configuration. It defaults to `false`. Permission mode, host authorization and project policy apply to the tool. Read `AgentSnapshot.memory` for supplied documents, recent updates and project mode. Read `Session::read_memory_documents(data_dir, workspace, &agent)` for the current on-disk documents and `kuku::memory::MemoryMode::for_workspace(data_dir, workspace)` for the on-disk policy. For user-directed management through `manage_memory`, pass the workspace used to read the documents in both `Edit` and `SetMode`. Use `agent.config.workspace` from that snapshot or the canonical Session workspace when unset. Pass the document version in `Edit`. Use the stable change ID for `Accept`, `Reject` and `Undo`. [Wire fields](server-api.md#memory-actions)

The lower-level `Query` `Run` exposes host events through the non-exhaustive `UiEvent` and `ToolEvent` enums; keep a fallback match arm for each. `UiEvent` includes `ModelRequest` and `ModelRecovery`. `ModelRequest` carries the request ID and ordinal, while `ModelRecovery` carries request IDs and bounded retry information. See [Agent loop](../how-it-works/agent-loop.md) for their behavior.

`SessionOptions::new(workspace, data_dir, config)` accepts resolved configuration. Options add Prompt assets, resource limits, and a host `ToolAuthorizer`. Set both `AgentConfig.connection` and `AgentConfig.model` for an explicit selection. With neither set, kuku uses the preset's pair if one is configured, then the Session default. Read the retained starting pair with `Session::default_model()`.

When you supply an `AgentConfig.workspace`, kuku resolves it to an absolute path during configuration. Changing the target of a symbolic link later cannot redirect a pending approval.

`AgentConfig` can also set a preset, reasoning effort, service tier, output tokens, instructions, working directory, and Skill options. `AgentConfig.tools` overrides the preset's tool selection. The resolved preset instructions, model pair, and tools are stored when creating or configuring the Agent. Later file edits take effect when the preset is applied again. [Session lifecycle and receipts](../how-it-works/sessions.md)

`Input::new` defaults to `InputSource::User`. Set `Input.source` to `Host(name)`, `External(name)` or `Agent(address)` for host input, an external event or an ordinary Agent message. The runtime reserves `Job`, `Delegation` and `Result` for its own deliveries. Hosts can create an Agent separately, send with `Activation::Enqueue` and choose when to advance it. [Input sources](events.md#input-sources) · [Delegated work](../how-it-works/sessions.md#delegated-work)

`Input.timing` distinguishes `InputTiming::NextStep`, the default, from `InputTiming::NextTurn`. `AgentSnapshot.execution_id` identifies the current execution. `Observation::Live` carries its source Agent, execution identity, Turn and latest committed cursor when the update was published. Use `agent_view` to start observation at the cursor that matches the selected Agent state.

`AgentSnapshot.config` is the requested configuration, and `active_config` records the configuration used by active or waiting execution. Model and reasoning settings can change at the next unprepared model request. Workspace, behavior and tool settings take effect on the next Turn.

Call `Session::save_input_image(agent, bytes).await` to retain a PNG or JPEG for the recipient, then add its returned reference to `Input.images`. The built-in Session transport accepts images when the selected route reports support in `AgentSelection.image_input`. The SDK validates the image content, bounds each image at 1 MiB and 32 Mi pixels, and allows up to four images per input. Unsaved inputs can be assembled from multiple saved images. Recently staged attachments stay available for one minute before the ordinary output retention policy applies. When a request reaches its byte limit, the runtime prioritizes the current attachments and includes earlier image groups as space permits. An Agent with queued attachments can switch to a text-only route after those inputs are admitted or withdrawn.

When exposing retryable creation over a transport, `open_for_creation` checks the initial input, configuration and optional Prompt directory against the persistent claim. The host still creates the Agent and submits its input using stable command identities. Use `verify_creation(&input, &config, prompts_dir)` if the claimed Session is already open.

`Session::read_agents` reconstructs offline recovery state from the journal and maps an unterminated `Running` state to `Interrupted`, even while another runtime is active. Use an open Session's `agent` or `agents` methods for its current live state.

Use `SessionHistory::read_with_turns(events_path)` to get history visibility, Turn numbering, and their committed cursor together. Use `page_before` for bounded event pages, `includes` to test active history, and `rewind_page` to page through a message rewind. Use `Session::agents_with_cursor` or `Session::read_agents_with_cursor` to read the roster and cursor together. `session_files` discovers journals from the filesystem, and `SessionFile::listing` reads the title, status, and waiting Agents for a picker.

Use `Session::jump_history` to switch a finished Turn and keep current files. For a point in the current history, `Session::preview_file_rewind` returns workspace-relative paths, the proposed line additions and removals when available, skipped paths, and a fingerprint. After the user approves the preview, pass its fingerprint to `Session::jump_history_with_file_restore`. The SDK rejects a stale plan before applying it. File restoration uses only verified records from direct calls to the built-in `write_file` and `edit_file`. Script and shell changes are outside its scope. [Session behavior](../how-it-works/sessions.md#message-rewind)

## Host adapters

Set `SessionOptions.model_adapter` to an `Arc<dyn ModelAdapter>` to supply a model transport, and append `Arc<dyn ToolAdapter>` values to `SessionOptions.tools` for additional tools. The [external-caller tests](../../../crates/kuku/tests/adapter_runtime.rs) exercise both through the public SDK with real file actions, host denial, retained output and awaited cancellation cleanup.

A `ModelAdapter` receives the frozen `ModelRequest`: selected connection, protocol, endpoint, model, native settings, correlation and the exact prepared body, without authentication headers. It returns a `ModelStream` of `ModelEvent` values. Configuration selection and `agent_selection` do not resolve environment credentials; the built-in HTTP transport resolves them immediately before sending. Custom transports own authentication. The SDK retains the same preparation barrier, request quota, model capacity, response validation, usage and journal path. Dropping the adapter's pending future or returned stream must release its transport resources.

Tool call IDs must be unique across all model steps within one Agent Turn, including after resumption. A separate Agent or Turn may reuse an ID.

A `ToolAdapter` supplies an immutable `ToolSpec` at open and executes the final `ToolAuthorization` with a `ToolCancellation` signal. Built-in names cannot be replaced. Presets and `AgentConfig.tools` select from the combined available definitions. Every invocation passes the existing host authorizer and durable preparation/dispatch boundary. Declared writes and external actions join the Agent’s ordered workspace action group; declared reads stay outside that group and may overlap other tools. The tool must clean up owned work before returning, including after cancellation; the SDK waits for that return. A known incomplete cleanup is returned as `ToolOutput.cleanup_incomplete` and makes `cancel` or `close` fail.

Tool content uses the command output format and public `read_output` fallback. The first model view includes a complete reference and truncation flags and is bounded by `ToolSpec.max_result_bytes` and the runtime preview limit. Oversized structured data is retained in that output instead of the journal. Returned buffers are allocated by the host adapter; the SDK's retained capture and model view have separate limits.

## Workspace execution

Models call [`run_command` or `run_js`](tools.md#run-a-native-program) using the Session's selected tools. An embedding host reads the `structured` field of `kuku::event::EventPayload::ToolResult` via `Session::events` or `Session::observe`. Decode a command outcome with `kuku::execution::CommandExecutionFacts::from_structured`. `invocation` preserves the program and argument boundaries or the selected interpreter and its command text. `started`, `termination`, `exit_code`, and `signal` describe the process outcome as observed by the host. `capture_complete`, `cleanup_incomplete`, and `output_ref` describe retained evidence and cleanup. As a trusted host, use `Session::read_output` with `output_ref.id` to inspect a bounded page and `OutputSegment::as_bytes()` to read the original bytes. `reported_tests` contains counts observed in program output. Arbitrary external file effects may remain unknown.

For execution stops and Job cancellation, pass `StopRequester::User` for direct user actions and `StopRequester::Host` for automation. Read `JobResult.stop_source` for attribution. The original operation can still succeed if it finishes as a stop is requested.

When the tool returns a [Session Job](tools.md#session-jobs), call `Session::jobs(agent)` to list recent and running Jobs or `Session::job(agent, job_id)` to inspect one. Use `Session::wait_job(agent, job_id).await` to await its terminal result or `Session::cancel_job(agent, job_id, requester).await` to request cancellation and await cleanup. Job states are `running`, `completed`, `failed`, `timed_out`, `cancelled`, and `interrupted`. The terminal `JobSnapshot.result` contains the action's structured outcome. Once the command's capture is finalized, its `output_id` uses the same output reader as other captures and its `output_ref` gives the captured byte range.

`RuntimeLimits.job_admission_timeout_ms` bounds time to start a process or script worker and defaults to 30 seconds. `RuntimeLimits.job_foreground_wait_ms` starts at admission and controls the foreground observation window. A top-level call has a 300-second total deadline by default, including admission. Its requested timeout is capped by `RuntimeLimits.max_job_seconds`, which defaults to 3600. `RuntimeLimits.max_command_seconds` optionally applies a separate limit to each process, including nested script commands.

Use `RuntimeLimits.max_command_memory_bytes` to set an OS memory ceiling for direct commands and commands started by `run_js`. The default is `None`. Unix applies an address-space limit to each process, which its descendants inherit. Windows applies a committed-memory limit to the existing process Job Object. The command result reports the requested ceiling in `memory_limit_bytes`.

A `run_js` result has `kind: "workspace_script_result"`. Decode it with `kuku::WorkspaceScriptFacts::from_structured`. The result contains the script's inline return `value` and its observed host `actions`. When the complete JSON is retained separately, `value` is null and `output_ref` locates it. Each action records its ID, tool, status, summary, truncation, and bounded result. An `unknown` action status means the host could not confirm its final outcome. At the script level, `timed_out`, `cleanup_incomplete`, and `not_dispatched` help reconcile partial work, including after a script fails. See [script methods](tools.md#javascript-tool-composition).

For the journal's nested dispatch and outcome facts, decode `workspace.action` events with `kuku::execution::WorkspaceActionReceipt::from_event`. Correlate by `action_id` within the parent `tool_call_id`. A dispatch record without a matching outcome leaves the effect unknown.

`kuku::execution::FileMutationFacts` describes a write, exact edit, or removal. The facts include the path, observed before and after hashes where available, byte counts, and `commit_state`. A `published_unconfirmed` state means the file change occurred and final persistence could not be confirmed. Inspect the file before retrying.

`RuntimeLimits.workspace_script` bounds each invocation's memory, JavaScript execution time, host requests, operation queue, and result size. Time spent awaiting a host action does not spend the JavaScript execution budget. To share capacity across Sessions, set `SessionOptions.workspace_host` to clones of a `WorkspaceExecutionHost`. The process-wide default allows two script workers and eight concurrent workspace operations. Commands, file I/O, and retained output reads have separate operation pools shared by direct tools and script host actions. `WorkspaceExecutionHost::metrics` gives active, peak, and started worker counts without starting a worker.

## Named values

Call `Session::save_named_value(agent, name, source, replace).await` with a `kuku::session::NamedValueSource` of `Text`, `Json`, `Bytes`, or `Output`. `Output` binds an existing capture by ID without copying it. `Session::named_value` resolves one name. `Session::named_values` lists its Agent's bindings without reading payloads. For a closed Session, `Session::read_named_values(events_path, agent)` returns the same metadata without opening a writer.

Use `Session::read_agent_output(agent, output_id, &OutputRead)` to enforce the Agent's output access, and `Session::read_saved_agent_output` for the equivalent read from a closed Session. Submit resolved `OutputReference` values with `Session::send_with_values` or `Session::send_configured_with_values` to bind them to the input. [Naming and sharing semantics](tools.md#named-session-values)

Use `Session::send_edited(input, values, event_id)` to rewind to a visible user message and submit its replacement in one durable operation. Reusing the same command ID with the same replacement and original event returns the original receipt.

## Calling program

```bash
cargo run -p kuku --example session_task -- \
  --workspace /path/to/work --prompt-file /path/to/task.txt \
  --config /path/to/config.toml --data-dir /path/to/session-data \
  --connection work --model your-model-id \
  --output /path/to/result.json
```

Use `--session-id` to reopen and `--command-id` to retry delivery after losing a receipt. Results include durable model, tool, and Turn counts, the journal path and cursor, provider settings and reports, limits, duration, and cleanup. `runtime_completed` means execution settled. A benchmark still needs its actual judge. `--max-requests N` optionally caps attempts across this open runtime. The example reports `null` for `max_requests` when this option is omitted. `--max-agents` sets the retained Agent limit. `--max-context-tokens` caps the configured context window in tokens. `--max-request-bytes` independently caps serialized request bytes and inherits the SDK default when omitted.

## Limits and accounting

Registered `ToolAdapter` calls share the host operation capacity. Override `ToolAdapter::execute_with_limits` to use the Session's `RuntimeLimits` in your own executor. The SDK applies its retained-output quota to the returned content and streams large structured values into the capture. The adapter owns the allocations and processes inside that executor.

`RuntimeLimits.workspace_io` configures the file budgets used by direct tools and `run_js` host actions. Each operation gets its own budget. Clone a `WorkspaceExecutionHost` into the Sessions that should share worker and host operation capacity. Set that capacity for the execution host independently of its Session or Agent count.

Native file I/O has a 30-second deadline to start. A started file operation has a separate 30-second cooperative deadline, after which its result still needs confirmation from the worker. A retained output read or search has a 10-second deadline which includes admission. Both operations have bounded capacity independent of commands.

| Workspace I/O limit | Default | Applies to |
| --- | ---: | --- |
| `scan_bytes` | 2 GiB | Source bytes read by a search or file scan |
| `scan_entries` | 1,000,000 | Entries examined by a workspace scan or Session journal query |
| `scan_timeout_ms` | 30,000 | Elapsed time for traversal, search, and Session journal queries, checked at read and directory entry boundaries. Set `None` for a host-managed deadline. |
| `search_path_bytes` | 64 MiB | Candidate paths held for sorting one search |
| `search_line_bytes` | 1 MiB | Source bytes buffered for one search line |
| `text_bytes` | 8 MiB | Edit source and replacement text or a full write payload |
| `context_file_bytes` | 256 KiB | Each memory or project instruction file |

The default limits allow 64 Agents, 128 pending inputs per Agent, 65,536 input bytes, four simultaneous model streams, eight tools per Agent, 8 MiB per retained output, an 8 KiB first preview, and 128 transient observations. Set `RuntimeLimits::max_request_bytes` to cap serialized requests when the host needs a transport limit. Output previews require at least 1 KiB for a complete reference and flags.

`RuntimeLimits.max_read_file_bytes` sets the byte budget for [direct model-facing file reads](tools.md#notes-by-tool), independently of `max_preview_bytes`, which still governs search pages and retained-output previews.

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
