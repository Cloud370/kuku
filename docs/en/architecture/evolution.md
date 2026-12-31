# Core Evolution and Contract Boundaries

[Core direction](core-direction.md) is the single baseline for product and architecture commitments. This page adds **evolution ownership, implementation evidence entry points, high-risk boundary details, and external reference boundaries** without repeating baseline clauses or tracking task progress (see [Development](../contributing/development.md) for task tracking).

## Runtime and Harness evolution boundaries

Default and application Harnesses share the same public SDK for creation, input, configuration, advance/control, queries, and observation. They may decide context materials and activation policies, but never bypass durable admission, tool authorization, or cleanup (see [Agent loop architecture](agent-loop.md)). Keep ordinary internal responsibilities in cohesive single-crate modules; introduce adapters only where external capabilities genuinely vary.

| Typical evolution scenario | Harness-layer additions | Runtime guarantees |
|---|---|---|
| Independent delegation | Task brief, curated materials, recipient selection, result synthesis | New Agent with independent context, stable address, execution and message facts |
| Team / controlled discussion | Member list, optional task board, turn-taking and stop rules | Same Agents and direct delivery; optional enqueue-only without activation |
| Always-on assistant | Persistent timers / external ingress, cross-Session routing, Memory selection, notification policy | Reopenable state, correlated inputs, waiting, bounded execution, queryable results |
| Work-centered orchestration | External work IDs, dispatch, review, and completion rules | External references correlating inputs and results; Agent idleness never implies work success |

- **Late replies bind to original context**: A long-lived assistant name may route to different Sessions over time, but late replies or approvals still route to the original Session, Agent, and pending request—never to the newest Session behind that name.
- **Cross-boundary reconciliation**: Business records may live outside Session journals. Hosts reconcile across boundaries using SDK idempotency keys and observation cursors without distributed transactions.
- **Threshold for changing the baseline**: Rust signatures, event envelopes, numeric limits, and checkpoint layouts are engineering choices. Changing identity scope, mandating Task objects, switching to default forking, or weakening persistence guarantees requires explicitly revising [Core direction](core-direction.md) first.

## Implementation evidence entry points

Core runtime paths have public entry-point examples and targeted integration tests:

- [SDK example](../../../crates/kuku/examples/session_task.rs) — Public calls to open a Session and complete a task
- [Session runtime tests](../../../crates/kuku/tests/session_runtime.rs) — Concurrent Agents, deferred authorization, and cancellation
- [Context tests](../../../crates/kuku/tests/context_runtime.rs) — Verifies identical model inputs across reopen
- [Server integration tests](../../../crates/kuku-server/tests/session_execution.rs) — Verifies execution continues after observation clients disconnect

## Persistence and handoff details

- **Sealed journals, frame checks, and self-healing**: Eligible clean closes may atomically publish the journal as an embedded recovery checkpoint plus independently decodable gzip history frames, continuing subsequent appends on the plaintext tail. Reading sealed history must verify opened gzip frames. Corrupted or unusable recovery views rebuild from readable facts; after replay repairs an unusable embedded checkpoint, the next clean close atomically replaces it (exempt from the compaction size threshold, still subject to the checkpoint size cap).
- **Concurrent read isolation and standalone listing**: Read-only scans hold a fixed file handle and committed boundary, never blocking the writer from opening or appending; writer recovery for one Session never blocks access to another. History reads share immutable Turn ownership and message previews in the committed index (queries copy evidence on demand; commits update only affected index entries). Session listing reads summaries and Agent states directly from sealed journals without depending on execution or history indexes, falling back to scanning committed events only when data is missing or unavailable.
- **Compaction budget and handoff floor**: Reserve output space before calculating available input-token share; transport request byte limits are handled separately. Generate handoffs only at tool-batch settlement boundaries. If summarization fails, the original segment remains authoritative and raw logs plus retained outputs stay queryable under existing rules. Completed user rounds stay intact or record their outcome (including delivered reply) in the checkpoint, and structured file mutations travel with the checkpoint.
- **Pre-stream overflow fallback**: If the Provider rejects an oversized request before streaming begins (even if local pressure was below threshold), enabled auto-compaction may generate one checkpoint at that boundary and retry a smaller replacement request (the rejected attempt is logged separately while preserving current inputs). Failures after streaming starts go to existing termination handling. Rewinding past summarized work invalidates the corresponding checkpoint and restores surviving history.
- **Handoff evidence and corrections**: Successor segments preserve unfinished user inputs as admitted plus runtime notices after the latest task response. Handoffs record verified outcomes, next steps, shortest verified locations (such as path + symbol or output ID + byte range), running Job references, and a deduplicated changed-file list; an optional brief corrections section ties failures or explicit corrections to evidence.

