# Tools

This page describes the default public Session tool surface used by CLI and server. Presets or explicit tool selection can narrow it.

## Built-In Tools

| Tool | Required args | Optional args | Risk |
|---|---|---|---|
| `find_files` | none | `path`, `pattern`, `max_depth` | `read` |
| `read_file` | `path` | `offset`, `limit`, `tail` | `read` |
| `view_image` | `path` | none | `read` |
| `stat_file` | `path` | `version` | `read` |
| `read_output` | `id` or `name` | `offset`, `limit`, `search` | `read` |
| `search_output` | `text` and either `id` or `name` | `stream`, `offset`, `limit` | `read` |
| `search_text` | `pattern` | `path`, `include`, `view`, `offset`, `limit`, `context` | `read` |
| `list_models` | none | none | `read` |
| `fetch_url` | `url` | none | `read` |
| `query_session` | none | `search`, `kind`, `conversation`, `after`, `from_turn`, `to_turn`, `limit`, `skip_rolled_back` | `read` |
| `edit_file` | `path`, `old_text`, `new_text` | `replace_all`, `expected_version`, `brief` | `edit` |
| `write_file` | `path`, `content` | `expected_version`, `brief` | `edit` |
| `remove_file` | `path` | `expected_version`, `brief` | `edit` |
| `update_memory` | `text` and either `quote` or `source` | `before`, `scope`, `heading`, `suggest` | `session` |
| `run_command` | `program` | `args`, `cwd`, `background`, `timeout`, `title` | `command` |
| `run_js` | `code` | `background`, `timeout`, `title` | `execute` |
| `list_jobs` | none | `before` | `session` |
| `wait_job` | `job_id` | none | `session` |
| `cancel_job` | `job_id` | none | `session` |
| `save_value` | `name` and either `output_id` or `value` | `replace` | `session` |
| `list_values` | none | `prefix`, `after`, `limit` | `read` |

Tool guidance follows the actual tool selection. Reply-only Agents receive no tool workflow. Collaboration instructions follow the available tools. The optional `brief` on file edits and writes is a display label.

`view_image` and user image attachments are available on built-in Chat Completions, Messages, and DeepSeek Responses routes when the selected model declares image input. The tool accepts a workspace PNG or JPEG up to 1 MiB and applies the same path authorization as file reads. Model requests include up to four distinct recent tool images that fit the remaining request byte budget after attachments, newest first. In Chat Completions, tool results remain text; the corresponding images are labeled with their tool call and sent directly after that batch of results. In Messages, a tool image is an image block inside the corresponding tool result. Prefer viewing available images directly when the task depends on visual details. A tool result whose image is omitted still names the snapshot and reports file metadata. Each Agent's prompt states its active input and output modalities and whether it can use `view_image`. A route without image support sends text and states why; the Agent must not guess the contents. [Chat Completions image input](https://api-docs.deepseek.com/guides/vision/) · [DeepSeek Responses image input](https://api-docs.deepseek.com/guides/responses_api/#image-input)

Conditional skill tools:

- `list_skills(offset?, limit?)`
- `search_skills(query, offset?, limit?)`
- `use_skill(skill_name)`

