# Workspace execution and Session variables

## Product commitments

kuku should let a model complete real engineering work on a stock Windows installation without requiring Python, Node.js, Git Bash or proficiency in PowerShell. Linux and macOS are first-class hosts. Keep the Rust SDK small and usable on its own. Idle Agents, ordinary conversation and single file operations should incur no script-worker cost. After a large task, memory should fall back toward the idle baseline. Measure on both constrained and well-equipped execution hosts.

Users, models and SDK callers should agree about what was requested, what ran and which results exist. Every tool should produce useful model-facing evidence and machine-readable facts for hosts. A TUI can summarize and expand those facts. Future clients can consume the same SDK contract. Existing internal APIs and demo clients may be replaced when they impede these goals.

## Proposed execution surface

Embed a pinned QuickJS engine in the distributed kuku binary and activate a worker on demand. Accept a JavaScript function body with top-level `await` and a return value. Standard JavaScript supplies variables, template literals, loops, conditionals, JSON and promises. Publish the available host methods and their actual signatures. A stock installation should run the same workspace script across all three OSes. Python's familiar standard library is a real advantage for tasks such as quoted multiline CSV. Supply a small, correct parser when a recurring task warrants one. A separate Python distribution, Node compatibility layer and global template-expansion pass carry substantial costs for this use case.

