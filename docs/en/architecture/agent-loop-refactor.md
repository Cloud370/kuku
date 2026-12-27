# Agent loop refactoring proposal

**Goal.** A new way of working should fit the existing execution model. A developer can write a different Agent loop using the same public operations as kuku, without implementing tool scheduling, approval recovery, cancellation or journal replay. A user can add a message during a long operation without stopping it.

This design expands the [delivery plan](evolution.md). [Core Direction](core-direction.md) defines the commitments. Keep changes to interactive defaults, automated approval and protocol integration separate.

## What should survive the next change

An Agent receives information, decides what to do, acts and uses the outcome to decide again. The default Harness usually asks a model for that decision. Other Harnesses can apply a rule, consult another Agent or wait for a person. A new outcome makes a decision possible. It never requires a model call by itself.

Keep the guarantees stable. Runtime records who requested work, who may act, what happened and where the outcome belongs. Harness decides which evidence matters and when to continue or deliver. Waiting for a new source of evidence should reuse request correlation and wakeup. The source owns the meaning of its reply. The Session driver should not need a new branch for every source.

Keep proposals and actions distinct. A proposed call may never run. One script call can produce [several authorized workspace operations](../../../crates/kuku/src/execution/receipt.rs). A Harness can delegate without a model call. Keep the links between them without requiring every action to start and finish inside a model Step.

When a feature seems to require changing the shared loop, name the execution guarantee that is missing. If the existing guarantees suffice, implement the change in the Harness, Host or relevant adapter. A new guarantee should have one owner and a focused failure test.

## What to replace

Today Session starts a nested Query and consumes Run events to drive work. When an Agent needs a reply from the user, the pause can pass through `QuestionPaused`, `Done(None)` and an empty stream before the driver infers a normal pause from the execution identity. The same code must distinguish cancellation and an unexpectedly broken stream. Independent Query startup also selects different recovery, tool dispatch and persistence paths.

**Give each decision one owner.** Keep one SDK crate, journal, provider stack, Prompt assets, context preparation, native Skills, tools, JavaScript and Jobs. Retire the external process hook lifecycle and its matcher language. Keep package Skill discovery. Remove duplicate assistant text, empty result fields and permission rule strings. Store exact proposals, prepared actions and decisions. Omit inert budget and permission settings from the public Agent and Skill types.

| Owner | Decision or fact it owns | Code to retire |
| --- | --- | --- |
| Session Runtime | Durable Agent addresses, inboxes, admission, one active execution per Agent, stop, cleanup and Turn settlement | Driver interpreting UI events or end of stream as an execution outcome |
| Harness | Context selection, delegation, whether to proceed with proposed calls, next action and sufficient evidence for delivery | Completion policy embedded in stream decoding, question handling and tool helpers |
| Step and tool batch within Runtime | One prepared request, its attempts, proposed calls and paired results | Repeated transfers of the whole `PendingRun` between stream, permission and tool states |
| Runtime execution of an action | Authorization, dispatch, actual outcome and cleanup, including work that outlives the Step | Inferring the effect of an action from a model-facing receipt |
| Host | Granted capabilities, choice of reviewer, external triggers and routing | Privileges inferred solely from the name `main`, or a protocol-specific Agent loop |
| Observer | Read committed facts and bounded live progress | Polling UI events to advance models or dispatch tools |

**What remains in the default loop?** Use `step()` to combine a model request with normal handling of its proposed calls. Continue with tool results or return when a wait is committed. Given a candidate answer, decide whether to request another Step, wait for specific evidence or deliver. The name is illustrative. A custom Harness can use the two operations separately.

The default Harness keeps programming, Shell, JavaScript and verification guidance. Code and Personal can initially share it. A long-lived assistant can route to several Session-local Agents. A reply to an existing request always targets its original Session, Agent and request. The server is one Host using the public SDK. Keep the TUI, Web client and server architecture outside this rewrite.

## Replacement order

### 1. Separate worker exit from Turn settlement

Start with [the Session driver](../../../crates/kuku/src/session/runtime/driver.rs), [question handling](../../../crates/kuku/src/session/runtime/questions.rs) and [Run advancement](../../../crates/kuku/src/query/run.rs). Carry a committed pause directly to the driver. Remove the empty-stream inference for it. Then move completion, cancellation and failure to explicit outcomes. Keep progress delivery bounded and independent. A worker can exit while its Turn remains open. Keep execution identity checks to reject stale writes.

Session owns the durable settlement decision. History, summaries, delegated results and SDK completion must agree after interruption on either side of the commit.

