# Session events

Use `kuku show SESSION_ID` for the latest saved answer. To find out which Turn handled your message or whether a command ran, inspect the Session's `events.jsonl`.

## Reading events

```bash
kuku events SESSION_ID --limit 20 --json
kuku events SESSION_ID --kind tool.result --all --json
```

The first command prints the last 20 records. The second lists saved tool results. Each line on `stdout` has an increasing Session-local `id` and a `kind`. Where present, `ts` is the timestamp. Pagination goes to `stderr`.

After a disconnect, pass the last committed `id` to `--after`. Use `--before` for older records, `--agent` to narrow the search, or `--file PATH --all --json` to read a local journal including sealed history. [CLI](cli.md#kuku-events) · [Server API](server-api.md)

## Trace a receipt

```bash
kuku events SESSION_ID --kind runtime.operation --all --json
```

1. Find the first `inputs_accepted` operation whose `record.receipt_ids` contains your `receipt.event_id`. Use `record.turn` if present. Otherwise the acceptance event’s `id` names the new Turn. Several receipts can share it.
2. Match `record.address` and the Turn on `turn_settled`. Read `status`, `output`, `error` and `usage`. A successful settlement has status `idle`. The delivered answer can differ from the last `model.response`. For a stopped execution also check `agent_stopped` and `record.interruption.turn`.
3. For an open Turn, inspect `delegation_waiting`, `question_waiting`, `permission_waiting` or `script_permission_waiting` and the corresponding replies. Use the [SDK receipt API](sdk.md#follow-an-input) to resolve the current outcome.

The receipt ID is the event that queued the input or its replacement. A single operation admits the batch in order, even with long command IDs. `message_indices` gives the zero-based positions in `receipt_ids` that still need a message on this admission. A `message_rewind` lists withdrawn receipts in `removed_receipt_ids`.

A single cancellation can produce several delegation results with the same receipt ID. For just those result entries, `result_request_ids` and `removed_result_request_ids` list the original delegation receipt IDs in the same order. Match the request when following a specific result.

## Trace a tool call

Match records by Agent, Turn and `tool_call_id`. For example, a deferred call can start with the following `tool.call` fields.

```json
{"tool":"call_tool","args":{"name":"mcp__repo__Second.echo","arguments":{"operation":"structured"}}}
```

The model history keeps that proposal. Look up `mcp__repo__Second.echo` in the submitted batch’s `definitions`. The prepared `args` are `{"operation":"structured"}`. Permission and dispatch records name the target. The original call ID pairs it with one `tool.result`. Dispatch requires matching preparation and permission. Inconsistent records prevent reopening.

For a captured host result, inspect `structured.tool`, `structured.binding` for MCP and `structured.output_ref` for the stored bytes. Inside `run_js`, follow each `workspace.action` by its parent call ID and `action_id`. External actions record the exact tool name, including for declared reads. Look for `facts.args_sha256` at dispatch and `facts.binding` for MCP. [SDK decoding](sdk.md#workspace-execution)

Check `outcome_unknown`, `cleanup_incomplete` and `output_persistence_failed` separately under `structured` or the nested action’s `facts`. They flag an unconfirmed effect, unfinished cleanup and a failure to save output, respectively. If dispatch has no matching outcome or the effect is unknown, [check before retrying](../how-it-works/permissions.md#recovery-and-side-effects).

## Record kinds

| Kind | What it records |
|---|---|
| `session.created` | Session identity, creation time and initial default model. |
| `runtime.operation` | `record.operation` names a Session state change. `agent_created` can include a conversation `title`. `agent_renamed` records the address and new title. `agent_created` or `execution_started` can carry `external_harness: true`. See [Session records](../../../crates/kuku/src/session/runtime/record.rs). |
| `turn.started`, `message.user` | A new Turn and individual admitted messages with [trusted sources](#input-sources). These also exist for Turns without a model request. |
| `turn.interrupted`, `turn.cancelled` | Interruption reason and optional bounded `partial_reply`, or cancellation with `stop_source` and an optional `stop_event_id`. |
| `runtime.skill_catalog`, `context.skills` | Each new [Skill snapshot](skill-format.md#runtime-snapshotting) is split into `data` chunks numbered by `part` from zero. The following `context.skills` associates `catalog_id` with a Turn. Later Turns can reference it without repeating the chunks. |
| `runtime.context_segment`, `runtime.context_admitted`, `runtime.step_prepared` | Frozen static context, appended messages and prepared Step bounds. `body_hash` identifies the encoded request. `input_skills` lists input selections. The first `runtime.step_prepared` or `runtime.compaction_finished` confirming a catalog update includes `catalog_changes` (`tools`, `skills`). | When present, `tool_image_count` counts tool images attached to this request after deduplication.
| `runtime.model_dispatched`, `model.response`, `model.error` | For built-in HTTP providers, dispatch starts after local authentication and request construction. A marker alone cannot confirm receipt by the provider. Match the response or failure by Agent, `turn` and `request_id`. |
| `runtime.provider_report`, `runtime.model_usage`, `runtime.provider_replay` | Provider metadata, accounting and protocol-native continuation data when available. |
| `runtime.model_retry`, `runtime.tool_arguments_rejected` | [Retry phases](#runtimemodel_retry-payload) and invalid tool arguments discarded before execution. |
| `runtime.model_rejected` | Provider rejection for context size before a [compaction attempt](../how-it-works/sessions.md#model-context-and-compaction). |
| `runtime.compaction_started`, `runtime.compaction_finished`, `runtime.checkpoint_file_changes` | Trigger and outcome. A successful finish includes the new `segment`, `summary` and estimated input tokens before and after compaction. File changes link to the segment. After failure, check `continues_with_previous_context`. |
| `tool.call` | A proposal with `tool`, original `args`, `request_id`, `index` and `tool_call_id`. |
| `runtime.tool_batch_submitted` | `origin` (`model` or `harness`), `request_id`, ordered `tool_call_ids` and `definitions` mapping each target name to a fingerprint or `null` for an unknown tool. |
| `runtime.tool_prepared` | Final `args`, a `source_fingerprint` binding the ordered input sources and target `workspace`, plus `binding` for MCP. |
| `permission.requested`, `permission.allow`, `permission.deny` | Request or decision for a tool and call ID. Decisions include `source`. Denials include `reason`. |
| `runtime.tool_dispatched`, `tool.result` | Pre-execution dispatch marker and [paired result](tools.md#reading-a-tool-result). A Harness decline produces one `blocked` result per call with `structured.kind` set to `not_dispatched` and `structured.source` set to `harness`. |
| `workspace.action` | An operation inside `run_js`. Match `action_id` within `tool_call_id` and inspect `tool`, `target`, `status` and `facts`. |

### Counting large tool results

A `tool_directory` message lists deferred tools or groups them by source. A changed directory is appended to the active context.

To see what the model received, read the confirmed `runtime.context_admitted` message with `origin: "tool_results"`. The [batch budget](sdk.md#limits-and-accounting) can shorten previews even when `tool.result.truncated` is false. The original `tool.result` stays intact. Shortened JSON previews carry `batch_truncated: true`.

A confirmed `runtime.context_admitted` with `origin: "project_instructions"` records the rendered message and `instructions` with its directory, state and source hashes. The latest visible entry for that directory takes precedence. A confirmation can also record `recent_dirs` for later checks, including directories that previously had no rules.

A Step can return more tool results than fit on one journal line. Read the `block_offset` parts in order for the same Agent, `segment` and `ordinal`. Together they contain `block_count` blocks and count as one message in `context_head`. A new part at offset zero restarts that message. Only a matching `runtime.step_prepared` or successful `runtime.compaction_finished` confirms it. The SDK handles this when you reopen a Session.

## Input sources

On `message.user`, `conversation` is the recipient. Optional `delivery.channel` records the client label for user inputs and question replies. The label grants no authority. `delivery.command_id` links to the input and `delivery.steering` marks admission into an existing Turn. `delivery.values` carries output references separately from `text`. A Job returns its own output and console references this way, even when its preview is shortened. This adds no access grant and keeps the usual retention period. Pasting a reference into text grants no access. The queue and [server history](server-api.md#snapshot-history-and-observation) use the same source structure.

Restoring `events.jsonl` alone recovers receipts, [named value](sdk.md#named-values) metadata, grants and admitted messages. Keep the Session’s `outputs/` files to read the original bytes. If a capture is missing, the SDK can still verify its delivery receipt. Reading it or attaching it to a new input fails with `Error::OutputUnavailable`.

| `source.kind` | `source.identity` |
|---|---|
| `user` | Omitted for human input |
| `question_reply` | Object with `request`, original `turn`, `question` and `required` |
| `host`, `external` | Host or external source name |
| `agent` | Sender's Session address for an ordinary message |
| `job` | Background Job ID |
| `delegation` | Object with the delegating `agent` and `request` ID |
| `result` | Object with the responding `agent`, matching `request` ID and `status` (`completed`, `failed`, `cancelled` or `withdrawn`) |

For example, `{"kind":"result","identity":{"agent":"reviewer","request":"r1","status":"completed"}}` identifies the answer to `r1`. Verify the actual work separately.

Question operations in `runtime.operation` include `question_requested`, `question_waiting` and `question_replied`. The subsequent `message.user` admission retains the source. Render a linked answer once. `memory_publishing` and `memory_mode_publishing` record intent. Refresh the view on `memory_updated` or `memory_mode`. Inspect `record.updates` in a `memory_updated` operation for saved changes and suggestions. Inspect the `update_memory` tool result for a failed tool action.

For a Turn with selected MCP tools, `mcp_tools_selected` records their names and definition fingerprints. On reopen, only matching tools from connections supplied by the host can run in that Turn.

## `runtime.model_retry` payload

Count reported usage once per Agent, `turn`, `request_id` and one-based `attempt`. A failed attempt can report tokens or a charge before the retry succeeds. Only successful attempts contribute to TTFT and TPS.

If a token or cost counter would overflow, the `runtime.model_usage` event keeps the original measurement and sets `usage_error` to `counter_overflow`. The affected Turn or Agent total omits that measurement. Other counters and later attempts still contribute.

Use these fields to follow provider retries of a prepared request.

| Field | Type | Meaning |
|---|---|---|
| `kind` | string | Always `runtime.model_retry`. |
| `agent`, `request_id` | string | Agent address and prepared request ID. |
| `turn` | integer | Owning Turn. |
| `failed_kind` | enum | `authentication`, `permission_denied`, `quota_exhausted`, `context_too_large`, `invalid_request`, `rate_limited`, `timeout`, `provider_unavailable`, `transport`, `internal`, `unknown`, or `invalid_response`. |
| `phase` | enum | `waiting` (logged before sleep), `started` (before redispatch), or `stopped`. |
| `failed_attempt`, `max_attempts`, `attempt` | integer | One-based counters. `attempt` is the upcoming attempt in `waiting`/`started` and the final failed attempt in `stopped`. `failed_attempt` is the prior failed call when retrying and the current failed call when stopped. |
| `delay_ms` | integer | Backoff in `waiting` and `0` otherwise. |
| `will_retry` | boolean | `true` for `waiting`/`started`, `false` for `stopped`. |
| `message` | string | Bounded, sanitized error text (no credentials or terminal escape codes). |
| `status` | HTTP `u16` or null | HTTP status when known. |
| `stop_reason` | enum or null | `non_retryable`, `attempt_limit`, `request_budget`, `disabled`, or `stream_started`. `null` before stop. |
| `ts` | timestamp string | Event timestamp. |

Count a provider retry when its `started` record appears. A `waiting` record with `recovery: "regenerate_tool_arguments"` identifies a separate regeneration after `runtime.tool_arguments_rejected`. It omits `status` and `stop_reason`. A `model.response` with `stop_reason` set to `length` interrupts the Turn without dispatching its calls.

## Live deltas vs. committed records

Text deltas and progress notices are transient. Use the journal for saved answers and results. A tool result can carry `structured.stop_source` and a `job_finished` operation can carry `result.stop_source`. Read [stop attribution](server-api.md#background-jobs) separately from the outcome and cleanup. [File layout](file-layout.md#session-layout)
