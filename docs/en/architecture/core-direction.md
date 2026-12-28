# Core Direction — Read First

This page defines the target. Guides and code describe shipped behavior. Read this page first, then only task-relevant code and [Evolution](evolution.md). Keep it under 100 lines, replace superseded decisions and mirror the English source in Chinese. Documentation approval alone does not start implementation.

## Product and design test

kuku is an **embeddable, file-native Rust Agent SDK with a usable default Harness**. A small, complete execution runtime supports interactive work, independent subagents, Teams, and event-driven long-running work. Embedded callers use the public SDK directly. For the interactive product, the server owns execution through that SDK and the CLI and TUI use a common client protocol. [Interactive clients](interactive-clients.md)

**High performance, low resource use, reliability and ease of use for people and models are core requirements.** Prioritize first paint, keystroke response and large Session recovery on slow storage. Keep work proportional to new or requested data. Each mechanism needs a concrete job and one owner. The default Harness supplies prompts, tools, model selection and delegation. Custom Harnesses control recipients, context, scheduling and completion through the SDK while preserving persistence, authorization and execution.

The default Harness follows the user’s intended stage of work, including exploration, drafts and delivery. Evaluation callers own benchmark budgets, scoring and unattended scheduling. A normal turn follows the conversation and tool results to completion. A caller with an execution budget can enforce it independently.

Leave the generation limit to the provider when its protocol allows omission. An Agent or host can set an explicit ceiling. Presets for protocols that require a limit supply it in configuration.

## What belongs in model context

