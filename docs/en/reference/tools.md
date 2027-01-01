# Tools

When you give kuku a task (such as "run the tests and show only the first failure"), the Agent combines tools automatically. You can also name tools directly in chat or restrict them in an [Agent preset](agent-format.md).

| Use case | Tools |
|---|---|
| [Find files or locate code](#files-and-skills) | `find_files` matches names, `search_text` searches contents by regex, `read_file` reads by line. |
| [Discover external tools](#find-and-call-a-tool) | `tool_search` looks up names and arguments; `call_tool` invokes deferred tools. |
| [Change files](#change-a-file) | `edit_file` replaces exact text, `write_file` writes whole files, `remove_file` deletes one file. |
| [Run programs](#run-a-native-program) or [compose batches](#javascript-tool-composition) | `run_command` runs one program, `run_js` combines calls and computes a result; both can return a [Job](#session-jobs). |
| [Inspect large output](#retained-tool-output) | `search_output` searches literal text, `read_output` reads byte ranges, `save_value` [saves named references](#named-session-values) for reuse. |
| [User and multi-Agent coordination](#session-coordination-tools) | `ask_user` requests decisions, `delegate` assigns work for a result, `send_message` sends updates. |
| Recall history and durable memory | `query_session` searches [this Session's history](#conversation-and-ledger-inspection); `update_memory` saves [lasting instructions or project facts](#update_memory). |

Examples like `read_file({path: "README.md"})` show the tool name and arguments; in scripts, call `await tools.read_file({path: "README.md"})`.

## Built-In Tools

- **Explicit override**: Setting `tools` replaces the preset's list; with `tools: []`, the Agent can still answer directly and deliver delegated results.
- **[CLI narrowing](cli.md#kuku-run)**: `--no-agents` disables `delegate`, `send_message`, and `list_agents` (keeping `ask_user`); `--no-skills` disables Skill loading and all three Skill tools. Explicitly selecting a disabled tool fails validation.

| Tool | Required | Optional | Risk |
|---|---|---|---|
| `find_files` | — | `path`, `pattern`, `max_depth`, `after`, `limit` | `read` |
| `search_text` | `pattern` | `path`, `include`, `view`, `offset`, `limit`, `context` | `read` |
| `read_file` | `path` | `start_line`, `limit`, `tail`, `reread` | `read` |
| `stat_file` | `path` | `version` | `read` |
| `view_image` | `path` | — | `read` |
| `edit_file` | `path`, `old_text`, `new_text` | `replace_all`, `expected_version`, `brief` | `edit` |
| `write_file` | `path`, `content` | `expected_version`, `brief` | `edit` |
| `remove_file` | `path` | `expected_version`, `brief` | `edit` |
| `run_command` | `program` | `args`, `cwd`, `background`, `timeout`, `title` | `command` |
| `run_js` | `code` | `background`, `timeout`, `title` | `execute` |
| [`tool_search`](#find-and-call-a-tool) | `query`, `names`, or `source` | `source` filter, `offset`, `limit` | `read` |
| [`call_tool`](#find-and-call-a-tool) | `name`, `arguments` | — | `execute` (target permissions apply) |
| `list_jobs` | — | `before`, `limit` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text`, plus `id` or `name` | `stream`, `offset`, `limit` | `read` |
| `read_output` | `id` or `name` | `offset`, `limit` | `read` |
| `save_value` | `name`, plus `output_id` or `value` | `replace` | `session` |
| `list_values` | — | `prefix`, `after`, `limit` | `read` |
| `ask_user` | `question`, `options`, `required` | — | `session` |
| `delegate` | `task` | `to`, `values`, [creation options](#options-for-a-new-agent) | `session` |
| `send_message` | `to`, `message` | `wake`, `values` | `session` |
| `list_agents` | — | `after`, `limit` | `session` |
| `list_models` | — | `offset`, `limit` | `read` |
| `list_skills` | — | `offset`, `limit` | `read` |
| `search_skills` | `query` | `offset`, `limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`, `view`, `kind`, `conversation`, `event_id`, `offset`, `before`, `after`, `limit`, `skip_rolled_back` | `read` |
| `update_memory` | `text`, plus `quote` or `source` | `before`, `scope`, `heading`, `suggest` | `session` |

### Find and call a tool

- **Shared selection and prefix stability**: Direct calls, discovery, and scripts share the Agent's tool selection. Common tools ship with full definitions; **deferred** tools initially expose only names and short descriptions (or per-source counts for large catalogs). Looking up definitions never rewrites the existing tool list or message history.
- **Entry exposure rules**: The default tool set exposes `tool_search` and `call_tool` from the first request. When a host restricts tools: selecting deferred tools exposes both; selecting only scriptable non-deferred external tools exposes `tool_search` only; an empty selection exposes neither.
- **Catalog refresh**: A new catalog replaces the old one; even with identical names, parameters, permissions, or server versions may have changed. Re-check current definitions when needed; update notices require no action.
- **Search arguments and pagination**:
  - Keyword search: `tool_search({query: "echo", source: "repo"})`; exact lookup: pass 1–16 complete names in `names`; browse one source: pass only `source` and pagination options.
  - `source` is an MCP server key, `host`, or `builtin`. If an MCP server itself is named `host` or `builtin`, pass `mcp:host` or `mcp:builtin` (keep copying the tool name unchanged).
  - Pages default to 6 definitions, max 16. If a result lists names without schemas, request one definition with `names: [name], limit: 1` (a single definition may exceed the batch preview target, though it must still fit the model request). Spelling suggestions never execute a tool for you.
  - Inside scripts, `tools.tool_search` lists only methods callable from that script along with their JS inputs and return behavior; if one external schema exceeds the script reply limit, look up the exact name with top-level `tool_search`.

Copy `name` verbatim (case and punctuation included) and follow `input_schema`. Call declared tools directly; use `call_tool` at the top level only for `deferred: true` tools. This example uses the [MCP test server](../../../crates/kuku/tests/mcp_stdio/server.py) registered as `repo` (its `Second.echo` requires string `operation`; see [Connect a server](sdk.md#connect-an-mcp-stdio-server)):

```js
tool_search({names: ["mcp__repo__Second.echo"]})
call_tool({name: "mcp__repo__Second.echo", arguments: {operation: "structured"}})
```

In [QuickJS](#javascript-tool-composition), tools marked `scriptable: true` are called by the same exact name (including deferred tools), using brackets when the name contains punctuation. Paste this directly as `run_js` `code`:

```javascript
const name = "mcp__repo__Second.echo";
const found = await tools.tool_search({names: [name]});
const tool = found.tools.find(t => t.name === name);
if (!tool?.scriptable) return {name, error: "Unavailable in this script"};
const reply = await tools[name]({operation: "structured"});
return "data" in reply ? reply.data : reply;
```

- **External values and large output**: External tools place inline results in `data` (which may be `null`). When omitted, check `capture_complete` and retain the full `output_ref` (the same ID may point to a larger capture), then [read by byte range](#retained-tool-output) `[offset, offset + bytes)` within the remaining bytes per page.
- **JS integer precision**: Prefer strings for large IDs when the tool supports them. Integers outside ±9,007,199,254,740,991 can be rounded in JavaScript; read the original digits as text from the indicated range (the script receives a `hint` explaining why `data` was omitted). To send a larger numeric ID, call the tool directly at the top level with the raw number.
- **Protocol integer literal range**: Model tool arguments and MCP results support integers from −9,223,372,036,854,775,808 through 18,446,744,073,709,551,615. Out-of-range arguments block the entire batch; out-of-range results are rejected by kuku. Use JSON strings for longer IDs.

### What needs approval

Risk labels describe tool purpose, not read-only status (for example, `list_jobs` and `cancel_job` are both `session`, but only the former is read-only). Actual execution is governed by [tool permissions](../how-it-works/permissions.md).

- **Approval scope and boundaries**: The three workspace modes (Full access / Ask / Read-only), host overrides, TUI `Tab` to [review a request](../how-it-works/permissions.md#approve-an-action), discovery granting no permission, exact binding (`call_tool` and scripts bind target, account scope, final arguments, and catalog), and per-operation `run_js` checks (interrupts or failures do not roll back prior writes) all follow [tool permissions](../how-it-works/permissions.md). Answering `ask_user` cannot approve an action.
- **Batch concurrency**: Submit independent calls together — file reads overlap, and reads after a workspace write in the same batch wait for the write. Check each result separately; shared files can still be modified by other Agents or programs, so pass `expected_version` when the version matters.

### Continue to the next page

Omit the cursor on the first call and keep filters and view constant across pages. A page may contain fewer than `limit` entries, and the last page may still be full.

- **Text-paged results** (`read_file`, `find_files`, `search_text`, `list_models`): Look for the final standalone `<kuku_page>` line for the next argument or end marker. Tags inside numbered lines belong to the file; quoted paths are JSON strings. Copy structured paths or cursors verbatim. Narrow the scope before concluding if a scan was incomplete.
- **JSON and QuickJS results**: Check `has_more` (`page` for `query_session`) and pass the returned cursor back verbatim.

| Tool | Pass back | Unit |
|---|---|---|
| `read_file` | `next_start_line` → `start_line` | 1-based starting line |
| `find_files`, `list_agents`, `list_values` | `next_after` → `after` | Entries after a path, Agent address, or name |
| `list_jobs`, `query_session` | `next_before` → `before` | Older Jobs or events |
| `list_models`, `list_skills`, `search_skills`, `tool_search` | `next_offset` → `offset` | 0-based entries to skip |
| `search_text` | `next_offset` → `offset` | Matching lines in `lines`; matching files in `files` and `count` |
| `read_output`, `search_output` | `next_offset` → `offset` | Bytes to skip (`search_output` `limit` counts matches) |

## Files and Skills

### Find and read files

Relative paths resolve from the Agent's workspace. Open known paths directly; otherwise search by name or content first and reuse returned paths.

| Tool | Core purpose | Default page / budget |
|---|---|---|
| `find_files` | List a directory or match filenames recursively by glob | 100 entries/page; skips common build/dependency dirs |
| `stat_file` | Check existence, size, type, and optional SHA-256 | Computes `content_hash` only with `version: true` |
| `search_text` | Regex search inside files (`lines` / `files` / `count`) | 100 entries/page; hits ordered by line within each file |
| `read_file` | Read line ranges or tail preview | First screen ~4 KiB / 80 lines; ranged reads default 32 KiB |

#### `find_files` and `stat_file`

- **`find_files`**: `find_files({path: "docs", limit: 10})` lists direct children in string array `paths`; pass a glob (for example, `find_files({pattern: "docs/**/*.md"})`) to recurse. `max_depth: 0` checks direct children only; `1` adds one level. Common build and dependency directories are skipped. Keep the trailing `/` on directories when passing `after`; `page_count` counts this page and `entry_count` counts scanned entries.
- **`stat_file`**: `stat_file({path: "README.md", version: true})` returns existence, size when available, and type (`file`, `directory`, `other`, or `missing`). Set `version: true` only when you need a regular file's SHA-256 `content_hash`.

#### `search_text`

Search a file or directory by regex — for example, `search_text({pattern: "timeout_ms", include: "**/*.rs", context: 2})`. Multiple hits on one line count once; all three views sort files by path and hits by line number within each file.

Both `find_files.pattern` and `search_text.include` start from `path`: with `path: "src"`, `"*.rs"` matches Rust files at any depth under `src`, `"./*.rs"` matches only direct children, and `"api/*.rs"` matches direct children under `src/api`. Returned paths can be used directly.

| `view` | What it returns | `offset` / `limit` unit |
|---|---|---|
| `"lines"` (default) | Matching lines in `matches`; with `context: 2`, `context_lines` adds up to 2 lines before and after (check `context_truncated` for gaps). Counts matching lines only. | Matching lines |
| `"files"` | One path per matching file | Matching files |
| `"count"` | `{path, match_count}` per matching file (full count) | Matching files |

- **Totals and scan completeness**: `search_text({path: "app.log", pattern: "ERROR", view: "count"})` gives totals without paging through every hit. `match_count` / `file_count` cover this page; `total_match_count` / `total_file_count` cover all verified files in the scan.
- **Scan limits**: `find_files` and `search_text` default to 100 results per page; scans may continue past the page limit. If `scan_complete: false`, even an empty result is partial — narrow the scope and inspect `scan_limit` or `unchecked_file`. Directory searches count files skipped for invalid UTF-8; directly targeting such a file marks the search incomplete.

#### `read_file`

`read_file({path: "app.log"})` shows small files in full; for large files, the first screen previews up to 80 lines within about 4 KiB and may append a separate tail sample.

- **Range reads**: `read_file({path: "app.log", start_line: 41, limit: 20})` reads lines 41–60. Passing either `start_line` or `limit` enables the larger page budget (32 KiB default, including line numbers and notices), with the next `start_line` in the footer when more content follows. If the first screen showed only a line prefix, the next page retries that line with the larger budget; if a full page still cannot fit it, the gap is marked and reading continues at the next available line.
- **Edge cases**: Empty files return `[Empty file]`, and starting past EOF reports the requested line and total line count. In scripts, both return empty `raw_text` with no next page; if the first line exceeds the page limit, the script gets an error with the line number — switch to `tools.read_file({path, stream: true})` with `.lines()` (supports lines up to 128 KiB).
- **Tail preview and caching**: `read_file({path: "app.log", tail: 20})` previews the last 20 lines (no line numbers or version; omit `start_line` and `limit`). When the requested lines at the same version remain visible in the Agent's context, kuku can reference the prior read (`cached: true`); pass `reread: true` to force re-display.
- **Full-read rule**: Covering all numbered pages of the current version without gaps satisfies the full-read prerequisite for [edits](#change-a-file). Tail samples, clipped line prefixes, `tail` previews, and omitted content do not count. For large calculations, use [streaming reads in a script](#javascript-tool-composition).

### Change a file

| Intent | Prerequisite |
|---|---|
| Replace one match | `edit_file` replaces `old_text` directly when it occurs once; for duplicates, add surrounding context or read a range uniquely identifying the match in the current version. |
| Replace all matches | Before `edit_file` with `replace_all: true`, the Agent must have read the current version in full or performed a confirmed full write of it. |
| Create or overwrite | `write_file` creates missing parent directories inside the workspace; overwriting an existing file requires the same full-version prerequisite as `replace_all` (partial edits alone do not qualify). |
| Delete a regular file | Supply `expected_version`, or hold a full read/write of the current version; for binary files, call `stat_file({path, version: true})` for `content_hash`. Final symlinks are rejected. |

- **Resolving ambiguity**: End samples can reveal a second match but cannot select an edit target; clipped lines or evicted pages can also hide matches. Read the target lines with `start_line` and add enough surrounding context in `old_text`.
- **Version lock and formatting**: `edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` preserves unrelated edits. Pass `expected_version` (`sha256:` string or 64 hex digits) from a read or confirmed write to require an unchanged file — this check is in addition to the table above.
- **Write validation and display**: kuku re-verifies the version at write time, preserves CRLF when replacing LF text inside CRLF files, displays `brief` as the change note, and returns a change preview or the first changed line on success.
- **Error codes**: Check `structured.reason_code` in the [tool result](#reading-a-tool-result): `snapshot_required` / `full_snapshot_required` means read the missing content; `snapshot_stale` / `old_text_not_visible` means reread the file and verify the target; exceeding [resource limits](sdk.md#limits-and-accounting) returns `resource_limit` before touching the file.

### Images, downloads and Skills

- **`view_image`**: Opens workspace PNG or JPEG files under ordinary file-read permissions.
  - **Size and preview**: Source max 32 MiB and 33,554,432 pixels; files up to 1 MiB keep original bytes, while larger images produce a transparent-background preview ≤ 1 MiB reporting both source and view dimensions (source unchanged; Session retains view bytes). `structured.preview` marks conversion; `structured.source` and `structured.view` report width, height, byte count, and MIME type.
  - **Routes and quotas**: Requires an image-capable model and a route accepting tool images (Chat Completions, Messages, or official OpenAI and DeepSeek Responses endpoints, including ChatGPT subscriptions; some routes accept user attachments only). Requests count user attachments first, then up to 4 distinct recent tool images newest-first within the byte budget. If only metadata arrives, the Agent cannot judge image content. A text-only Turn does not by itself evict tool images. Replay uses retained bytes while they remain available and fit the request.
- **`fetch_url`**: Accepts HTTP(S) URLs up to 8,192 bytes without embedded username or password. Check `structured.status` for HTTP status (including error codes), and read the body with [`read_output`](#retained-tool-output) using `structured.output_ref.id`. Bodies are bounded by both the 50 MiB download cap and available [output quota](sdk.md#limits-and-accounting) (8 MiB per output by default, including storage overhead). Cancellation discards partial downloads.
- **Skill tools**:
  - `list_skills` browses this Turn's catalog (including [packaged Skills](package-format.md) when enabled); `limit` defaults to 20, max 50. `search_skills` searches names, descriptions, headings, and text; `limit` defaults to 10, max 25. Both start `offset` at 0.
  - `use_skill` loads instructions and the directory, or confirms the same revision is already loaded. If instructions do not fit beside other results, retry `use_skill` alone in the same Turn. A Skill counts as loaded only after full instructions reach the model; reading [Skill resources](skill-format.md#skill-resources) still requires appropriate file tools and permissions.

## Run a native program

`run_command` launches `program` directly without a shell. Each `args` entry is a literal argument (preserving spaces, quotes, and shell metacharacters); omit `args` when there are none. Standard input immediately returns EOF.

```json
{"program":"git","args":["status","--short"],"title":"Check local changes"}
```

- **Working directory and lookup**: `cwd` defaults to the Agent's workspace and accepts absolute or workspace-relative paths. Prefix executables relative to `cwd` with `./` on every platform; bare names resolve via the service's `PATH` (if the local service missed a `PATH` update, run `kuku server restart` from the updated environment when idle).
- **Environment and interpreters**: Commands inherit the kuku process environment; `$HOME` in `args` stays literal. Invoke an interpreter explicitly for one-off environment variables or shell syntax/scripts:
  - Linux / macOS: `{"program":"bash","args":["-c","RUST_LOG=debug cargo test"]}` or `{"program":"sh","args":["./verify.sh"]}`
  - Windows: `{"program":"pwsh","args":["-NoProfile","-NonInteractive","-Command","$env:RUST_LOG='debug'; cargo test; exit $LASTEXITCODE"]}` or batch `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`
  - Later calls revert to the host environment.
- **Result verification**: Always check `termination`, `exit_code`, and `capture_complete`. Tool status `ok` can accompany a nonzero exit code; shells return their own exit code, so preserve failure codes when chaining checks; stderr output alone does not indicate failure. If saving output fails, check the recorded process result before retrying to avoid duplicate side effects.
- **Previews and summaries**: With `read_output` enabled, outputs over 2 KiB or 40 lines return a preview and output ID (default preview budget 8 KiB including reference; a shorter preview does not imply incomplete capture). kuku extracts diagnostics and failing tests for Cargo and pytest, and summarizes plain `tsc`, `go test`, `node --test` spec, and Git short / porcelain v1 status (`output_summary` identifies the stream and byte ranges); other formats show sample rows or JSON keys. Long failed commands with complete captures append the tail of stderr (or stdout if empty). [Read back by range](#retained-tool-output) without rerunning.

## Session Jobs

A top-level `run_command` or `run_js` can return either a finished result or a **Job handle**. Add a short `title` (up to 80 characters) for easy identification later.

| Setting | Behavior |
|---|---|
| Default | Waits up to 10 seconds by default after start for a direct result; incoming input may return a handle sooner. |
| `background: true` | Shortens that wait to 1 second; fast commands can still return directly. |
| `timeout` | Total lifetime in positive whole seconds including queue wait; defaults to 300s, capped by the host (3,600s default). The [host](sdk.md#workspace-execution) can also cap process duration separately. |

When `structured.kind` is `"job"`, keep `job_id`; the handle records the original `timeout_ms` and may include an `output_id` for checking progress. The Agent can continue other work, and kuku delivers the final outcome automatically even after the initiating Turn ends.

- **`list_jobs({limit: 5})`**: Lists this Agent's Jobs newest-first; default and max page size are both 25.
- **`wait_job({job_id: "job-7"})`**: Blocks when the next step depends on that Job. If interrupted by new input, `wait_yielded`'s `incoming_source` names the source (`identity` is the other Job's ID when caused by a Job); the first wait after a follow-up may return `wait_snapshot` with current status — review the message before replying or resuming the wait.
- **`cancel_job({job_id: "job-7"})`**: Requests cancellation and waits for cleanup. Once settled, both `wait_job` and `cancel_job` return a completion receipt with status, available timing, and result details.
- **Lifecycle and checks**: Disconnecting a client leaves Jobs running; closing the Session cancels them (`on_session_close: "cancel"`). Stop requests record only who asked — check `timed_out`, exit code, or signal separately. If cleanup is unconfirmed, inspect the Job and its side effects before retrying. See [Job lifetime and delivery](../how-it-works/sessions.md#background-jobs).

## Retained Tool Output

Commands, downloads, scripts, external tools, and long delegated replies can retain output in the Session for inspection without rerunning. Access by `id` (for example, `out_42`) or [saved `name`](#named-session-values). Agents must own the output or hold a shared reference; the host authorizes each search and read separately.

| Direct call | Starting point and limits |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | Literal UTF-8 search, optionally restricted to `stdout` or `stderr`; scans up to 8 MiB of new bytes per call; `limit` counts matches (default 32, max 128). |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | Reads from byte offset 4,096; `limit` counts raw bytes (default 8 KiB, max 32 KiB). |

- **Offsets and cross-stream matches**: Both default to byte **0**; search literals must be 1–4,096 UTF-8 bytes. Offsets count stdout and stderr together in capture order. Matches report `stream`, `offset`, and exclusive `end_offset`; a match can span segments interrupted by the other stream, so check each `segments` entry's `stream` when reading back.
- **Cursor continuation**: While `has_more` is `true` (even on an empty page), continue with returned `output_id` as `id` and `next_offset` as `offset`. Direct reads also enforce a 64 KiB JSON limit, so pages may be shorter than requested. To read a hit, request `end_offset - offset` bytes starting at `offset` (paging if needed). Each reader tracks its own offset; viewing a log in the UI does not move the Agent's position.
- **Completeness flags**: On reads, `complete` means writing finished; if both `has_more` and `complete` are `false`, check later with the same `next_offset` for new data. `capture_truncated` means quota dropped bytes; `cleanup_incomplete` means pipe cleanup timed out. On searches, `capture_complete` reports capture completeness independently of pagination.
- **Encoding and segments**: Byte pages can split UTF-8 characters; in scripts, use `out.line_records()` or `await out.text()`. To reconstruct raw bytes, use `raw_bytes` when present and the UTF-8 bytes of `text` otherwise. `segments` preserve order, offsets, and byte lengths; display text strips ANSI colors, and Windows may decode intact lines using the host OEM code page; `lossy_utf8` flags replacement characters.

## Named Session values

Ordinary captures may [expire](../how-it-works/sessions.md#output-and-cleanup); saving a named reference keeps it readable and shareable across Session reopens.

```js
save_value({name: "build_log", output_id: "out_42"})
read_output({name: "build_log", limit: 1024})
delegate({task: "Find the first build failure", values: ["build_log"]})
```

- **Saving and naming**: `output_id` aliases an existing capture without copying bytes; `value` stores up to 16 KiB of JSON (strings keep raw UTF-8 text). Names are case-sensitive, start with an ASCII letter, and allow up to 64 ASCII letters, digits, `_`, or `-`.
- **Listing and replacement**: `list_values({prefix: "build"})` returns `values` sorted by name (max 32 per page; pass `next_after` → `after`). Saving the same source again is a no-op; pass `replace: true` to change the binding.
- **Ownership and sharing**: Names belong to one Agent. `delegate` or `send_message` accepts up to 8 distinct outputs in `values` (exact name or whole reference `{id, offset: 0, bytes}`). Recipients read by shared ID; replacing the sender's name later leaves delivered references intact.

## JavaScript tool composition

Use `run_js` to compute, join, or filter data before it enters the model context. Each `code` block runs as a fresh async function body in QuickJS with standard JavaScript and top-level `await`, without `import`, `require`, Node.js globals, or browser APIs like `fetch` (use `run_command` for Node.js or project scripts).

Example 1 — stream-count every `TODO` occurrence in a file (including multiple per line):

```javascript
const path = "README.md";
const file = await tools.read_file({path, stream: true});
let count = 0;
for await (const line of file.lines()) {
  count += (line.match(/TODO/g) || []).length;
}
return {path, count};
```

Example 2 — run Git once to count tracked paths and keep the output reference:

```javascript
const run = await tools.run_command({program: "git", args: ["ls-files"]});
const {exit_code, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) return {exit_code, capture_complete, output_ref};
let tracked = 0;
for await (const line of run.stdout.lines()) tracked++;
return {tracked, output_ref};
```

### Check each action

- **Discovery and concurrency**: `tools.methods` lists built-in methods and inputs; use `tools.tool_search` when available to [find external tools](#find-and-call-a-tool). Use a small `Promise.all` for independent reads; `await` and verify dependencies sequentially.
- **Returns and errors**: Built-in tools return business fields directly (for example, `(await tools.read_file({path})).raw_text`). Failed calls throw an `Error` with `message`, `status`, and `tool` — inspect any `commit_state`, `output_ref`, or `data` before retrying. Use `Promise.allSettled` for partial success (rejected `reason` keeps error details when serialized to JSON); catching an error does not erase recorded actions or logs.
- **`tools.find_files`**: `await tools.find_files({pattern: "**/*.rs"})` returns string array `paths` (empty array valid); a path exceeding the model preview length can occupy a script page alone. [Page explicitly](#continue-to-the-next-page) with `after: page.next_after` while `page.has_more`. Each call can rescan a changing directory tree; check `scan_complete` separately before reporting totals.
- **Edit version evidence**: Reads inside a script satisfy [edits](#change-a-file) only within that script. Pass snapshot `content_hash` as `expected_version` to lock the version, or omit the key if not needed (passing `expected_version: undefined` fails before dispatch).
- **`tools.run_command`**: `await tools.run_command({program, args, cwd, timeout})` waits for exit; only `program` is required (put `background` and `title` on the outer `run_js`). Integer exit codes (even nonzero) return `exit_code`, `duration_ms`, `capture_complete`, `output_ref`, `stdout`, and `stderr`. Denial, launch failure, timeout, or cancellation throws — check `status` and any `program`, `termination`, `signal`, or `output_ref` on the error.
- **Timers and budgets**: Short delays use `await new Promise(r => setTimeout(r, 250))` (ms) with `clearTimeout(id)` to cancel; timers clean up when the script ends. Pure timer waits count toward the JS time budget (30s default); host waits count only toward the overall deadline, not the JS budget. Wait for Jobs outside the script with `wait_job`.

### Read and return large results

**Complete data reads**: Call `await .text()` / `await .json()` (max 1 MiB) or iterate `.lines()` with `for await` (max 128 KiB per line, LF / CRLF stripped).

| Source | Usage and constraints |
|---|---|
| File snapshot | `const file = await tools.read_file({path})` returns full `raw_text`, `content_hash`, and all three methods; throws if over limit and suggests `stream: true`. |
| Large file stream | `const file = await tools.read_file({path, stream: true})` exposes all three methods with no initial chunk or hash; omit `start_line`, `limit`, `tail`, and `reread`. Each page needs authorization and supplies no edit evidence. |
| [Retained output](#retained-tool-output) | `const out = await tools.read_output({id})` then `await out.text()`, `await out.json()`, or `out.lines("stderr")`; defaults to `stdout` (also used for downloads and saved values). |
| Command stream | `await run.stdout.text()`, `await run.stdout.json()`, or `run.stderr.lines()`; both streams support all three methods. Reading past inline data requires `read_output`. |

All complete readers above must start from the beginning without filters; they throw on gaps, incomplete captures, lossy decoding, or file changes detected while streaming. Let errors surface or report what was missing — never treat a partial scan as a total.

**Range reads and raw diagnostics**: Pages specifying `start_line`, `limit`, or `tail` on a file, or `offset` or `limit` on output, omit `.text()`, `.json()`, and `.lines()`. For raw output diagnostics, call `const out = await tools.read_output({id})` (or `{name}`) and iterate `out.chunks()` or `out.line_records()` with `for await`.

| `run_js` call | Return behavior |
|---|---|
| `await tools.read_file({path, start_line: 41, limit: 20})` | Page `raw_text`, full-file `content_hash`, and `next_start_line` when more lines exist. Having the hash does not count as a full read; `tail` previews have no hash. |
| `await tools.read_output({id, offset, limit})` | One byte page with `segments`; script pages default to 65,536 bytes, max 80,000 bytes. |
| `out.chunks()` | Raw segment pages (works for incomplete captures too); `complete` means writing finished — check `capture_truncated` and `cleanup_incomplete` separately. |
| `out.line_records()` | Line records across both streams (`text`, `stream`, byte offsets, and truncation flags); pass `"stdout"` or `"stderr"` to filter to one stream. |
| `await tools.search_output({id, text})` | Inspect `matches` and [page by byte offset](#retained-tool-output). |

- **Compact return values**: `return run.stdout` (or `stderr`) always returns `{stream, bytes, capture_complete, output_ref}`; use `return await run.stdout.text()` for content. JSON exceeding the inline limit (16 KiB default) or nesting deeper than 122 arrays/objects is automatically saved under `output_ref` when quota allows.
- **Console and unhandled rejections**: `console.log` / `info` / `debug` / `warn` / `error` share one bounded log (`console.error` does not throw). When a script returns `undefined`, the model receives the log; any other return value (including `null`) takes priority — return `{answer, notes}` to show both. While a script Job runs, `list_jobs` returns its `output_id` after the first log line for `read_output`; once settled, structured output links it via `console_output_ref` (errors include the ID when already persisted). Unhandled promise rejections remaining after microtasks (including inside async timer callbacks) fail the script — handle explicitly with `await`, `.catch()`, or `Promise.allSettled()`.
- **Building large outputs**: Within one script, call `const {id} = await tools.create_output({})`, `await tools.append_output({id, text})` for each UTF-8 batch, and `const saved = await tools.finish_output({id})`, verifying `saved.capture_complete` before using `saved.output_ref`. Save/list retained values via `tools.save_value` and `tools.list_values` with the same arguments as the [direct tools](#named-session-values).

## Session Coordination Tools

### Ask the user

`ask_user` returns immediately with `id`, `status: "pending"`, `required`, and guidance. Pass a nonempty `question` and 1–4 nonempty `options` (recommended first) within the input byte limit; users can also type free-form answers.

```json
{"question":"Which time zone should the report use?","options":["Local time","UTC"],"required":true}
```

Set `required: true` when the answer is needed before delivery, or `false` if the user may answer afterward. Continue independent work while waiting; no option is auto-selected. See [Waiting and replies](../how-it-works/sessions.md#waiting-and-replies).

### Request a result or send an update

```js
delegate({name: "reviewer", title: "Windows launcher", task: "Check how the launcher finds programs on Windows"})
send_message({to: "reviewer", message: "Include Windows 10"})
delegate({to: "reviewer", task: "Review the fix"})
```

- **New Agent**: Omit `to`. The recipient gets independent context, so include the goal, constraints, and material in `task` or `values`. Omit `name` for an automatic address; name collisions fail instead of routing to the existing Agent.
- **Follow-up**: Pass the returned address in `to` with only `task` and optional `values` (omit `title` and all creation options). The recipient starts a new Turn with its own context and settings.
- **One-way update**: `send_message` returns a delivery receipt and normally wakes an eligible idle recipient; set `wake: false` to queue for a later Turn. Use `delegate` when you need a reply.
- **Lookup and matching**: `list_agents({})` returns Agents in address order (max 32 per page) with `status` and available `title`, `assignment`, and `assignment_task` excerpt. Delegation receipts include recipient state, address, request ID, and `task_preview`. The recipient may still be handling an earlier assignment, so match replies by request ID (an idle Agent may have finished unrelated work).
- **Delivery and large-reply previews**: Recipients can reply normally even with `tools: []`, and [delegated results](../how-it-works/sessions.md#delegated-work) arrive automatically. To wait, send a brief progress reply without tool calls (`wait_job` accepts Job IDs only). Long replies preview up to the smaller of `max_preview_bytes` and `max_input_bytes` (8 KiB default, including notice); read the rest via `read_output` with the attached ID (the notice states when the full text is unavailable).

### Options for a new Agent

| Option | Effect |
|---|---|
| `title` | Optional display title in the user's language, chosen to stay useful across follow-ups. See [Title limits](sdk.md#operations). |
| `name`, `instructions`, `workspace` | Address, standing instructions, and working directory (defaults to the Session workspace). |
| `preset`, `tools` | Omitting `tools` uses the preset's list, or all available tools when there is no preset. |
| `connection`, `model` | Supply both connection and exact model ID, or omit both to inherit the preset/Session default; validated at creation. |
| `reasoning_effort`, `service_tier` | Select supported options independently; set `service_tier` only when explicitly requested. |

`list_models({})` reads local configuration only (no network calls, no default changes); page with `offset` / `limit` to inspect connections, model IDs, thinking options, service tiers, media capabilities, and effective image input. If a route is too large to display, use `kuku config models`. Delegation receipts include the known model selection and `view_image` availability; structured details include `event_id`, `workspace`, and available `effective_tools` and modalities.

## Conversation and Ledger Inspection

Use `query_session` for missing evidence from the active Agent's visible history, including compacted messages. Specify `conversation` to look in another Agent's history. The current batch is excluded. Rewound events are hidden unless `skip_rolled_back: false` is explicit.

- **Search** with a literal phrase or a list of up to eight phrases, e.g. `{"search":["retry","timeout"],"view":"user"}`. Matching ignores case. Each phrase fits in 160 JSON-encoded bytes excluding quotes. A match in the current human input is referenced separately by `current_input_match`, leaving space for earlier evidence. Each phrase gets a chance to supply evidence. Nearby hits can share an excerpt. The default `dialogue` view covers human and assistant text. Choose `user`, `assistant`, `agent` (incoming Agent messages), or `tools` (calls and receipts). Assistant history includes text that accompanied tool calls and the final answer the Harness delivered. Use `kind` in place of `view` for diagnostics such as `model.response`, which can include undelivered drafts.
- **Browse** without a search. The newest matching records are selected and displayed in chronological order. To check later corrections, use `{"view":"user","after":29}` without the old keywords. Both ID bounds are exclusive. The default limit is 20.
- **Read** a returned `event_id` without search terms. `text` is complete and `excerpt` is partial. Start at zero or pass the excerpt's `offset`. Use `next_offset` to continue within the same text. Positions are UTF-8 byte offsets. Keep the same conversation and any explicit event kind. When `metadata_truncated` is true, the preview omits some metadata to leave room for the matching text. You can still search by tool call ID and expand the result by `event_id`.
- **Coverage** applies to the requested filters. `page: "end"` exhausts matching records, not the contents of each excerpt. For `more`, pass `next_before` as `before`. When phrases progress independently, apply each `resume` entry separately with the other filters unchanged. An `incomplete` scan reports a gap. Continue where possible before concluding that evidence is absent.

## `update_memory`

When the host enables writes for `main`, this tool modifies one [Memory](../how-it-works/memory.md) item. `text` must be a single line without a Markdown list marker, backed by **exactly one** source of evidence below:

| Evidence | Condition |
|---|---|
| `quote` | Exact excerpt from user input or a recorded answer admitted to this Turn. `scope` defaults to `project`; use `global` only on an explicit cross-project request. |
| `source` | Project-relative path verified by `read_file` in this Turn; a read by a delegated Agent in the same workspace also qualifies once its result reaches this Turn. File version must still match. |

- **Editing and deletion**: `heading` takes a section title without Markdown markers. For replacement, put exact, uniquely identifiable observed text in `before`; for deletion, supply `before`, a direct user `quote`, and explicit `text: null`. Modifying handwritten items requires an explicit user request.
- **Review and outcome**: Set `suggest: true` to submit for review ([policy](../how-it-works/permissions.md#memory) can also require it). Check `structured.status` (`saved`, `suggested`, or `unchanged`); saves and suggestions also return `id`, `scope`, `before`, and `text`.

## Reading a tool result

Within the same Agent's Turn, match [`tool.result` records](events.md#record-kinds) to their calls by `tool_call_id`. Denied calls have no dispatch record but still have a result. Job handles account for the original call; the final outcome arrives separately.

| Field | Meaning |
|---|---|
| `status` | `ok`, `error`, `blocked`, or `cancelled` |
| `summary` | Short outcome summary |
| `model_content` | Tool text before the shared batch budget applies |
| `truncated` | Whether the result was shortened or command capture was incomplete |
| `structured` | Optional details (exit code, output reference, file error `reason_code`, etc.) |

Items in a large batch share a budget for what reaches the model. Shortened results keep the call identifier and outcome. Use a narrower file range or retained output ID for omitted details; retries and reopens preserve the view already shown to the model.
