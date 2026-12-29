# Agent loop

A **Turn** starts when an Agent admits a new round of work. More inputs can join that Turn. A **Step** is one logical model request and the tool batch proposed by its response, if any. A Turn can have zero Steps. For example, a coordinator can delegate a task, wait for the result and deliver it without consulting a model.

## From input to result

1. The Session commits an input, returns a [receipt](../reference/sdk.md#follow-an-input) and schedules eligible work. On admission, the Agent's Harness gets a read-only view of the Turn.
2. The Harness chooses the [next action](../reference/sdk.md#choose-the-next-action). The default Harness requests a model Step when it has no candidate answer. The Session [prepares the request](../architecture/prompt-assembly.md) once. A technical retry reuses it.
3. A complete tool proposal goes to the Harness for review. If submitted, the runtime prepares and [authorizes](permissions.md) each operation. Independent calls can overlap. Conflicting workspace operations run in order. If declined, each call gets a result explaining why it did not run.
4. Once calls have paired results, the Harness chooses again. A model reply without calls gives it a candidate answer. The default Harness waits for outstanding [delegations](sessions.md#delegated-work) before offering an answer. The Session checks [required user decisions](sessions.md#waiting-and-replies) before committing delivery.

An output-length stop interrupts the Turn. No part of that response's tool batch runs. The journal retains the response for inspection. [Retry limits](../reference/sdk.md#limits-and-accounting) · [Events](../reference/events.md)

## Waiting and completion

A wait can release the worker while the Turn stays open. A reply can start a new execution of that same Turn. No model request or observer is needed to keep the wait alive. Use the [input outcome](../reference/sdk.md#follow-an-input) to distinguish a pause, a stop, an interruption and a delivered answer.

A completed Turn establishes what the Agent delivered. Check the actual files, command output or tests to verify the task. [Recovery and side effects](permissions.md#recovery-and-side-effects) · [Context compaction](sessions.md#model-context-and-compaction)
