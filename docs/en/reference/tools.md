# Tools

Ask kuku to “run the tests and show me the first failure.” The Agent can run the command, search the saved log and read just the failed assertion. You can also name the tools you want it to use or choose them in an [Agent preset](agent-format.md).

| What you need | Tools to use |
|---|---|
| [Find a file or a line of code](#files-and-skills) | `find_files` matches names, `search_text` matches a regex inside files, `read_file` opens a range. |
| [Find an external tool](#find-and-call-a-tool) | `tool_search` looks up names and arguments. `call_tool` runs a deferred tool. |
| [Change a file](#change-a-file) | `edit_file` replaces exact text. `write_file` supplies the whole file. `remove_file` deletes one file. |
| [Run a program](#run-a-native-program) or [work in batches](#javascript-tool-composition) | `run_command` runs one program. `run_js` combines calls and computes a result. Both can return a [Job](#session-jobs). |
| [Inspect a long result](#retained-tool-output) | `search_output` finds literal text, `read_output` opens the matching bytes and `save_value` [keeps a reference](#named-session-values) for later. |
| [Ask for help](#session-coordination-tools) | `ask_user` asks for a decision, `delegate` requests a result and `send_message` sends an update. |
| Recall earlier work | `query_session` searches [this Session](#conversation-and-ledger-inspection). `update_memory` saves [a lasting instruction or project fact](#update_memory). |

Examples such as `read_file({path: "README.md"})` show the tool name and its arguments. In a script, call `await tools.read_file({path: "README.md"})`.

## Built-In Tools

An explicit `tools` list replaces the preset's list. With `tools: []` the Agent can still answer and return delegated work. [CLI flags](cli.md#kuku-run) can narrow the selection. `--no-agents` disables `delegate`, `send_message` and `list_agents`, leaving `ask_user` available. `--no-skills` disables Skill loading and all three Skill tools. Explicitly selecting a tool disabled by these flags fails validation.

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
| [`tool_search`](#find-and-call-a-tool) | `query`, `names` or `source` | `source` filter, `offset`, `limit` | `read` |
| [`call_tool`](#find-and-call-a-tool) | `name`, `arguments` | — | `execute` (target permissions apply) |
| `list_jobs` | — | `before`, `limit` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text` and either `id` or `name` | `stream`, `offset`, `limit` | `read` |
| `read_output` | `id` or `name` | `offset`, `limit` | `read` |
| `save_value` | `name` and either `output_id` or `value` | `replace` | `session` |
| `list_values` | — | `prefix`, `after`, `limit` | `read` |
| `ask_user` | `question`, `options`, `required` | — | `session` |
| `delegate` | `task` | `to`, `values`, [creation options](#options-for-a-new-agent) | `session` |
| `send_message` | `to`, `message` | `wake`, `values` | `session` |
| `list_agents` | — | `after`, `limit` | `session` |
| `list_models` | — | `offset`, `limit` | `read` |
| `list_skills` | — | `offset`, `limit` | `read` |
| `search_skills` | `query` | `offset`, `limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`, `kind`, `conversation`, `before`, `after`, `from_turn`, `to_turn`, `limit`, `skip_rolled_back` | `read` |
| `update_memory` | `text` and either `quote` or `source` | `before`, `scope`, `heading`, `suggest` | `session` |

### Find and call a tool

Direct calls, discovery and scripts share the Agent's tool selection. Common tools include full definitions. For **deferred** tools, the model first sees names and short descriptions, or counts by source for a large directory. Looking up a definition leaves the original tool list and messages in place.

The default tool set includes `tool_search` and `call_tool` from the first request. If a host limits the tool set, selected deferred tools make both available. A scriptable external tool alone adds only search. An empty selection exposes neither.

A new directory replaces the previous directory. A revision can indicate changed parameters, permissions or a server upgrade even when the names match. Check the current definition when you need a tool. An update requires no action.

Use a keyword query such as `tool_search({query: "echo", source: "repo"})` or supply 1–16 exact `names`. The optional `source` is a server key, `host` or `builtin`. To browse one source, pass just `source` and any paging options. Pages default to 6 definitions, at most 16. If the MCP server itself is named `host` or `builtin`, use `mcp:host` or `mcp:builtin` as its source. Copy the tool name unchanged.

If a result lists names without schemas, ask for one definition in a separate call with `names: [name], limit: 1`. A single definition can exceed the shared preview target. The model request still has to fit. A spelling suggestion never runs a tool on your behalf.

Inside a script, `tools.tool_search` lists only methods you can call there, with their JavaScript arguments and return behavior. If a single external schema exceeds the script reply limit, look up that exact name with top-level `tool_search`.

Copy the returned `name` exactly, including case and punctuation. Follow `input_schema`. Call a declared tool directly. Only deferred tools (`deferred: true`) use `call_tool` at the top level. This example uses the [MCP test server](../../../crates/kuku/tests/mcp_stdio/server.py) registered as `repo`. Its `Second.echo` tool requires a string called `operation`. [Connect a server](sdk.md#connect-an-mcp-stdio-server)

```js
tool_search({names: ["mcp__repo__Second.echo"]})
call_tool({name: "mcp__repo__Second.echo", arguments: {operation: "structured"}})
```

In [QuickJS](#javascript-tool-composition), call a `scriptable: true` tool by that same name, even when deferred. Use brackets for names with punctuation. To run the same example in a script, paste this into `run_js` as its `code`.

```javascript
const name = "mcp__repo__Second.echo";
const found = await tools.tool_search({names: [name]});
const tool = found.tools.find(t => t.name === name);
if (!tool?.scriptable) return {name, error: "Unavailable in this script"};
const reply = await tools[name]({operation: "structured"});
return "data" in reply ? reply.data : reply;
```

External tools put the actual inline value in `data`, which can be `null`. If `data` is absent, check `capture_complete` and keep the entire `output_ref`. The ID can refer to a larger capture. [Read by byte range](#retained-tool-output) from `offset` up to, but excluding, `offset + bytes`, limiting each page to the remaining bytes.

Keep large record IDs as strings when the tool accepts them. JavaScript can round integers outside ±9,007,199,254,740,991. For those replies, read the original digits as text from the indicated range. The script gets a `hint` explaining why `data` was omitted. To send a larger numeric ID, call the tool directly using its original digits.

The supported range for integer literals in model tool arguments and MCP results is −9,223,372,036,854,775,808 through 18,446,744,073,709,551,615. An out-of-range integer in the arguments prevents the batch from running. An out-of-range integer in a result causes kuku to reject that result. Use JSON strings for longer IDs.

### What needs approval

The risk label describes the tool. [Permissions](../how-it-works/permissions.md) decide whether an action can run. For example, `list_jobs` and `cancel_job` both have the `session` label, but only the first is read-only.

- **Full access** allows actions subject to host policy and built-in safeguards. **Ask** requires approval for actions that are not read-only, including writes, commands and delegation. **Read-only** blocks those actions.
- The host can also deny an action or ask for approval in any mode. In the TUI, press `Tab` from the composer to [review the request](../how-it-works/permissions.md#review-a-request). Check the Agent, directory and final arguments. Answering `ask_user` cannot approve an action.
- Discovery grants no permission. For `call_tool` and scripts, approval covers the actual tool, server and account scope where applicable, final arguments and working directory. A changed binding cannot reuse an old approval.
- The host checks `run_js` and each operation it calls. The permission mode applies to each operation, so a script can read files and then pause for approval at a write. Earlier writes remain if a later action fails or you stop the script.

Submit independent calls together. File reads can overlap. A read following a workspace change in the batch waits for it. Check each result separately. Other Agents and programs can still change shared files, so use `expected_version` when the version matters.

### Continue to the next page

Omit the cursor on the first call. Keep the same filters and view. A page can be shorter than `limit`, and the last page can be exactly full.

In a paged text result from `read_file`, `find_files`, `search_text` or `list_models`, look for the final `<kuku_page>` line. It gives the next argument or marks the end. A tag inside a numbered line belongs to the file. Quoted paths are JSON strings. Copy the structured path or cursor directly. If a scan was incomplete, narrow the search before drawing conclusions.

In JSON results and QuickJS, follow `has_more` and copy the returned value into the next call.

| Tool | Pass back | Unit |
|---|---|---|
| `read_file` | `next_start_line` as `start_line` | First line to read, starting at 1 |
| `find_files`, `list_agents`, `list_values` | `next_after` as `after` | Entries after a path, Agent address or name |
| `list_jobs`, `query_session` | `next_before` as `before` | Older Jobs or events |
| `list_models`, `list_skills`, `search_skills`, `tool_search` | `next_offset` as `offset` | Entries to skip, starting at 0 |
| `search_text` | `next_offset` as `offset` | Matching lines in `lines`, matching files in `files` and `count` |
| `read_output`, `search_output` | `next_offset` as `offset` | Bytes to skip. Search `limit` counts matches. |

## Files and Skills

### Find and read files

Relative paths start in the Agent's workspace. If you know the file, open it directly. Otherwise, search by name or content and use the returned path.

- `find_files({path: "docs", limit: 10})` lists immediate entries as strings in `paths`. A glob such as `find_files({pattern: "docs/**/*.md"})` searches recursively. `max_depth: 0` means direct children, `1` adds one level. Common build and dependency directories are skipped. Keep the trailing `/` on directories when passing `next_after` as `after`. `page_count` counts this page, `entry_count` the scan.
- `stat_file({path: "README.md", version: true})` checks existence, size when available and type (`file`, `directory`, `other` or `missing`). Only set `version: true` when you need a regular file's SHA-256 `content_hash`.

**Search by content.** `search_text({pattern: "timeout_ms", include: "**/*.rs", context: 2})` searches by regex. Set `path` to one file or directory. A line with several hits counts once. All three views list files in path order. Within each file, hits follow line order.

Both `find_files.pattern` and `search_text.include` start at `path`. With `path: "src"`, `"*.rs"` matches Rust files anywhere under `src`, `"./*.rs"` matches only its direct children, and `"api/*.rs"` matches files directly under `src/api`. Use returned paths as they are.

| `view` | What you see | `offset` and `limit` count |
|---|---|---|
| `"lines"` (default) | Read hits from `matches`. With `context: 2`, `context_lines` also gives up to two lines on either side. Check `context_truncated` for gaps. Only hits count. | Matching lines |
| `"files"` | One path per matching file | Matching files |
| `"count"` | One `{path, match_count}` per matching file, with its full count | Matching files |

For example, `search_text({path: "app.log", pattern: "ERROR", view: "count"})` gives a total without paging through every hit. `match_count` and `file_count` describe this page. `total_match_count` and `total_file_count` cover all verified files in the scan.

`find_files` and `search_text` default to 100 results per page. The scan can continue past the page limit. If `scan_complete: false`, even an empty result is partial. Narrow the scope and check `scan_limit` or `unchecked_file`. A directory search counts files skipped for invalid UTF-8. If you explicitly request such a file, the search is incomplete.

**Read by line.** `read_file({path: "app.log"})` shows a small file in full. For large files the first page previews up to 80 lines within about 4 KiB and may sample the end separately.

- `read_file({path: "app.log", start_line: 41, limit: 20})` requests lines 41–60. Setting either option uses the larger page budget (32 KiB by default, including line numbers and notices). If there are more lines, the footer gives the next `start_line`. If the first preview shows only a line prefix, the next page tries that line with the larger budget. If a full page still cannot hold it, the result marks the gap and continues at the following line when available.
- An empty file returns `[Empty file]`. Starting past the end reports the requested line and the total line count. In scripts, both cases have empty `raw_text` and no next page. If a page cannot fit its first line, the script gets an error with the line number. Try `tools.read_file({path, stream: true})` and `.lines()` for lines up to 128 KiB.
- `read_file({path: "app.log", tail: 20})` previews the last 20 lines without numbers or a version. Omit `start_line` and `limit`.
- If the same Agent can still see the requested lines from the same version, kuku can point to the earlier read (`cached: true`). Set `reread: true` to show them again.

Numbered pages covering the current version without gaps count as a full read for [edits](#change-a-file). End samples, line prefixes, `tail` previews and text omitted from the model's view do not count. For large calculations, [stream the file inside a script](#javascript-tool-composition).

### Change a file

| Intent | What the Agent needs |
|---|---|
| Replace one occurrence | `edit_file` can replace `old_text` directly if it occurs exactly once. For repeated text, include more surrounding text or read a range that singles out one occurrence in the current version. |
| Replace all occurrences | `edit_file` with `replace_all: true` requires a full read or the Agent's own confirmed full write of this version. |
| Create or overwrite | `write_file` creates missing parent directories in the workspace. Overwriting requires the same full-file knowledge as `replace_all`. A partial edit alone cannot establish it. |
| Remove a regular file | Supply `expected_version`, or use a version the Agent has already seen or written in full. For a binary file, use `stat_file({path, version: true})` and pass its `content_hash`. A final symlink is rejected. |

An end sample can reveal a second match but cannot select a location for editing. A clipped line or an evicted page can also hide a match. If the target is ambiguous, read the intended lines with `start_line` and include enough surrounding text in `old_text` to identify one occurrence.

For example, `edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` preserves unrelated changes. To require an unchanged file, add `expected_version` from a read or confirmed write. Use the returned `sha256:` string or all 64 hexadecimal digits. For edits and overwrites this check is additional to the requirements above.

kuku verifies the version again at write time. It preserves CRLF when matching and replacing LF text in a CRLF file. `brief` labels the change for display. A successful edit shows a preview or the first changed line.

Check `structured.reason_code` in the [result](#reading-a-tool-result). For `snapshot_required` or `full_snapshot_required`, read the missing content. For `snapshot_stale` or `old_text_not_visible`, reread the current file and verify the target. An edit that exceeds its [resource limits](sdk.md#limits-and-accounting) returns `resource_limit` before changing the file.

### Images, downloads and Skills

- `view_image` opens a workspace PNG or JPEG with ordinary file-read permissions. The source can be up to 32 MiB and 33,554,432 pixels. Files up to 1 MiB keep their original bytes. For larger files, kuku prepares a preview of at most 1 MiB, keeps transparency and reports both sets of dimensions. The original file stays untouched. The Session retains the bytes prepared for viewing. In the result, `structured.preview` indicates a conversion. `structured.source` and `structured.view` report width, height, byte count and MIME type. It requires an image-capable model and a route that accepts tool images (Chat Completions, Messages, or the official OpenAI and DeepSeek Responses endpoints, including ChatGPT subscriptions). Some routes only accept user attachments. After attachments, up to four distinct recent tool images fit into a request, newest first, subject to the byte budget. If only metadata arrives, the Agent cannot judge the image.
- `fetch_url` accepts an HTTP(S) URL up to 8,192 bytes without a username or password. Check `structured.status` for the HTTP status, including errors. Use `structured.output_ref.id` with [`read_output`](#retained-tool-output) for the body. The body must fit both the 50 MiB download limit and the available [output quota](sdk.md#limits-and-accounting) (8 MiB per output by default, including storage overhead). Cancellation discards the partial download.
- `list_skills` browses this Turn's catalog, including [packaged Skills](package-format.md) when enabled. `search_skills` searches names, descriptions, headings and text. `offset` skips entries from zero. The default and maximum `limit` are 20 and 50 for listing, 10 and 25 for search. `use_skill` loads instructions and the directory, or confirms that revision is already loaded. If the instructions do not fit alongside other results, call `use_skill` on its own in the same Turn. A Skill only counts as loaded when the full instructions reach the model. Reading [Skill resources](skill-format.md#skill-resources) still needs the appropriate file tools and permissions.

## Run a native program

`run_command` starts `program` directly. Each `args` entry is one literal argument, even if it contains spaces, quotes or shell characters. Omit `args` for no arguments. Standard input returns EOF.

```json
{"program":"git","args":["status","--short"],"title":"Check local changes"}
```

- `cwd` defaults to the Agent's workspace and accepts absolute or workspace-relative paths. Use `./` for executables relative to `cwd` on any platform. Bare names use the service's `PATH`. If the local service missed a `PATH` change, run `kuku server restart` from the updated environment once it is idle.
- Commands inherit the environment of the kuku process that runs them. A shell variable such as `$HOME` stays literal in `args`. To set a variable for one command, use the target platform's interpreter, for example `{"program":"bash","args":["-c","RUST_LOG=debug cargo test"]}`. Later calls start with the host environment again. On Windows with PowerShell 7, use `{"program":"pwsh","args":["-NoProfile","-NonInteractive","-Command","$env:RUST_LOG='debug'; cargo test; exit $LASTEXITCODE"]}`.
- For shell syntax or a script, pass the interpreter explicitly, for example `{"program":"sh","args":["./verify.sh"]}`. Windows batch files also need an interpreter, for example `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`.
- **Check `termination`, `exit_code` and `capture_complete`.** Tool status `ok` can accompany a nonzero exit code. A shell reports its own exit code, so preserve failures when combining checks. Output on stderr alone does not indicate failure. If saving the output fails, check the recorded process result before retrying. The program may already have changed files.

With `read_output` available, commands returning more than 2 KiB or 40 lines give the Agent a preview and an output ID. The default preview budget is 8 KiB, including the reference. A shortened preview can still point to a complete capture.

Recognized Cargo and pytest reports highlight diagnostics and failing tests. Plain `tsc`, `go test`, `node --test` spec and Git short or porcelain v1 status reports can also be summarized. `output_summary` identifies the stream and byte ranges behind a summary. Other formats get a preview, often with sample rows or JSON keys. For a long failed command with a complete capture, the generic preview includes the end of stderr or, if empty, stdout. [Read the relevant range](#retained-tool-output) without rerunning the command.

## Session Jobs

A top-level `run_command` or `run_js` can return either a finished result or a **Job handle**. Give the action a short `title` (up to 80 characters) so you can recognize it later.

| Setting | What it controls |
|---|---|
| Default | Once the program or script starts, kuku waits up to 10 seconds by default for a direct result. New input can bring back a handle sooner. |
| `background: true` | Shortens that wait to 1 second. A fast command can still return its result directly. |
| `timeout` | Total lifetime in positive whole seconds, including the wait to start. Defaults to 300, capped by the host (3,600 by default). The [host](sdk.md#workspace-execution) can also limit each process. |

If `structured.kind` is `"job"`, keep `job_id`. The handle records the original `timeout_ms` and may include an `output_id` for reading progress. The Agent can continue other work. kuku delivers the outcome automatically, even if the initiating Turn has ended.

- `list_jobs({limit: 5})` lists this Agent's five newest Jobs. Pages default to 25 Jobs, which is also the maximum.
- `wait_job({job_id: "job-7"})` waits when the next step depends on that Job. If new input interrupts the wait, `wait_yielded` identifies the source in `incoming_source`. For a Job, `identity` is its ID. The first wait after a follow-up can return `wait_snapshot` with the current status. Check the message before deciding whether to reply or keep waiting.
- `cancel_job({job_id: "job-7"})` requests cancellation and waits for cleanup. Both control tools return a completion receipt once the Job settles, with status, available timing and result details.

Disconnecting a client leaves Jobs running. Closing the Session cancels them (`on_session_close: "cancel"`). A stop request identifies who asked to stop. Check the actual outcome separately, including `timed_out`, exit code or signal. If cleanup is unconfirmed, review the Job and its effects before retrying. [Job lifetime and delivery](../how-it-works/sessions.md#background-jobs)

## Retained Tool Output

Commands, downloads, scripts, external tools and long delegated replies can leave output in the Session. Inspect it without repeating the action. Choose either `id` (for example `out_42`) or a [saved `name`](#named-session-values). The Agent must own the output or have a shared reference. The host authorizes each search and read separately.

| Direct call | Starting point and limits |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | Find literal UTF-8 text, optionally in `stdout` or `stderr` only. Scan up to 8 MiB of new bytes per call. `limit` counts matches, default 32, maximum 128. |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | Open a range starting at byte 4,096. `limit` counts raw bytes, default 8 KiB, maximum 32 KiB. |

Both start at byte **0** by default. Literals must be 1–4,096 UTF-8 bytes. Offsets count stdout and stderr together in capture order. Search matches include `stream`, `offset` and an exclusive `end_offset`. A match can span chunks of one stream with the other stream in between. Check the `stream` of each entry in `segments` when reading that range.

**Continue with the returned cursor.** While `has_more` is true, reuse `output_id` as `id` and `next_offset` as `offset`, even after an empty page. A direct read also has a 64 KiB JSON limit, so a page can be shorter than requested. To read a hit, start at its `offset` and request `end_offset - offset` bytes, paging if necessary. Each reader chooses its own offset. Viewing a log in the UI does not advance the Agent's position.

**Check what was captured.** On a read, `complete` means the writer has finished. When `has_more` and `complete` are both false, use `next_offset` later for new data. `capture_truncated` means the quota discarded bytes. `cleanup_incomplete` means pipe cleanup reached its deadline. On a search, `capture_complete` describes the capture independently of pagination.

A byte page can split a UTF-8 character. For text in scripts, use `out.line_records()` or `await out.text()`. To reassemble bytes, use `raw_bytes` where present and the UTF-8 bytes of `text` elsewhere.

`segments` preserve order, offsets and byte lengths. Display text strips ANSI colors. Windows can also decode intact lines using the host OEM code page. `lossy_utf8` flags replacement characters.

## Named Session values

Keep a build log for a follow-up, even after reopening the Session. Ordinary captures can [expire](../how-it-works/sessions.md#output-and-cleanup).

```js
save_value({name: "build_log", output_id: "out_42"})
read_output({name: "build_log", limit: 1024})
delegate({task: "Find the first build failure", values: ["build_log"]})
```

- `output_id` names a capture without copying its bytes. Alternatively, pass `value` for up to 16 KiB of JSON. Strings retain their UTF-8 text. Names are case-sensitive, start with an ASCII letter and allow up to 64 ASCII letters, digits, underscores or hyphens.
- `list_values({prefix: "build"})` returns `values` in name order, up to 32 per page. Pass `next_after` as `after` to continue. Saving the same source again is harmless. Use `replace: true` to change a binding.
- Names belong to one Agent. `values` on `delegate` or `send_message` accepts up to eight distinct outputs as exact names or whole references (`id`, `offset: 0` and `bytes`). The recipient reads by the shared ID. Replacing the sender's name later leaves the delivered reference intact.

## JavaScript tool composition

Use `run_js` to calculate, join or filter data before it reaches the model. Each `code` block runs as a fresh async function body in QuickJS. Use standard JavaScript and top-level `await`. For Node.js or project scripts, use `run_command` with an installed interpreter. QuickJS has no `import`, `require`, Node.js globals or browser APIs such as `fetch`.

For example, count every occurrence of `TODO` in a file, including several on one line. Paste this into `code` in a workspace with a `README.md`.

```javascript
const path = "README.md";
const file = await tools.read_file({path, stream: true});
let count = 0;
for await (const line of file.lines()) {
  count += (line.match(/TODO/g) || []).length;
}
return {path, count};
```

For fresh command output, run the program once. This example counts tracked paths in a Git repository and keeps the reference for follow-up.

```javascript
const run = await tools.run_command({program: "git", args: ["ls-files"]});
const {exit_code, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) return {exit_code, capture_complete, output_ref};
let tracked = 0;
for await (const line of run.stdout.lines()) tracked++;
return {tracked, output_ref};
```

### Check each action

`tools.methods` lists built-in methods and inputs. Find [external tools](#find-and-call-a-tool) with `tools.tool_search` when available. For independent reads, use a small `Promise.all` batch. Await each result before starting work that depends on it.

Built-in tools return their fields directly, for example `(await tools.read_file({path})).raw_text`. A failed action throws an `Error` with `message`, `status` and `tool`. Check any `commit_state`, `output_ref` or `data` before retrying. For partial success, `Promise.allSettled` keeps each rejected call's error in `reason`, including when serialized to JSON. Catching an error leaves the recorded actions and logs intact.

- `await tools.find_files({pattern: "**/*.rs"})` returns `paths`, an array of strings. An empty match list is valid. A path too long for the model preview can occupy a script page on its own. [Page explicitly](#continue-to-the-next-page) with `after: page.next_after` while `page.has_more`. Each call can rescan a changing tree. Check `scan_complete` separately before reporting a total.
- A file read can support [edits](#change-a-file) in this script only. Pass the snapshot's `content_hash` as `expected_version` to require that version. Omit the argument if you don't need the check. Explicit `expected_version: undefined` fails before dispatch.
- `await tools.run_command({program, args, cwd, timeout})` waits for exit. Only `program` is required. Put `background` and `title` on the outer `run_js`. An integer exit code, even nonzero, returns `exit_code`, `duration_ms`, `capture_complete`, `output_ref`, `stdout` and `stderr`. Denial, launch failure, timeout or cancellation throws. Check `status` and any `program`, `termination`, `signal` or `output_ref` on the error.
- For a short delay, use `await new Promise(r => setTimeout(r, 250))` in milliseconds. `clearTimeout(id)` cancels a timer. Timers end with the script. Timer-only waits count toward the JavaScript time budget (30 seconds by default). Host waits count toward the overall deadline and are excluded from this JavaScript budget. To wait for a Job, call `wait_job` outside the script.

### Read and return large results

**For complete data**, call `.text()` or `.json()` with `await`, or iterate `.lines()` with `for await`. The first two read up to 1 MiB. Each line can use up to 128 KiB including the LF or CRLF, which the reader removes.

| Source | Examples |
|---|---|
| File snapshot | `const file = await tools.read_file({path})` returns the full `raw_text`, `content_hash` and all three methods. If the snapshot exceeds the limit, the call throws and suggests `stream: true`. |
| Large file | `const file = await tools.read_file({path, stream: true})` provides all three methods without exposing a first chunk or hash. Omit `start_line`, `limit`, `tail` and `reread`. Each page needs authorization. Streaming supplies no edit evidence. |
| [Retained output](#retained-tool-output) | `const out = await tools.read_output({id})` then `await out.text()`, `await out.json()` or `out.lines("stderr")`. All three methods default to `stdout`, also used for downloads and saved values. |
| Command | `await run.stdout.text()`, `await run.stdout.json()` or `run.stderr.lines()`. Both streams support all three methods. Reading beyond inline data requires `read_output`. |

Start at the beginning without filters. These readers throw on gaps, incomplete captures, lossy decoding or a detected file change while streaming. Let the error surface or report what was missing. A partial scan cannot establish a total.

**For a range**, set any of `start_line`, `limit` or `tail` on a file, or `offset` or `limit` on output. Pages omit `.text()`, `.json()` and `.lines()`. **For diagnostics**, use `const out = await tools.read_output({id})` or pass `{name}` instead. Iterate `out.chunks()` or `out.line_records()` with `for await`.

| Inside `run_js` | What you get |
|---|---|
| `await tools.read_file({path, start_line: 41, limit: 20})` | The page’s `raw_text`, the entire file’s `content_hash` and, if more lines are available, `next_start_line`. A hash alone does not count as a full read. A `tail` preview has no hash. |
| `await tools.read_output({id, offset, limit})` | One byte page with `segments`. Script pages default to 65,536 bytes, at most 80,000. |
| `out.chunks()` | Pages with raw segments, even for partial captures. `complete` means writing ended. Check `capture_truncated` and `cleanup_incomplete` separately. |
| `out.line_records()` | Records with `text`, `stream`, byte offsets and truncation flags for both streams. Pass `"stdout"` or `"stderr"` to select one. |
| `await tools.search_output({id, text})` | Inspect `matches` and [continue by byte offset](#retained-tool-output). |

Return a small JSON value. `return run.stdout` always gives `{stream, bytes, capture_complete, output_ref}`. To return the text, use `return await run.stdout.text()`. The same applies to `stderr`. If JSON exceeds the inline limit (16 KiB by default) or nests more than 122 arrays and objects, kuku saves it under `output_ref` when quota permits.

`console.log`, `info`, `debug`, `warn` and `error` share one bounded log. Logging an error does not throw. If the script returns `undefined`, the model receives the log. Any other return value, including `null`, takes priority. Return `{answer, notes}` to show both. While the script Job runs, get its `output_id` from `list_jobs` after the first log entry. Pass it as `id` to `read_output`. When the Job finishes, its structured result identifies the saved log in `console_output_ref`.

If a script fails after logging, the error includes the saved console ID when available. Read it with `read_output` if enabled. A rejected promise left unhandled after the current microtasks run fails the script, including a rejection in an async timer callback. Use `await`, `.catch()` or `Promise.allSettled()` to handle failures explicitly.

To build a large output, start with `const {id} = await tools.create_output({})`, call `await tools.append_output({id, text})` for each UTF-8 batch, then `const saved = await tools.finish_output({id})` in the same script. Check `saved.capture_complete` before using `saved.output_ref`. To keep selected results, use `tools.save_value` and `tools.list_values` with the [same arguments](#named-session-values) as the direct tools.

## Session Coordination Tools

### Ask the user

`ask_user` returns immediately with an `id`, `status: "pending"`, `required` and guidance. Supply a nonempty question and one to four nonempty options, recommended first, within the input byte limit. The user can also type an answer.

```json
{"question":"Which time zone should the report use?","options":["Local time","UTC"],"required":true}
```

Set `required` to `true` if the task needs the answer before delivery, or `false` if the user can reply after delivery. Continue independent work while waiting. No option is selected automatically. [Waiting and replies](../how-it-works/sessions.md#waiting-and-replies)

### Request a result or send an update

```js
delegate({name: "reviewer", title: "Windows launcher", task: "Check how the launcher finds programs on Windows"})
send_message({to: "reviewer", message: "Include Windows 10"})
delegate({to: "reviewer", task: "Review the fix"})
```

- **New Agent.** Omit `to`. The recipient starts with independent context, so include the goal, constraints and relevant material in `task` or `values`. Omit `name` for an automatic address. A name collision fails without assigning the task to the existing Agent.
- **Follow-up.** Set `to` to the returned address. Supply only `task` and optional `values` alongside it. Omit `title` and all other creation options. The recipient uses its own context and settings in a new Turn.
- **One-way update.** `send_message` returns a delivery receipt and normally wakes an eligible idle recipient. Set `wake: false` to queue for a later Turn. Use `delegate` when you need a reply.

`list_agents({})` returns up to 32 Agents per page in address order. It shows `status` and, when available, `title`, the active `assignment` and its `assignment_task` excerpt. A delegation receipt includes the recipient's state, address, request ID and a `task_preview` of the work just delivered. The recipient may still be working on an earlier assignment. Match a reply by request ID. An idle Agent may have finished unrelated work.

The recipient can reply normally, even with `tools: []`. The [matching result](../how-it-works/sessions.md#delegated-work) arrives automatically. To wait, the Agent can give a short progress reply without calling tools. `wait_job` accepts only a Job ID. Long answers have a preview capped at the smaller of `max_preview_bytes` and `max_input_bytes` (8 KiB by default), including the notice. Use the attached ID with `read_output` for the rest. The notice says if the full answer is unavailable.

### Options for a new Agent

| Option | Effect |
|---|---|
| `title` | Optional display title in the user's language. Choose a topic that remains useful across follow-ups. [Title limits](sdk.md#operations) |
| `name`, `instructions`, `workspace` | Choose an address, standing instructions and a working directory. The directory defaults to the Session workspace. |
| `preset`, `tools` | Omit `tools` to use the preset's list or, without a preset, all available tools. |
| `connection`, `model` | Supply both the connection and exact model ID, or omit both for the preset or Session default. Creation validates the selection. |
| `reasoning_effort`, `service_tier` | Choose supported settings independently. Set a service tier only when explicitly requested. |

`list_models({})` reads the current configuration without contacting providers or changing defaults. Page through the results with `offset` and `limit` to check the connection, model ID, thinking options, tiers, media and effective image input. If a route is too large to display, see `kuku config models`. The delegation receipt reports the known selection and `view_image` availability. Its structured details include `event_id`, `workspace` and, when available, `effective_tools` and modalities.

## Conversation and Ledger Inspection

Use `query_session` to find earlier [Session events](events.md), including work summarized during compaction. For example, `query_session({conversation: "reviewer", kind: "tool.result", limit: 5})` finds that Agent's five most recent tool results.

- `search` matches text without regard to case. `kind` selects an event type. Specify `"context.skills"` to include Skill catalog records, which are hidden by default.
- To go back in time, pass `next_before` as `before`. This excludes the boundary event. `after` sets an exclusive lower bound on event IDs. `from_turn` and `to_turn` count back from `0` (most recent), inclusive. `skip_rolled_back` defaults to `true`.
- `limit` defaults to 20. Recent matches take priority and `events` appear in increasing ID order. Check `scan_complete` and `scan_limit` for gaps, even when `has_more` is false. An `abbreviated` event keeps its ID, kind and available Turn and tool-call identifiers.

## `update_memory`

When the host enables writes for `main`, this direct tool changes one [Memory](../how-it-works/memory.md) item. Supply a single line of `text` without a Markdown list marker and exactly one source of evidence.

| Evidence | When to use it |
|---|---|
| `quote` | An exact excerpt from the user's input or recorded answer admitted to this Turn. `scope` defaults to `project`. Use `global` only with an explicit cross-project request. |
| `source` | A project-relative path verified by `read_file` this Turn. A delegated Agent in the same workspace can supply the read if its result reached this Turn. The file version must still match. |

Use `heading` for a section title without Markdown markers. To replace an item, copy its exact, uniquely identifiable observed text into `before`. To delete it, include `before`, a direct user `quote` and explicit `text: null`. Changing handwritten items requires the user's explicit request.

Set `suggest: true` to request review. [Policy](../how-it-works/permissions.md#memory) can require it. Check `structured.status` for `saved`, `suggested` or `unchanged`. Saves and suggestions also return `id`, `scope`, `before` and `text`.

## Reading a tool result

Match a [`tool.result` record](events.md#record-kinds) to its call by `tool_call_id` within the Agent's Turn. A denied call has a result without dispatch. A Job handle accounts for the original call and the outcome arrives separately.

| Field | Meaning |
|---|---|
| `status` | `ok`, `error`, `blocked` or `cancelled` |
| `summary` | Short description of the outcome |
| `model_content` | Tool text before the shared batch limit applies |
| `truncated` | Whether the result was shortened or the command capture was incomplete |
| `structured` | Optional details such as an exit code, output reference or file error `reason_code` |

Large batches share a budget for what the model sees. A shortened result still identifies the call and its outcome. Use a narrower file range or the retained output ID for omitted details. Retries and reopens preserve the view already shown.