**Tools can process the full dataset. By default, give the model only what it needs to make decisions and verify results.** Choose what to include from the first Step. Cached content still occupies the window, and later compaction cannot undo the initial cost. To count errors, scan the log and report the count, the range covered and any gaps. To diagnose an error, show the relevant lines and how to inspect more. Judge stable guidance and examples by their effect on the [whole task](../contributing/testing.md#performance-and-cache-checks). **Show what the Agent can do. Load details on demand.** Use one exact [call name](workspace-execution.md#tool-discovery-and-execution) across discovery, direct calls and QuickJS. Search may suggest alternatives. Execution requires an exact binding. Discovering a tool leaves earlier requests intact.

## Preserve from kuku

- **Keep behavioral Prompt text in versioned assets/templates**, outside Rust execution branches and tool implementations. Structured runtime facts are not themselves Prompt templates.
- **Keep Prompt rendering, context assembly, and provider adaptation separate.** Assets own wording; context owns selection, ordering, and recorded sources; providers declare model capabilities and translate prepared requests. Persist what entered model context.
- Keep provider connections and model selection configurable in files. Compose the stable Prompt from separate template layers. Append situational guidance at the Step where it becomes relevant. Check the assembled requests for missing or repeated guidance across retries, model switches and reopens.
- Preserve native Skills, configurable Presets/Tiers, file-backed facts, inspectable assembly, useful provider/tool implementations, and relevant tests. Rewrite coupled ownership and execution paths; the existing [Prompt Assembly](prompt-assembly.md) is evidence, not a requirement to keep its replay algorithm.

## Persistent objects and execution records

| Concept | Target meaning |
|---|---|
| Session | Persistent history and execution facts for a set of Agents; the unit of opening, recovery, resource ownership, and data retention |
| Agent | A Session-local stable address with its own context, current configuration, pending input, and resumable execution state |
| Turn | A recorded round of admitted work for one Agent; ending a Turn does not establish business-task success |
| Step | One logical model request and the tool calls caused by its response |
| ToolCall | A proposed tool call from the model, paired with a result. It may cause zero, one or several independently authorized actions |
| Job | A handle for an existing background execution and output, not another executor or copied result |

Session and Agent are the core persistent objects. Use **flat, readable Agent addresses**, for example `main`, `reviewer`, and `agent-3`, unique and never reassigned within a Session. Titles may change; suspension, reopening, and later work keep the same identity. Humans, model tools, and runtime use that address; cross-Session references add the Session identity. Do not add a hidden parallel Agent UUID/alias system. Example spellings are not frozen API names.

Record creation relationships separately. A default main Agent has no intrinsic authority over all others; creation ancestry is not task ownership, communication permission, or resource lifetime. Subagents normally remain in the same Session. Independent Agents may communicate when authorized; a parent Turn ending does not cancel descendants. Task boards, Team membership/roles, and long-lived assistant identities belong to Harnesses. Work may span Agents/Sessions; accept external correlation without requiring a Task object for ordinary SDK use.

## One execution path

- Session is the SDK execution entry point. The built-in Harness and application Harnesses use the same public Turn operations. Runtime alone commits input, checks authority, dispatches actions and settles Turns. Hosts provide tools and policy through the SDK. Package discovery contributes Skills only.
- Agent creation and input submission support caller idempotency: retrying the same command returns its original durable receipt; conflicting reuse is rejected. Receipt, model admission, and completion are distinct facts. Context grants no new authority.
- Delivery, admission, and activation are separate. Default sending wakes an idle recipient; a custom Harness may enqueue without activation and control later advancement. Running Agents admit input only at safe boundaries. Preserve pending input, batch admission, and coalesce wakeups. Explicit stops need authorized continuation.
- One Agent has at most one advancing execution chain; different Agents can run concurrently. The Session writer serializes commits; model/tool I/O does not hold the writer. Inbox and status are derived from the committed log. Preserve the trusted author, target, purpose and correlation of inputs through admission, display and replay. The default Harness tracks explicit delegations per request. The runtime returns the matching outcome to the delegator once and resumes eligible work at a safe boundary. Ordinary messages and independent Jobs carry no such completion dependency. Explicit tool lists are exact. Returning a result requires no tools. [Agent collaboration](../reference/tools.md)
- Prepare each Step once, binding admitted input, resolved model/settings, tool definitions, and context. Technical retries reuse it under one retry owner. Later input/configuration applies at later boundaries; obsolete callbacks cannot mutate a replacement execution.
- Accept a model's tool calls as a batch. Run independent work concurrently, order conflicts safely, bind authorization to final arguments and the actual tool definition, and preserve call/result pairing and partial failures.
- Runtime progresses independently of observers. Expose submission, configuration, explicit advancement/control, query, and resumable observation through the same public SDK. Losing or slowing a subscriber cannot lose committed results or cause unbounded buffering.

## Model choice and independent context

- Support **OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages** as distinct wire protocols through the same runtime. Each must support the core streaming, tool-use, and multi-turn execution path. Resolve capabilities for the actual configured endpoint/model; sharing a protocol does not imply identical reasoning, caching, service options, or server-side state. Keep protocol encoding, connection authentication, and model capabilities separate. Vendor-specific handling stays at the provider boundary without adding another executor or changing the core context model.
- Use one resolver for the SDK, user interfaces, main Agents, and subagents. Presets define behavior, tools, and optional initial model defaults. A model is identified by its connection name and exact model ID. Reusable model settings belong to that pair. The configured default is explicit. Agent choices apply to that Agent, while changes to the global default apply to new Sessions.
- Offer the current model catalog through the read-only `list_models` tool. It has optional pagination. Keep the catalog out of the frozen Prompt prefix. Validate explicit selections against the current runtime configuration. Listing models does not send provider requests or change the Session default.
- Adapters describe and validate available reasoning and service options. These are independent choices: enabling supported acceleration does not implicitly change the model or reasoning. Do not impose a universal `fast/ultrafast` ladder. Unsupported explicit choices fail visibly. Record requested settings, resolved settings sent, and provider-reported settings when available; unavailable confirmation stays unknown.
- New Agents start with **independent context by default**, without forking the parent's transcript. A Harness explicitly chooses task material and references. Reusing an Agent preserves its own accumulated context. Resource defaults do not imply context inheritance; a route change must not silently carry incompatible provider-specific settings.
- Resolve the input limit at each new request from the configured route's available capacity and the user's limit, using 256,000 tokens when the user has not selected one. New Agents follow the Session limit until given an explicit override. Use the existing context compaction and recovery path. A settings change takes effect at the next new request and leaves admitted history and technical retries intact.

## Durable facts and cache continuity

- **One Session journal is enough to recover the conversation.** Copying `events.jsonl` into an empty Session directory restores the Agent identities, inputs, admitted context, Skill snapshots, actions, pending decisions, receipts and settlements. Store each distinct Skill catalog once in that journal and reuse its reference. No database, catalog directory, cache or second index is required. Workspace files, credentials and large external output bytes stay outside the conversation. Recover their recorded metadata and model-visible results without claiming unavailable bytes still exist.
- **Committed files are authoritative; memory is disposable acceleration.** Start with one append-only Session log, one owning writer, and separate large-output files. Recover with bounded streaming reads and append incrementally without rescanning history. Small rebuildable indexes may support identity, idempotency, and lookup; add checkpoints or physical segmentation only for measured needs.
- Define durable barriers before acknowledging input, dispatching effects, and confirming results. Save referenced output before confirming its reference. Recovery reconstructs facts, not suspended async stacks. Unknown effects are not automatically repeated; persistence failure stops dependent work. Record necessary facts, not every internal transition.
- Stream tool output with bounded buffers and explicit quotas. First model admission uses a rule-based structured summary or bounded fallback with readable references and visible filtering/incompleteness. Preserve that exact view. Short calls and Jobs share execution/output; later Job completion is not a second result for the original ToolCall. No hidden command rewriting, global shell hooks, or default summarizer LLM.
- Read retained bytes by range. Search each stream independently and return positions in the same byte coordinates. UI reads leave the model’s position unchanged. Retain references for their promised lifetime, not OS temporary-file expiry. Do not introduce a generic Artifact platform.
- **Maximize prefix reuse for each Agent across Steps, Turns and reopens.** Within a segment the submitted system instructions, tools, prelude and admitted history are immutable. Store admitted content once. Never regenerate it from changed templates, configuration or files, or prune earlier results. Append relevant changes at the end. Routine memory writes, catalog refreshes and background activity must preserve the reusable prefix, including across segment boundaries.
- Rebuild only when keeping the prefix would violate a constraint such as capacity, protocol compatibility or access scope. Commit the successor segment, reason and any handoff. Preserve the longest valid prefix and verify the reset. A new segment alone never justifies invalidation. Providers control cache retention. Agents keep independent histories. [Performance and cache checks](../contributing/testing.md#performance-and-cache-checks)

The main Agent uses its foreground context to save explicit standing instructions and verified coding lessons through an authorized tool. No separate model call reviews a Turn. Inferred preferences and conflicts require review. Default to the project. Only explicit cross-project intent allows global notes. Subagents can contribute attributable project evidence. Check host, tool and project permissions together. Keep editable Markdown, preserve unrelated bytes and show each Agent's supplied entries, sources and reversible changes. Verify mutable facts at use. Freeze ordinary notes until a fresh context and append urgent corrections or withdrawals.

## Waiting and resource lifetime

- Questions belong to the asking Agent and its original work. Allow independent work while a question is open. At a dependency, wait for a decision or use an explicitly permitted first choice after the response window. An optional question may outlive delivery. Admit each reply once at a safe boundary. Preserve drafts and keep assumptions, replies and authorization distinct. Persist request, action and reply correlation. Resume only a matching live request after revalidation. Never infer approval or replay arbitrary in-flight processes.
- Distinguish waiting, canceling current execution, and closing live resources. Cancellation stops new dispatch and cleans up owned work; asynchronous close awaits cleanup and durable writes and reports failures. Reopening restores pending facts for explicit Harness scheduling. Timers, external event intake, cross-Session assistant routing, and outgoing delivery policies belong to the Harness/host.
- Separate the first recorded stop request from the observed outcome and cleanup. Apply this distinction to Turns, tools, scripts and Jobs. Preserve explicit user, Agent, host, deadline and shutdown signals when known. An exit code or process signal alone cannot identify who caused it. Missing settlement stays unconfirmed. Give the owning Agent and authorized clients the same facts. Append bounded feedback at the next normal request boundary without changing an admitted prefix, waking an idle Agent solely for a stop notice or duplicating a delivered result.
- Bound model requests, tool processes, inbox admission, output and observer queues separately. Dormant Agents need no polling, dedicated OS threads or processes, or permanent full-history copies. Share immutable assets and suitable clients. Waiting for a person consumes no model-execution slot. Background work must leave capacity for interactive work and have bounded cost even on a cache miss.

## Workspace, trust, and scope

Workspace actions should return bounded model evidence and machine-readable execution facts for hosts. Explicitly named Session values should survive reopening with on-demand access to their content. The proposed [workspace execution design](workspace-execution.md) covers scripting, retention, resource costs and acceptance.

A workspace is an ordinary directory. Agents share it by default; callers may choose another directory. Core behavior is identical with and without Git. Worktrees, commits, and merges remain explicit choices; file conflict checks use observed content/version. The SDK does not seize process cwd, environment, signals, global logging, or unrelated processes.

Target trusted callers/single-user use; the host supplies strong OS isolation when needed. The default local entry explicitly uses a trusted-local policy; embedded hosts can supply their own policy. A host authorization boundary receives the real caller, final action/arguments, and directory, and allows, denies, or defers it. Error/cancellation is never permission. No mandatory rule DSL, role hierarchy, approval platform, or model-based safety classifier is required.

Do not start with all-plugin composition, hot-swappable loops, generic event middleware, multiple storage backends, distributed writers, built-in Team/task platforms, or workflow DSLs. Reference systems supply evidence for individual contracts, not a package layout or product to reproduce.

## Delivery and engineering choices

**Support only the current version of kuku.** Design SDK APIs, CLI commands, tool schemas, HTTP and streaming protocols, addresses, configuration and Session formats without backward compatibility constraints. Replace superseded behavior directly. Omit legacy aliases, compatibility wrappers, fallback readers, dual writes and migration code for older versions.

Keep the SDK independently embeddable. Isolate client, platform and optional integration dependencies in their owning layers. [Review dependency costs](../contributing/code-style.md#dependencies) and remove superseded code and unused dependencies in the same change. Update callers, prompts, examples, tests and documentation together. Preserve user files, verification evidence and coverage of current behavior. [SDK delivery stages](evolution.md#delivery-plan-public-sdk-execution-slice)

Deliver real single-Agent work through the public SDK and a thin CLI first, then early independent Agents using different providers, then durable waiting and small external-orchestration examples. Choose a few mature benchmark cases with their original verifiers, plus focused contract tests. Do not build a benchmark platform or demand an architecture-proof phase before useful execution.

**Rebuild the development workflow alongside the runtime.** A fresh coding session must be able to pick up scoped work, reproduce validation, report evidence, and leave a reliable handoff without prior chat history. Keep progress out of architecture prose, preserve private work records, and keep tracking and test tooling lightweight. [Development](../contributing/development.md) owns this workflow; it is not a runtime dependency.

Ownership, identity, admission, configuration scope, durable effects, and resource limits are the target commitments. Exact Rust signatures, event schemas, numeric limits, parsers, selected cases, and checkpoint choices are engineering decisions within them. Change this baseline explicitly if evidence requires a different commitment; do not infer a new direction from one reference implementation.