**First test.** In the [question suite](../../../crates/kuku/tests/session_interactive/questions.rs), hold the old worker after recording the wait and releasing execution ownership. Answer, let a new worker resume, then release the old one. With no observer, assert one admission of the reply and one settlement of the original Turn. Repeat with an observer disconnecting. A missing outcome must still surface as failure.

### 2. Give each tool batch an owner

Record all calls from a model response as one batch. Let the Harness inspect the complete proposal before [tool preparation](../../../crates/kuku/src/query/runtime_tools.rs). It can decline the batch or submit it to Runtime. Submission grants no authority. Runtime still checks each actual operation after preparation. A declined batch retains the proposals and a paired, truthful non-execution outcome for each call. Reopening an undecided batch cannot silently authorize or dispatch it.

The batch owns the ready queue, active calls, approval references and result pairing. Track the model-facing result, authorization status and actual outcome independently. Keep the current conflict order, concurrency bounds and foreground approval timing for this change. A call needing approval can coexist with other active calls. Release the worker only when those calls settle or transfer to an owner such as a Job. After resumption, pair outstanding calls with actual results or valid receipts before the next model request.

Remove both event-driven call loops in the Session driver, including the one in `cleanup_failed_run`. The batch also owns cancellation and cleanup after failure. A failed output commit prevents further model calls. A cleanup failure remains visible on close even with no observer. Reuse the [adapter failure tests](../../../crates/kuku/tests/adapter_runtime.rs).

Each model response has one owner until every call is accounted for. Only the Harness requests another logical Step. Runtime owns bounded technical retries of a prepared request.

Separate approval and dispatch in [lifecycle recovery](../../../crates/kuku/src/query/lifecycle.rs). Retry a confirmed undispatched action only after checking the current grant, origin, tool definition, arguments and target. Treat dispatch without a confirmed result as unknown until reconciled. Reuse committed results. Record stop source, observed outcome and cleanup independently.

**Test.** Interrupt before dispatch, after dispatch and after result commit. Count actual calls and paired results. Include two successive approvals, a failed sibling, conflicting file edits and a cancelled batch. Reuse [batch tests](../../../crates/kuku/tests/session_runtime/batches.rs) and [interactive recovery](../../../crates/kuku/tests/session_interactive.rs).

### 3. Remove standalone execution

Give [Session admission](../../../crates/kuku/src/session/runtime/boundary.rs) sole ownership of Turn creation and admitted messages, including single inputs currently recorded by [Query startup](../../../crates/kuku/src/query/start.rs). A Turn must be able to settle without calling a model. Reopen and retrieve the original input and the Harness's answer without a synthetic model response.

Retire the public Query builder, standalone locking, event-driven Run API, independent replay and dispatch, inline XML handoff, secondary webpage summarizer and output-length regeneration. Keep Session streaming, approval and targeted cancellation. A truncated model response interrupts the Turn and its incomplete calls never execute. Reuse Session selection at each effective configuration change and recheck authority at dispatch.

Move [manual compaction](../../../crates/kuku/src/session/runtime/compaction.rs) onto shared context preparation and delete its throwaway Run. Verify that compaction admits no empty message, starts no Turn and only summarizes the selected Agent's completed work. Cover [interrupted compaction on reopen](../../../crates/kuku/tests/context_runtime_capacity/mod.rs).

Track a submission by its durable receipt, the Turn that admits it and that Turn's settlement. Several messages can join one Turn. Expose withdrawal, waiting and interruption. Dropping a listener or a result future only ends observation. Retire duplicate inference from worker lifetime or the latest Agent snapshot, including [CLI tracking](../../../crates/kuku-cli/src/commands/run/observe.rs) once that information reaches the client.

**Test.** Exercise Session using controlled model responses. Reopen during approval, steer the current Turn and queue a separate next Turn. Each caller must recover its own outcome.

### 4. Extract the default Harness and delete residual state

Let a Harness advance a Turn through a scoped public SDK handle. It can select work, request a model response, decide how to handle the returned batch, delegate under the current Turn's authority, wait for specific replies or offer an answer with the results it used. The default Harness composes these same operations. Only Runtime can dispatch authorized actions and record their results. Keep raw result injection private.

The Harness decides outside the Session lock. Runtime rechecks ownership, required input and the selected dependencies at commit. If a requested reply has arrived before a wait is recorded, return it to the Harness without starting inference. Otherwise record the wait. On delivery, account for required replies received during generation and release any remaining waits for optional evidence. An optional reply cannot replace an answer owed to a delegator. A committed pause needs no second suspend call.

Recover each [delegation](../../../crates/kuku/src/session/runtime/delegation.rs) by originating Turn, request, received result and remaining wait. Derive these from committed facts where possible. Record when work requires an external Harness. Until the application supplies it again, keep that work queryable and inactive. No serialized Rust continuation, policy registry or automatic fallback to the default Harness is needed.

