# File layout

## kuku home

Default root is `~/.kuku/`, or `$KUKU_HOME/` when set:

```text
$KUKU_HOME/
├── config.toml
├── credentials/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── packages/
├── agents/
├── skills/
├── logs/
└── p/
```

- **`logs/`** — observability logs and rotating [provider traces](environment-variables.md#provider-trace-logs) under `logs/provider-trace/`. Session facts live only in each Session's `events.jsonl`.
- **`credentials/`** — owner-only plaintext key files written by interactive setup and referenced via `api_key = "file:<absolute-path>"`. Secrets are never copied into `config.toml` or printed by `kuku config show`. All workspaces sharing the same data directory share this folder (accessible to processes running as the same OS user). On Unix, the directory is `0700` and files are `0600`; on Windows, a protected ACL restricts access to the current user. Symlinks and insecure permissions are rejected rather than auto-repaired. Files are unencrypted and are not auto-deleted when config changes.

Subscription accounts are stored separately under `credentials/subscriptions/<channel>/<account>.json`. The private parent file `host.json` holds a stable host ID and a local key for deriving opaque account identifiers from authorized emails. The account record holds the masked email, registration, and current token set. Credentials are owner-only plaintext and follow the same platform rules as saved keys. Renewal and sign-out serialize updates to that account across processes and publish the whole record atomically. Signing out clears the tokens and retains the account's registration.

## Project-scoped layout

kuku keys Sessions, project Memory, and policy by the canonical path of the workspace (opening via a symlink hits the same data). For `/code/my-app`:

```text
$KUKU_HOME/p/code/my-app/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── memory.mode.lock
├── permission-mode.json
└── sessions/
```

`memory.md` contains the editable notes. kuku keeps evidence and undo information in `memory.json` and coordinates writes with `memory.lock`. The optional `memory.mode` contains `auto`, `suggest` or `off`. A project setting takes precedence over the home setting. The project’s `memory.mode.lock` coordinates policy changes with Agent writes. An unreadable setting disables Agent writes. Treat metadata and Session logs as private because they can retain excerpts after a note is removed. [Manage Memory](../guides/manage-memory.md)

All seven names in this layout are reserved for project data. When a workspace path component matches one of them, ignoring leading tildes and ASCII case, kuku adds one `~` to that component in the stored path. For example, `/code/memory.mode` maps to `p/code/~memory.mode`, and `/code/~sessions` maps to `p/code/~~sessions`. The workspace itself keeps its original name.

## Session layout

Generated Session IDs start with the local date and time (`YYYYMMDD-HHmm`), followed by a hyphen and a random UUID without separators. Use the full ID when resuming a Session.

```text
<data-dir>/p/<workspace>/sessions/<session-id>/
├── events.jsonl
├── events.jsonl.lock
└── outputs/<output-id>.output
```

To restore a conversation, copy the committed `events.jsonl` into an empty Session directory. The journal contains Agent identities, inputs, admitted context, [Skill snapshots](skill-format.md#runtime-snapshotting), actions, pending decisions, receipts and Turn outcomes. You can recover these records without a separate catalog, cache or index.

- `events.jsonl.lock` holds the single-writer OS lock. The lock file may remain after close.
- `outputs/` stores command captures, downloads, derived outputs and named values in bounded frames. Copy this directory with the journal if you need the original bytes. The journal alone preserves names, sharing metadata and the results the model saw. Missing output bytes remain unavailable.
- To continue a Turn pinned to a different version of the built-in `kuku-docs` Skill, keep the matching `skill-resources/kuku-docs/<version>.bundle` under the service data directory. The journal identifies the version. It does not contain the reference archive.
- Workspace files and credentials remain outside the Session directory.
- Agents use flat addresses inside the journal with no per-Agent subdirectories or hidden aliases.
- Journals start as plain JSONL. On [eligible clean closes](../how-it-works/sessions.md#when-the-journal-compacts), kuku can seal older records into independent gzip frames with an inline checkpoint while continuing to append JSONL to the tail. `kuku events --file <path> --all --json` reads both layouts transparently. [Session events](events.md) · [Sessions](../how-it-works/sessions.md) · [SDK](sdk.md)

## Directory creation intents (Unix)

When creating directories on Unix, the SDK may temporarily place an empty, owner-only `.kuku-mkdir-v1-<sha256>.intent` lock file in the parent directory (hashed from the child's raw filename bytes) to serialize creation and crash recovery. It syncs the intent and parent before `mkdir`, syncs the created directory and parent afterward, and removes the intent on success.

Do not delete `.intent` files while SDK resources may be opening — subsequent opens recover interrupted creations automatically. Windows uses write-through handles, flushes, and atomic moves instead of intent files.

## User and project extensions

Conventional locations:

- User: `<data-dir>/agents/`, `<data-dir>/skills/`, `<data-dir>/packages/`
- Project: `<workspace>/.kuku/agents/`, `<workspace>/.kuku/skills/`, `<workspace>/.kuku/packages/`

The data directory defaults to `~/.kuku/`. Select a different one with `KUKU_HOME` or `--data-dir`. See [discovery](config.md#discovery) for other tools' directories and name conflicts.
