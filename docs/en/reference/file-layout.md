# File layout

## kuku home

Default root is `~/.kuku/`, or `$KUKU_HOME/` when set:

```text
$KUKU_HOME/
├── config.toml
├── tui.toml
├── credentials/
├── service/
│   ├── connection.json
│   └── instance.lock
├── client-pending/
├── input-history/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── packages/
├── agents/
├── skills/
├── skill-resources/
├── logs/
│   ├── runtime/
│   ├── session/
│   ├── host/<host>/
│   └── provider-trace/
└── p/
```

- **`tui.toml`** (uses `tui.toml.lock` when writing): Local TUI preferences (language, theme, status line, notifications, and main Agent model memory). [Terminal preferences](config.md#terminal-preferences)
- **`service/`**: Private discovery metadata (`connection.json`) and single-instance lease lock (`instance.lock`) for the managed local service.
- **`client-pending/`**: Durable client-side pending command directory used by `kuku pending` to reconcile submissions with missing receipts.
- **`input-history/`**: Cross-Session TUI input history grouped by workspace and service connection (capped at 128 entries / 16 MiB per scope). [Input history](cli.md#input-history)
- **`skill-resources/`**: Materialized archive cache for built-in Skills (for example, `skill-resources/kuku-docs/<version>.bundle`).
- **`logs/`**: Observability logs split into `runtime/` (daily runtime logs), `session/` (per-Session logs), `host/<host>/` (host logs), and `provider-trace/` (rotating [provider traces](environment-variables.md#provider-trace-logs)). Session facts live only in each Session's `events.jsonl`.
- **Installer directories**: Official install scripts also create `bin/` (executables) and `cache/` (verified archive cache) under `$KUKU_HOME/`.
- **`credentials/`**: Owner-only plaintext key files written by interactive setup and referenced via `api_key = "file:<absolute-path>"`. Secrets are never written into `config.toml` or printed by `kuku config show`. All workspaces sharing the same data directory share this folder (accessible to processes running as the same OS user). On Unix, the directory must be `0700` and files `0600`; on Windows, a protected ACL restricts access to the current user. Symlinks and insecure permissions are rejected rather than auto-repaired. Files are unencrypted and are not auto-deleted when config changes.
- **Subscription accounts**: Stored separately under `credentials/subscriptions/<channel>/<account>.json` under the same permission rules. The private parent file `host.json` holds a stable host ID and a local key for deriving opaque account identifiers from authorized emails. The account record holds the masked email, registration, and current token set. Renewal and sign-out serialize updates under a cross-process lock and publish the whole record atomically; signing out clears the tokens while retaining the registration.

## Project-scoped layout

kuku keys Sessions, project Memory, and permission policy by the canonical path of the workspace (opening via a symlink hits the same data). For `/code/my-app`:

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

- **Memory and policy**: `memory.md` holds editable notes; `memory.json` holds evidence and undo information, coordinated with `memory.lock`. The optional `memory.mode` contains `auto`, `suggest`, or `off` (project takes precedence over user home), coordinated with `memory.mode.lock` for policy changes and Agent writes. An unreadable setting disables Agent writes. Treat metadata and Session logs as private because they can retain excerpts after a note is removed. [Manage Memory](../guides/manage-memory.md)
- **Reserved-name escaping**: All seven names above are reserved for project data. When a workspace path component matches one of them, ignoring leading tildes and ASCII case, kuku prepends one `~` to that component in the stored path (for example, `/code/memory.mode` → `p/code/~memory.mode`, `/code/~sessions` → `p/code/~~sessions`). The workspace keeps its original name.

## Session layout

Generated Session IDs start with the local date and time (`YYYYMMDD-HHmm`), followed by a hyphen and a random UUID without separators. Use the full ID when resuming a Session.

```text
<data-dir>/p/<workspace>/sessions/<session-id>/
├── events.jsonl
├── events.jsonl.lock
└── outputs/<output-id>.output
```

To restore a conversation, copy the committed `events.jsonl` into an empty Session directory. The journal contains Agent identities, inputs, admitted context, [Skill snapshots](skill-format.md#runtime-snapshotting), actions, pending decisions, receipts, and Turn outcomes — no separate catalog, cache, or index is needed.

- **`events.jsonl.lock`**: Single-writer OS lock; may remain on disk after close.
- **`outputs/`**: Bounded frames storing command captures, downloads, derived outputs, and named values. Copy this directory with the journal if you need the original bytes; the journal alone preserves names, sharing metadata, and model-visible results, while missing output bytes stay unavailable.
- **Built-in `kuku-docs`**: To continue a Turn pinned to an older version of the built-in `kuku-docs` Skill, keep `skill-resources/kuku-docs/<version>.bundle` under the service data directory. The journal stores only the version, not the archive.
- **Boundaries and addresses**: Workspace files and credentials remain outside the Session directory; Agents use flat addresses inside the journal with no per-Agent subdirectories or hidden aliases.
- **Journal compaction**: Journals start as plain JSONL. On [eligible clean closes](../how-it-works/sessions.md#when-the-journal-compacts), kuku can seal older records into independent gzip frames with an inline checkpoint while continuing to append JSONL to the tail. `kuku events --file <path> --all --json` reads both layouts transparently. [Session events](events.md) · [Sessions](../how-it-works/sessions.md) · [SDK](sdk.md)

## Directory creation intents (Unix)

When creating directories on Unix, the SDK may temporarily place an empty, owner-only `.kuku-mkdir-v1-<sha256>.intent` lock file in the parent directory (SHA-256 of the child's raw filename bytes) to serialize creation and crash recovery. It syncs the intent and parent before `mkdir`, syncs the created directory and parent afterward, and removes the intent on success.

Do not delete `.intent` files while SDK resources may be opening — subsequent opens recover interrupted creations automatically. Windows uses write-through handles, flushes, and atomic moves instead of intent files.

## User and project extensions

- User: `<data-dir>/agents/`, `<data-dir>/skills/`, `<data-dir>/packages/`
- Project: `<workspace>/.kuku/agents/`, `<workspace>/.kuku/skills/`, `<workspace>/.kuku/packages/`

The data directory defaults to `~/.kuku/`; override it with `KUKU_HOME` or `--data-dir`. See [discovery](config.md#discovery) for other tools' directories and name conflicts.
