# Agent loop

kuku separates decision logic (the Harness) from durable state, authorization, and scheduling (the Session): a round of work does not have to make a model call, and every input, tool batch, and interruption boundary is explicit and inspectable.

- **Turn:** Starts when an Agent admits a new round of work; additional inputs can join it while open.
- **Step:** One logical model request and the tool batch proposed by its response, if any. A Turn can have zero Steps — for example, a coordinator can delegate work, wait for the result, and deliver it without calling a model.

## From input to result

```mermaid
flowchart TD
    A["New input written to events.jsonl"] --> B{"Harness decision"}
    B -->|"Request model"| D["Run one Step"]
    B -->|"Delegate task"| E{"Batch review and permission check"}
    B -->|"Wait for open delegation"| Wait["Pause and release worker slot"]
    B -->|"Propose delivery"| Deliv{"Required question check"}
    Deliv -->|"No pending required"| C["Settle Turn delivery"]
    Deliv -->|"Pending required question"| Wait
    D -->|"Text-only candidate answer"| B
    D -->|"Length stop or error"| Abort["Interrupt Turn"]
    D -->|"Propose tool calls"| E
    E -->|"Decline or block (record blocked)"| B
    E -->|"Approval required (Defer)"| Approve["Pause for approval and release slot"]
    Approve -->|"Approval reply received"| E
    E -->|"Allow execution"| G["Run concurrently or detach to Job"]
    G -->|"Results persisted"| B
```

1. **Commit and admit:** The Session persists the input, returns a [receipt](../reference/sdk.md#follow-an-input), and schedules eligible work. Once admitted, the Agent's Harness receives a read-only view of the Turn.
2. **Decide and request:** The Harness [chooses the next action](../reference/sdk.md#choose-the-next-action). When it has no candidate answer, the default Harness requests a model Step; the Session [prepares the request](../architecture/prompt-assembly.md) once, and technical retries reuse it.
3. **Review and execute the batch:** A complete tool proposal goes to the Harness for review first.
   - **Submit:** Prepare and [authorize](permissions.md) each item; independent calls can run concurrently, while conflicting workspace operations run in order.
   - **Decline:** Skip the entire batch; every call receives a result explaining why it did not run.
4. **Delivery check:** Once every call has a paired result, the Harness decides again. A reply with no tool calls becomes a candidate answer; the default Harness waits for [open delegations](sessions.md#delegated-work) before delivering, and the Session checks for [required user decisions](sessions.md#waiting-and-replies) before committing delivery.

- **Output-length truncation:** Hitting the model output limit immediately interrupts the Turn. None of the tool calls in that response run, while the raw response stays in the journal. [Retry limits](../reference/sdk.md#limits-and-accounting) · [Events](../reference/events.md)

## Waiting and completion

- **Zero-slot waiting:** Waiting releases the worker slot while keeping the Turn open; receiving a reply launches a fresh execution to resume the same Turn. No model call or observer is needed to keep the wait alive.
- **Status clarity:** Use the [input outcome](../reference/sdk.md#follow-an-input) to distinguish a pause, stop, interruption, and delivered answer.
- **Delivery vs. verification:** A completed Turn only proves what the Agent delivered. Verify task completion by inspecting actual files, command output, or tests. [Recovery and side effects](permissions.md#recovery-and-side-effects) · [Context compaction](sessions.md#model-context-and-compaction)