Use `list_skills` or `search_skills` for discovery and `use_skill` for instructions and the Skill directory. Read its references with normal file tools. [Skill resources](skill-format.md#skill-resources)

## `update_memory`

The host can enable this direct Session tool for `main`. It changes one [Memory](../how-it-works/memory.md) item at a time.

| Argument | Meaning |
|---|---|
| `text` | A single-line item without the Markdown list marker. Use explicit `null` with `before` and a direct user `quote` to delete. |
| `before` | Exact text of a previously observed item for a replacement or deletion. The item must be uniquely identifiable. |
| `scope` | `project` by default. `global` requires a `quote` expressing cross-project intent. |
| `heading` | Optional section title without a Markdown heading marker. |
| `quote` | Exact excerpt of direct user input or a recorded answer admitted to the current Turn. |
| `source` | Project-relative path verified by `read_file` in the current Turn, or by an Agent in the same workspace whose delegated result was admitted to this Turn. Use for project findings. The file version must still match the read. |
| `suggest` | Set `true` to propose the change for review. Project policy can require suggestions. |

Supply exactly one of `quote` and `source` to identify the supporting evidence. The runtime checks source and scope before making changes. Editing or deleting a handwritten entry requires a direct user request. A successful tool result reports `saved`, `suggested` or `unchanged` in `structured.status`. A save or suggestion includes `id`, `scope`, `before` and `text`. [Permissions](../how-it-works/permissions.md#memory)

## Session Coordination Tools

| Tool | Required args | Optional args | Risk |
|---|---|---|---|
| `ask_user` | `question`, `options`, `if_unanswered` | none | `session` |
| `delegate` | `task` | `to`, `values`, creation options below | `session` |
| `send_message` | `to`, `message` | `wake`, `values` | `session` |
| `list_agents` | none | none | `session` |

```js
delegate({task: "Check PATH handling on Windows", name: "reviewer"})
send_message({to: "reviewer", message: "Include Windows 10"})
delegate({to: "reviewer", task: "Review the fix"})
list_agents()
```

- **New Agent** — Omit `to` to create an Agent with independent context and deliver its first `task`. Omit `name` for an automatic address. A name conflict fails without sending the task to the existing Agent.
- **Existing Agent** — Supply its address in `to`. Include only `task` and optional `values` with that address. The Agent handles the task in a new Turn with its own context and settings.
- **Ordinary message** — `send_message` returns a delivery receipt. It wakes an eligible idle recipient by default. Set `wake: false` to queue the message for a later Turn without interrupting ongoing work or waking the recipient. The runtime does not send the recipient's answer back automatically.
- **Status** — `list_agents()` returns a compact snapshot of the Agents in this Session.

`delegate` acknowledges dispatch with the recipient and request ID. The runtime [delivers the matching result](../how-it-works/sessions.md#delegated-work) automatically. The recipient can finish with a normal answer. The result preview, including any notice, is limited to the smaller of `max_preview_bytes` and `max_input_bytes` (8,192 bytes by default). For longer answers, use [`read_output`](#retained-tool-output) with the supplied ID to read the full text. If retention fails, the result flags the truncation.

Creation options are `name`, `instructions`, `tools`, `preset`, `connection`, `model`, `reasoning_effort`, `service_tier` and `workspace`. Use `instructions` for standing guidance. Put the immediate assignment and relevant context in `task`. A [preset](agent-format.md) can supply the defaults. Omit `tools` for the preset's tools or, without a preset, all available tools. An explicit list selects exactly those tools, as in the [SDK](sdk.md#operations). With `tools: []` the Agent can answer without tools and its result still returns automatically.

Supply `connection` and the exact `model` ID together for an explicit selection. Omit both to use the preset's selection or the Session default. Use `list_models()` if the route is uncertain or configuration changed. It lists registered routes from the current runtime configuration, with reasoning, service tiers, declared media and effective image input. It has no search or pagination parameters. If an exceptionally large catalog does not fit, it reports how many rows were omitted; `kuku config models` lists the configured pairs. It neither probes a provider nor changes the Session default. Creation validates the exact selection again. The model sees the available model selection and `view_image` support. The structured receipt also records `event_id`, `workspace` and, when available, `effective_tools` and modalities.

`ask_user` takes a nonempty question, one to four nonempty option strings (recommended first) and `if_unanswered` (`wait`, `use_first` or `skip`). The combined text must fit the input byte limit. It returns `id`, `status: "pending"`, the policy, `deadline_ms` and guidance. The user can answer in free text. See [Waiting and replies](../how-it-works/sessions.md#waiting-and-replies).

```json
{"question":"Which timezone should the report use?","options":["Local time","UTC"],"if_unanswered":"wait"}
```

`--no-agents` (or `AgentConfig.no_agents`) removes `delegate`, `send_message`, and `list_agents` while retaining `ask_user`. See [CLI](cli.md#kuku-run) for host flags.

## Conversation and Ledger Inspection

`query_session` reads historical session events that are no longer in the visible conversation context.

Important filters:

- `conversation`: limit to one conversation address
- `kind`: limit to one event kind
- `after`: only events with id greater than this value
- `from_turn` and `to_turn`: relative turn window
- `skip_rolled_back`: defaults to `true`

`query_session` is for historical recall, not for data already present in the current messages.

## Run a native program

Pass the executable as `program` and one literal string per argument in `args`. Omit `args` for a program with no arguments. Empty strings, spaces, quotes, and shell metacharacters can be parts of arguments. The working directory defaults to the Agent's workspace. Use `cwd` for a different workspace-relative or absolute directory. Prefix an executable path relative to `cwd` with `./` on any platform. Standard input supplies EOF.

```json
{"program":"git","args":["status","--short"]}
```

Use a shell only for operations that need its syntax or when the user explicitly requests it. This also applies to commands launched through `run_js`. Pass an interpreter available on the current platform as `program`. Executable names such as `node` use the service process’s search path. If the local service predates a PATH change, run `kuku server restart` from the updated environment when the service is idle.

On Windows, batch files require an explicit interpreter. For example, run `npm.cmd` with `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`.

```json
{"program":"sh","args":["./verify.sh"]}
```

The [embedding host](sdk.md#workspace-execution) can set a process deadline. The same [Session Job](#session-jobs) behavior applies to commands and scripts. An optional top-level `title` explains the action's purpose on its card and while its Job is running.

In the TUI, the command's details expose the actual invocation: the program and arguments, or the selected shell and command text.

An exited process can return tool status `ok` with a nonzero `exit_code`. A shell invocation reports the outer shell's exit code. Preserve each required check's failure when composing commands or pipelines. The command card shows elapsed time and flags stderr separately from the exit status. Check `termination`, `exit_code`, and `capture_complete` in the structured facts.

When the Agent has `read_output`, short command output appears inline. Output above 2 KiB or 40 lines returns a bounded view and retained output reference. The view gives recognized build/test evidence or describes each stream's observed prefix, including bounded samples for multiline text. For JSON Lines, the view can show observed keys and how to process the data through an available script. Use `read_output` to inspect a relevant range. The TUI can show an excerpt independently.

For recognized human output from a long native Cargo build, check, Clippy, test, or ordinary Pytest run, the view can summarize progress and successful test lines while showing diagnostics and failing assertions. A summary names its rule and gives an example byte range to reopen. The structured `output_summary` includes the stream and half-open merged offsets for its source ranges. The raw capture remains available through `read_output`. Explicit machine-readable modes, test discovery, and incomplete captures use the generic preview.

Long plain TypeScript compiler reports can group repeated errors by exact code and message. Each group includes its count and sample source locations. Pretty and multiline diagnostics use the generic preview.

Long plain `go test` reports can count package results while retaining test failures and compiler diagnostics with their source ranges. JSON, verbose and unrecognized reports use the generic preview.

Long `node --test` spec reports can summarize test counts and retain failing assertions, TODO diagnostics, and their source ranges. Other reporters and unrecognized reports use the generic preview.

Long Git short status and line-oriented porcelain v1 can group rows by staged, unstaged, conflicting, untracked and ignored state. The view keeps counts, representative rows with Git quoting, and a hint for filtering each raw status row in `run_js`. Other Git status formats use the generic preview. [Git status formats](https://git-scm.com/docs/git-status#_output)

The default Session preview is bounded to 8 KiB, including its summary and retained reference. A complete capture can still have a truncated preview. For a long, failed command with complete capture, the generic preview includes the end of stderr or stdout when stderr is empty. Recognized test counts and selected build or test lines can accompany the excerpt. Missing executables, start failures, timeouts, and cancellation have separate termination values. Recognized Rust test and pytest summaries carry program-reported counts and bounded evidence. [SDK execution facts](sdk.md#workspace-execution)

## Session Jobs

A top-level `run_command` or `run_js` returns its outcome when it settles within the observation window, which starts once the process or script worker starts. The default foreground window is 10 seconds. Use `background: true` for a one-second window and continue independent work if the call returns a Job. If execution is still running at the boundary, the tool returns a handle with `structured.kind: "job"` and `structured.job_id`. The handle includes `on_session_close: "cancel"` and the original budget in `timeout_ms`. Use `timeout` in seconds to request a different budget within the host limit. A deadline with confirmed cleanup produces `timed_out`.

[Job lifetime and result delivery](../how-it-works/sessions.md#background-jobs) · [Permissions](../how-it-works/permissions.md)

- `list_jobs({})` returns up to 25 of the current Agent's Job summaries, newest first. Pass the returned `next_before` as `before` for the next page.
- `wait_job({job_id})` waits for one of the current Agent's Jobs to settle. Use it when the next action needs that result.
- `cancel_job({job_id})` requests cancellation of one of the current Agent's Jobs and waits for cleanup.

A receipt such as `Job job-7 (run_command): Cancelled` with `Stop source: user.` means the host reported a direct user stop. The same source field can appear with a different outcome if the process was already finishing. Inspect any reported exit code or signal separately. If cleanup remains unconfirmed, inspect effects before repeating writes or commands.

When the target settles, both control tools return the bounded completion receipt used for automatic delivery, including terminal status, elapsed time when known and the available result or failure details. A pending `wait_job` can also return `kind: "wait_yielded"` when a next-step message or another owned Job outcome arrives. Its receipt identifies the incoming source and the observed target. The new input arrives separately at the next eligible Step. If the model tries to wait before replying to user steering, the first pending wait returns a current `wait_snapshot`. A later wait can subscribe normally. SDK `Session::wait_job` waits for the specified terminal state. Use retained output references to inspect captures. The SDK Job lookup provides the full execution facts. [Job API for embedding hosts](sdk.md#workspace-execution)

## JavaScript tool composition

`run_js({code})` runs a fresh async JavaScript function body. Use top-level `await`, standard JavaScript built-ins and the methods listed in `tools.methods`. Use the outer `background: true` option to start a [Session Job](#session-jobs). Each call has its own variables. Module loading (`import`, `import()`, `require`), Node.js globals and browser APIs such as `fetch` are unavailable. Run a project script with `run_command` and its installed interpreter.

For short delays use `await new Promise(resolve => setTimeout(resolve, 250))`. The delay is in milliseconds. `clearTimeout(id)` cancels a pending callback. Timers share the script lifetime and stop on return or cancellation. Pending timers are bounded by the script's queue limit. Waiting on a timer alone consumes the JavaScript time budget. For a Job's completion, use automatic delivery or `wait_job`.

Syntax and runtime errors include a line and column in the submitted `code` when the engine identifies the location. An error that identifies a missing `tools.name(...)` method points to `tools.methods` and suggests calling the named tool separately if the Agent has it as a top-level tool. If host actions already ran, the result also shows a bounded set of observed outcomes, including command termination and retained output references, published file changes and their commit states, and saved outputs. Use these facts to resume from completed work. When `read_output` is available, use the returned ID and byte offset to read retained bytes under the usual authorization.

Most host methods return `{status, result, truncated}`. Check for `status: "ok"` before using the structured `result`. An unsuccessful action includes an `error` message. Check `truncated` before treating a listing or page as complete. For example, `tools.read_file({path})` exposes raw file text in `result.raw_text`, the SHA-256 `content_hash` and the half-open byte range from `start_byte` to `end_byte`. A script can use these observed ranges for a subsequent edit without returning file contents to the model. Complete read coverage of the same file version also supports overwrite and removal. A script can edit or overwrite the exact version of its own confirmed full write within the same invocation. The actions still pass through host authorization and version checks.

Return a small JSON value to give the model the evidence it needs. A script that finishes without a value can use `console.log(...values)` to return bounded text. The bounded console log is readable by output ID while a script Job runs. The script result includes `console_output_ref` when it published console text. An explicit value, including `null`, takes precedence as the return value. To process large captures, iterate `tools.output_lines({id, stream: "stdout"})` and keep only the state needed for the computation. The original bytes remain available through [retained output](#retained-tool-output). Each call owns its JavaScript variables until it finishes. Persist selected results as a [named value](#named-session-values) or write a requested deliverable to the workspace.

`await tools.run_command({program, args?, cwd?, timeout?})` waits for the command to settle. To detach the script, set `background: true` on the outer `run_js` call. A process exit with an integer code resolves to `{exit_code, duration_ms, capture_complete, output_ref, stdout, stderr}`, including on nonzero exit. Actions such as a denied dispatch, a launch failure, a timeout or cancellation reject with an error. The error includes `status` and carries `termination`, `signal`, or `output_ref` when available. A native launch failure also carries a bounded `program` label, which can appear with the termination in the script’s recovery evidence.

For either stream, `await run.stdout.text()` reads the complete decoded text up to 1 MiB, and `await run.stdout.json()` parses that text as JSON. Use `for await (const line of run.stderr.lines())` to stream decoded text without LF or CRLF terminators. Lines can contain up to 128 KiB each. The helpers reject incomplete or lossy output. Use `tools.output_chunks({id: run.output_ref.id})` to inspect retained partial output or raw bytes. Reads that page through retained output use the authorized `read_output` method.

Returning `run.stdout` or `run.stderr` as JSON produces a string for an empty complete stream or for complete, losslessly decoded text already included in the command response. Other streams produce `{stream, bytes, capture_complete, output_ref}`. Use the reference for a separate authorized read. The script return size limit applies to the serialized value.

For example, check a Git working tree and return a count derived from the complete status output.

```javascript
const run = await tools.run_command({program: "git", args: ["status", "--porcelain"]});
const {exit_code, duration_ms, capture_complete, output_ref} = run;
if (exit_code !== 0 || !capture_complete) {
  return {exit_code, duration_ms, capture_complete, output_ref};
}
const entries = (await run.stdout.text()).split("\n").filter(Boolean).length;
return {exit_code, duration_ms, entries, output_ref};
```

`output_chunks({id, offset?, limit?, search?})` iterates the bounded output pages with original stream segments and raw bytes. The default scan window is 65,536 bytes, with at most 80,000 bytes per request. `output_lines({id, stream?, offset?, limit?})` iterates decoded lines without their trailing newline and takes unfiltered pages. Both accept `name` in place of `id` and keep reading the original output ID once the iterator resolves the name. Each line carries its stream, byte offsets and completeness flags. Script host methods report denied, failed and cancelled actions independently of the script's return value.

`await tools.output_text({id, stream?})` reads up to 1 MiB of complete, lossless text from one retained stream. It accepts `name` in place of `id` and defaults to `stdout`, which also holds fetched text and named values. It uses the same `read_output` authorization as the iterators. For a JSON response, use `JSON.parse(await tools.output_text({id}))` and return the fields needed in the next model step.

Call `search_output({id, text, stream?, offset?, limit?})` directly or use `await tools.search_output(...)` in `run_js`. It finds exact UTF-8 bytes in retained output. It accepts `name` in place of `id` and uses the same `read_output` authorization. Each request scans up to 8 MiB of new retained bytes in Rust and returns up to 32 matches by default, with a maximum of 128. The direct tool returns the search result as JSON. In `run_js`, check `status` before reading `result`. Continue with the returned `output_id` and `next_offset` while `has_more` is true, including on empty pages. Read matching bytes with `read_output({id, offset, limit})` using the reported offsets.

Matches are ordered by completion in the capture. Each match gives `stream`, `offset` and exclusive `end_offset` in the merged byte coordinates. A match can span frames of one stream, so filter by its stream when reading back a range interleaved with the other stream. `capture_complete` describes the original capture, separately from whether the scan has more pages.

For a large derived result, take `result.id` from `await tools.create_output({})`, then `await tools.append_output({id, text})` for each batch of UTF-8 text. Check each action's status. Call `await tools.finish_output({id})` and check `result.capture_complete` before relying on the new `result.output_ref`. The original capture remains available independently.

An output draft belongs to the current script invocation. See the [authorization rules for draft actions](../how-it-works/permissions.md).

When a script's JSON return exceeds the inline limit, kuku saves the complete value as retained output if it fits the Session's output quota. The result includes an `output_ref`; an Agent with `read_output` access can inspect the saved value by ID without repeating the script.

## Retained Tool Output

`read_output` reads retained output by ID or the current Agent's named value by exact name. With a running command's output ID, it returns the complete capture frames available at the time of the read. Every call passes host authorization. The limits below apply to the direct tool. For the script reader's schema, see `tools.methods`.

Retained outputs use Session-local IDs such as `out_42`. The number comes from the durable reservation event. The same ID follows the capture into a Job, named value or Agent handoff, and stays assigned to that capture after reopening the Session.

| Argument | Contract |
|---|---|
| `id` | Exact output ID from a tool result, such as `out_42`. Use exactly one of `id` and `name`. |
| `name` | Exact name of a saved value owned by the Agent |
| `offset` | Nonnegative raw byte offset across stdout and stderr in capture order; defaults to `0` |
| `limit` | Positive raw byte budget. Defaults to 8 KiB (`8192`) and is capped at 32 KiB (`32768`). |
| `search` | Optional literal filter: `1`–`4096` UTF-8 bytes, no longer than `limit` |

The result is complete JSON in `model_content`, at most 64 KiB; `structured` contains the same value. Encoding overhead or replacement of invalid UTF-8 can reduce the returned page below the requested scan limit. The tool keeps the reader's raw byte offsets and never cuts the JSON text. A search that cannot fit the result bound even at its minimum scan window returns an error asking for a shorter literal.

`segments` preserve stream identity, capture order, raw offsets and byte lengths. `next_offset` and `has_more` control continuation; always pass `next_offset` to the next read instead of adding `limit`. Literal search can retain overlap between scan windows. An empty matching page with `has_more: true` still requires continuation. `filtered` identifies search results and `lossy_utf8` reports replacement of invalid or split UTF-8 bytes.

The text view removes ANSI color codes. On Windows, it reads UTF-8 first and tries the host OEM code page for intact text lines on either pipe. Binary data and partial characters can still require replacement. Whenever the display text differs from the captured bytes, `raw_bytes` carries the original bytes. Otherwise its UTF-8 text represents those bytes directly. SDK callers can use `OutputSegment::as_bytes()` for either case.

`complete` reports writer finalization. When both `has_more` and `complete` are false, the read has reached the currently available end of the capture. To check for later output, reuse `next_offset`. `capture_truncated` reports discarded output at the capture quota. `cleanup_incomplete` reports a pipe cleanup deadline. `summary` contains the reader's selected build/test lines. See [Output and cleanup](../how-it-works/sessions.md#output-and-cleanup) for capture lifetime and cleanup semantics.

Offsets are supplied by each caller. Repeated reads of finalized output do not consume it, and UI reads cannot advance a model cursor. Invalid IDs, argument types, scan limits, or search lengths produce an error without an out-of-range read.

## Named Session values

Use `save_value({name, output_id})` to give an existing capture a durable name without copying its bytes, or `save_value({name, value})` to store a literal JSON value of up to 16 KiB. Strings retain their UTF-8 text. Names are case-sensitive, start with an ASCII letter and contain up to 64 ASCII letters, digits, underscores or hyphens.

Use `list_values({prefix?, after?, limit?})` to discover names, kinds, and references. The result contains `values` and `next_after`. It returns at most 32 entries in name order. Pass `next_after` as `after` to continue. Read contents on demand with `read_output({name})`. Bindings belong to the current Agent and survive closing and reopening the Session. Saving the same source again is idempotent. Supply `replace: true` to bind an existing name to a new source.

When these tools are available to a script, call `await tools.save_value({name, value})` to retain a computed value or pass `output_id` to bind a retained output. Use `await tools.list_values()` to discover the current Agent's names. Both methods use the same arguments and authorization as their direct tools.

Use `delegate({to, task, values: ["build_log"]})` or `send_message({to, message, values: ["build_log"]})` to share a fixed reference. You can share up to eight exact names or whole-output references in one message. A later replacement of `build_log` leaves the delivered reference intact. The recipient can read that reference by its shared ID.

## Tool Result Envelope

Every tool returns the same top-level shape:

| Field | Meaning |
|---|---|
| `status` | `ok`, `error`, `blocked`, or `cancelled` |
| `summary` | Short outcome line |
| `model_content` | Evidence for the next step |
| `truncated` | Whether the evidence is truncated, including incomplete capture on a command |
| `structured` | Optional machine-readable detail |

Snapshot-related errors from file changes retain `structured.kind: "error"` and add a recovery-oriented `reason_code` such as `snapshot_required`, `full_snapshot_required`, `snapshot_stale`, or `old_text_not_visible`.

Within one advancing Agent, kuku serializes the `read_file`, `stat_file`, `edit_file`, `write_file`, `remove_file`, `run_command`, and `run_js` slots. Other read-only tools can overlap them. Different Agents can advance concurrently in the same Session. Snapshot hash checks protect file operations against changes between reads and writes, including changes by external processes.

## Notes By Tool

- `find_files` lists immediate entries by default and searches recursively when given a `pattern` glob. `max_depth` overrides the default, with `0` for immediate entries and `1` to search one directory level below. Relative directory paths end in `/`. The scan skips common build directories. Large listings report the total and suggest a narrower query.
- `read_file` returns a numbered page starting at the 1-based `offset`. The optional `limit` caps the number of lines. A direct model call has a separate byte budget of 32 KiB per page by default, including line numbers and the continuation notice. A page cut by that limit reports where to continue. If the starting line alone exceeds the limit, the result labels a short prefix and gives the next line when available. That prefix does not count as a fully observed line. Exact pages that cover the whole file version together qualify as a complete read for later writes.
- `read_file({path, tail: 20})` previews the last 20 lines of a UTF-8 file. Omit `offset` and `limit`. It reads a bounded suffix, keeps the newest lines when truncated, and returns unnumbered text (`result.raw_text` in scripts). This preview omits the full-file hash and supplies no write evidence. Use a numbered read for a versioned edit.
- `stat_file` returns the path type (`file`, `directory`, `other`, or `missing`), existence and available size. With `version: true`, it streams the bytes of a regular file to compute its SHA-256 `content_hash` and returns the hash without the file contents.
- `search_text` is regex-based. The default `lines` view shows each match with its path, line number, and a bounded excerpt. Use `files` to list paths or `count` to group the current page's matches by file. `offset` counts matching lines from zero. Direct pages use the runtime preview limit (8 KiB by default). Pass `next_offset` to continue the same search. Matching lines take priority over nearby lines requested with `context`. The response reports omitted context and incomplete scans. When the scan knows which file was skipped, `unchecked_file` gives one example and the reason.
- Listings and text searches report `scan_complete: false` when a budget stops the scan. Text search also reports an incomplete scan when a candidate cannot be read or verified. Counts then cover only the verified portion, and the result starts with a hint to search a smaller path or restrict file types. Invalid UTF-8 files are skipped. An edit that exhausts its input or replacement budget fails with `reason_code: resource_limit` before publication. See [SDK limits](sdk.md#limits-and-accounting).
- `fetch_url` downloads an HTTP(S) response body up to 50 MiB. The result includes the HTTP status even for an error response. In a Session, the complete body must fit the available output quota. Once the download finishes, the requesting Agent can pass `output_ref.id` to `read_output`. Cancelling a download discards the partial body. A standalone query returns a temporary file path. URLs with embedded passwords are rejected.
- Web conversion bounds the downloaded HTML, the amount of markup parsed, and the returned summary. Use `fetch_url` and `read_output` for a retained response that exceeds the conversion budget.
- `query_session` returns JSON with `events`, `omitted_events`, `scan_complete`, and `scan_limit`. Results are ordered by ascending event ID. An abbreviated event keeps its ID, kind, and available Turn and tool-call identifiers, with `abbreviated: true`. The scan keeps the newest matches when older ones would exceed the response budget.
- `edit_file` can replace known `old_text` directly when it occurs exactly once in the current file. Edits to other parts of the file are preserved. For repeated text, the tool accepts a single match within the observed ranges of the current version. Supply more surrounding text if several locations qualify. `replace_all=true` requires knowledge of the whole file version. LF input is mapped to CRLF only when needed to match a CRLF file, and the replacement preserves that line-ending style. The file hash must still match at write time. A committed edit reports the affected lines in a bounded preview, or the first changed line when a preview is unavailable.
- `write_file` creates any missing parent directories inside the workspace when it creates a file. It can overwrite a file version that the Agent has fully read or supplied through its own confirmed `write_file` in its effective history. The current path and hash must match that evidence. A partial edit does not establish knowledge of the resulting whole file.
- `remove_file` removes a regular file when `expected_version` matches the current hash or, if omitted, after a whole-file read of the same version. For a binary file, obtain the hash with `stat_file({path, version: true})` and pass it as `expected_version`. A final symlink is rejected.
- File tools accept the returned `sha256:` version or the same full 64-digit SHA-256 digest as `expected_version`. The content check uses all digest bits.
- `edit_file` and `write_file` accept `expected_version` with the `content_hash` of an earlier read or confirmed write as an additional version check. Use this when the operation must fail on any change to the whole file since that observation.
