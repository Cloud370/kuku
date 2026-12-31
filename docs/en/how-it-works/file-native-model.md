# File-native execution

Instead of hiding conversations inside an opaque database, every Session in kuku is backed by an append-only `events.jsonl` journal and a directory of retained command outputs, while tools read and write real files in your workspace. The TUI, CLI, Web client, and embedded hosts share the same Rust runtime. By default, the local service stores Sessions under `$KUKU_HOME` (overridable via `--data-dir`), while direct Rust SDK embedders choose their own storage root. Run `kuku show SESSION_ID` anytime for the latest reply, or `kuku events SESSION_ID` to inspect every input, request, tool call, and result. [File layout](../reference/file-layout.md) · [Manage Sessions](../guides/manage-sessions.md)

## How context is recorded and replayed

To keep prompt prefixes reproducible and preserve cache hits, each Agent keeps an append-only record of what the model saw and never rewrites earlier messages. [Prompt assembly](../architecture/prompt-assembly.md)

- **First request:** Loads prompt templates, Agent instructions, and initial Memory (frozen with the context segment), plus current workspace rules as applicable.
- **Subsequent requests:** Keeps prior messages verbatim and appends only new inputs, tool results, and [changes to project rules](../reference/config.md#prompt-files-and-project-instructions) (workspace rules enter admitted messages independently and are rechecked on new Turns).
- **Reopen replay:** Even if files on disk have changed since, reopening a Session replays the exact historical context recorded in the journal.

## Ownership, disconnects, and recovery

Execution belongs to the server or host process rather than a terminal connection. Multiple Agents can operate on the same workspace concurrently inside one Session, each with its own address, inbox, and context. [Sessions](sessions.md) · [Run the server](../guides/run-the-server.md)

- **Survives disconnects:** Closing the TUI, CLI, or browser leaves accepted work running in the HTTP service. Reopening any Session restores its context, pending requests, and retained outputs.
- **Cursor-based observation:** Clients pull committed events by cursor or read an Agent's latest snapshot; live stream deltas only show in-flight progress. A client disconnect never loses committed records.
- **Crash repair and side effects:** Reopening repairs a truncated tail line in `events.jsonl` and reconstructs pending work. A dispatch record alone leaves the outcome unknown — see [Recovery and side effects](permissions.md#recovery-and-side-effects) for approvals, interrupted scripts, and missing results.
- **Embed the Rust SDK directly:** Applications can run Agents in-process and persist Sessions directly via the SDK — start with [your first request](../reference/sdk.md#first-request) and [supply a Harness](../reference/sdk.md#choose-the-next-action) as needed. Terminal, script, and browser clients reuse the same runtime over the [HTTP server](../reference/server-api.md).
