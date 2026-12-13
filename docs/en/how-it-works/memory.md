# Memory

Memory is editable Markdown for guidance that should survive a Session. Keep lasting preferences, project conventions and pointers to authoritative files here. Keep credentials, transcripts, one-off instructions and approvals out. A note grants no permission to act.

## What reaches an Agent

A fresh context for `main` loads global Memory followed by project Memory. Other Agents receive only the Memory for their workspace. This scope controls automatic context assembly. It does not isolate processes that share an OS account. See [File layout](../reference/file-layout.md) and [Permissions](permissions.md).

The **Supplied** view shows the recorded context for the selected Agent. It can establish what kuku sent, never whether the model followed a note. When an entry has a recorded file reference, kuku checks the workspace file against its observed hash. If the file changed or cannot be verified within the read limits, the supplied text points to the path and omits that item's old value. Handwritten notes may have no verifiable source. Check mutable facts in the current workspace.

At the start of a new Turn, kuku rereads documents it manages and rechecks their file references. Changes start a new context segment. A purely handwritten file without tracking metadata can stay frozen until a fresh context. If a document or its metadata cannot be verified, kuku omits that scope. Edits and undo cannot retract previously sent text. Reopening and technical retries preserve the recorded request prefix. Tell an active Agent directly about any correction it needs immediately. [Prompt assembly](../architecture/prompt-assembly.md)

## Background learning

New terminal UI Sessions enable learning. For a new command-line Session, opt in with [`kuku run --learn`](../reference/cli.md#kuku-run). The [SDK](../reference/sdk.md) also requires opt-in. Reading existing notes and editing them manually work independently of learning. The workspace tool permission mode applies to tool calls. Use the project learning mode to control background saves in the kuku data directory.

| Project mode | What happens after eligible work finishes |
|---|---|
| `auto` (default) | Save eligible changes automatically. Leave uncertain proposals for review. |
| `suggest` | Show proposals for approval before saving. |
| `off` | Skip background learning. Existing notes remain available. |

A completed Turn with user input, a question reply or a delegation can trigger a separate, tool-free request to the Agent's configured model. This can send excerpts of that Turn and relevant existing notes to the provider and consume additional tokens. Foreground delivery does not wait for the review. Filtering and model judgment can miss useful instructions or misclassify material.

The review must cite recorded evidence. User instructions to `main` can establish a preference. Successful tool results can support project findings, including from a subagent. An Agent's retelling, an unanswered question or a timed assumption cannot establish user intent. A review may produce no changes. Check the source before relying on a saved note. [Manage Memory](../guides/manage-memory.md)
