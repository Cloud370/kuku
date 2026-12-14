# Memory

Memory is editable Markdown for guidance that should survive a Session. Keep lasting preferences, project conventions and pointers to authoritative files here. Leave credentials, transcripts, one-off instructions and approvals out. A note grants no permission to act.

## What reaches an Agent

A new `main` context loads global Memory followed by project Memory. Other Agents receive only the Memory for their workspace. This scope controls automatic context assembly. Processes running under the same OS account share its access. [File layout](../reference/file-layout.md) · [Permissions](permissions.md)

**Supplied to** shows the notes supplied when kuku assembled the selected Agent’s current context. **Activity** shows later saves, suggestions and edits. When an entry has a recorded file reference, kuku checks the workspace file against its observed hash while loading the notes. If the file changed or cannot be verified within the read limits, the supplied text points to the path and omits that item's old value. Check mutable facts in the current workspace before using a note.

Normal saves, updates from other Sessions and direct file edits are read when creating a fresh context. Within an existing context, the Agent sees the result of its own tool call. Corrections, forgetting and undo in the same Session can enter an existing context as scoped updates appended for subsequent requests. The earlier requests and Session history retain their recorded content. Reopening and technical retries reuse the recorded prefix. [Prompt assembly](../architecture/prompt-assembly.md)

Each scope has a 128 KiB limit for its encoded entries, including sources, and a 160 KiB limit for the complete context document. Before saving or undoing an edit, kuku reserves space for the path notices that may replace notes if their sources change. If an external edit exceeds these limits, shorten the Markdown file to make the notes available again.

## How notes are saved

During ordinary work, `main` can save explicit long-term instructions and verified, reusable project findings with [`update_memory`](../reference/tools.md#update_memory). Subagents can contribute verifiable project findings. The tool runs during the Turn, and the Agent receives the outcome with its ordinary tool results. When a new description cites a file version already used for an edit, kuku offers it for review, even after undo. If you undo a note based on a user message, a reworded proposal citing that same message also requires review. An exact replay leaves the file unchanged.

Notes default to the current project. Global notes require explicit cross-project intent from the user. Inferred preferences and conflicts are for review. Use direct user instructions for user intent and verified file evidence for project findings. When translating, rewriting or testing material, save only a separate standing instruction directed at the Agent. Temporary exceptions affect the current task.

The server and ordinary CLI enable Agent writes for `main`. An embedding host opts in with [`SessionOptions.allow_memory_writes`](../reference/sdk.md#operations). Project policy, [tool permissions](permissions.md#memory) and host authorization still apply.

| Project mode | Agent behavior |
|---|---|
| `auto` (default) | Save eligible changes and leave uncertain proposals for review. |
| `suggest` | Leave proposals for the user to review before saving. |
| `off` | Disable changes and suggestions by the Agent. |

Reading existing notes and user-directed management in the terminal are available in every project mode. [Manage Memory](../guides/manage-memory.md)
