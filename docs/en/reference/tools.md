# Tools

Ask kuku to “run the tests and show me the first failure.” The Agent can run the command, search the saved log and read just the failed assertion. You can also name the tools you want it to use or choose them in an [Agent preset](agent-format.md).

| What you need | Tools to use |
|---|---|
| [Find a file or a line of code](#notes-by-tool) | `find_files` matches names, `search_text` matches a regex inside files, `read_file` opens a range. |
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
| `find_files` | — | `path`, `pattern`, `max_depth` | `read` |
| `search_text` | `pattern` | `path`, `include`, `view`, `offset`, `limit`, `context` | `read` |
| `read_file` | `path` | `offset`, `limit`, `tail` | `read` |
| `stat_file` | `path` | `version` | `read` |
| `view_image` | `path` | — | `read` |
| `edit_file` | `path`, `old_text`, `new_text` | `replace_all`, `expected_version`, `brief` | `edit` |
| `write_file` | `path`, `content` | `expected_version`, `brief` | `edit` |
| `remove_file` | `path` | `expected_version`, `brief` | `edit` |
| `run_command` | `program` | `args`, `cwd`, `background`, `timeout`, `title` | `command` |
| `run_js` | `code` | `background`, `timeout`, `title` | `execute` |
| `list_jobs` | — | `before` | `session` |
| `wait_job` | `job_id` | — | `session` |
| `cancel_job` | `job_id` | — | `session` |
| `fetch_url` | `url` | — | `read` |
| `search_output` | `text` and either `id` or `name` | `stream`, `offset`, `limit` | `read` |
| `read_output` | `id` or `name` | `offset`, `limit`, `search` | `read` |
| `save_value` | `name` and either `output_id` or `value` | `replace` | `session` |
| `list_values` | — | `prefix`, `after`, `limit` | `read` |
| `ask_user` | `question`, `options`, `if_unanswered` | — | `session` |
| `delegate` | `task` | `to`, `values`, [creation options](#options-for-a-new-agent) | `session` |
| `send_message` | `to`, `message` | `wake`, `values` | `session` |
| `list_agents` | — | — | `session` |
| `list_models` | — | — | `read` |
| `list_skills` | — | `offset`, `limit` | `read` |
| `search_skills` | `query` | `offset`, `limit` | `read` |
| `use_skill` | `skill_name` | — | `read` |
| `query_session` | — | `search`, `kind`, `conversation`, `after`, `from_turn`, `to_turn`, `limit`, `skip_rolled_back` | `read` |
| `update_memory` | `text` and either `quote` or `source` | `before`, `scope`, `heading`, `suggest` | `session` |

### What needs approval

The risk label describes the tool. [Permissions](../how-it-works/permissions.md) decide whether an action can run. For example, `list_jobs` and `cancel_job` both have the `session` label, but only the first is read-only.

- **Full access** allows actions subject to host policy and built-in safeguards. **Ask** requires approval for actions that are not read-only, including writes, commands and delegation. **Read-only** blocks those actions.
- The host can also deny an action or ask for approval in any mode. In the TUI, press `F2` to [review the request](../how-it-works/permissions.md#review-a-request). Check the Agent, directory and final arguments. Answering `ask_user` cannot approve an action.
- The host checks `run_js` and each operation it calls. The permission mode applies to each operation, so a script can read files and then pause for approval at a write. Earlier writes remain if a later action fails or you stop the script.

## Notes By Tool

### Find and read files

Relative paths start in the Agent's workspace. For example, to find a setting and see the code around it, use `search_text({pattern: "timeout_ms", include: "**/*.rs"})`, then open the reported file with `read_file({path: "src/config.rs", offset: 40, limit: 20})`.

| Tool | How to narrow the result |
|---|---|
| `find_files` | Omit `pattern` to list immediate entries. A glob such as `"docs/**/*.md"` searches recursively. `max_depth: 0` lists direct children and `1` includes one more level. Directories end in `/`. Common build and dependency directories are skipped. |
| `search_text` | Set `path` to a file or directory. `view: "lines"` shows paths, line numbers and excerpts, with optional `context` on each side. Matches take priority. `"files"` lists paths and `"count"` groups this page's matches by file. |
| `read_file` | `offset` is a line number starting at **1**. `limit` counts lines. For logs, `tail: 20` returns the last 20 lines without numbers or a version. Use `tail` alone with `path`. |
| `stat_file` | Check existence, available size and type (`file`, `directory`, `other` or `missing`). Add `version: true` to get a regular file's SHA-256 `content_hash` without returning its contents. |

**Search pages.** `search_text` skips `offset` matching lines, starting at **0**. The default page holds up to 100 matches within 8 KiB. Pass `next_offset` to continue. If a listing or search reports `scan_complete: false`, narrow the path or glob before drawing conclusions from a count or an empty result. Text search skips invalid UTF-8 and can identify an unreadable or unverified file in `unchecked_file`.

**File pages.** A numbered read defaults to 32 KiB including line numbers and the continuation notice. Follow the suggested next line. Pages covering the same version without gaps count as a full read. A prefix of an oversized line leaves that line unread. A `tail` preview supplies no evidence for later file changes.

### Change a file

| Intent | What the Agent needs |
|---|---|
| Replace one occurrence | `edit_file` can replace `old_text` directly if it occurs exactly once. For repeated text, include more surrounding text or read a range that singles out one occurrence in the current version. |
| Replace all occurrences | `edit_file` with `replace_all: true` requires a full read or the Agent's own confirmed full write of this version. |
| Create or overwrite | `write_file` creates missing parent directories in the workspace. Overwriting requires the same full-file knowledge as `replace_all`. A partial edit alone cannot establish it. |
| Remove a regular file | Supply `expected_version` or fully read the current version. For a binary file, use `stat_file({path, version: true})` and pass its `content_hash`. A final symlink is rejected. |

For example, `edit_file({path: "settings.toml", old_text: "retries = 2", new_text: "retries = 3"})` preserves unrelated changes. To require an unchanged file, add `expected_version` from a read or confirmed write. Use the returned `sha256:` string or all 64 hexadecimal digits. For edits and overwrites this check is additional to the requirements above.

kuku verifies the version again at write time. It preserves CRLF when matching and replacing LF text in a CRLF file. `brief` labels the change for display. A successful edit shows a preview or the first changed line.

Check `structured.reason_code` in the [result](#tool-result-envelope). For `snapshot_required` or `full_snapshot_required`, read the missing content. For `snapshot_stale` or `old_text_not_visible`, reread the current file and verify the target. An edit that exceeds its [resource limits](sdk.md#limits-and-accounting) returns `resource_limit` before changing the file.

### Images, downloads and Skills

- `view_image` opens a workspace PNG or JPEG with ordinary file-read permissions. The source can be up to 32 MiB and 33,554,432 pixels. Files up to 1 MiB keep their original bytes. For larger files, kuku prepares a preview of at most 1 MiB, keeps transparency and reports both sets of dimensions. The original file stays untouched. The Session retains the bytes prepared for viewing. In the result, `structured.preview` indicates a conversion. `structured.source` and `structured.view` report width, height, byte count and MIME type. It requires an image-capable model and a route that accepts tool images (Chat Completions, Messages or DeepSeek Responses). Some routes only accept user attachments. After attachments, up to four distinct recent tool images fit into a request, newest first, subject to the byte budget. If only metadata arrives, the Agent cannot judge the image.
- `fetch_url` accepts an HTTP(S) URL up to 8,192 bytes without a username or password. Check `structured.status` for the HTTP status, including errors. Use `structured.output_ref.id` with [`read_output`](#retained-tool-output) for the body. The body must fit both the 50 MiB download limit and the available [output quota](sdk.md#limits-and-accounting) (8 MiB per output by default, including storage overhead). Cancellation discards the partial download.
- `list_skills` browses this Turn's catalog, including [packaged Skills](package-format.md) when enabled. `search_skills` searches names, descriptions, headings and text. `offset` skips entries from zero. The default and maximum `limit` are 20 and 50 for listing, 10 and 25 for search. `use_skill` loads instructions and the directory, or confirms that revision is already loaded. Reading [Skill resources](skill-format.md#skill-resources) still needs the appropriate file tools and permissions.

## Run a native program

`run_command` starts `program` directly. Each `args` entry is one literal argument, even if it contains spaces, quotes or shell characters. Omit `args` for no arguments. Standard input returns EOF.

```json
{"program":"git","args":["status","--short"],"title":"Check local changes"}
```

- `cwd` defaults to the Agent's workspace and accepts absolute or workspace-relative paths. Use `./` for executables relative to `cwd` on any platform. Bare names use the service's `PATH`. If the local service missed a `PATH` change, run `kuku server restart` from the updated environment once it is idle.
- For shell syntax or a script, pass the interpreter explicitly, for example `{"program":"sh","args":["./verify.sh"]}`. Windows batch files also need an interpreter, for example `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`.
- **Check `termination`, `exit_code` and `capture_complete`.** Tool status `ok` can accompany a nonzero exit code. A shell reports its own exit code, so preserve failures when combining checks. Output on stderr alone does not indicate failure.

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

- `list_jobs({})` returns up to 25 of this Agent's Jobs, newest first. Pass `next_before` as `before` for older entries.
- `wait_job({job_id: "job-7"})` waits when the next step depends on that Job. A new message or another Job's outcome can return `wait_yielded`. If a user follow-up needs a reply, the first pending wait can return `wait_snapshot`. Check the target's status, respond, then wait again if necessary.
- `cancel_job({job_id: "job-7"})` requests cancellation and waits for cleanup. Both control tools return a completion receipt once the Job settles, with status, available timing and result details.

Disconnecting a client leaves Jobs running. Closing the Session cancels them (`on_session_close: "cancel"`). A stop request identifies who asked to stop. Check the actual outcome separately, including `timed_out`, exit code or signal. If cleanup is unconfirmed, review the Job and its effects before retrying. [Job lifetime and delivery](../how-it-works/sessions.md#background-jobs)

## Retained Tool Output

Commands, downloads, scripts and long delegated replies can leave their full results in the Session. Use the output ID (for example `out_42`) or one of the current Agent's [saved names](#named-session-values). Choose exactly one of `id` and `name`. The Agent must own the output or have a shared reference. The host authorizes each search and read separately.

| Direct call | Starting point and limits |
|---|---|
| `search_output({id: "out_42", text: "FAILED"})` | Find literal UTF-8 text, optionally in `stdout` or `stderr` only. Scan up to 8 MiB of new bytes per call. `limit` counts matches, default 32, maximum 128. |
| `read_output({id: "out_42", offset: 4096, limit: 1024})` | Open a range starting at byte 4,096. `limit` counts raw bytes, default 8 KiB, maximum 32 KiB. Optional `search` filters the page by a literal that must fit within `limit`. |

Both start at byte **0** by default. Literals must be 1–4,096 UTF-8 bytes. Offsets count stdout and stderr together in capture order. Search matches include `stream`, `offset` and an exclusive `end_offset`. A match can span chunks of one stream with the other stream in between. Check the `stream` of each entry in `segments` when reading that range.

**Continue with the returned cursor.** While `has_more` is true, reuse `output_id` as `id` and `next_offset` as `offset`, even after an empty page. Filtered pages can overlap. A direct read also has a 64 KiB JSON limit, so a page can be shorter than requested. If the filter cannot fit, shorten it. Each reader chooses its own offset. Viewing a log in the UI does not advance the Agent's position.

**Check what was captured.** On a read, `complete` means the writer has finished. When `has_more` and `complete` are both false, use `next_offset` later for new data. `capture_truncated` means the quota discarded bytes. `cleanup_incomplete` means pipe cleanup reached its deadline. On a search, `capture_complete` describes the capture independently of pagination.

`segments` preserve order, offsets and byte lengths. Display text strips ANSI colors. Windows can also decode intact lines using the host OEM code page. `lossy_utf8` flags replacement characters and `filtered` flags a filtered view. Where display text differs from the original, `raw_bytes` holds the bytes. Otherwise use the UTF-8 bytes of `text`.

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

Use a direct tool for one action. Use `run_js` to repeat work or condense large results before sending them to the model. Each `code` argument is a fresh async function body. Check `tools.methods` for the available host calls and their inputs. Top-level `await` and standard JavaScript built-ins work. The script has no `import`, `require`, Node.js globals or browser APIs such as `fetch`. Run project scripts via `run_command` with an installed interpreter.

For example, count tracked files in two directories without putting either listing in the conversation. This example uses `run_command` and `read_output` inside `run_js`.

```javascript
const rows = [];
for (const path of ["crates", "docs"]) {
  const run = await tools.run_command({program: "git", args: ["ls-files", "--", path]});
  const {exit_code, capture_complete, output_ref} = run;
  if (exit_code !== 0 || !capture_complete) {
    rows.push({path, exit_code, capture_complete, output_ref});
    continue;
  }
  let tracked = 0;
  for await (const line of run.stdout.lines()) {
    if (line) tracked++;
  }
  rows.push({path, tracked, output_ref});
}
return rows;
```

### Check each action

Most methods return `{status, result, truncated}`. Use `result` when `status` is `"ok"` and inspect `error` on failure. Check `truncated` before treating a page as complete. An approved write can survive a later script error. Use the reported line and column, command outcomes, file changes and output references to resume only unfinished work.

- `tools.read_file({path})` returns `result.raw_text`, `content_hash` and the byte range from `start_byte` up to but excluding `end_byte`. The script can edit observed text or reuse its own confirmed full write in the same call. The [file rules](#change-a-file) still apply.
- `await tools.run_command({program, args, cwd, timeout})` waits for exit. Only `program` is required. Put `background` and `title` on the outer `run_js`. An integer exit code, even nonzero, returns `exit_code`, `duration_ms`, `capture_complete`, `output_ref`, `stdout` and `stderr`. Denial, launch failure, timeout or cancellation throws. Check `status` and any `program`, `termination`, `signal` or `output_ref` on the error.
- For a short delay, use `await new Promise(r => setTimeout(r, 250))` in milliseconds. `clearTimeout(id)` cancels a timer. Timers end with the script. Timer-only waits count toward the JavaScript time budget (30 seconds by default). Host waits count toward the overall deadline and are excluded from this JavaScript budget. To wait for a Job, call `wait_job` outside the script.

### Read and return large results

| Inside `run_js` | Use for |
|---|---|
| `await run.stdout.text()` or `await run.stdout.json()` | Read up to 1 MiB of complete, losslessly decoded text, or parse it as JSON. Both streams support these methods. |
| `run.stderr.lines()` | Iterate strings with `for await`, stripping LF or CRLF. Lines can be up to 128 KiB. Like `.text()`, this rejects incomplete or lossy output. |
| `await tools.output_text({id})` | One complete retained stream up to 1 MiB. `stream` defaults to `stdout`, also used for downloads and saved values. |
| `tools.output_lines({id, stream, offset, limit})` | Iterate line records with stream, byte offsets and completeness flags. Omit `stream` for both streams. Use unfiltered pages. |
| `tools.output_chunks({id, offset, limit, search})` | Iterate pages with original segments, including partial captures and raw bytes. The script reader scans 65,536 bytes by default, at most 80,000 per request. |

Selecting `read_output` makes the three `tools.output_*` helpers and `tools.search_output` available in scripts. They accept `name` in place of `id`. For JSON, use `JSON.parse(await tools.output_text({id}))`. Iterators keep using the first resolved ID. For `await tools.search_output({id, text})`, check `status` before reading `result.matches`.

Return a small JSON value. Returning a stream directly gives a string only for a complete empty stream or complete lossless text already included with the command. Otherwise it gives `{stream, bytes, capture_complete, output_ref}`. When JSON exceeds the inline limit (16 KiB by default), kuku retains it under `output_ref` if quota permits. Without a return value, `console.log` supplies bounded text. An explicit `null` takes precedence. A script Job's published console output can be read as it runs and the result includes `console_output_ref`.

To build a large output in batches, take `result.id` from `await tools.create_output({})`, call `await tools.append_output({id, text})` for each UTF-8 batch, then `await tools.finish_output({id})`. Check each status and the final `result.capture_complete` before using `result.output_ref`. Finish the draft in the same script. To keep selected results, use `tools.save_value` and `tools.list_values` with the [same arguments](#named-session-values) as the direct tools.

## Session Coordination Tools

### Ask the user

`ask_user` returns immediately with an `id`, `status: "pending"`, `if_unanswered`, `deadline_ms` and guidance. Supply a nonempty question and one to four nonempty options, recommended first, within the input byte limit. The user can also type an answer.

```json
{"question":"Which time zone should the report use?","options":["Local time","UTC"],"if_unanswered":"wait"}
```

Choose `wait` when the answer is required, `use_first` when the first choice is an acceptable default after the initial 30-second window (extendable once), or `skip` when the task can finish without a decision. Continue independent work while waiting. [Waiting and replies](../how-it-works/sessions.md#waiting-and-replies)

### Request a result or send an update

```js
delegate({name: "reviewer", task: "Check how the launcher finds programs on Windows"})
send_message({to: "reviewer", message: "Include Windows 10"})
delegate({to: "reviewer", task: "Review the fix"})
```

- **New Agent.** Omit `to`. The recipient starts with independent context, so include the goal, constraints and relevant material in `task` or `values`. Omit `name` for an automatic address. A name collision fails without assigning the task to the existing Agent.
- **Follow-up.** Find an address and status with `list_agents()`. With `to`, supply only `task` and optional `values`. The recipient uses its own context and settings in a new Turn.
- **One-way update.** `send_message` returns a delivery receipt and normally wakes an eligible idle recipient. Set `wake: false` to queue for a later Turn. Use `delegate` when you need a reply.

A delegation receipt gives the recipient and request ID. The recipient can reply normally, even with `tools: []`. The [matching result](../how-it-works/sessions.md#delegated-work) arrives automatically. To wait, the Agent can give a short progress reply without calling tools. `wait_job` accepts only a Job ID. Long answers have a preview capped at the smaller of `max_preview_bytes` and `max_input_bytes` (8 KiB by default), including the notice. Use the attached ID with `read_output` for the rest. The notice says if the full answer is unavailable.

### Options for a new Agent

| Option | Effect |
|---|---|
| `name`, `instructions`, `workspace` | Choose an address, standing instructions and a working directory. The directory defaults to the Session workspace. |
| `preset`, `tools` | Omit `tools` to use the preset's list or, without a preset, all available tools. |
| `connection`, `model` | Supply both the connection and exact model ID, or omit both for the preset or Session default. Creation validates the selection. |
| `reasoning_effort`, `service_tier` | Choose supported settings independently. Set a service tier only when explicitly requested. |

`list_models()` takes no arguments. It reads the current configuration without contacting providers or changing defaults. Check the connection, model ID, thinking options, tiers, declared media and effective image input. If the catalog omits rows for space, use `kuku config models`. The delegation receipt reports the known selection and `view_image` availability. Its structured details include `event_id`, `workspace` and, when available, `effective_tools` and modalities.

## Conversation and Ledger Inspection

Use `query_session` to find earlier [Session events](events.md), including work summarized during compaction. For example, `query_session({conversation: "reviewer", kind: "tool.result", limit: 5})` finds that Agent's five most recent tool results.

- `search` matches text without regard to case. `kind` selects an event type. Specify `"context.skills"` to include Skill catalog records, which are hidden by default.
- `after` selects IDs strictly greater than the supplied ID. `from_turn` and `to_turn` count back from `0` (most recent), inclusive. `skip_rolled_back` defaults to `true`.
- `limit` defaults to 20. Recent matches take priority and `events` appear in increasing ID order. Check `omitted_events`, `scan_complete` and `scan_limit` for gaps. An `abbreviated` event keeps its ID, kind and available Turn and tool-call identifiers.

## `update_memory`

When the host enables writes for `main`, this direct tool changes one [Memory](../how-it-works/memory.md) item. Supply a single line of `text` without a Markdown list marker and exactly one source of evidence.

| Evidence | When to use it |
|---|---|
| `quote` | An exact excerpt from the user's input or recorded answer admitted to this Turn. `scope` defaults to `project`. Use `global` only with an explicit cross-project request. |
| `source` | A project-relative path verified by `read_file` this Turn. A delegated Agent in the same workspace can supply the read if its result reached this Turn. The file version must still match. |

Use `heading` for a section title without Markdown markers. To replace an item, copy its exact, uniquely identifiable observed text into `before`. To delete it, include `before`, a direct user `quote` and explicit `text: null`. Changing handwritten items requires the user's explicit request.

Set `suggest: true` to request review. [Policy](../how-it-works/permissions.md#memory) can require it. Check `structured.status` for `saved`, `suggested` or `unchanged`. Saves and suggestions also return `id`, `scope`, `before` and `text`.

## Tool Result Envelope

Match a [`tool.result` record](events.md#record-kinds) to its call by `tool_call_id` within the Agent's Turn. A denied call has a result without dispatch. A Job handle accounts for the original call and the outcome arrives separately.

| Field | Meaning |
|---|---|
| `status` | `ok`, `error`, `blocked` or `cancelled` |
| `summary` | Short description of the outcome |
| `model_content` | What the model sees next |
| `truncated` | Whether the result was shortened or the command capture was incomplete |
| `structured` | Optional details such as an exit code, output reference or file error `reason_code` |

Within a batch, independent file reads can overlap. A read after a file change waits for that change. Other Agents and external programs can still modify shared files. Use `expected_version` when you need to detect intervening changes.
