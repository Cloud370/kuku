# Server API

The terminal and script clients share the same HTTP Session contract. The server owns execution exclusively and resolves workspaces, model selections, and provider credentials on its host; execution continues when observers disconnect, and reconnecting resumes the stream. See [Run the server](../guides/run-the-server.md).

## Authentication and versions

- **Bearer auth**: Protected endpoints require `Authorization: Bearer TOKEN` (including on loopback). Explicitly started services use the configured access token; the default server tool policy trusts authenticated users and allows file and command tools.
- **Public probe and denials**: `GET /health` requires no authentication and returns `ok: true` with the server build `version`. Clients use the current contract directly; missing or invalid credentials return `401` with `auth_required`. Managed services also validate the loopback host and any request-supplied Origin.

## Endpoints

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/health` | Liveness probe and build version |
| `GET` | `/service/status` | Effective service identity and runtime state |
| `GET` | `/service/model-default-plan` | Validate a local file-only default-model change plan against the managed service config |
| `POST` | `/service/restart` | Ask a managed service to release Sessions and shut down cleanly for replacement |
| `POST` | `/service/browser-ticket` | Issue a one-time ticket for the browser Web client (requires Bearer auth) |
| `POST` | `/service/browser-session` | Exchange a ticket to establish a browser Web client session (public endpoint) |
| `GET` | `/sessions` | List retained Sessions (supports `workspace` or `search` filters) |
| `DELETE` | `/sessions/{id}` | Delete a closed Session |
| `POST` | `/sessions/{id}/commands` | Submit a durable command |
| `GET` | `/sessions/{id}/receipts/{command_id}` | Look up a committed command receipt |
| `GET` | `/sessions/{id}/agents` | Get summaries of all Agents in the workspace's Session |
| `GET` | `/sessions/{id}/snapshot` | Get Agent and queue snapshot at a committed cursor |
| `GET` | `/sessions/{id}/memory` | Read editable Memory documents on demand for the selected Agent |
| `GET` | `/sessions/{id}/history` | Read conversation entries before or after a cursor |
| `GET` | `/sessions/{id}/history/destinations` | List Turns where messages can be edited or conversation continued |
| `GET` | `/sessions/{id}/history/destinations/{event_id}/files` | Preview verifiable workspace file changes after a finished Turn |
| `GET` | `/sessions/{id}/history/rewinds/{rewind_event_id}` | Read-only expansion of one committed message rewind group (leaves active history unchanged) |
| `GET` | `/sessions/{id}/observe` | Subscribe to committed records, workspace permission changes, and live transient progress after a cursor (NDJSON) |
| `GET` | `/sessions/{id}/events` | Paginate raw committed facts for auditing |
| `GET` | `/sessions/{id}/events/{event_id}/draft` | Read original text and image attachments of a committed user message |
| `GET` | `/sessions/{id}/queued/{input_id}/draft` | Read original text and image attachments of a queued user message (`input_id` matches original `command_id`) |
| `GET` | `/sessions/{id}/outputs/{output_id}` | Bounded read of retained tool output |
| `GET` | `/sessions/{id}/jobs` | List Session background Jobs (filterable by owning Agent) |
| `GET` | `/sessions/{id}/jobs/{job_id}` | Query a single Job snapshot and available result |
| `DELETE` | `/sessions/{id}/jobs/{job_id}` | Cancel a Job and return its terminal snapshot |
| `GET` | `/sessions/{id}/values` | List named values for the selected Agent |
| `PUT` | `/sessions/{id}/values/{name}` | Bind a named value or explicitly replace its source |
| `GET` | `/models` | Fetch the configured model catalog |
| `GET` | `/models/resolve` | Resolve effective settings for a candidate Agent config |
| `GET` | `/sessions/{id}/permissions` | List pending approvals (with `kind`, `request`, optional `job_id`, and `blocks_turn` indicating whether that Turn is blocked) |
| `GET` / `PUT` | `/workspaces/permissions` | Read or set the workspace permission mode |
| `GET` | `/workspaces/permissions/observe` | Subscribe to workspace permission mode changes (NDJSON pushing `workspace_permission` and `heartbeat`) |
| `GET` | `/workspaces` | List workspaces |
| `GET` | `/workspaces/resolve`, `/workspaces/files`, `/workspaces/skills` | Resolve server paths, or search workspace files and Skills |

- **Service status and orderly restart**: `/service/status` returns `version`, `instance_id`, `pid`, effective `data_dir` and `config_path`, `draining`, and `busy`; file-backed services also return `config_sha256` (loaded file revision) and `config_default_model` (default connection and model resolved from it). `POST /service/restart` returns `202` when writers have been released and shutdown is in progress; `409` with `service_busy` lists unfinished work (including running Jobs) in `busy`. Managed clients wait for the old process to release its service lease before starting the replacement.
- **Default-model change validation**: `GET /service/model-default-plan` is available only on managed services with a loaded config file (requires Bearer auth), accepting `connection`, `model`, and `config_sha256` query parameters. The service checks the connection and exact model ID in its own environment and returns `config_sha256` plus `register_previous_default` when the old default must be explicitly preserved, enabling concurrency-safe local config edits. The check is file-only and returns `Cache-Control: no-store`.
- **Permissions and pending approvals**:
  - `/sessions/{id}/permissions` aggregates pending approvals across Agents in the Session (including scripts and background Jobs). The Web client displays request ownership and submits replies to `request.conversation`; refresh the list after reconnecting or when another client approves.
  - Both `/sessions/{id}/permissions` and `/workspaces/permissions` take `workspace` as a query parameter. Workspace permission mode is a JSON string (`"full"`, `"ask"`, or `"read-only"`), with `GET` returning `null` when unsaved; `PUT` accepts a mode string and applies it immediately to open Sessions for that workspace.
  - Each `approvals` item has `kind` set to `tool` (direct tool call) or `script` (in-script operation); treat request IDs as opaque strings. Owning `job_id` and `blocks_turn` may change while waiting. Reply with a `reply_permission` command targeting the corresponding Agent and request ID.

## Commands and receipts

Choose a unique Session ID and `command_id` before the first send. The body must contain the server's absolute `workspace` path, target `agent` address, and `command_id`; include `create` to configure the initial Agent when sending to a new Session.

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

- **Initial config and switching**: `create: {}` uses Session defaults, and the server enables [Agent Memory writes](../how-it-works/memory.md) for `main` by default. Explicit model selection requires both `connection` and exact `model` ID in `create` (e.g., `{"connection":"work","model":"your-model-id"}`); switch existing Agents with `configure`. Agent context and settings persist across clients. See [SDK model selection](sdk.md#operations).
- **Input attachments and channel label**:
  - `channel` (optional on `send`, `replace_queued`, `reply_question`): up to 64 UTF-8 bytes with at least one letter or digit, allowing internal spaces and `.-_+`; omit when unknown. Visible to the model—never put credentials in it or use it for authorization.
  - `images` (optional on `send`): array of `{label, offset, data}`, where `label` matches `text` at UTF-8 byte `offset`, and `data` is base64-encoded PNG/JPEG. Up to 4 images per message, ≤ 1 MiB each before encoding; owned by the recipient Agent and admitted only by image-capable routes. Command identity covers both text and image contents.
  - `source_dir` (optional per image, e.g. `"docs/screens"`): forward-slash-separated workspace-relative directory, ≤ 4,096 UTF-8 bytes (omit for root or unknown source). Included in command identity and used at submission to match workspace [project instructions](config.md#prompt-files-and-project-instructions); image bytes always come from `data`.

| Command `type` | Additional fields | Behavior |
|---|---|---|
| `send` | `text`, optional `timing`, `create`, `values`, `original_message` | Durable delivery. Default `steer` allows joining the current Turn at a safe boundary; `next_turn` waits for the next Turn. `original_message` is a visible user message event ID; one receipt confirms both history rewind and replacement delivery. |
| `create_agent` | optional `config` (default `{}`), `title` | Create an Agent at the addressed path with independent context. |
| `rename_agent` | `title` | Change the addressed Agent's conversation title without triggering execution. |
| `configure` | `config` | Change model or default settings at a safe boundary. |
| `set_context_limit` | `session` (boolean), `tokens` (positive integer or `null`) | Set or reset the context input limit; `session: true` updates the shared limit for inheriting Agents while `agent` still names an existing Agent for the receipt. |
| `reply_question` | `request_id`, `text` | Reply to the exact matching pending question. |
| `memory` | `action` | Review memory changes, edit entries, or set project Memory mode. |
| `reply_permission` | `request_id`, `allow` | Decide the exact matching pending authorization. |
| `withdraw` | `input_command_id` | Withdraw a queued input, or return its current status. |
| `replace_queued` | `input_command_id`, `text`, optional `image_markers` | Replace a queued input's text and attachments while keeping queue position and timing. |
| `rewind_message` | `target_event_id`, optional `text` | Rewind to before the specified user message without changing workspace files; if `text` is supplied, it must match stored text. |
| `history_jump` | `target_event_id`, optional `file_restore` | Continue the selected Agent's conversation from the finished Turn at that settlement cursor. |
| `compact` | — | Compact earlier context for the selected idle or interrupted Agent; track progress and outcome via `compaction` history entries; use a new `command_id` to retry after failure. |
| `restore_context` | — | Undo the selected Agent's latest still-active compaction while preserving visible messages. |
| `advance` | — | Explicitly resume advancing Agent execution. |
| `review_job_cleanup` | `job_id` | Confirm review of a pending Job's terminal cleanup state, clearing the `job_cleanup_reviews` block while preserving the original Job and queued receipts. |
| `cancel` | `execution_id`, optional `requester` (default `host`) | Stop the observed execution, await cleanup, and pause queued inputs. |
| `interrupt` | `execution_id`, optional `requester` (default `host`) | Interrupt the observed execution and continue eligible queued inputs after successful cleanup without retrying the interrupted Turn. |

- **Receipt shape**: Success responses contain top-level `ok`, `receipt` (`command_id`, `event_id`, `agent`), and `replayed`; input commands also return top-level `status` (`queued` / `accepted` / `withdrawn`). Durable receipts confirm delivery only; Turn admission and settlement are recorded separately by the runtime.
- **Rust client and extension fields**: Use `Action::CreateAgent { config, title }` / `Action::RenameAgent { title }` in the Rust client (following [title rules](sdk.md#operations); `title` sits alongside `config` on creation, and `agent` still takes the address after a rename). Use `config_patch` to modify config while sending to an existing Agent; add `create_agent_if_missing: true` when scripts need to create missing Agents in an existing Session; pass `prompts_dir` (absolute server path to custom Prompts) for new Sessions; use `bootstrap_skill` on `send` to attach a Skill at the admission boundary.
- **Replacing queued attachments**: Each item in `replace_queued`'s `image_markers` gives an original attachment `label` and new UTF-8 byte `offset`; omitted items are removed. The commit records a new receipt and withdraws the original input together. If the original input is already admitted or absent from the queue, returns `409` with `input_not_queued`.
- **Idempotent replay and lost-response recovery**: If no response arrives, query `/receipts/{command_id}` with `workspace` (missing returns `404` + `receipt_not_found`). Resend with the original Session, Agent, `command_id`, and payload (including original `channel`); replaying a committed command returns the original receipt, while a conflicting intent with the same `command_id` returns `409`. Add `?replay_only=true` to check replay only, returning `receipt_not_found` if uncommitted.
- **Shutdown recovery and error codes**: Replaying a saved approval does not resume execution (if the server exited after persisting the decision, call `advance` once capacity returns); resending a previously queued input while an Agent is stopped keeps it queued. Error bodies use `{"ok":false,"code":"...","message":"..."}` (some also include `parameters`): `400` invalid argument, `403` permission denied (`permission_denied`), `404` resource not found, `409` conflict (including stale execution ID or mismatched reply), `413` history page or single entry exceeds 1 MiB response budget (`history_page_too_large` / `history_entry_too_large`), `429` execution capacity exhausted, `503` service draining (`service_draining`), `507` output quota exceeded (`output_quota_exceeded`). Keep the original `command_id` when retrying uncertain deliveries.

### Memory actions

- **Snapshot view (`agent.memory`)**: Contains supplied documents (`supplied`), skipped scopes (`unavailable`), recent changes (`updates`), and project mode (`mode`). Each document has `scope`, `version`, filtered `content` that entered context (display this to users), and inspectable `entries` (retaining original text, `origin`, and file `reference` even when `stale`). Each update has `id`, `status` (`saved` / `suggested` / `rejected` / `undone`), `change`, and observed document `version`. Tool errors appear in the tool result.
- **On-demand reads**: `GET /sessions/{id}/memory?workspace=...&agent=...` (both parameters required) returns `{"ok":true,"workspace":"...","documents":[...]}`. The returned `workspace` is the selected Agent's project path and may differ from the outer Session workspace; `main` returns global and project documents, while other Agents return project documents only. Edits require the matching document `version`.
- **Submitting changes**: Send `type: "memory"` with `action` in a standard command envelope. `edit` and `set_mode` require copying the returned `workspace` verbatim into `action.workspace`; if the Agent switched projects, the edit is rejected even with matching document versions—reload, reconfirm, and submit a new command. Reuse a `command_id` only for the exact same action and target.

| `action.kind` | Required fields and rules |
|---|---|
| `set_mode` | `workspace` and `mode` (`auto`, `suggest`, or `off`). |
| `accept`, `reject`, `undo` | `id` of a matching recent update on that Agent. |
| `edit` | `workspace`, `scope` (`project` / `global`), `version`, and single-line `before` and `after` without list markers (`before: null` to add, `after: null` to delete; `version` may be `""` when adding). Only `main` may manage `global`. |

## Snapshot, history and observation

Clients follow these four steps to build and maintain a consistent view:

### 1. Read snapshot (`/snapshot` and `/agents`)

Query `GET /sessions/{id}/snapshot?workspace=...&agent=...` (missing Agent returns `404` + `agent_not_found`); use `/agents?workspace=...` when only all summaries and cursor are needed.

- **Base fields**: `session_id`, `session_default_model`, `workspace`, committed `cursor`, selected `agent` snapshot, `agents` summaries, `pending` inputs (each with `receipt` and `input`), and effective model `selection` (resolution failure returns `selection_error`). When an execution has a pending config change, `pending_selection` or `pending_selection_error` is also returned; in open Sessions, `cleaning_up: true` appears when a `stopped` Agent's executor is still cleaning up.
- **Agent identity and routing**: Every snapshot and summary includes durable `creation_event_id` (independent of name and activity ordering) and nullable `title` (`agent_renamed` sets `state_changed: true` without adding a conversation entry; refresh summaries to update). Summary `model` is the effective model ID (`null` if unknown; bound config during execution takes precedence over pending edits). `last_model_route` holds an endpoint digest and `service_tier` (`null` for provider default). Snapshots also carry execution ID, pending `questions`, and pending `permission`.
- **Live phase (`progress=true`)**:
  - `progress.phase` values: `waiting_for_model`, `thinking`, `streaming`, `tool_arguments`, `running_tools`, `waiting_for_job` (includes `job_id` for an auto-promoted foreground tool blocking the next model step), `retrying_model`, `retry_stopped`, `retry_decision_unknown`.
  - **Retry details**: Retry phases include a `retry` object (attempt count, failure kind, request ID, and policy metadata; `will_retry: false` when stopped), sourced from durable [`runtime.model_retry` records](events.md#runtimemodel_retry-payload) (with `phase` and `will_retry`; during `phase: "waiting"`, compute remaining delay from `delay_ms` and `ts`).
  - **Reply preview (`reply_preview`)**: Contains `execution_id`, `turn`, optional `turn_number`, `phase` (`thinking` / `streaming` / `tool_arguments`), `text` capped at 64 KiB UTF-8, `truncated`, total visible `output_bytes`, and optional cumulative `output_tokens` (live `model_output_usage` updates the same count; resets on new requests or retries). Optional `preparing_file_contents: true` (also in live `tool_arguments` / `reply_preview`) indicates only that the provider identified a file-writing tool—not that writing has started.
  - **Reasoning preview (`reasoning_preview`)**: Optional bounded prefix of provider-visible reasoning text or summary (Responses provides this via typed stream or final fields; opaque reasoning counts as activity only and stays in provider replay; live `reasoning_preview` appends text, and committed `assistant` entries may also include it).
  - **Native I/O phase (`tool_io`)**: Keyed by tool-call ID with phases `waiting_for_capacity`, `waiting_for_worker`, `executing`, `confirming_after_timeout` (live `tool_io` events carry phase and `id`; dispatch alone does not prove a worker started).
  - **Sibling Agents**: Other entries in `agents` at the same cursor may carry `progress.phase`; `streaming` also includes up to 512 UTF-8 bytes in `progress.preview`, while `thinking` and `tool_arguments` indicate activity only.
- **Usage, cost, and Turn duration**:
  - `agent.usage`: cumulative tokens and counts of requests reporting input/output; `cache_measured_input_tokens` / `cache_measured_read_tokens` sum requests with valid paired counts; `latest_request` provides single-request input/output, context window, `input_limit_tokens`, duration, and `latest_request.ttft_us` (microseconds) when measured; `latest_context` holds the latest input measurement for the current context and known limit; `measured_output_tokens` / `measured_elapsed_us` sum requests reporting both; `ttft_total_us` / `ttft_requests` track time to first token. Snapshot `context` projects settings and limits for the next new request. See [terminal usage fields](cli.md#terminal-interface).
  - `session_costs`: sum across all retained Agents at the same cursor, with `reported_nanodollars`, `estimated_nanodollars` (billionths of a dollar), and `unknown_requests`.
  - **Turn duration**: `agent.turn_started_at_ms` is the Unix millisecond timestamp of the latest Turn's first admission, and `agent.turn_elapsed_ms` is its settled elapsed time (ms); committed `inputs_accepted` frames for new Turns may also carry `turn_started_at_ms`.
- **Delegation, pending items, and recovery state**:
  - **Delegation tracking**: `agent.pending_delegations` maps request IDs to recipients until the delegator admits each result; `waiting_for_delegation` (optional on both Agent and summary) identifies the request currently blocking progress (status is `waiting` while waiting; other results may arrive and queue first). Recipient `assignment` identifies the current `sender` and `request`; trace only matching delegations when diagnosing blocking questions or approvals. See [delegated work](../how-it-works/sessions.md#delegated-work) for scheduling and slot rules.
  - **Task excerpts and pending items**: `assignment_task` (cleared when delegation ends), `admitted_task`, and `queued_task` are bounded nullable excerpts excluding question replies; rely on `pending_inputs`, `questions` (in creation order, with `id`, `agent`, `turn`, `tool_call_id`, `text`, `options`, `required`; required questions block final delivery without blocking independent work; refresh snapshots and adopt their cursor on reconnect), and `permission` for queue and pending state.
  - **Blocked and cleanup review**: `resume_blocked: true` means an unconfirmed tool result blocks advancement (see `last_error`); committed `interrupt` / `cancel` return receipts even if later cleanup fails, which snapshots report separately. `job_cleanup_reviews` lists Job IDs awaiting review in order; after checking terminal state, submit `review_job_cleanup` (bound to `job_id`) to clear the block. Answer `ask_user` or pending authorizations using snapshot request IDs; concurrent replies are validated individually. Reopening preserves pending requests and queued inputs; unconfirmed dispatches may already have modified the workspace, so inspect before continuing. See [Sessions](../how-it-works/sessions.md).

### 2. Page through history (`/history`)

Query `GET /sessions/{id}/history?workspace=...&agent=...&before=CURSOR_PLUS_ONE&limit=...` for the latest page in ascending order up to the snapshot. Valid `limit` range is `1..=256` (default `40`), with a 1 MiB response-body cap per page (overage returns `413`). Page older with `next_before` → `before` (exclusive), and newer with `next_after` → `after` (exclusive; bounded scans hitting their cap may return an empty page with a continuation cursor).

- **Active history and rewind groups**: `entries` contains active conversation only; `rewind_groups` (default empty) summarizes each group with `rewind_event_id`, original-position `target_event_id`, `agent`, and optional `turn_number`. Group headers share the page budget with active entries at the target's original timeline position, keeping co-located headers together in both scan directions; if headers alone exceed `limit`, they occupy a dedicated page (subject to the byte cap).
- **Common fields and entry types**: Each record carries durable `id`, `agent`, optional `turn` / `turn_number` / `ts` (RFC 3339) / `turn_started_at_ms`, and `type`:

| `entry.type` | Key fields and projection notes |
|---|---|
| `user` | `agent` is the recipient, `source` is the [input source](events.md#input-sources) (same shape as `pending[].input`; only `source.kind: "user"` is human input; match delegated tasks and results on `source.identity.request`); includes `values` when output references are attached and `has_images: true` when images are attached. |
| `assistant` | Model-visible reply text; may carry `reasoning_preview` when the provider exposes reasoning. |
| `tool_call` / `tool_result` | Tool call and result; `tool_result` may include summary, structured details, and `output_id`. |
| `question` / `question_reply` | Question and reply; `question_reply` contains original `turn`, `request_id`, `question_text`, `command_id`, and `text`; subsequent admission adds no extra `user` entry (a separate user message with identical text remains its own event). See [waiting and replies](../how-it-works/sessions.md#waiting-and-replies). |
| `permission` / `permission_reply` | Authorization request and decision; `permission` includes `approval_kind` (`tool` / `script`) and original `request`. |
| `status` | Cancellation or interruption status (`status: "interrupted"` / `"cancelled"`). Explicit interruption includes `execution_id`, `stop_source`, `text` (up to 64 KiB or `null`), and `truncated` (raw journal links `turn.cancelled` via `stop_event_id`), freezing `turn_summary` on that entry. Raw `turn.interrupted` (failure after streaming text) also projects as `type: "status"` (`status: "interrupted"`), storing reason in `text` plus `partial_reply` (up to 64 KiB UTF-8) and `truncated` (for rendering interrupted output and replacing previews). |
| `error` | Raw `model.error` projection with `code` (from raw journal `error_kind`), `text` (provider diagnostic), and `request_id`. |
| `retry` | Retry decision entry with a structured `retry` object (consult snapshot for current activity). |
| `catalog_changed` / `compaction` | Catalog change or context compaction record; if compaction commits first, changes merge into `compaction`. Both list only affected categories (`tools` and/or `skills`) in `catalog_changes`. |
| `turn_summary` | Settled Turn summary: `tool_calls` (including calls awaiting authorization), available `elapsed_ms`, `input_tokens` / `output_tokens` when all model requests reported them, and `cache_hit_percent` from paired counts (late accounting after explicit interruption updates Agent totals without rewriting frozen entries). |
| `job_finished` | Background Job terminal entry; fields listed under [Background Jobs](#background-jobs). |

- **User-message picker and draft reads**: `/history?user_only=true` returns previews up to 512 characters and empty `rewind_groups` (pages hitting the byte budget may be short while still providing `next_before`). Fetch raw full text and images on demand: `GET /sessions/{id}/events/{event_id}/draft?workspace=...&agent=...` for committed messages, and `GET /sessions/{id}/queued/{input_id}/draft?workspace=...&agent=...` for queued messages (`input_id` is the original command ID). Both return `{text, images}`.

### 3. Expand rewind groups and jump history

- **Expand rewind group**: `GET /sessions/{id}/history/rewinds/{rewind_event_id}?workspace=...&agent=...&before=...&limit=...` (`agent` required and must match the group; `before` exclusive; `limit` same as `/history`, `1..=256`, default `40`), returning `entries` and `next_before` with the same projection as normal history. Overlapping ranges assign each record to the first applicable rewind for the same Agent; read-only expansion never changes active history or model context, and subsequent rewinds never remove earlier group pages.
- **Jump destinations**: `GET /sessions/{id}/history/destinations` (`workspace`, `agent`, optional `before`, `limit` `1..=256`, default `40`) returns newest-first `points` and exclusive `next_before`. Each point includes `event_id`, `turn`, display `number`, optional `preview`, `current_branch`, `can_continue` (when `true`, `event_id` is usable as `history_jump` target), and optional `prompt_event_id` (pass to the draft endpoint for full text and images, including saved Turns). Conversation-only switches pause active execution as needed and preserve queued inputs.
- **File-restore preview**: `GET /sessions/{id}/history/destinations/{event_id}/files` (`workspace`, `agent`) returns `changes` (`path`, `remove`, added/removed `lines` or `null`), `skipped`, and `fingerprint`. Pass the confirmed `fingerprint` as `history_jump.file_restore` to restore files, or omit to leave files untouched.

### 4. Subscribe to live observation (`/observe`)

Connect to `GET /sessions/{id}/observe?workspace=...&agent=...&after=CURSOR` for an NDJSON stream after the snapshot (omit `agent` to observe the entire Session). Advance the resume cursor only from committed records; on disconnect or lag, reconnect from the last committed cursor.

| Frame `type` | Key fields and handling |
|---|---|
| `committed` | `id`, `kind`, and as applicable `agent`, conversation `entry`, `state_changed`, `operation`, `settlement`. `live_commit` marks new commits beyond the attached journal head (distinguishing new events from catch-up replay). `delivery` reports queue changes: `accepted` (`receipt_ids` in admission order of each input's `receipt.event_id`, plus `turn` including steering), `withdrawn` (`input_id`), `replaced` (`input_id`, `replacement_id`); `message_rewind` / `history_jump` carry `rewind_command_id` to restore drafts; refresh queue snapshots when multiple delegation results share a receipt ID. |
| `live` | `agent`, `execution_id`, `turn`, `cursor`, optional `turn_number`, and transient `event` (match IDs and replace previews when committed results arrive). With `include_agent_activity=true` on a single-Agent subscription, receives sibling Agent activity (text deltas and settlement previews capped at 512 bytes, tool outputs omitted, summaries supply the last preview on reconnect). |
| `workspace_permission` | `mode` (`"full"` / `"ask"` / `"read-only"` / `null`); pushed on attach and when workspace permission mode changes. |
| `lagged` | `skipped` count of dropped transient observations; durable state remains intact. |
| `heartbeat` / `error` | Keepalive heartbeat or stream-level error. |

Common `event.type` values inside `live` frames:

| `event.type` | Key fields and semantics |
|---|---|
| `text` | `content`: visible reply text delta (truncated to 512 bytes for sibling Agents). |
| `reasoning_preview` | `content`: appended reasoning text or summary delta in single-Agent subscriptions. |
| `reply_preview` | `event.phase`, `event.content`, `event.truncated`, `output_bytes`, `output_tokens`, and optional `preparing_file_contents`; replace the in-memory preview in place before appending subsequent deltas (prefix capture and new-delta subscription share the same attach boundary). |
| `model_output_usage` | `output_tokens`: updates cumulative output token count for the selected Agent's current request. |
| `tool_io` | `id`, `phase`: live phase of native file or retained-output I/O. |
| `thinking` / `tool_arguments` | Activity phase only (`tool_arguments` may carry `preparing_file_contents: true`); tool execution is still anchored on committed dispatch. |

## Raw events and retained tool output

- **Raw journal audit**: `GET /sessions/{id}/events?workspace=...&after=0&limit=100` returns `events` (each with `id` and `payload`) and `next_after`; valid `limit` range is `1..=256` (default `100`). Optional `agent` filters within each scanned page; `next_after` advances even when there are no matches. See [Session events](events.md) for journal structure.
- **Reverse pagination**: Pass `reverse=true` for the latest page, or `before=<id>` for records strictly below that ID; records within a page stay in ascending ID order, with the oldest scanned ID in `next_before`. Continue paging while the cursor advances (even if a filtered page is empty). Rust client `events` and `events_before` both accept an optional Agent; approval records are filed under the Agent owning the Turn.
- **Retained output reads**: `GET /sessions/{id}/outputs/{output_id}` takes `workspace` and optional `agent` (default `main`), `offset`, and `max_bytes` (the Agent must own or have been shared the output). Data chunk sits under `output`; when `output.has_more` is `true`, pass `output.next_offset` to continue. See [retained output](tools.md).

## Background Jobs

Every Job route requires `workspace`.

- **List and query**:
  - `GET /sessions/{id}/jobs`: Authenticated hosts may query Session-wide or pass `agent` to restrict by owner. The first page lists all running Jobs first, followed by up to 64 recent settled Jobs; pass non-null `next_before` → `before` for earlier settled Jobs. Groups sort newest first; refresh the first page for updates.
  - `GET /sessions/{id}/jobs/{job_id}` and `DELETE /sessions/{id}/jobs/{job_id}` both require the owning `agent` (model tools are limited to the caller). Individual queries return the snapshot directly (including available terminal `result`; when `output_id` is present, read retained command output through the output endpoint). Unknown IDs or cross-Agent access return `404` + `job_not_found`. Both `GET` endpoints can read closed Sessions without opening them.
- **Cancellation and terminal states**: `DELETE` waits for settlement and returns the result snapshot; repeating on a terminal Job returns the existing result; calling `DELETE` on an unsettled Job in a Session not opened by this server returns `409` + `job_not_active`.
- **Requester and stop attribution**:
  - Cancellation query parameters and execution-stop commands accept `requester`: `user` (direct user action) or `host` (default, automation)—attribution only, grants no permission.
  - Stop records, tool facts, and Job `result.stop_source` distinguish `user`, `host`, `agent`, `new_input` (script paused before its next action to handle a new message, not a user cancel), `timeout`, `session_closed`, and `unknown` (omitted on normal completion). Check terminal state, exit code or signal, and `cleanup_incomplete` separately.
- **Snapshot fields and observation events**:
  - Observation frames report `job_started`, `job_output_published`, and `job_finished` so hosts can refresh lists without receiving sibling tool bodies. Errors `job_not_found` and `job_not_active` return requested `agent` and `job_id` in the optional string map `parameters` (pick copy by `code`, keeping `message` for diagnostics).
  - Snapshots keep the original `title` (unchanged across states) and current/terminal `summary`. Host snapshots may include bounded `command` (`CommandInvocation` with `program` and literal `args`, same visibility as the owning Agent's tool input; omitted for scripts and oversized commands; display as data only, never execute). `elapsed_ms` measures from dispatch (elapsed at observation while running, total through settlement when terminal); `started_at` / `finished_at` are event cursors; `timeout_ms` is the original total deadline; timed-out Jobs with confirmed cleanup have status `timed_out`.
  - The owning Agent's history and observation stream include a `job_finished` entry (`job_id`, `status`, `summary`, `stop_source`, `cleanup_incomplete`, original `turn`, available `elapsed_ms`, optional `output_id`, plus structured `command` duration and termination facts for commands), which may arrive after the Turn settles.

## Named values

- **List**: `GET /sessions/{id}/values?workspace=...&agent=...` returns `{ "values": [...] }`, each item containing `name`, `kind`, and `reference` (`id`, `offset`, `bytes`); read bytes via the output endpoint using the same Agent.
- **Save and replace**: `PUT /sessions/{id}/values/{name}` accepts `{workspace, agent, source, replace?}` (`replace` defaults to `false`). `source` has `kind` and `value`, supporting four kinds: `text` (UTF-8 string), `json` (JSON value), `bytes` (array of byte values), and `output` (existing output ID). New Sessions may include `create` to configure the initial `main` Agent before the first input; the response returns saved metadata.
- **Bind to input**: When sending `send` to an existing Agent, pass selected `reference` objects in `values` to bind them to that input. See [named Session values](tools.md#named-session-values).

## Discover models and workspaces

- **`/models`**: Returns `default_model` (connection and model pair), `connections` (including `subscription_label` with account alias and masked email when available for subscription connections), and `models` (`connection`, `model`, `purpose`, plus resolved request URL, settings, capabilities, output, or resolution error).
- **`/models/resolve`**: Pass `connection` and `model` together for explicit selection, supporting overrides for `reasoning_effort`, `service_tier`, `output`, and `max_output_tokens`. Returned `selection` separates model declarations from adapter media support.
- **Workspace discovery**: `/workspaces` returns `workspaces`; `/workspaces/resolve` resolves an existing absolute directory passed as `workspace` to its canonical path; `/workspaces/files` and `/workspaces/skills` support `query` filtering, returning workspace-relative `paths` and name+description `skills` respectively.
- **Matching and ranking**: Session `search` and both workspace `query` filters match characters in order case-insensitively, prioritizing exact and prefix matches; queries with more than 16 distinct words match literally as a phrase; empty filters preserve original order. `/workspaces/skills` ranks name matches ahead of description matches and returns up to 40 entries.
