# Server API

The terminal and script clients use the same HTTP Session contract. The server owns execution and resolves workspaces, model selection and provider credentials on its machine. Observers can disconnect and return while execution continues. [Run the server](../guides/run-the-server.md)

## Authentication and versions

Authenticated clients send `Authorization: Bearer TOKEN`, including on loopback. An explicitly started service uses its configured access token. The default server tool policy trusts the authenticated user and permits file and command tools.

Public `GET /health` returns `ok: true` and the server build in `version`. Clients use the current HTTP contract directly. Missing or rejected credentials return `401` with `auth_required`. A managed server also checks its loopback host and any supplied origin.

## Endpoints

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/health` | Liveness and build version |
| `GET` | `/service/status` | Effective service identity and activity |
| `GET` | `/service/model-default-plan` | Validate a file-only model-default plan against the managed service config |
| `POST` | `/service/restart` | Ask a managed service to release its Sessions and stop for orderly replacement |
| `GET` | `/sessions` | List retained Sessions, optionally filtered by `workspace` or `search` |
| `DELETE` | `/sessions/{id}` | Delete a closed Session |
| `POST` | `/sessions/{id}/commands` | Submit a durable command |
| `GET` | `/sessions/{id}/receipts/{command_id}` | Look up a committed command receipt |
| `GET` | `/sessions/{id}/agents` | Summarize Agents in the workspace's Session |
| `GET` | `/sessions/{id}/snapshot` | Current Agent and queue state at a committed cursor |
| `GET` | `/sessions/{id}/memory` | Look up the selected Agent’s current editable Memory documents |
| `GET` | `/sessions/{id}/history` | Read conversation entries before or after a cursor |
| `GET` | `/sessions/{id}/history/destinations` | List Turns available for editing a message or continuing the conversation |
| `GET` | `/sessions/{id}/history/destinations/{event_id}/files` | Preview verified workspace changes after a finished Turn |
| `GET` | `/sessions/{id}/history/rewinds/{rewind_event_id}` | Read one committed rewind group without changing active history |
| `GET` | `/sessions/{id}/observe` | Follow committed entries and transient progress after a cursor |
| `GET` | `/sessions/{id}/events` | Page through raw committed facts |
| `GET` | `/sessions/{id}/outputs/{output_id}` | Read bounded retained tool output |
| `GET` | `/sessions/{id}/jobs` | List Session Jobs or filter by owner |
| `GET` | `/sessions/{id}/jobs/{job_id}` | Inspect a Job and its available result |
| `DELETE` | `/sessions/{id}/jobs/{job_id}` | Cancel a Job and return its terminal status |
| `GET` | `/sessions/{id}/values` | List the selected Agent's named values |
| `PUT` | `/sessions/{id}/values/{name}` | Bind a named value or explicitly replace its source |
| `GET` | `/models` | Configured model catalog |
| `GET` | `/models/resolve` | Resolve effective settings for a proposed Agent configuration |
| `GET` | `/sessions/{id}/permissions` | List pending approvals with `kind`, `request`, optional `job_id` and `blocks_turn` indicating whether the Agent's Turn is waiting on this decision |
| `GET` / `PUT` | `/workspaces/permissions` | Read or set the workspace permission mode |
| `GET` | `/workspaces` | List workspaces |
| `GET` | `/workspaces/resolve`, `/workspaces/files`, `/workspaces/skills` | Resolve a server path or discover workspace files and Skills |

The status response includes the build `version`, `instance_id`, `pid`, effective `data_dir` and `config_path`, `draining`, and `busy`. For a file-backed service, `config_sha256` identifies the loaded file revision and `config_default_model` gives the default pair the service resolved from those bytes. For a managed restart, `202` acknowledges that writers have been released and the process is stopping. `409` with `service_busy` includes active work such as running Jobs in `busy`. The managed client starts the replacement after the previous process releases its service lease.

`GET /service/model-default-plan` is available on a managed service with an active config file. It requires bearer authentication and accepts the query fields `connection`, `model`, and `config_sha256`. The service checks the requested connection and exact model ID against its active file in its own environment. The response includes `config_sha256` and, when the old default needs an explicit registration, `register_previous_default`. The client can use this response to perform a guarded local file edit. Planning is a file-only check and returns `Cache-Control: no-store`.

Use the Session’s pending list to show approvals across Agents, including scripts and background Jobs. The Web client displays each request with its owner and sends the reply to `request.conversation`. Refresh the list after reconnecting or replying from another client.

Pass `workspace` as a query parameter for both permission endpoints. Workspace mode is a JSON string (`"full"`, `"ask"`, or `"read-only"`), or `null` on GET before a preference is saved. PUT accepts a mode string and applies it to the workspace’s open Sessions. Each entry in `approvals` has a `kind` of `tool` for a direct call or `script` for an operation inside a script. Treat the request ID as opaque. Job ownership and whether the Turn is blocked can change while the same request is pending. Reply with a `reply_permission` command for the request’s Agent and ID.

## Commands and receipts

Choose a unique Session ID and command ID before the initial send. The body includes the absolute path to the workspace on the server, the target Agent address and the command identity. Include `create` with initial Agent configuration when sending to a new Session.

`send`, `replace_queued` and `reply_question` accept an optional `channel` label. Use up to 64 UTF-8 bytes with at least one letter or digit. Internal spaces and `.-_+` are allowed. Omit the label when unknown. The model can see it. Never put credentials in it or use it for authorization.

Each entry in the optional `images` array on `send` contains `label`, `offset`, and `data`. The label must match `text` at the given UTF-8 byte offset. `data` contains base64-encoded PNG or JPEG bytes. Send at most four images of 1 MiB each before base64 encoding. Images are stored under the recipient in the Session and admitted only by an image-capable route. The command identity covers the image contents as well as the text.

An image may include `source_dir`, for example `"source_dir": "docs/screens"`. Supply a workspace-relative directory with forward slashes, at most 4,096 UTF-8 bytes. Omit the field for the root or an unknown source. The directory participates in command identity and selects [project instructions](config.md#prompt-files-and-project-instructions) in the workspace at submission. Image bytes always come from `data`.

`set_context_limit` uses the same command and receipt endpoint. A positive `tokens` value sets the limit. A null value resets it. Set `session: true` to change the shared setting for Agents that inherit it. The `agent` field still addresses an existing Agent for the receipt.

```json
{
  "workspace": "/code/my-project",
  "agent": "main",
  "command_id": "input-389cd599",
  "type": "send",
  "text": "Summarize this directory",
  "timing": "steer",
  "create": {}
}
```

Use `create: {}` for the Session default. The service enables [Agent Memory writes](../how-it-works/memory.md) for `main` by default. For an explicit selection, pass both `connection` and the exact `model` ID in `create`, for example `{"connection":"work","model":"your-model-id"}`. Send a `configure` command to select a different pair on an existing Agent. An Agent keeps its own context and settings across clients. [SDK selection](sdk.md#operations)

| Command `type` | Additional fields | Effect |
|---|---|---|
| `send` | `text`, optional `timing`, `create`, `values`, and `original_message` | Durable delivery. The default `steer` lets the input join the current Turn at a safe boundary. `next_turn` waits for the next Turn. `original_message` sends an edit to an existing Agent. The event ID must identify a visible user message. A single receipt confirms the history rewind and replacement delivery. |
| `create_agent` | `config`, optional `title` | Create the addressed Agent with independent context. |
| `rename_agent` | `title` | Change the addressed Agent's conversation title without starting work. |
| `configure` | `config` | Change model or defaults at a safe boundary. |
| `reply_question` | `request_id`, `text` | Answer the exact pending question. |
| `memory` | `action` | Review a change, edit a note or set the project Memory mode. |
| `reply_permission` | `request_id`, `allow` | Decide the exact pending authorization. |
| `withdraw` | `input_command_id` | Withdraw a queued input or return its current status. |
| `replace_queued` | `input_command_id`, `text`, optional `image_markers` | Replace queued text and attachments while preserving the queue position and timing. |
| `rewind_message` | `target_event_id`, optional `text` | Switch to the conversation before the specified user message. Workspace files stay unchanged. Any supplied text must match the stored message. |
| `history_jump` | `target_event_id`, optional `file_restore` | Continue the selected Agent's conversation from the finished Turn at this settlement cursor. |
| `compact` | | Compact earlier context for the selected idle or interrupted Agent. Follow `compaction` history entries for progress and outcome. Use a new command ID to retry a failed attempt. |
| `restore_context` | | Undo the selected Agent's latest active compaction while keeping its visible messages. |
| `advance` | | Explicitly resume an Agent. |
| `cancel` | `execution_id`, `requester` | Stop the observed execution, await cleanup and pause queued inputs. |
| `interrupt` | `execution_id`, `requester` | Interrupt the observed execution and continue eligible queued inputs after successful cleanup; do not retry the interrupted Turn. |

A successful command returns JSON with `ok`, `receipt` and `replayed`. `receipt` includes `command_id`, `event_id` and `agent`. Input commands can report `status` as `queued`, `accepted` or `withdrawn`. A durable receipt acknowledges delivery. The runtime records admission to a Turn and that Turn’s settlement separately.

In the Rust client use `Action::CreateAgent { config, title }` or `Action::RenameAgent { title }`. The [title rules](sdk.md#operations) apply to both. Send `title` alongside `config` on creation. Keep using the Agent address in `agent` after a rename.

To pair an existing Agent's new input with selection changes, send `config_patch`. To let a script create an absent Agent in an existing Session, also send `create_agent_if_missing: true`. For a new Session, use `create` for its initial Agent and optional `prompts_dir` for an absolute path to custom Prompt assets on the server.

Use `bootstrap_skill` on `send` to attach a Skill to that input at its admission boundary.

Each replacement marker contains the original attachment's `label` and its new UTF-8 byte `offset`. Attachments omitted from `image_markers` are removed.

`replace_queued` records a new receipt and marks the original input as withdrawn in the same commit. If the original input is already admitted or otherwise absent from the queue, the command returns `409` with `input_not_queued`.

If a response is lost, query the receipt endpoint with `workspace`. A missing receipt returns `404` and `receipt_not_found`. If you resend, keep the original Session, Agent, command ID and payload, including the original `channel` if supplied. Replaying a committed command returns the original receipt. Reusing a command ID for a conflicting intent returns HTTP `409`. `?replay_only=true` validates a candidate replay and returns `receipt_not_found` if the command has yet to commit.

Replaying a saved approval does not start execution. If the server stopped between saving the decision and resuming work, use `advance` once capacity is available. While an Agent is stopped, resending an input queued before the stop leaves it queued.

Client errors use `{"ok":false,"code":"...","message":"..."}`. Invalid requests return `400`, absent resources `404`, conflicting operations `409`, and an exhausted execution limit `429`. A stale execution identity or mismatched reply is a conflict. Retain the original command identity when retrying an uncertain delivery.

### Memory actions

Read `agent.memory` in the selected Agent's snapshot. It includes `supplied` documents, skipped scopes in `unavailable`, recent `updates`, and project `mode`. Each supplied document has `scope`, `version`, filtered `content` and inspectable `entries`. An entry can retain its original text, `origin` and file `reference` even when `stale`. Use `content` to show what entered context. Each update has its `id`, `status` (`saved`, `suggested`, `rejected` or `undone`), `change` and the observed document `version`. Tool errors appear in the tool result.

To read the current editable documents on demand, use `GET /sessions/{id}/memory?workspace=...&agent=...`. Both query parameters are required. The response is `{"ok":true,"workspace":"...","documents":[...]}`. The returned `workspace` identifies the selected Agent’s project. It can differ from the Session workspace in the query and command envelope. The documents follow the Agent’s scope, global and project for `main` and project for other Agents. Use each document’s `version` when editing.

Set `type` to `memory` and pass one `action` object in the normal command envelope. For `edit` and `set_mode`, copy the returned `workspace` into `action.workspace`. If the Agent has switched projects, the server rejects the change even when the documents have identical versions. Reload the documents and review the target before submitting a new command. Retry the same command ID only with the same action and target.

| `action.kind` | Fields |
|---|---|
| `set_mode` | `workspace` and `mode`, where `mode` is `auto`, `suggest` or `off` |
| `accept`, `reject`, `undo` | `id` of a matching recent update on this Agent |
| `edit` | `workspace`, `scope` (`project` or `global`), `version`, and single-line `before` and `after` without list markers. Use `before: null` to add, `after: null` to delete. For a new entry `version` can be `""`. Only `main` manages global entries. |

## Snapshot, history and observation

1. Request `/snapshot?workspace=...&agent=...`. The JSON response includes `session_id`, `workspace`, the committed `cursor`, a selected `agent` snapshot, an `agents` summary, `pending` inputs and the model `selection`. A selection failure appears as `selection_error`. The Agent snapshot can include `last_model_route` from its recorded request. Its endpoint is represented by a digest. When the request’s service tier is known, `service_tier` contains the tier name or is null for the provider default. Agent state carries the execution identity and open questions and any pending permission. Each Agent snapshot and summary includes its durable `creation_event_id`; clients can use it to present creation order independently of names and activity. Each pending item includes its `receipt` and `input`. A missing Agent returns `404` with `agent_not_found`. `/agents?workspace=...` provides all Agent summaries and a cursor without selecting a recipient. Add `progress=true` to request the observed phase at the snapshot cursor. `progress.phase` can be `waiting_for_model`, `thinking`, `streaming`, `tool_arguments`, `running_tools`, `waiting_for_job`, `retrying_model`, `retry_stopped` or `retry_decision_unknown`. The `waiting_for_job` phase includes the `job_id` of an automatically promoted foreground tool holding the next model step. An optional `preparing_file_contents: true` in the snapshot `reply_preview` and live `tool_arguments` or `reply_preview` events indicates that the provider has identified a file-writing tool, not that a write has started. Retry phases include a `retry` object with the attempt number, failure kind, request ID and available policy metadata. A stopped retry has `will_retry:false`.
2. Request `/history?workspace=...&agent=...&before=CURSOR_PLUS_ONE&limit=...` for the most recent page through that snapshot, in ascending order. Use the returned `next_before` for an earlier page. `before` is exclusive. `entries` contains only active conversation history; `rewind_groups` is a separate, default-empty list of summaries with `rewind_event_id`, original-position `target_event_id`, `agent`, and optional display `turn_number`. Group headers share the page budget with active entries at the target's original timeline position. Headers at the same position stay together in both scan directions. If they alone exceed `limit`, they occupy a page of their own, subject to the byte cap. Retry decisions appear as `type:"retry"` entries with a structured `retry` object. Check the snapshot for current activity. When available, `ts` is the recorded event timestamp in RFC 3339.
3. Expand a group on demand with `/history/rewinds/{rewind_event_id}?workspace=...&agent=...&before=...&limit=...`. `agent` is required and must match the group. `before` is an optional exclusive cursor; `limit` is bounded like `/history`. The response has `entries` and `next_before`, and reuses the normal display-entry projection. Overlapping ranges assign each entry to the first applicable rewind for the same Agent. These read-only pages never add hidden entries to active history or model context; later rewinds do not make earlier group pages disappear.

To page toward newer history, pass an exclusive `after` cursor and use the returned `next_after` to continue. A bounded scan can return an empty page with a continuation cursor. History entries include `turn_started_at_ms` when the Turn's first admission time is available, so clients can show elapsed time within the Turn on any page.

A `catalog_changed` entry reports changes for the selected Agent. If compaction commits them first, its `compaction` entry carries the update. In either case `catalog_changes` lists only the affected categories, `tools` and/or `skills`.

Use `/history?user_only=true` for a picker of active user messages. This mode returns message previews of up to 512 characters and an empty `rewind_groups` array. If the journal scan reaches its byte budget, the page may be short and still have a `next_before` cursor. Use `GET /sessions/{id}/events/{event_id}/draft?workspace=...&agent=...` to retrieve the exact recorded user text and its stored attachments. The response contains `text` and `images`. For an input still in the queue, `GET /sessions/{id}/queued/{input_command_id}/draft?workspace=...&agent=...` returns the same shape. History entries with attachments carry `has_images: true` so clients can load images on demand.
4. Connect to `/observe?workspace=...&agent=...&after=CURSOR` for NDJSON with commits after the snapshot. Add `include_agent_activity=true` with a selected Agent to receive sibling activity in the same subscription. Sibling text deltas and settlement previews are bounded, and sibling tool output is omitted. Agent summaries provide the last output or error preview when reconnecting. Omit `agent` to observe Session-wide. Update your resume cursor from committed records. Reconnect after the last committed cursor on disconnect or lag.

Committed observations set `live_commit` for events beyond the journal head captured when the stream attached. Use it to distinguish new events from catch-up when triggering notifications.

The selected Agent’s `agent.usage` contains cumulative token counts and counts of requests that reported input or output. `cache_measured_input_tokens` and `cache_measured_read_tokens` sum input and cache reads over the same requests with valid paired counts. When available, `latest_request` carries input and output usage, the known context window, the effective input limit (`input_limit_tokens`), and elapsed time for one request. `latest_context` carries the most recent input measurement for the current context, including its input limit when known. `measured_output_tokens` and `measured_elapsed_us` sum output and elapsed time for requests reporting both. `ttft_total_us` and `ttft_requests` give the sum and count of observed first-output delays. When measured, `latest_request.ttft_us` gives that request’s delay in microseconds. The snapshot's `context` field projects settings and limits for the next new request. [Terminal usage fields](cli.md#terminal-interface)

The snapshot’s `session_costs` sums all retained Agents at this cursor. `reported_nanodollars` and `estimated_nanodollars` are billionths of a US dollar. `unknown_requests` counts attempts with no known amount.

When available, `agent.turn_started_at_ms` is the latest Turn's first admission time in milliseconds since the Unix epoch. After settlement, `agent.turn_elapsed_ms` gives its final elapsed time in milliseconds. The committed `inputs_accepted` frame for a new Turn can also carry `turn_started_at_ms`.

`committed` lines contain `id` and `kind`, plus an Agent address, conversation entry or state-change indicator when applicable. `live` lines carry `agent`, `execution_id`, `turn`, `cursor` and a transient `event`. Match those identities to the current view and replace previews when committed results arrive. A `lagged` line carries `skipped` transient observations. The stream can also emit `heartbeat` or `error` lines. Durable state remains readable after lag.

`GET /sessions/{id}/history/destinations` accepts `workspace`, `agent`, and optional `before` and `limit`. It returns `points` newest first and an exclusive `next_before`. Each point gives its `event_id`, durable `turn`, display `number`, input `preview` when available, and `current_branch`. If `can_continue` is true, use `event_id` as the `history_jump` target. `prompt_event_id` identifies the original user message when available. Use the message draft endpoint with that event ID to retrieve the full text and images, including for saved Turns. A conversation-only switch pauses active execution if needed and preserves queued inputs.

`GET /sessions/{id}/history/destinations/{event_id}/files` accepts `workspace` and `agent`. It returns `changes`, `skipped` and the plan `fingerprint`. Each change includes `path`, `remove` and `lines` (added and removed, or null). Pass the approved fingerprint as `history_jump.file_restore` to apply the preview. Omitting it keeps the files.

A committed frame’s `delivery` reports queue changes. `accepted` carries `receipt_ids` (each input’s `receipt.event_id` in admission order) and the frame’s `turn` identifies the Turn admitting them, including steering admissions. `withdrawn` carries `input_id`, and `replaced` carries `input_id` and `replacement_id`. `message_rewind` and `history_jump` frames carry `rewind_command_id` so the initiating client can restore the unsent draft on commit. If several delegation results share a receipt ID, refresh the queue snapshot to see which requests remain pending.

A snapshot requested with `progress=true` may include `reply_preview` for the selected Agent. It carries `execution_id`, `turn`, optional `turn_number`, `phase`, `text` and `truncated`. The phase is `thinking`, `streaming` or `tool_arguments`. The text is a UTF-8 prefix of the active request's visible reply capped at 64 KiB. `truncated` means the reply has already exceeded the retained prefix. An optional `reasoning_preview` carries a bounded prefix of provider-visible reasoning text or a published summary for the selected Agent. Responses can supply this through typed reasoning or summary text in the stream or final output. Opaque reasoning state contributes activity and stays in provider replay. Live `reasoning_preview` events append to the text. Committed assistant entries can carry the same field.

Retry progress comes from durable [`runtime.model_retry` records](events.md#runtimemodel_retry-payload). `phase` identifies the retry stage and `will_retry` indicates whether the runtime plans another attempt. For `phase:"waiting"`, use `delay_ms` and the event timestamp `ts` to calculate the remaining delay.

For live native file and retained-output I/O, the snapshot may include `tool_io`, a map keyed by tool-call ID. Its phases are `waiting_for_capacity`, `waiting_for_worker`, `executing` and `confirming_after_timeout`. Live `tool_io` events carry the same phase and the call’s `id`. A recorded dispatch alone does not establish that a worker started.

At the same snapshot cursor, other Agents can also have `progress.phase` in their entries in `agents`. A `streaming` entry includes `progress.preview`, up to 512 UTF-8 bytes from the start of that Agent's active reply. Phases `thinking` and `tool_arguments` carry activity only.

The selected reply preview and matching `reply_preview` event include `output_bytes`, the visible reply bytes observed even beyond the retained prefix. `output_tokens`, when present, is the latest cumulative output count from the provider for that request. Live `model_output_usage` events update the same count for the selected Agent. A new request or retry starts its own counter.

On an Agent-scoped attachment with `include_agent_activity=true`, the stream can also send a `live` line with `event.type` set to `reply_preview`, the phase in `event.phase`, the prefix in `event.content` and the limit flag in `event.truncated`. Replace the matching in-memory preview with this prefix, then apply later deltas. The stream captures the prefix and begins following new deltas at the same attachment boundary. In this scope, live `thinking` and `tool_arguments` events indicate activity only. Tool execution begins at committed dispatch. Only committed records advance the resume cursor.

History entries carry a durable `id`, Agent address, optional Turn identity, its per-Agent display ordinal (`turn_number`) when known, and a `type` such as `user`, `assistant`, `tool_call`, `tool_result`, `question`, `permission`, `question_reply`, `permission_reply`, `status` or `error`. A `permission` entry includes `approval_kind` (`tool` or `script`) alongside its original `request`. A tool result can include a summary, structured details and a retained `output_id`. A committed frame can also carry the runtime `operation` or a `settlement` with the Turn result.

In a `user` entry, `agent` identifies the recipient and `source` carries the [input source](events.md#input-sources). Read the same field on `pending[].input` and on committed entries. Only `source.kind: "user"` denotes human input. For a delegated task and its result, match `source.identity.request` across the two conversations.

When present, `agent.pending_delegations` maps request IDs to recipient addresses until the delegator admits each result. The optional `waiting_for_delegation` field on the Agent and its summary identifies the specific request currently blocking progress. Other results can arrive first and stay queued. History and observation entries for accepted inputs include `values` when the delivery grants output references. The recipient’s `assignment` identifies the `sender` and `request` it is currently handling. Follow only matching assignments to find a question or approval blocking this Turn. The recipient may already have started another task by the time its previous result is admitted. When a delegator pauses for a specific result its status becomes `waiting`.

An active worker and its delegator share one server execution slot. If the sender fails while the worker is running, the worker keeps the slot. Other work can use it once everyone in the group has paused or finished. The server reserves capacity again before a reply or delegated result starts a worker.

An explicit interruption can produce a `status` entry with `status: "interrupted"`, the `execution_id`, `stop_source`, and the Turn identity and number when available. Its `text` holds up to 64 KiB of the interrupted reply, or is `null` if no visible text was retained. `truncated` indicates a longer partial reply. The raw journal can link its `turn.cancelled` event to the stop record with `stop_event_id`.

If the provider stream fails after emitting text, its `turn.interrupted` history entry includes `partial_reply` with up to 64 KiB of UTF-8 text and a `truncated` flag. Render it as interrupted output and replace the live preview. The separate `model.error` entry carries the provider diagnostic.

A settled Turn can have a `turn_summary` entry. An explicit interruption freezes the summary on the `status` entry with counters received up to the stop. Later accounting updates the Agent totals without rewriting that entry. The `turn_summary` object has `tool_calls`, the count of committed tool calls including calls awaiting authorization. Available measurements include `elapsed_ms` from admission to settlement, `input_tokens` and `output_tokens` when all model requests reported the corresponding count, and `cache_hit_percent` over requests with paired cache-read and input counts.

Agent snapshots and summaries include a nullable `title`. A committed `agent_renamed` operation sets `state_changed: true` without adding a conversation entry. Refresh the Agent summary to display its new title. The summary's `model` is the effective model ID, or `null` if unknown. While an execution has a bound configuration, it takes precedence over pending changes.

`assignment_task` previews the current `assignment` and clears when it ends. `admitted_task` and `queued_task` preview the latest admitted and still-queued task inputs independently. These excerpts are bounded, nullable and exclude question replies. Use `pending_inputs`, `questions` and `permission` for queue and decision state.

`questions` lists unresolved requests in creation order. Each carries `id`, `agent`, the original `turn`, `tool_call_id`, `text`, `options` and the boolean `required`. A required answer blocks final delivery. The Agent can keep working on independent steps. On reconnect, refresh the snapshot and use its cursor.

A `question_reply` history entry carries the original `turn`, `request_id`, `question_text`, `command_id` and `text`. The subsequent admission does not add another `user` entry. A separate message with identical text is still a separate event. [Waiting and replies](../how-it-works/sessions.md#waiting-and-replies)

A selected Agent with `resume_blocked:true` has an unconfirmed tool result that prevents normal advancement. Inspect `last_error` for the reason. A committed `interrupt` or `cancel` returns its command receipt even if later cleanup fails; the snapshot reports that failure separately.

A selected Agent can expose `job_cleanup_reviews`, the outstanding Job IDs in review order. Fetch the relevant Job to inspect its terminal result. An explicit `review_job_cleanup` command binds approval to its `job_id`. It releases that review while preserving the original Job and the queued input receipts.

To answer `ask_user` or a deferred tool authorization, use the request ID from the snapshot. Competing replies are checked against the exact pending request. Reopening a Session preserves pending requests and queued inputs. A dispatch without a confirmed result may have changed files or triggered a side effect. Inspect the workspace before continuing interrupted work. [Sessions](../how-it-works/sessions.md)

## Raw events and retained tool output

`/events?workspace=...&after=0&limit=100` returns `events` and `next_after`. The raw event page is for auditing. Each record has an `id` and `payload`. An optional `agent` filter applies within the scanned page, and `next_after` advances even if that page has no matches. See [Session events](events.md) for the journal schema.

To read older pages, pass `reverse=true` for the latest page or `before=<id>` for records strictly below that ID. Both return the page in ascending event order and report the oldest scanned ID in `next_before`. Use that ID to continue toward earlier history. Keep paging while the cursor advances, even on an empty filtered page. The Rust client accepts an optional Agent in both `events` and `events_before`. Approval records follow the Agent that owns the Turn.

Read a known tool output by its ID in `/outputs/{output_id}`, passing `workspace` and optionally `agent` (default `main`), `offset` and `max_bytes`. The Agent must own or have received the output. The response wraps the chunk in `output`. Pass `output.next_offset` to continue when `output.has_more` is true. [Retained output](tools.md)

## Background Jobs

Every Job route requires `workspace`. Authenticated hosts can use `GET /sessions/{id}/jobs` to browse the Session or add `agent` to restrict the list to one owner. The first page includes all running Jobs followed by up to 64 recent settled Jobs. Use a non-null `next_before` as `before` to retrieve earlier settled Jobs. Pages contain `jobs` ordered newest first in each group. Refresh the first page to see changes. Individual reads and cancellations require the owning `agent`. Model tools remain scoped to the caller. A Job lookup returns the snapshot directly, including the terminal `result` when available. Use `output_id`, when present, to read the retained command output through the output endpoint. An unknown Job ID or a Job belonging to another Agent returns `404` with `job_not_found`.

The Job cancellation query and execution stop commands accept `requester`. Send `user` for a direct user action or `host` (default) for automation. This attribution grants no permission. Stop records, tool facts and Job `result.stop_source` distinguish `user`, `host`, `agent`, `new_input`, `timeout`, `session_closed` and `unknown`. `new_input` means a script stopped before its next action to let the Agent handle a new message. It does not imply a user requested cancellation. Ordinary completion needs no source. Check terminal status, exit code or signal and `cleanup_incomplete` separately.

Observation frames report the operations `job_started`, `job_output_published`, and `job_finished`. A host watching Agent activity can refresh its visible list without receiving peer tool results. Errors `job_not_found` and `job_not_active` carry the requested `agent` and `job_id` in the optional string map `parameters`. Use the code to select an explanation and keep `message` for diagnostics.

The snapshot keeps the original display `title` across status changes. The `summary` describes the current execution state or terminal result.

Host Job snapshots may include `command`, a bounded `CommandInvocation` with the original `program` and literal `args`. Treat it like the owner’s tool input. Omit it for scripts and oversized invocations. Display it as data, never as an executable string. Model receipts and the Agent-scoped list do not include this extra field.

`elapsed_ms` measures from dispatch. A live lookup shows the elapsed time at observation. A terminal lookup returns the measured duration through settlement when available. `started_at` and `finished_at` are event cursors. `timeout_ms` gives the original total lifetime when recorded. A Job that reached its deadline and confirmed cleanup has status `timed_out`.

`DELETE /sessions/{id}/jobs/{job_id}` waits for the targeted execution to settle and returns the resulting snapshot. Repeating the request for a terminal Job returns its existing result. Both GET routes can read a closed Session without opening it. A DELETE for an unsettled Job in a Session that this server has not opened returns `409` with `job_not_active`.

The owning Agent's history and observation stream include a `job_finished` entry with `job_id`, `status`, `summary`, `stop_source`, `cleanup_incomplete`, the original `turn`, available `elapsed_ms`, any `output_id`, and, for command results, structured `command` duration and termination facts. This entry can arrive after its Turn settles.

## Named values

`GET /sessions/{id}/values?workspace=...&agent=...` returns `{ "values": [...] }`. Each item contains `name`, `kind`, and `reference` (`id`, `offset`, `bytes`). Read its payload through the output endpoint with the same Agent.

`PUT /sessions/{id}/values/{name}` takes a JSON body with `workspace`, `agent`, `source`, and optional `replace` (default `false`). The source object carries `kind` and `value`. Supported kinds are `text` for a UTF-8 string, `json` for a JSON value, `bytes` for an array of byte values, and `output` for an existing output ID. For a new Session, pass `create` with the initial `main` Agent configuration to save before the first input. The response contains the saved value metadata.

On `send` to an existing Agent, `values` can carry the selected `reference` objects. The command binds those exact references to the submitted input. [Named Session values](tools.md#named-session-values)

## Discover models and workspaces

`/models` returns `default_model` as a connection and model pair, plus `connections` and `models`. A subscription connection includes a `subscription_label` with an account alias and masked email when available. A model reports its `connection`, `model`, `purpose`, and resolved request URL, settings, capabilities and output, or a resolution error. `/models/resolve` accepts `connection` and `model` together for an explicit selection, and supports `reasoning_effort`, `service_tier`, `output`, and `max_output_tokens` overrides. The returned `selection` separates model declarations from the adapter's media support.

`/workspaces` returns `workspaces`. Pass an existing absolute directory as `workspace` to `/workspaces/resolve` to obtain the canonical path. `/workspaces/files` and `/workspaces/skills` also accept a `query` filter and return `paths` and `skills`, respectively. File matches are workspace-relative paths and Skill matches include names and descriptions.

Session `search` and the two workspace `query` filters match letters in order, ignoring case. Exact matches and prefixes come first. Searches with more than 16 distinct words match the full phrase literally. An empty filter preserves the usual order. `/workspaces/skills` ranks name matches ahead of description matches and returns the top 40 results.
