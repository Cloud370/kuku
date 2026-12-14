# Session events

Each Session writes one `events.jsonl` journal. Every row has a Session-local increasing `id`, a `kind`, and a timestamp `ts`. Cursors point to committed history; correlate work across Agents by combining Agent address, Turn, and request or tool-call ID.

## Reading events

```bash
kuku events SESSION_ID --limit 20 --json
```

Outputs one JSON record per line to `stdout` and prints the next-page flag/cursor to `stderr`. Use `--before` for older records, `--after` to scan forward, `--agent` / `--kind` to filter, or `--file <path> --all --json` to export a local journal (including sealed history). [CLI](cli.md#kuku-events) · [Server API](server-api.md)

## Record kinds

| Kind or group | What it records |
|---|---|
| `session.created` | Session metadata. |
| `runtime.operation` | Durable state transitions keyed by `record.operation`: `session_claimed`, `agent_created`, `agent_configured`, `input_delivered`, `inputs_accepted`, `input_withdrawal`, `turn_settled`, `execution_started`, `agent_stopped`, `agent_resumed`, plus pending requests and replies. |
| `turn.started`, `message.user`, `model.response`, `model.error` | Turn inputs and provider outcomes. The [input source](#input-sources) identifies who sent each message. `turn.completed`, `turn.interrupted`, and `turn.cancelled` mark terminal states. |
| `context.skills` | The content-addressed Skill catalog for a Turn, identified by `catalog_id`, with any bootstrap Skill names. |
| `runtime.context_segment`, `runtime.context_admitted`, `runtime.step_prepared` | Frozen static context, newly admitted messages, and prepared Step bounds (`body_hash` identifies the encoded request). |
| `runtime.checkpoint_file_changes` | A batch of recorded file changes added by a checkpoint, linked by `segment`. The model receives a bounded preview. |
| `runtime.provider_report`, `runtime.model_usage`, `runtime.provider_replay` | Provider metadata, token counters, and protocol-native continuation payloads when available. |
| `runtime.model_retry` | `waiting`, `started`, and `stopped` retry phases for a prepared request (see payload schema below). |
| `model.recovery` | One-time output-limit recovery retry for a direct `Query` (`attempt`, `max_attempts`, `reason`, `from_request_id`, `to_request_id`, and recovery-notice provenance). |
| `tool.call`, `runtime.tool_prepared`, `runtime.tool_dispatched`, `tool.result` | Requested tool call, bound args/definition, pre-side-effect dispatch, and recorded result (denied calls have a result without a dispatch). |
| `permission.requested`, `permission.allow`, `permission.deny` | Deferred authorization request and decision for a tool call; resumable wait/reply state lives in `runtime.operation`. |
| `handoff` | Compaction summary boundary used to open a successor context segment. |

Model responses and errors record the Agent address in `conversation`. Prepared Steps and provider reports use `agent`, and Session operations place the target inside `record`. Read an Agent snapshot for current state. [Session records](../../../crates/kuku/src/session/runtime/record.rs) · [Session SDK](sdk.md)

Read `stop_source` on `turn.cancelled` and the `agent_stopped` record. A `stop_event_id` links the Turn to the stop request. A tool can report `structured.stop_source` and a `job_finished` record can carry `result.stop_source`. Keep [stop attribution](server-api.md#background-jobs) separate from the actual outcome and cleanup. The owning Agent receives bounded feedback in the next normal context update. This does not add a human message.

## Input sources

On `message.user`, `conversation` identifies the recipient. When present, `delivery.command_id` links the message to its delivery. Read `source` to identify the author and purpose. `delivery.values` holds any granted output references separately from `text`. During context assembly the runtime renders them as `<kuku_output_refs>`. Pasting that tag in a message grants no access. The queue and [server history](server-api.md#snapshot-history-and-observation) use the same structure.

| `source.kind` | `source.identity` |
|---|---|
| `user` | Omitted for human input |
| `question_reply` | Object with `request`, original `turn` and `question` for a user's answer |
| `question_default` | Same correlation for a runtime assumption after the deadline |
| `host`, `external` | Host or external source name |
| `agent` | Sender's Session address for an ordinary message |
| `job` | Background Job ID |
| `delegation` | Object with the delegating `agent` and `request` ID |
| `result` | Object with the responding `agent`, matching `request` ID and `status` (`completed`, `failed`, `cancelled` or `withdrawn`) |

For example, `{"kind":"result","identity":{"agent":"reviewer","request":"r1","status":"completed"}}` identifies the answer to `r1`. A completed Turn still needs a check of the actual work.

Question operations in `runtime.operation` include `question_requested`, `question_extended`, `question_waiting`, `question_replied` and `question_defaulted`. The subsequent `message.user` admission retains the source. Render a linked answer once. Memory uses `memory_updated` and `memory_mode`. Inspect `record.updates` in a `memory_updated` operation for saved changes and suggestions. Inspect the `update_memory` tool result for a failed tool action.

## `runtime.model_retry` payload

`runtime.model_retry` is stored as an `EventPayload::Unknown` JSON object:

| Field | Type | Meaning |
|---|---|---|
| `kind` | string | Always `runtime.model_retry`. |
| `agent`, `request_id` | string | Agent address and prepared request ID. |
| `turn` | integer | Owning Turn. |
| `failed_kind` | enum | `authentication`, `permission_denied`, `quota_exhausted`, `context_too_large`, `invalid_request`, `rate_limited`, `timeout`, `provider_unavailable`, `transport`, `internal`, `unknown`, or `invalid_response`. |
| `phase` | enum | `waiting` (logged before sleep), `started` (before redispatch), or `stopped`. |
| `failed_attempt`, `max_attempts`, `attempt` | integer | One-based counters. `attempt` is the upcoming attempt in `waiting`/`started` and the final failed attempt in `stopped`; `failed_attempt` is the prior failed call when retrying and the current failed call when stopped. |
| `delay_ms` | integer | Backoff wait in `waiting`; `0` in `started` and `stopped`. |
| `will_retry` | boolean | `true` for `waiting`/`started`, `false` for `stopped`. |
| `message` | string | Bounded, sanitized error text (no credentials or terminal escape codes). |
| `status` | HTTP `u16` or null | HTTP status when known. |
| `stop_reason` | enum or null | `non_retryable`, `attempt_limit`, `request_budget`, `disabled`, or `stream_started`; `null` before stop. |
| `ts` | timestamp string | Event timestamp. |

Attempt counters include `started` rows, not `waiting` or `stopped`.

## Live deltas vs. committed records

Text deltas and progress notices are transient; the journal holds settled replies, tool results, and retained output references. After reconnecting, resume from your last committed cursor. A `runtime.tool_dispatched` without a matching `tool.result` means the action may already have modified the workspace. [Sessions](../how-it-works/sessions.md) · [File layout](file-layout.md)