## Verification and real cost accounting

Verify contracts with a few mature benchmark cases plus targeted fault injection and real cost breakdowns—never build an evaluation platform:

- **Lean benchmark set**: Pick 3–5 cases from a mature benchmark (such as the [Harbor task format](https://docs.harborframework.com/tasks/overview)), preserving original task, environment, and grader while recording adaptation points. Lightweight adapter scripts stay outside SDK runtime dependencies. Strictly separate infrastructure failures, runtime failures, and Agent task failures; small samples are diagnostic only.
- **Required contract matrix**: Exercise real storage, authorization, and execution paths covering idempotency and single chain, competing writers / tail corruption / unknown side effects, multi-connection independent routing, independent context and prefix replay, conflicting edits and large outputs, and durable waiting across reopen.
- **Real cost measurement**: Report uncached input, cache read/write, output, actual/estimated cost, and user-visible latency separately, distinguishing first exploration from continuation. Never substitute cache hit rate or cumulative tokens for real cost, and never promise a fixed Provider cache hit rate (see [Testing](../contributing/testing.md) for workflow).

## Interaction evolution requiring separate decisions (undecided proposals, not current defaults)

These interaction directions are not yet default runtime behavior. Settle product decisions and add acceptance tests before implementing:

- **Yielding execution**: Keep fast results inline. Before expanding [foreground Job interleaving](../../../crates/kuku/tests/session_jobs.rs), settle ownership, cancellation, and final delivery. Allowing an Agent to explain an action before approval requires pairing the entire batch of call results first (with an explicit deferred receipt when needed); the action stays suspended and real results deliver separately—never fake a pending decision with a recovery-time missing-result notice.
- **Concurrent approvals**: While A runs and B awaits approval, show B immediately during exploration. Allow independent C when order and capacity permit; keep C waiting if it depends on B; reject late approvals after cancellation or replacement.
- **Optional automatic review**: Preserve mandatory constraints of manual and read-only modes. Check tool and target limits before applying existing authorization. For operations the Host permits AI review on, persist the exact action and asynchronously review it against trusted user intent, attributing decision-maker and rationale, and re-verify before dispatch. Prompt only once when uncertain, review fails, or human consent is required; skip a second prompt on auto-allow. Keep the [permission gate](../../../crates/kuku/src/permission/runtime.rs) fast—no mandatory reasoning, custom sandbox, or user-authored command rules.
- **User takeover**: Grounded in "explain what this command will change first, and let me decide"—reply before executing and drop late auto-approvals. Requires separately settling yieldable tool scope, takeover detection, changes invalidating pending actions, and side-effect thresholds for auto-approval.

## Reference evidence and borrowing boundaries

External sources below corroborate individual contracts only; they do not dictate kuku's package layout, SDK vocabulary, security model, or default scheduling:

- **DSH source revision `39163dd30f703a79079e2d2446545cff3c453738`** ([Agent loop](https://github.com/deepseek-ai/deepseek-harness/blob/39163dd30f703a79079e2d2446545cff3c453738/packages/core/agent-loop/README.md) · [Team](https://github.com/deepseek-ai/deepseek-harness/blob/39163dd30f703a79079e2d2446545cff3c453738/packages/team/agent-team/README.md) · [Model capabilities](https://github.com/deepseek-ai/deepseek-harness/blob/39163dd30f703a79079e2d2446545cff3c453738/packages/llm/llm/src/types.ts)): Borrow prepared requests, lifecycle ownership, and Teams reusing ordinary Subagents; reject dual identity systems and full-plugin assembly.
- **Anthropic, [Building always-on agents](https://claude.com/resources/articles/building-always-on-agents)**: Borrow event-driven work and durable waiting; reject databases, long-lived daemons, and second executors.
- **Superagent prototype revision `8c32a9dc5d72c033816c6a8110b37f40cf94fba4`** ([Domain model](https://github.com/deepseek-ai/dsh-superagent-prototype/blob/8c32a9dc5d72c033816c6a8110b37f40cf94fba4/docs/001-domain.md) · [Side-effect queue](https://github.com/deepseek-ai/dsh-superagent-prototype/blob/8c32a9dc5d72c033816c6a8110b37f40cf94fba4/src/app/effects.ts) · [Design principles](https://github.com/deepseek-ai/dsh-superagent-prototype/blob/8c32a9dc5d72c033816c6a8110b37f40cf94fba4/docs/000-philosophy.md)): Borrow work/execution separation, durable side-effect intent, and routing to existing owners; keep Ticket/Mandate/Subscription platforms and GitHub-specific logic outside the core.
