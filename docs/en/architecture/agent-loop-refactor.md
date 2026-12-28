# Agent loop architecture

The [Agent loop](../how-it-works/agent-loop.md) separates policy from execution. The Harness chooses what to do with the available evidence. The Session decides whether an action may run and records its outcome. A Turn can finish without a model request. See the [Rust SDK examples](../reference/sdk.md#choose-the-next-action) for a coordinator and a batch reviewer.

## Execution ownership

| Owner | Responsibility |
|---|---|
| [Session driver](../../../crates/kuku/src/session/runtime/driver.rs) | Maintain each Agent's inbox and context across Turns. Serialize commits through one journal writer, allow one advancing execution per Agent and settle the Turn against its admitted inputs and usage. |
| [Harness](../../../crates/kuku/src/session/runtime/harness.rs) | Use a borrowed `Turn` to request a model Step, delegate to an existing Agent, wait for a specific reply or deliver an answer. Review each complete model proposal before preparation. |
| [Turn worker](../../../crates/kuku/src/query/run.rs) | Advance the chosen action, drain owned work on failure or cancellation and report completion, a committed pause, a permission request, cancellation or failure to the driver. |
| [Step](../../../crates/kuku/src/query/step.rs) | Bind one logical model request to its admitted context, tools, route and settings. Bound technical retries within that Step. Each stream owns its transport buffers. |
| [Tool batch](../../../crates/kuku/src/query/batch.rs) | Keep the submitted calls, queue, active slots, approval references and result pairing together. Overlap independent work within capacity and order conflicts. |
| [Host](../reference/sdk.md#host-adapters) | Grant capabilities, supply policy and reviewers, route external inputs and manage timers. The address `main` confers no general authority over other Agents. |

The server and embedded Hosts use the same SDK. [Interactive clients](interactive-clients.md) can disconnect without stopping work. Model and tool I/O, Harness decisions and observer delivery run outside the writer's critical section.

The default Harness uses the same operations as application Harnesses. Both share [Prompt assets, context preparation and provider adaptation](prompt-assembly.md), native Skills, tools, JavaScript and Jobs. [Package discovery](extension-runtime.md) contributes Skills only. The default guidance covers coding, Shell, scripting and verification. Code and Personal can share it. A long-lived assistant can route work among Agents while preserving the original Session, Agent and request for every reply.

## Decision boundaries

- **Capacity.** The Host limits independent executions. The Session decides whether an input can wake its Agent. While the Agent waits, a new message for the next Turn cannot trigger a different queued reply. Checking an approval receipt cannot start work. If the process stopped after saving the decision, explicitly advance the original Agent when capacity is available.
- **Evidence for decisions.** The Harness can inspect the latest completed batch in proposal order and read individual results on demand. It can also follow delegations in dispatch order, including admitted replies and retained output references. Both views use existing Session facts. Neither requires a full journal scan. Runtime bounds a batch refusal like any other tool preview and marks truncation.
- **Recovery.** A recorded cancellation retires the accepted input even if cleanup is interrupted. Withdrawal covers a retry queued for readmission. A stop request and the actual tool outcome are separate facts. Only eligible wake requests can start a waiting worker. A question reply alone cannot release a foreground workspace action.
- **Context continuity.** A retry keeps unconsumed calls and results paired across Turn boundaries. Rewind excludes withdrawn history before charging replay budgets. Undoing a checkpoint cannot authorize a new endpoint.
- **Admission and settlement.** [Session admission](../../../crates/kuku/src/session/runtime/boundary.rs) commits inputs before the Harness sees them. Runtime rechecks the execution identity on commit. A worker can release a waiting Turn for another execution to resume. An exit without a valid outcome is an error. [Input receipts](../../../crates/kuku/src/session/runtime/receipts.rs) follow the original Turn across worker changes.
- **Waiting and delivery.** Runtime admits an eligible reply or records the wait under the same lock as delivery. Waiting consumes no model slot. Delivery can replace a draft and must preserve every call/result pair. Runtime checks [required questions](../../../crates/kuku/src/session/runtime/questions.rs) before settling and releases remaining [delegation dependencies](../../../crates/kuku/src/session/runtime/delegation.rs) at settlement.
- **Model requests.** Only the Harness requests another logical Step. A retry keeps the prepared input. A size rejection can trigger a [checkpoint](../how-it-works/sessions.md#model-context-and-compaction) over that input. New steering, route changes and fresh Job timing belong at a later boundary.
- **Execution.** [Action preparation and authorization](../../../crates/kuku/src/query/runtime_tools.rs) follow batch submission. One call can cause any number of workspace actions. A grant resumes the original prepared action through the same policy check. Runtime rechecks permission mode and ownership at dispatch. A failed authorization returns a bounded error without dispatch. Only Runtime records action results. A batch must account for every call before the next model request. A Job can take ownership of live work. The [startup projection](../../../crates/kuku/src/context/runtime/startup.rs) keeps full arguments only for unpaired calls. Historical evidence stays in the journal. [Recovery](../../../crates/kuku/src/query/lifecycle.rs) distinguishes authorization, dispatch and results. See [side effects](../how-it-works/permissions.md#recovery-and-side-effects).

## Acceptance for extensions

Put a new algorithm in the Harness, host policy in the Host and protocol translation in the adapter. Extend Runtime only for a missing execution guarantee. Give it one owner and a focused failure test.

- **Public SDK.** [Delegate without a model](../../../crates/kuku/tests/session_harness.rs), reopen after the reviewer replies and resume with the correct Harness exactly once. Test a late optional reply and a failed delegation. Submit an all-read batch. For a mixed read/write batch, retain the plan and all non-execution results with zero preparations, authorization attempts or dispatches, including after reopen.
- **Races.** [Hold a worker after it commits a wait](../../../crates/kuku/tests/session_interactive/questions.rs). Resume before releasing it. With no observer and with a disconnect, require one admission, one settlement and no stale writes. [Follow receipts](../../../crates/kuku/tests/session_receipts.rs) through steering, approval and a separate next Turn.
- **Effects.** Interrupt [before dispatch, after dispatch and after result commit](../../../crates/kuku/tests/session_runtime/batch_recovery.rs). Count actual executions and results. Test [overlapping reads and conflicting edits](../../../crates/kuku/tests/session_runtime/batches.rs), [successive approvals and cancellation](../../../crates/kuku/tests/session_interactive.rs), and failed calls alongside successful ones. A failed output commit must stop dependent work. Surface cleanup failures on close.
- **Cost.** Compare a small task and a large reopened Session with a background update. Measure model calls, dispatches, journal I/O, peak memory and delay to admission. Check [prefix reuse](../contributing/testing.md#performance-and-cache-checks) after steering, retries and reopen. Waiting alone must require neither polling nor inference.

## Interaction changes proposed separately

The following cases need product decisions and acceptance tests before changing defaults.

- **Yielding work.** Keep fast results inline. Extend [foreground Job steering](../../../crates/kuku/tests/session_jobs.rs) only where ownership, cancellation and eventual delivery are clear. To let the same Agent explain an action before approval, pair every call first, using an explicit deferral receipt where needed. Keep the action pending and report its outcome separately. A missing-result recovery message cannot stand in for a live decision.
- **Concurrent approval.** With A running and B needing approval, try displaying B immediately. Allow independent C when ordering and capacity permit. Make dependent C wait. Reject late approvals after cancellation or supersession.
- **Optional automatic review.** Keep manual and read-only choices binding. Check tool and target restrictions before grants. For actions the host permits an AI to review, persist the exact action for asynchronous review against trusted user intent. Attribute the decision and reason, then revalidate before dispatch. Uncertainty, reviewer failure or required human consent should prompt once. An automatic allow should need no confirmation. Keep the [gate](../../../crates/kuku/src/permission/runtime.rs) fast, without mandatory inference, a custom sandbox or user-maintained command patterns.
- **User takeover.** Test “Explain what this command changes first. I'll decide.” Answer before execution and discard a late automatic approval. Decide which tools may yield, how to detect takeover, which changes invalidate pending actions and which effects qualify for automatic approval.

## Subsequent protocol integration

The first proposed test has T3 Code launch kuku over ACP and inject an MCP tool. Map incoming work to SDK submissions and use the existing batch, permission and cancellation paths. On reconnect, reject stale approval if the tool source changes even with an identical schema. Distinguish delegation through a T3-owned MCP tool from direct outbound ACP delegation by kuku. Test multiple reviewers, optional evidence and correlated external CI replies as those integrations require them. Keep one execution path across adapters.