| Work | Proposed entry point and ownership |
|---|---|
| Inspect, search or precisely change one file | Keep concise direct tools. Scripts may compose the same authorized actions. Give actions with equal semantics the same name and one Rust implementation. Render line numbers and decoration in the view. |
| Batch or dependent workspace operations | One script may find, search, read, edit, write, stat and remove files. Keep intermediate values local. Teach a complete read → compute → deliver example. Models should inspect unknown formats and otherwise finish a specified transformation in one call. |
| Run an installed program | Give the model `run_command({program, args?, cwd?, timeout?, background?, title?})`. Pass arguments literally. Resolve an omitted `cwd` to the Agent workspace. A top-level `title` explains the purpose of a command or script to the user. Direct tools and `run_js` share the Rust process executor. Tools accept a deadline within the host limit. The total deadline covers admission and the original execution. |
| Run a shell script or use shell syntax | Set `program` to the interpreter. Pass its flags and script as separate entries in `args`. Authorize and record the actual invocation, including its interpreter and working directory. |
| Delegate, ask a user or wait for a reply | Session owns durable receipts, identities and waits. A child Agent may run scripts within its granted tools. A no-tools child can only reply. Keep the task separate from standing instructions. The runtime [returns results by request](../how-it-works/sessions.md#delegated-work). |

## Tool discovery and execution

An Agent has one effective set of tools. Selection limits discovery, direct calls and scripts alike. Common tools keep their full declarations. Give deferred tools a short directory entry, grouping large collections by service. `tool_search` returns exact names, argument schemas and available ways to call them. Append discoveries to the conversation. Keep existing declarations and admitted messages unchanged. A model without native discovery can use a stable `call_tool({name, arguments})` for deferred tools without writing JavaScript.

The default selection includes `tool_search` and `call_tool` from the first Turn. Explicit selections get only the helpers their tools need. Pin the catalog for each Turn. When a connected MCP server announces a change, validate the complete new list for subsequent Turns. Recheck the target before dispatch so a pending call cannot silently move to a replacement. Append Skill and deferred tool changes once with the next regular request and show a single update in the client. This requires no polling, extra model request or prefix rewrite.

Use `tools.read_file(args)` and `tools.mcp__github__search_issues(args)` in QuickJS. `tools[name](args)` also handles names with punctuation. Scripts use the same property regardless of which schemas the model saw. Install lightweight handles for eligible actions and keep large definitions out of the VM's startup data. Use ordinary JavaScript for computation.

Every scriptable action is an awaited function. Built-ins return their own fields directly. Failed actions reject with a readable error, including any known effect. An empty search and an integer exit code are valid results. Reject an explicitly supplied but undefined file version before serialization. External data stays under `data`. A retained value carries a host-supplied byte range. Preserve the runtime’s own receipts independently of what the script returns.

Give scripts a complete file snapshot, an explicit range or a version-checked stream. Never present a first block as a whole file. File and output readers provide text, JSON and lines. Raw pages and line records belong to the output handle. Keep workspace searches explicitly paged because a new page can rescan a changed tree. See [JavaScript tool composition](../reference/tools.md#javascript-tool-composition).

Keep the original tool name and an unambiguous server key. Exact lookup resolves a name to a specific action. Reject collisions, missing bindings and stale approvals. A name unsuitable for a provider's function declarations can still travel as a string. Review and authorize the resolved action with its service, account scope, definition, arguments and workspace. Preserve the original model call and result pairing through retries and reopens. Changing an account or service must never redirect an outstanding action.

## First views and further reading

Show small files in full. Start large files with a bounded view and offer explicit ranges. Reuse an unchanged range only while this Agent still has its exact contents. Let the caller request the original again. A native read in the same batch can disambiguate a targeted edit. An explicit `expected_version` also allows deletion of a matching file, including binary content. Otherwise overwriting or deleting a file requires full contents already shown to the Agent or a confirmed full write of that version. Report whether a search actually finished and distinguish a page count from a total. Keep execution, capture, scan coverage and preview limits separate.

Line numbers start at 1. Use `start_line` for the first line to read. Use `offset` only for how many items or bytes to skip, starting at 0. Ordered listings can continue `after` a stable key. Keep `limit` in the same units as the page. Return `has_more` and a matching `next_start_line`, `next_offset` or `next_after` when another page is available. For newest-first histories, use an exclusive `before` cursor and return `next_before` for older records. Explain incomplete scans separately. Size pages at record boundaries so the caller always receives valid JSON. Keep model previews bounded. A script must receive at least one complete matching path when one remains, or an explicit failure if that path exceeds its own transfer budget.

Bound the combined evidence from a burst of results before first admission. Preserve each call's identity, failures, confirmed effects and a way to inspect omissions. Completion order must not decide which evidence survives. A local script's observations stay scoped to that script. Keep accepted history stable until a capacity handoff. Carry unfinished work, confirmed file changes and useful references across that boundary. Explicitly supplied instructions stay intact. Large task materials can travel as authorized Session output references.

## Host facts and model evidence

One proposed call can lead to zero, one or several actions. A declined batch leaves a result per call without dispatch. A single `run_js` can start several independently authorized operations. The [SDK](../reference/sdk.md#workspace-execution) exposes the model-facing result alongside structured facts. Use the parent `tool_call_id` and each nested `action_id` to inspect partial effects. A program can also have external effects the host cannot identify.

A test runner with a recognized report can yield counts, the first failing case, a bounded excerpt and a reference. An unfamiliar runner can yield an exit status and a useful excerpt. Never infer a passing suite from a successful script return. Keep model evidence bounded but sufficient for the next judgment. Hosts must be able to handle results without parsing model prose. Preserve the exact view already accepted into model context.

A writer that supplied the entire contents of a file and received confirmation of its successful write knows that version. It should be able to edit or overwrite that same version without reading its own output back. Scope this evidence to the originating actor and its effective history. A focused edit can use exact text supplied by the caller when it matches one location in the current file. A current partial read can distinguish repeated occurrences. A partial read or edit establishes only the range observed for operations requiring whole-file knowledge. A deterministic script can transform a fully read file without sending the whole file to the model. The host must still authorize the action and verify the current version at dispatch.

A top-level command or script starts once. Admission and total execution are bounded by one runtime deadline before and after transfer to a Job. The foreground observation window starts after the process or script worker starts. Promotion preserves the original execution, deadline and retained output. Waiting subscribes to the matching terminal result. Supplying a Job result through an explicit wait consumes its automatic model delivery, and new input can steer the Agent at a safe boundary. Deadline expiry requests cleanup, and the terminal result preserves observed output and any remaining uncertainty.

Schedule workspace reads together within a model response. Dispatch workspace mutations, arbitrary programs and scripts in call order with respect to reads and other workspace mutations. A read queued after a blocked mutation waits for it. Calls outside the workspace can continue independently, subject to authorization and capacity. Once a command or script returns a Job handle, the caller can continue while the Job runs. Each call retains its own result and authorization.

Validate the complete model response before [Harness review](../reference/sdk.md#review-an-entire-tool-batch). Malformed argument JSON in a complete tool-use response is subject to the [runtime retry policy](../reference/sdk.md#limits-and-accounting). The rejected response stays out of subsequent model input. For a submitted batch, record each prepared action and its authorization separately from dispatch. Failure to persist required evidence stops dependent work.

## Proposed command output path

Keep one execution path across direct tools, JavaScript and Jobs. The tool catalog and Prompt explain how to choose a tool. The executor prepares and authorizes the final invocation. The capture writer owns stdout, stderr, quotas and the retained reference. Rust observers derive evidence from this capture. The model gets a bounded view, the clients use the same structured facts and output reference, and context admission records the exact view sent.

Use complete short output when it fits the model preview budget. Start with an additional short-output limit of 2 KiB and 40 lines, then calibrate against real workloads. A long result provides useful evidence, the observed data shape and a retained reference. Label whether the shape comes from a prefix or a validated format. Show representative fields or columns and a short extraction hint for the methods actually available to the Agent. Give failures diagnostic space first. Distinguish the process outcome, capture completeness and the presentation limit. Use the same presentation policy for foreground results, automatic Job delivery and explicit Job control. When a Job finishes, keep both the return value and console references from its structured result, even in a shortened preview. Give status, output references and paging cursors priority over optional action details. Returning them to the owner does not grant access or extend retention.

Use direct tools for routine file work, including several independent edits. Launch programs with literal arguments. Reserve shell interpreters for shell-specific tasks or explicit requests. Use `run_js` for computation, rule-based transformations and analysis of retained output. Name the tool consistently in model instructions and diagnostics. Keep QuickJS as the implementation name. Show short examples using only available methods and actual result fields. Measure successful outcomes, first attempts, model requests and shell launches inside and outside scripts.

`read_output` reads a byte range of the authorized capture. Use `search_output` for literal matches, including from JavaScript. Match each stream separately across interleaved frames. Positions and continuation offsets use the original capture order. Bound scanning, check cancellation and report capture completeness. The TUI and model can read the same range independently.

### Built-in rule format

Use an explicit subset of RTK's TOML rule format for line-level filtering. Share `[filters.<name>]`, `description`, `match_command`, `strip_ansi`, the mutually exclusive `strip_lines_matching` and `keep_lines_matching`, `head_lines`, `tail_lines`, `max_lines`, and `[[tests.<name>]]`. Match RTK's processing order for these fields. Compile rules once, reject unsupported fields with a diagnostic, and pin the upstream revision when borrowing a rule and its fixtures. [RTK filter format and order](https://github.com/rtk-ai/rtk/blob/b8cb15167268b7a27519b84f79e53c4cb742bafe/src/core/toml_filter.rs#L600)

Select a rule using the prepared native program and argument boundaries. Evaluate `match_command` on a deterministic rendering of that invocation for rule matching only. Treat output modes and reporters as part of eligibility. Preserve the authorized command and arguments. Use the generic preview when selection is ambiguous or the captured format has no verified rule.

Use TOML for predictable noise lines and a Rust parser for multiline diagnostics and test reports. Extend the current streaming report collector and use one view builder for both. A view records its kind and the selected rule identity. The process outcome stays authoritative. Label summaries and preserve source ranges for actionable evidence. Store ranges only for retained bytes, including stream identity when stdout and stderr interleave. Keep the generic view available when a formatter fails, loses decisive evidence or expands the result.

| Initial rule family | Evidence to keep |
|---|---|
| `cargo build`, `cargo check`, `cargo clippy` | Outcome, diagnostic blocks, source locations and warnings |
| `cargo test` | Suite counts, failing tests and relevant assertions |
| `pytest` | Observed outcome counts, failure names and locations |
| `go test` | Affected packages, failed tests and diagnostic excerpts |
| `tsc` | Source locations, error codes and diagnostic messages |
| `vitest`, `jest` | Suite counts, failed cases and relevant assertions for recognized reporters |
| `npm install`, `npm ci`, `pnpm install` | Resolution and lifecycle errors, dependency conflicts and security warnings |
| `git status` | File status groups and conflicts for recognized long results |

Use the actual captured format in every family. A rule borrowed from RTK may depend on additional flags or a different reporter, so port the fixtures and verify the same mode before enabling it. Output whose body is the requested evidence, such as a diff or a search result, uses the generic preview and raw range reader.

### Delivery order

1. Stabilize the native command interface and generic preview. Cover the one-second Job observation and result delivery in the same public execution workflow.
2. Add Rust-backed literal search through the existing retained-output reader and JS host boundary.
3. Land the shared rule format with one full Cargo slice, including diagnostics, source ranges and replay tests. Add the remaining rule families in independently verified batches before claiming first-release coverage.
4. Compare the full candidate and the generic-preview baseline through the SDK, installed TUI and representative tasks. Use the recorded evidence to select the next improvement. [Command output acceptance](../contributing/testing-advanced.md#command-output-and-long-task-acceptance)

## Output and named data

Direct file tools and JavaScript host actions use the same bounded readers. Search validates UTF-8 as it reads and uses required regex literals to identify candidate lines. It verifies each file before admitting its matches. Workspace operation permits are held until cancellation or normal completion has settled the underlying work. Workspace I/O budgets are configured in [RuntimeLimits](../reference/sdk.md#limits-and-accounting), and shared capacity comes from the execution host.

Linux search opens files relative to a pinned workspace directory when the kernel supports constrained path resolution. Large directory searches can scan ordered ranges in parallel with a bounded supply of additional process-wide threads. The ranges share a read budget and join before their pages are merged. Match order and counts are preserved for completed scans.

Directory browsing starts with immediate entries. A file glob or explicit depth enables search below the directory. Keep small listings intact. When a listing exceeds the result budget, include its scope, total and ways to narrow it within the same budget. Native calls and scripts share this behavior. See [tool reference](../reference/tools.md).

Use one bounded reader for direct tools and JS. Offer line iteration and byte chunks for scripts. Preserve stream identity, actual offsets, decoding boundaries, raw bytes and truncation. JSON and regular expressions are native script operations. Multiline CSV needs a record parser. Small structured results may return inline. Large derived data should stream to a fresh Session output and return its reference after it is saved. Original logs remain independently readable. Write a workspace file when the user wants a deliverable.

A URL download returns a Session output reference that the same Agent can inspect with the output reader. Keep the downloaded bytes out of the project tree unless the user requests a file.

Image inspection uses the selected model and protocol's native tool-result media. Authorize the normalized workspace path and save a bounded snapshot in Session output storage. Context admits the image type and immutable reference. Request preparation loads eligible references from the current and previous turn within the remaining wire budget, and the adapter renders them for its protocol. Older results contribute their text. Retention pins the recent snapshots and applies the regular expiry policy to older ones. Verify replay after the workspace file changes and after close and reopen, and check refusal before reading a protected or denied path. See [tool reference](../reference/tools.md).

| Data | Lifetime and visibility |
|---|---|
| Script locals, functions and promises | One invocation. Release the heap when the worker is disposed. |
| Ordinary tool output | Each result has a traceable receipt and bounded retention. Models can compare two recent builds without predicting which one should be named. If bytes have expired, report that fact while preserving the execution outcome. |
| Explicitly named Session value | Bind a readable name to a specific value or existing output. Persist across Turns, disconnect, close and reopen. Load metadata first, content on demand. Default visibility is the owning Agent. Share a selected reference with another Agent. |
| Workspace deliverable | An ordinary user file with its own lifecycle. The same workspace may host independent Sessions. |

Let users bind a paste or attachment **before** it enters model context. A model may bind an identified result by name and source without copying its text. An explicit selection such as a TUI mention carries the resolved reference. Discover relevant names on demand. Similar names must not silently resolve to a different value. Repeating a binding to the same source is idempotent. A different source under an existing name needs an explicit update. Persist the new content before switching the binding. Already dispatched work or delegated inputs continue to refer to the value originally selected. A live path and a saved baseline have deliberately different semantics.

Bound the number of names and the retained bytes per Session. Rebinding an alias should not duplicate its target. Reclaim ordinary outputs after their promised retention when no named value, in-flight operation or handoff depends on them. When space is insufficient, preserve existing baselines and report the failed update or truncated capture. Deleting a Session leaves user workspace files intact. Project-wide variables, persistent JS heaps and a standalone artifact service have no established first-slice use.

Credential aliases are an optional convenience to reduce repeated pasting and accidental display. Prefer existing configured credentials. Keep secrets out of examples and avoid expanding an alias into a prompt or persisted tool arguments. Giving an external program a credential gives that program access to its value. A general secret manager or isolation guarantee is outside this proposal.

## Scheduling, interruption and resource ownership

Keep tool previews and reader pages small enough for the model to inspect. Stream the body to Session storage under the host's per-capture and total disk budgets. Report an exhausted budget or a write failure at the operation that encountered it. Model generation limits are configured independently.

Make host I/O genuinely asynchronous. Independent reads may use `Promise.all`. Dependent edits use `await` on their predecessor. Partial-success workflows may use `Promise.allSettled`. Batch large inputs so the JS heap does not retain every file. Cap heap, stack, elapsed time, host buffers, queued and active work, captured bytes and retained disk usage. Share execution budgets across Agents on the **execution host**. An attached phone affects client layout and rendering, not a desktop server's execution budget. Start with configurable limits and measure before adding adaptive scheduling or a warm worker pool.

Check the actual Agent, action, final arguments and target when dispatching each side effect. Program execution is its own permission since a program can modify files outside file-tool controls. Reuse process-tree cleanup and output capture. On interruption, stop new dispatch, settle owned work and report completed actions. The Session orders eligible foreground input and each side-effect dispatch under the same lock. If input arrives first, the script stops before that action, even when authorization or transfer to a Job is in progress. A TUI may show “Stopped · 12 of 40 files changed” when those counts are known.

A deferred script action retains its prepared arguments and request identity. While the script waits, release the host operation permit and count the suspended VM against its worker and heap budgets. Only a live VM can receive the action's result at the suspended call. [Tool permissions](../how-it-works/permissions.md#recovery-and-side-effects) covers approval, revalidation and restart.

For long work, make elapsed execution and observed progress available at existing tool and Job boundaries. Keep process deadlines separate from observation windows and measure elapsed time using a monotonic clock. A quiet interval is evidence of silence. A stop decision can use a documented deadline, a definitive outcome or a concrete blocker. Deliver terminal outcomes promptly and let independent work continue. Coalesce progress with work the Agent is ready to handle. Inference should follow useful evidence or an explicit input.

Only explicit `wait_job` calls yield to other outcomes. A completed Job, delegated result or question reply joins the next model request without cutting short an unrelated foreground operation. An explicit wait yields to eligible next-step input, including directed Agent messages, delegated results and other Job outcomes. The wait receipt identifies what interrupted observation. The target continues until its own terminal condition or explicit cancellation. Keep next-turn inputs queued. Include observed timing when admitting work during a long operation. Answer a new question from available evidence before waiting or collecting more. Ordinary output traffic only updates the output view.

## Evidence needed for adoption

The implementation choice remains a proposal. A standalone native Windows embed demonstrates that a small statically linked host can evaluate source without Node or Python. Its executable size is not the release-size delta or resident memory of kuku. Five one-shot DeepSeek Flash requests at explicit low effort with only one tool available explored script familiarity and host-interface mistakes. They cannot establish tool selection, general model superiority or end-to-end completion. The local evidence directory is `benchmarks/acceptance/windows-js-capability/` in the originating checkout.

1. Deliver a vertical slice using the public SDK and installed TUI. Run an installed program, analyze its retained output in JS, expose structured facts and bounded model evidence, and reuse a named result after reopening the Session.
2. On native Windows, Linux and macOS, verify equal fixture outputs, Unicode and literal arguments including spaces, quotes and ampersands, missing executables, shell-specific entry points, encodings, timeout, cancellation and cleanup. Include stock Windows without installed scripting runtimes.
3. With the **full** eligible tool set, use DeepSeek Flash at high reasoning as the primary acceptance configuration and a lower setting to expose usability problems. Compare direct and script paths on a single edit and a large-log investigation. Measure correctness, calls, context bytes, tokens and elapsed time. Include ambiguous material, duplicate names, missing references and recovery from a failed first action.
4. Measure idle incremental memory and CPU, cold start, peak memory, disk growth and memory after completion on constrained and normal hosts. Run repeated builds, retain one baseline, resume it and verify the workspace stays clean. Include interrupted approval, partial writes, Agent handoff without polling and reconnect on an active job.

Set numerical limits, public type names, the initial JS binding list, worker reuse and further extension exposure using this evidence. Keep script glue out of the core Session state machine. Separate the design review from implementation and from acceptance of the preceding interactive-client branch.
