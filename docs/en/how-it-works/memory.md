# Memory

Memory uses editable Markdown to keep lasting preferences, project conventions, and pointers to authoritative files across Sessions, built around two guarantees: **always editable by hand, and automatically degraded when a cited source file changes**.

Do not store credentials, transcripts, one-off instructions, or approval decisions in Memory — a note never grants permission to act.

## Scope, source verification, and limits

Memory isolates visibility by scope and verifies cited workspace files on load so stale conclusions are not sent to the model. [File layout](../reference/file-layout.md) · [Permissions](permissions.md#memory)

- **Visibility scope:** `main` loads global Memory and the current project's Memory; subagents load only project Memory for their own workspace. This governs automatic context assembly only — processes running under the same OS account share that account's file access.
- **Source file verification:** Entries with file references are checked against the recorded workspace file hash on load. If a file has changed, is missing, or cannot be verified within read limits, the supplied text gives only a path hint and omits the old value. Verify mutable facts against the current workspace before relying on them.
- **When changes take effect:** Normal saves, updates from other Sessions, and direct Markdown edits take effect in the next fresh context. Within an existing context, the Agent sees its own writes through tool results; corrections, forgets, and undos made in the same Session are appended as scoped updates to subsequent requests and take effect immediately without rewriting the existing request prefix. See [Prompt assembly](../architecture/prompt-assembly.md).
- **Size limits:** Each scope is capped at **128 KiB** for encoded entries (including sources) and **160 KiB** for the complete context document. Before saving or undoing, kuku reserves room for path hints in case sources change later; if external edits exceed these limits, trim the corresponding Markdown file to recover.

## How notes are saved

Writes follow three principles — project-scoped by default, backed by verifiable evidence, and reviewed when uncertain — to keep mistaken entries from polluting future Sessions.

```mermaid
flowchart TD
    Req["main calls update_memory (visible when writes enabled)"] --> Gate{"Permission and policy gate"}
    Gate -->|"Project off / Read-only / Host deny"| Block["Block call"]
    Gate -->|"Ask or Host Defer"| Approve["Pause for approval and release slot"]
    Approve -->|"Approved"| Exec["Check evidence, limits, and bypass guards"]
    Gate -->|"Allow"| Exec
    Exec -->|"Exact replay"| Same["Return unchanged (file untouched)"]
    Exec -->|"suggest mode / suggest=true / guard hit"| Suggest["Queue suggestion in Memory panel"]
    Exec -->|"Checks pass"| Save["Write Markdown and record source"]
```

- **Writes and bypass guards:** During ordinary work, only `main` can call [`update_memory`](../reference/tools.md#update_memory) to save explicit long-term instructions and verified, reusable project findings; files read by a Subagent via `read_file` during a delegated task can serve as verifiable evidence for writes by `main`. The tool runs within the Turn and returns its outcome as an ordinary tool result. Rewording a claim that cites the same file version already used for a write requires user review (even after undo); after undoing a note derived from a user message, a reworded proposal citing that same message also requires review; exact replays leave the file unchanged.
- **Which instructions to save** — The default Prompt tells the Agent to follow directions about what to do next or how to reply within this Session. “From now on” alone does not request a Memory update. Save a rule only when the user explicitly asks for it to carry over to future Sessions. When translating, rewriting, or testing material across Turns, keep the user's instructions separate from the material itself.
- **Where to save** — Notes default to the current project. Global notes require explicit cross-project intent. Inferred preferences and conflicts go to review.
- **Enablement and modes:** The server and ordinary CLI enable writes for `main`; embedding hosts opt in via [`SessionOptions.allow_memory_writes`](../reference/sdk.md#operations). Project policy, [tool permissions](permissions.md#memory), and host authorization all apply together.

| Project mode | Agent behavior |
| --- | --- |
| `auto` (default) | Saves eligible changes automatically and leaves uncertain proposals for review. |
| `suggest` | Leaves proposals for user review and saves only after approval. |
| `off` | Disables Agent writes and suggestions. |

Reading existing notes and managing them manually in the terminal work in every mode. See [Manage Memory](../guides/manage-memory.md) for panel usage.
