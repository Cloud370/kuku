# Prompt Assembly

When the [Harness requests a model Step](../how-it-works/agent-loop.md), Session assembles a stable system Prompt, prelude messages, the Agent's admitted messages, and available tools, and the Provider adapter translates them to the target wire protocol. A Turn can also admit input and deliver a reply without issuing a model request or fabricating a model response.

- **Guidance writing bar**: Stable guidance must work across model capability tiers. Keep only rules and examples that help models [pick the right action or avoid wasted reads](core-direction.md#what-enters-model-context) across tasks, and verify transferability on unfamiliar inputs and phrasings.
- **Delivery and verification bar**: Match direct replies, workspace edits, and command runs to the user's requested deliverable. Judge whether extra work changes the outcome against the user's goal, use the lowest-cost reliable check to resolve doubts about delivery criteria, and keep deliverable format faithful to the request.

## Creating a context segment

On the first prepared request, the SDK assembles and freezes the segment's static assets once, persisting them to the `runtime.context_segment` journal event so later runs and reopens stay insulated from disk changes (see [Step preparation and segment creation](../../../crates/kuku/src/query/frozen.rs) · [Prompt assets](../../../crates/kuku/prompts)).

- **Loaded and frozen content**: Loads the Prompt catalog, Agent instructions, workspace instruction files, [Memory available to the Agent](../how-it-works/memory.md), and tool definitions; renders the system Prompt and prelude messages; and records them with the catalog and tool schemas in `runtime.context_segment`. Switching to a different working directory for a new segment reloads that directory.
- **Dynamic facts stay in the suffix**: Built-in project policies omit the current date; frozen preparation appends it as a persistent runtime message on first use and on date rollover (if a custom project template renders today's date, the segment remembers it and appends only a new notice on rollover without rewriting old messages; dates inside project files or Memory do not count as runtime notices). The static Agent catalog omits dynamic conversation counts, and Turn-level notices always stay in the suffix.
- **Skill catalog snapshot**: When Skill tools are enabled, the initial prelude contains discovery guidance and the full [Skill name catalog](../reference/skill-format.md#runtime-snapshotting). Later catalog changes append only to the suffix without rewriting the prelude. Discovery tools read the current Turn's fixed catalog; Skill reuse depends on the exact text present in admitted context, not a separate "loaded" flag.
- **Roles and metadata**: Only `main` gets [coordination guidance](../../../crates/kuku/prompts/agents/main.md) by default; unroled worker Agents receive general guidance and task instructions, and explicit instructions or Presets override default roles. YAML key-values between two leading standalone `---` lines in the main role file are stripped from model requests, while instructions after ordinary Markdown rules remain intact. Tool guidance (including custom blocks) is gated uniformly with MiniJinja conditions. A change to the Agent’s instructions appends a replacement notice to the current history. The latest notice overrides the initial role, including when the role is cleared. Compaction retains the current override. A rebuilt prelude starts with the selected role.
- **Execution environment declaration**: States the workspace root and the platform of the process executing tools (including distro and version reported on Linux). Demonstrate calling programs directly with literal arguments first, then list the few platform cases requiring a shell. Follow the project's runtime environment; do not probe interpreters at startup or assume availability merely because a name exists on `PATH`.

## Project instructions

Project instructions load on demand layer by layer for the directories each Agent actually touches—neither stuffing the prefix upfront nor crossing workspace or Host permission boundaries.

- **Layer precedence and boundaries**: The first model request supplies root-level instructions. From workspace root down to the target directory, each level independently applies [project instruction file precedence](../reference/config.md#prompt-files-and-project-instructions), closer directories override farther ones, and paths resolving to the same file within a directory are checked once. Workspace boundaries and Host read policies apply throughout; instruction files themselves never grant access rights.
- **Trigger sources and collection timing**:
  - **Image directory hints**: Hosts may attach workspace-relative source directories to user images, checked before the first image send. Local TUI supplies this hint only for known image paths confirmed inside the workspace (never guessed from clipboard pixels, markers, or resource links), bound to the workspace at submission time and ignored after switching workspaces.
  - **Confirmed file and script accesses**:
    - Any confirmed file read/write checks all ancestor directories and delivers updates on the next normal request; background script results check confirmed operations on delivery (including persistent writes recovered after interruption).
    - Direct tools and QuickJS provide identical evidence before shortening results (script failures still retain confirmed mutations). Prioritize writes, bound deduplicated directories, probes, and bytes, and report gaps.
    - Search hits and arbitrary command text do not count as file access. Newly discovered instructions may remind the model to review finished edits, but never block the first write, issue standalone requests, or retry actions.
- **Hard capacity limits**: Retain at most `32` directory hints per batch with path text totaling at most `8 KiB`; inspect at most `64` directories per preparation (including root and ancestors); every level honors the Host single-file limit (default `256 KiB`). Missing or oversized sibling files do not block readable rules; unreadable or oversized files report an error notice and never emit truncated fragments. If a single rendered directory exceeds the single-record journal cap, omit whole files from lowest to highest precedence while still honoring the model input budget.
- **Cross-Turn rechecks and compaction retention**:
  - **Cross-Turn rechecks**: New Turns recheck the root and up to `4` recently touched directories plus their ancestors (including directories previously without rules). Prioritize writes within the same batch and take the last access per directory in request order. Scopes evicted by compaction are rechecked when visited again.
  - **Change notices**: Diff each directory's current effective sources and contents against the model's latest visible record, appending replacement or removal notices only when changed, and strictly distinguishing "source unreadable" from "file deleted". Old requests remain untouched and replay verbatim from the journal.
  - **Compaction priority**: Retain current root instructions and pending rules, keeping full recent directory chains when space allows. Under pressure, evict delivered rules for least-recently-visited paths first, keeping closer directories over distant ancestors along the same path; never revive stale rules or treat summaries as full text. Retain the latest root status even after removal, and preserve recent withdrawal notices when possible. A checkpoint can quote an old instruction without making it current.

## Preparing the next Step

Newly rendered frozen preludes always follow the order **selected tool guidance → Agent behavior → project policy (workspace and platform facts) → [Memory available to the Agent](../how-it-works/memory.md)** so different workspaces sharing one Agent definition can reuse the opening prefix. Directory instructions enter admitted messages separately, and the model catalog is queried on demand via `list_models`. Restored or successor segments reusing an existing prelude preserve its original order.

```mermaid
flowchart TD
    Seg["Frozen segment prefix (system prompt, tool schemas, fixed prelude)"] --> Hist["Confirmed history prefix (append-only)"]
    Hist --> Delta["Incremental admitted suffix (pending commit)"]
    Delta --> Encode["Provider adapter encodes body (body_hash and byte cap)"]
    Encode --> Prep["Atomically commit context_admitted and step_prepared"]
    Prep --> Send["Send request to Provider endpoint"]
```

### Incremental assembly pipeline

1. **Read delta**: The active cursor reads newly committed events for the Agent while leaving the previously admitted prefix verbatim.
2. **Record admission**: Newly selected user inputs, assistant messages, bounded tool-result views (full output remains readable on demand), and runtime messages record into `runtime.context_admitted`.
3. **Encode and confirm**: The adapter encodes the request; before dispatch, `runtime.step_prepared` records the context segment, input boundary, source event watermark, effective settings, and request body hash. `prefix_hash` hashes the fixed segment boundary (system instructions, tools, and prelude), staying constant while the segment is unchanged—a canonical-content diagnostic, not a cache-hit guarantee. `prefix_context_head` and `history_prefix_hash` identify and hash confirmed history before the new suffix (`0` at a new segment boundary, advancing as confirmed history grows). A matching prepared record formally confirms the new suffix, which reopens use to rebuild the confirmed prefix.

### Runtime notices, provenance, and cache boundaries

- **System Prompt and runtime tags**: The system Prompt introduces kuku briefly; details live in the built-in `kuku-docs` Skill. `<kuku_runtime>` reports Agent address, optional display title (data only; renaming updates only the next notice without altering the frozen prefix), effective request settings, and Host hints on first use and on change. `<kuku_channel>` precedes the first channel-tagged user input and every channel change (including back to unknown), determined in that Agent's actual admission order; Job deliveries never change the user channel. Notices remain paired with their corresponding inputs across selection, rewind, and compaction.
- **Input source rendering**: Both admission and replay render from [recorded input sources](../reference/events.md#input-sources)—ordinary user text stays plain text, while Host messages, external events, Job results, Agent messages, and question answers are tagged with embedded reference tags escaped. Delegated tasks and results share a request ID; Session routes by durable identifiers rather than model-visible text ([context rendering](../../../crates/kuku/src/context/replay.rs)).
- **Memory and segment switches**: Routine Memory saves leave the frozen prelude untouched. Immediate corrections, forgets, or revocations append scoped `<kuku_memory_update>` entries at the end; direct manual edits to Memory files take effect in a new context. Handoffs and incompatible route changes start successor segments, stripping incompatible Provider-native continuation state on route switch ([Module contracts](module-contracts.md) · [reopen and tool-output tests](../../../crates/kuku/tests/context_runtime.rs)).
- **Provider cache markers**: OpenRouter Chat adds a top-level ephemeral automatic-caching marker only when the model ID starts with `anthropic/claude-`; Anthropic Messages retains its separate top-level marker behavior. Markers only request caching—eligibility, minimum prefix, upstream routing, and actual hits depend on the Provider and must be verified against reported usage. This rule does not apply to arbitrary Claude-compatible gateways, and kuku does not insert explicit breakpoints inside the shared prelude boundary; DeepSeek Chat uses server-side automatic caching without this marker.

## Prompt conditional templates

kuku standardizes on [MiniJinja](https://docs.rs/minijinja/latest/minijinja/syntax/) as the runtime renderer for `PromptCatalog` (`system.md`, `agents/`, `blocks/`, `runtime/`, `tools/`, `memory/`), shared by both built-in templates and Host overrides.

- **Ownership and reuse**: Rust supplies structured facts and placement; templates own model-facing wording, conditions, and formatting. `run_js` appends available method signatures after the rendered `tools/run-js.md` introduction (custom intros never change callable script actions). When `run_command` is available, the latest `<kuku_runtime>` supplies `config_cli` guidance for both direct and scripted calls. The frozen `tools/config-cli.md` template receives the Host's current managed CLI command prefix as JSON in `invocation`, or `none` if unavailable. Changing the launcher appends a notice without rewriting tool definitions, including when writing a checkpoint. Pending command and script approvals still bind to the actual CLI invocation.
- **Render timing and compaction templates**: Model capabilities, project policies, tool guidance, delegation, and workspace permissions render only after input resolution completes. [Context compaction](../how-it-works/sessions.md#model-context-and-compaction) separates [summarization instructions](../../../crates/kuku/prompts/runtime/compaction-instruction.md) from the [checkpoint shown to the Agent](../../../crates/kuku/prompts/runtime/compaction-context.md): restore selected Skills into the candidate context before generating model history for the first capacity check, then check again after summarization before replacing the active request. Committed segments reuse Prompts directly from the journal.
- **Engine selection**: MiniJinja supports string loading and render work limits. Tera supports runtime templates but adds no need for a second engine. Askama generates code at compile time and cannot cleanly handle runtime overrides, so the repository keeps a single renderer ([MiniJinja Environment](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Tera](https://docs.rs/tera/latest/tera/) · [Askama](https://askama.rs/en/stable/)).

### Authoring conventions

- **Language boundary**: Built-in Prompt guidance and examples (including example filenames) are English only. User inputs, project instructions, Memory, custom templates, and tool data preserve their original language.
- **Syntax and formatting**: Interpolate with `{{ value }}`, control flow with `if` / `elif` / `else` / `for` (supporting booleans, membership, and typed comparisons), format with filters such as `join`, reuse fragments via macros or catalog includes, and escape literal template syntax with raw blocks. Use `kebab-case` filenames and `snake_case` fact names; place multi-line control tags on their own lines with one blank line between sections. Pure formatting edits must preserve wording and runtime tags such as `<kuku_delegation>`.
- **Conditional capability statements**: Let the renderer choose capability claims and keep body text task-focused—for example, switching guidance by actual adapter image capability and showing `view_image` guidance only when that tool is available:

```jinja
{% if agent.image_input.supported %}
You can see image attachments in kuku.
{% if "view_image" in tools %}
When the task depends on the visual contents of a workspace image, inspect it with view_image.
{% endif %}
{% else %}
You cannot see any images in kuku. Treat filenames and metadata as file information.
Never guess what the image contains. Attribute any prior observation that you relay.
{% endif %}
```

### Facts and placement

Facts come from their owning authoritative modules (for example, the model resolver merges manual and discovered modalities, and the tool registry resolves the effective toolset). Add a new named fact when a template needs a new condition; keep side-effecting decisions like authorization and dispatch strictly in the runtime.

| Fact field | Meaning |
|---|---|
| `agent.model.input_modalities`, `agent.model.output_modalities` | Resolved model input/output modality declarations; `none` when missing. |
| `agent.image_input.supported` | Whether the Agent's effective adapter supports image input; `false` when unconfirmed or text-only. |
| `agent.image_input.status` | Machine-readable reason such as `supported`, `unconfirmed`, `unsupported_by_model`, or `unsupported_on_route`. |
| `tools` | Tool name set ultimately exposed to the model after selection and policy filtering. |
| `models` | Model metadata passed during custom context assembly; normal Sessions query `list_models` on demand. |
| `step.permission_mode` | Effective permission mode for the current Step. |
| `host.client_handles_approvals` | In the permission notice, whether the host delegates approval decisions to a client. Only affects the description of Ask. |

- **Match data to placement**: System Prompt and prelude receive segment-level static facts (model, tools, workspace). Step-level templates may use dynamic facts such as permission mode, and high-churn guidance goes into the Step suffix. Registered models are queried via `list_models` and validated on use; reloading config never rewrites an existing prefix. Directory Agent Presets receive name, configured connection and model, tool names, and workspace when instantiating role instructions (reused on later Steps); directly passed Agent instructions insert as plain text.

### Rendering and acceptance

- **Minimal overrides and full snapshots**: Custom directories need only supply files to override; loading fills the rest from built-in templates. Once Session persists the complete catalog, rendering trusts only that snapshot and errors by name on missing templates.
- **Single compilation and cached reuse**: Compile templates once per loaded catalog. Reuse compiled environments and rendered segments while facts stay stable; re-render affected segments on config-change boundaries, and replay committed text directly on reopen.
- **Data isolation against injection**: `include` and `import` resolve only by name within the loaded catalog. Workspace instructions, Memory, Skill bodies, user messages, and tool outputs pass strictly as plain data; template directives parse only in catalog source.
- **Strict validation and bounds**: Render plain text with strict undefined mode, reporting syntax errors or missing required fields by asset name and location before dispatch. Represent known empty values explicitly per field contract (`none`, empty collection, or `false`). Loops and includes count against render step and output caps ([Environment config](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Strict undefined mode](https://docs.rs/minijinja/latest/minijinja/enum.UndefinedBehavior.html)).
- **Regression coverage**: Test both built-in and overridden templates, both branches of capability conditions, literal template syntax inside inserted data, and prefix stability across Steps.
