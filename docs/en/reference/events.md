# Session events

Run `kuku show SESSION_ID` for the latest saved answer. To investigate which Turn handled a message or whether a command ran, inspect `events.jsonl` in the Session directory.

## Reading events

```bash
kuku events SESSION_ID --limit 20 --json
kuku events SESSION_ID --kind tool.result --all --json
```

The first command prints the latest 20 records; the second lists all saved tool results. Each line on `stdout` is one record containing an increasing Session-local `id`, `kind`, and optional timestamp `ts`; pagination info goes to `stderr`.

- **Resume and filtering**: After a disconnect, pass the last committed `id` to `--after`. Use `--before` to page backward, `--agent` to filter by Agent, or `--file PATH --all --json` to read a local journal including sealed history. See [CLI](cli.md#kuku-events) · [Server API](server-api.md).

## Trace a receipt

```bash
kuku events SESSION_ID --kind runtime.operation --all --json
```

1. **Locate the Turn**: Find the first `inputs_accepted` record whose `record.receipt_ids` contains `receipt.event_id`. Use `record.turn` if present; otherwise use the acceptance event's `id` (multiple receipts may share a Turn).
2. **Verify settlement**: Match `record.address` and Turn in `turn_settled`, and read `status` (`idle` on success), `output`, `error`, and `usage` (the delivered answer may differ from the last `model.response`). If execution was stopped, also inspect `agent_stopped` and `record.interruption.turn`.
3. **Track open Turns**: Inspect `delegation_waiting`, `question_waiting`, `permission_waiting`, `script_permission_waiting`, and their corresponding replies, or query current outcomes directly with the [SDK receipt API](sdk.md#follow-an-input).

- **Batch admission and rewind**: Receipt IDs point to the event where an input was queued or replaced. Even with long command IDs, a single operation admits the entire batch in order; `message_indices` gives zero-based indices into `receipt_ids` that still need a message written on this admission; `message_rewind` lists withdrawn receipts in `removed_receipt_ids`.
- **Shared-receipt delegation results**: A single cancellation may emit multiple delegation results sharing the same receipt ID. For those result items only, `result_request_ids` and `removed_result_request_ids` list the original delegation receipt IDs in the same order; match by request when tracking a specific result.

## Trace a tool call

Link records for one call by Agent, Turn, and `tool_call_id`. For example, a deferred tool's `tool.call` looks like:

```json
{"tool":"call_tool","args":{"name":"mcp__repo__Second.echo","arguments":{"operation":"structured"}}}
```

- **Call-chain verification**: Model history retains the raw proposal. Look up `mcp__repo__Second.echo` in the submitted batch's `definitions`; prepared `args` are `{"operation":"structured"}`, permission and dispatch records both use the target tool name, and the original call ID pairs with a single `tool.result`. Dispatch requires matching preparation and authorization records; inconsistent records prevent reopening the Session.
- **Host results and `run_js`**: For captured host results, inspect `structured.tool`, MCP `structured.binding`, and `structured.output_ref`. Inside `run_js`, trace each `workspace.action` by parent call ID and `action_id` (external tools record exact names, including declared reads); check `facts.args_sha256` at dispatch and `facts.binding` for MCP. See [SDK decoding](sdk.md#workspace-execution).
- **Anomaly flags**: Check `outcome_unknown` (unconfirmed effect), `cleanup_incomplete` (unfinished cleanup), and `output_persistence_failed` (output save failure) separately under `structured` or nested action `facts`. If dispatch lacks a matching result or its effect is unknown, [verify before retrying](../how-it-works/permissions.md#recovery-and-side-effects).

## Record kinds

| Kind | What it records |
|---|---|
| `session.created` | Session identity, creation time, and initial default model. |
| `runtime.operation` | `record.operation` marks a Session state change: `agent_created` may include conversation `title`; `agent_renamed` records address and new title; `agent_created` or `execution_started` may carry `external_harness: true`. See [Session record definitions](../../../crates/kuku/src/session/runtime/record.rs). |
| `turn.started`, `message.user` | A new Turn and individual admitted messages (with [trusted sources](#input-sources)); also present for Turns with no model request. |
| `turn.interrupted`, `turn.cancelled` | Interruption reason and optional bounded `partial_reply`; or cancellation `stop_source` and optional `stop_event_id`. |
| `runtime.skill_catalog`, `context.skills` | Each new [Skill snapshot](skill-format.md#runtime-snapshotting) is split into `data` chunks indexed by `part` from 0; the following `context.skills` binds `catalog_id` to the Turn so later Turns reference it without repeating chunks. |
| `runtime.context_segment`, `runtime.context_admitted`, `runtime.step_prepared` | Frozen static context, appended messages, and prepared Step bounds. `body_hash` identifies the encoded request, and `input_skills` lists input-selected Skills; the first `runtime.step_prepared` or `runtime.compaction_finished` confirming a catalog update includes `catalog_changes` (`tools`, `skills`); when present, `tool_image_count` counts deduplicated tool images attached to the request. |
| `runtime.model_dispatched`, `model.response`, `model.error` | Built-in HTTP providers record dispatch after completing local auth and request construction (the marker alone cannot confirm server receipt); pair responses or errors by Agent, `turn`, and `request_id`. `model.error` records error category in `error_kind` and diagnostic in `message` (projected as `code` and `text` in `/history`). |
| `runtime.provider_report`, `runtime.model_usage`, `runtime.provider_replay` | Provider metadata, usage accounting, and protocol-native continuation data when available. |
| `runtime.model_retry`, `runtime.tool_arguments_rejected` | [Retry phases](#runtimemodel_retry-payload) and invalid tool arguments discarded before execution. |
| `runtime.model_rejected` | Provider rejection for context limit (followed by a [compaction attempt](../how-it-works/sessions.md#model-context-and-compaction)). |
| `runtime.compaction_started`, `runtime.compaction_finished`, `runtime.checkpoint_file_changes` | Compaction trigger and outcome: on success, includes new `segment`, `summary`, and estimated input tokens before/after, with file changes linked to that segment; on failure, check `continues_with_previous_context`. |
| `tool.call` | Call proposal with `tool`, raw `args`, `request_id`, `index`, and `tool_call_id`. |
| `runtime.tool_batch_submitted` | `origin` (`model` / `harness`), `request_id`, ordered `tool_call_ids`, and `definitions` mapping each target tool name to its definition fingerprint (`null` for unknown tools). |
| `runtime.tool_prepared` | Final `args`, `source_fingerprint` binding ordered input sources and target `workspace`, plus `binding` for MCP calls. |
| `permission.requested`, `permission.allow`, `permission.deny` | Authorization request or decision for a tool and call ID (decisions include `source`; denials include `reason`). |
| `runtime.tool_dispatched`, `tool.result` | Pre-execution dispatch marker and [paired result](tools.md#reading-a-tool-result). A Harness decline emits a `blocked` result per call (`structured.kind: "not_dispatched"`, `structured.source: "harness"`). |
| `workspace.action` | Operation inside `run_js`; match `action_id` within `tool_call_id` and inspect `tool`, `target`, `status`, and `facts`. |

### Counting large tool results

This section covers `runtime.context_admitted` context-injection records (deferred tool directory, tool-result batch trimming, project instructions) and cross-line chunk reassembly.

- **`tool_directory`**: Lists deferred tools or groups them by source; appended to the end of active context when the catalog changes.
- **Inspecting what the model actually saw (`origin: "tool_results"`)**: Check the confirmed `runtime.context_admitted` record. Even when `tool.result.truncated` is `false`, the [batch budget](sdk.md#limits-and-accounting) may shorten previews (original `tool.result` remains intact; shortened JSON previews carry `batch_truncated: true`).
- **Project-instruction records (`origin: "project_instructions"`)**: Confirmed `runtime.context_admitted` records store rendered text and `instructions` (directory, state, source hashes), where the latest visible entry per directory wins; confirmation records may also carry `recent_dirs` (including directories that previously had no rules) for later checks.
- **Cross-line chunk reassembly**: When a Step's tool results exceed the single-line journal cap, read `block_offset` parts in order for the same Agent, `segment`, and `ordinal`; all `block_count` blocks together count as **1 message** in `context_head`. Seeing offset 0 again restarts that message; confirmed only by a matching `runtime.step_prepared` or successful `runtime.compaction_finished`. The SDK handles reassembly automatically on reopen.

## Input sources

- **Delivery metadata (`message.user`)**: `conversation` is the recipient; optional `delivery.channel` records the client label on user inputs and question replies (grants no permissions); `delivery.command_id` links the original input; `delivery.steering` marks admission into an existing Turn; `delivery.values` carries output references separately from `text` (Jobs still return output and console references this way when previews are shortened, without adding grants or extending retention; pasting a reference into text grants no access). Queues and [server history](server-api.md#snapshot-history-and-observation) share the same source structure.
- **Durability boundary**: `events.jsonl` alone recovers receipts, [named value](sdk.md#named-values) metadata, granted permissions, and admitted messages. Reading raw bytes requires keeping the `outputs/` directory (if a capture is missing, the SDK can still verify delivery receipts, but reading or attaching it to a new input fails with `Error::OutputUnavailable`).

| `source.kind` | `source.identity` |
|---|---|
| `user` | Omitted for human input |
| `question_reply` | Object with `request`, original `turn`, `question`, and `required` |
| `host`, `external` | Host or external source name |
| `agent` | Session address of an ordinary message sender |
| `job` | Background Job ID |
| `delegation` | Object with delegating `agent` and request ID `request` |
| `result` | Object with responding `agent`, matching request ID `request`, and `status` (`completed`, `failed`, `cancelled`, or `withdrawn`) |

For example, `{"kind":"result","identity":{"agent":"reviewer","request":"r1","status":"completed"}}` identifies the reply to `r1` (verify actual delivered content separately).

- **Question, Memory, and MCP binding records**:
  - **Questions**: `runtime.operation` includes `question_requested`, `question_waiting`, and `question_replied`; subsequent `message.user` retains the source, and correlated replies render once.
  - **Memory**: `memory_publishing` and `memory_mode_publishing` record intent only—refresh the UI on `memory_updated` or `memory_mode`; inspect `record.updates` in `memory_updated` for saved changes and suggestions, and `update_memory` tool results for tool failures.
  - **MCP tool locking**: Turns with selected MCP tools record `mcp_tools_selected` (names and definition fingerprints); after reopen, that Turn may invoke only tools whose name and fingerprint match connections supplied by the host.

## `runtime.model_retry` payload

- **Usage deduplication and overflow protection**: Count reported usage once per Agent, `turn`, `request_id`, and 1-based `attempt` (failed attempts before a successful retry may still report tokens or cost; TTFT and TPS count successful attempts only). If token or cost totals would overflow, `runtime.model_usage` retains the raw measurement with `usage_error: "counter_overflow"`, skipping that entry in affected Turn/Agent totals while other counters and subsequent attempts continue normally.

| Field | Type | Meaning |
|---|---|---|
| `kind` | string | Always `runtime.model_retry`. |
| `agent`, `request_id` | string | Agent address and prepared request ID. |
| `turn` | integer | Owning Turn. |
| `failed_kind` | enum | `authentication`, `permission_denied`, `quota_exhausted`, `context_too_large`, `invalid_request`, `rate_limited`, `timeout`, `provider_unavailable`, `transport`, `internal`, `unknown`, or `invalid_response`. |
| `phase` | enum | `waiting` (logged before sleep), `started` (logged before redispatch), or `stopped`. |
| `failed_attempt`, `max_attempts`, `attempt` | integer | 1-based counters. In `waiting`/`started`, `attempt` is the upcoming attempt and `failed_attempt` is the previous failure; in `stopped`, they are the final failure and current failed call respectively. |
| `delay_ms` | integer | Backoff in milliseconds during `waiting`; `0` otherwise. |
| `will_retry` | boolean | `true` for `waiting`/`started`; `false` for `stopped`. |
| `message` | string | Bounded, sanitized error text (no credentials or terminal control chars). |
| `status` | HTTP `u16` or null | HTTP status code when known. |
| `stop_reason` | enum or null | `non_retryable`, `attempt_limit`, `request_budget`, `disabled`, or `stream_started`; `null` before stop. |
| `ts` | timestamp string | Event timestamp. |

- **Retry count and special cases**: A `started` record counts as one provider retry. A `waiting` record with `recovery: "regenerate_tool_arguments"` indicates separate argument regeneration after `runtime.tool_arguments_rejected`, omitting `status` and `stop_reason`. A `model.response` with `stop_reason` set to `length` interrupts the Turn directly without dispatching its tool calls.

## Live deltas vs. committed records

Text deltas and progress notices are transient; rely on the journal for saved answers and results. Tool results may carry `structured.stop_source` and `job_finished` operations may carry `result.stop_source`; check [stop attribution](server-api.md#background-jobs) separately from outcome and cleanup. See [file layout](file-layout.md#session-layout).