**SDK test.** An external coordinator delegates one review without calling a model and delivers the result. Reopen after the result is recorded. Require no private interfaces, polling, duplicate delegation or automatic execution under the wrong Harness.

**Race test.** Check late results separately. A result must stay with its request and cannot spuriously trigger a model or enter an unrelated Turn.

Delete remaining execution overrides and duplicated transition flags in [Query state](../../../crates/kuku/src/query/types.rs). Keep Agent context and inbox across Turns, usage and admitted IDs for the Turn, frozen request and retry state for the Step, and call queues for the batch. Streams own transport buffers. End with no shared mutable object carrying all these lifetimes.

## Acceptance for the four changes

- **Change the algorithm using only the SDK.** Add a review Harness outside the SDK. Allow an all-read batch to proceed normally. If a response proposes a read followed by a write, present the whole plan without running either call. Assert zero authorization attempts and zero dispatches for that batch, including after reopen. Verify that the plan is still queryable. No change to the driver, provider, approval, scheduling or replay code should be needed to add this Harness.
- **Extend at integration time.** Test multiple reviewers, optional evidence and a correlated external CI reply when the corresponding integration needs them.
- **Demonstrate removal.** Aim for a net reduction in production execution code. Include moved files and replacements, explain any growth and list retired decisions and transitions. Eliminate duplicate settlement, hidden model calls from hooks, standalone dispatch, UI-driven execution, end-of-stream inference and whole-Run handoffs. Keep regression coverage.
- **Preserve resource behavior.** Compare the same small task and a large reopened Session with a background update. Count model calls, tool dispatches, journal I/O, peak memory and delay from steering to admission. No polling or inference just to wait. Verify the next request's reusable prefix across retry, steering and reopen. Use [the existing acceptance checks](../contributing/testing.md).

## Interaction changes proposed separately

**Steering during slow work.** Accept messages immediately. Show whether a message is queued or already admitted. Keep one model chain per Agent. Return fast results inline. When a supported long operation needs to yield, give the model one correlated receipt and deliver the eventual outcome separately. Preserve the existing call/result pairing. Only a true dependency should prevent further work. Start with [foreground Job steering](../../../crates/kuku/tests/session_jobs.rs). Extend to deferred actions only when ownership, cancellation and result delivery are tested.

**Approval during a batch.** With A running, B awaiting approval and C independent, propose showing B immediately and letting C proceed when ordering and capacity allow. Repeat with C dependent on B and verify it waits. A superseded or cancelled action rejects late approval. Do not treat a normal message, silence or a question default as approval.

**Explain before approval.** The Host can immediately show the prepared action, target and reason. To let the same Agent answer a follow-up before approval, first pair every call in that model response with a result or an explicit deferral receipt. Keep the action pending and report its eventual outcome separately. Never use the [missing-result recovery message](../../../crates/kuku/src/context/replay.rs) for a live approval.

**Different waits recover differently.** Reuse request identity, idempotent replies and wake checks. Keep optional questions skippable. Required decisions block dependent work. A detached Job can outlive its Turn. An interrupted script retains evidence of completed effects and loses its live continuation. Do not replay a script to recreate an approval. External schedules belong to the Host or Harness.

**Optional automatic review.** Keep the [authorization gate](../../../crates/kuku/src/permission/runtime.rs) fast. Check both tool access and the requested operation on its target. A grant to read a file confers no write access. Enforce explicit restrictions first. Apply known grants to routine actions. Persist requests that need review. For actions the Host permits an AI to review, let it inspect trusted user intent and the exact prepared action asynchronously. Record who decided and why. Revalidate before dispatch. Route uncertainty, reviewer failure and actions requiring human consent to the user. Keep manual and read-only choices binding. No mandatory model calls, custom sandbox or user-maintained command regexes. Approval alone cannot confine a running process.

**Joint test.** During automatic review, the user says “Explain what this command changes first. I'll decide.” Once the user takes over the pending decision, discard a late AI approval. Answer before execution. Verify that automatic approval needs no confirmation and fallback to human review prompts only once. Decide separately which tools may yield, how to recognize takeover, what invalidates an action after steering and which effects may be approved automatically. Keep existing defaults until then.

## Subsequent protocol integration

Use T3 Code launching kuku over ACP with an injected MCP tool as the first integration case. The ACP Host maps incoming work to SDK submissions. Injected tools use the same batch, authorization and cancellation path as local tools. Reconnect with a changed tool source and reject an obsolete grant even if the schema matches. Test outbound ACP as a correlated external delegation. Keep a T3-owned MCP delegation distinct from one kuku starts directly. Neither adapter adds a new loop. These checks belong to integration and can follow the four structural changes.
