# Prompt assembly

When a [Harness requests a model Step](../how-it-works/agent-loop.md), the Session prepares a stable system prompt, a prelude, the Agent's admitted messages and its available tools. The provider adapter converts this canonical request to the selected wire protocol. A Turn can admit input and deliver an answer without a model request or a synthetic model response.

Write stable guidance for models with different capabilities. Keep a rule or example when it helps models [choose the right action or avoid unnecessary reads](core-direction.md#what-belongs-in-model-context) across tasks. Check that it transfers to unfamiliar inputs and different phrasings. Use the requested deliverable to decide whether to reply, write to the workspace or execute a command.

Use the user's goal to judge whether further work could change the result. Use the least costly checks that resolve uncertainty about the requested outcome, including explicit delivery requirements. The form of delivery follows the request.

## Start a context segment

On first preparation, the SDK loads the Prompt catalog, Agent instructions, workspace instruction files, [Memory available to that Agent](../how-it-works/memory.md), and tool definitions. It renders the system and prelude with the selected resources. The built-in project policy excludes the current date; frozen Session preparation appends it as a durable runtime admission on first use and when the date changes. Static Agent catalogs omit changing conversation counts, while Turn-specific notices remain in the suffix. With Skill tools enabled, the initial prelude contains discovery guidance and the complete [Skill name catalog](../reference/skill-format.md#runtime-snapshotting). Catalog changes enter the suffix without rewriting the frozen prelude. Discovery tools read the current Turn’s pinned catalog. Skill reuse is based on the exact body in admitted context, not a separate loaded flag. The journal records the catalog, rendered material and tool schemas in `runtime.context_segment`. The workspace is read again when preparing a segment for a different workspace. [Preparation and segment creation](../../../crates/kuku/src/query/frozen.rs) · [Prompt assets](../../../crates/kuku/prompts)

Only `main` gets the default [coordinator instructions](../../../crates/kuku/prompts/agents/main.md). A worker without a role gets the shared guidance and its assignment. Explicit instructions or a preset supply the role instead. YAML metadata stays out of the model request. Use MiniJinja conditions for tool-specific guidance, including in custom blocks.

The main role file may start with a YAML mapping between two lines containing `---`. Ordinary Markdown dividers leave the instructions intact. If a custom project policy already renders today's date, the segment remembers it. A new day adds a notice without changing the earlier messages. Dates in project files and memory do not count as runtime notices.

The execution context gives the workspace root and the platform of the process that runs tools. On Linux the platform includes the reported distribution and version. Give direct program and literal argument examples first, then show the few platform-specific cases that need a shell. Follow the project's runtime. Do not launch interpreters at startup or treat a name on PATH as proof that a runtime works.

## Project instructions

Supply the root rules on the first model request. Apply the [project file precedence](../reference/config.md#prompt-files-and-project-instructions) independently in each directory from the root to the target. The closest directory takes precedence. Check each resolved file once per directory. Respect workspace boundaries and host read policy. Instructions cannot grant access.

A host can attach a workspace-relative source directory to a user image. Check it before sending the image for the first time. The local TUI supplies this hint only for a known image path inside the workspace. Do not infer a path from clipboard pixels, markup or a resource link. Bind an image hint to the workspace at submission. Ignore it after switching workspaces. For a background script, use the confirmed actions when its result reaches the Agent, including durable writes recovered after an interruption. After a confirmed file read or change, check its ancestors for the next normal request. Direct tools and QuickJS supply the same evidence before results are shortened. Keep confirmed changes even if the script fails. Prioritize writes and bound distinct directories, probes and bytes. Report gaps. Neither search hits nor arbitrary command text imply a file access. A newly discovered rule can prompt review of completed edits. It never blocks a first write, starts a request or retries an action.

Each batch keeps up to 32 directory hints within 8 KiB of path text. A preparation checks at most 64 directories including the root and ancestors. The host’s per-file limit (256 KiB by default) applies at every depth. A missing or oversized companion file cannot displace readable rules. Report unreadable or oversized files without sending fragments. If the rendered rules for one directory exceed a journal record, omit whole files starting with the lowest priority. The model’s input budget still applies.

On a new Turn, recheck the root and up to four recently touched directories with their ancestors. Within a batch, give writes priority and use the latest access in request order for each directory. After compaction, check a released scope again only on a fresh visit to it or a descendant. This includes directories that had no rules on the last visit. Compare each directory’s effective sources and content with its latest visible admission. Append a replacement or removal only when it changes. Distinguish an unavailable source from a deletion. Keep earlier requests intact. Replay the admitted text from the Session journal. Compaction keeps current root rules and rules awaiting delivery. Keep the full chain of applicable rules for recently used directories while space permits. Under pressure, release already delivered rules from less recent paths first, keeping closer rules ahead of distant ancestors. Never revive a superseded instruction or count a summary as its full text.

## Prepare the next Step

Newly rendered frozen preludes put selected tool guidance first, followed by Agent behavior, project policy, and [Memory available to that Agent](../how-it-works/memory.md). The built-in project policy holds workspace and platform facts. Directory instructions enter the admitted messages. The configured model catalog is queried on demand with `list_models`, independently of the frozen prelude. Guidance follows the Agent's available tools. Behavior precedes workspace policy so workspaces with the same Agent definition can share that prefix. Resumed and successor segments that reuse a recorded prelude preserve its order.

1. The active cursor reads new committed events for this Agent and retains the previously admitted prefix.
2. Newly selected user input, assistant messages, tool-result views and runtime messages are recorded in `runtime.context_admitted`. A large tool result contributes its bounded model view while the full retained output remains available to the caller.
3. The adapter encodes the request. Before dispatch, `runtime.step_prepared` records the segment, input boundary, source watermark, effective settings and request-body hash. `prefix_hash` hashes the fixed segment boundary—system instructions, tools and prelude—and remains stable while that segment is unchanged; it is a canonical-content diagnostic, not a cache-hit guarantee. `prefix_context_head` and `history_prefix_hash` identify and hash only already-confirmed history before the newly appended suffix; the boundary is zero for a new segment, and the history hash changes as confirmed history grows. A matching preparation confirms the admitted suffix. Reopening reconstructs the confirmed prefix from these records.

The system Prompt gives a short introduction to kuku. The model can consult the bundled `kuku-docs` Skill for details. A `<kuku_runtime>` notice supplies the Agent address, optional display title, effective request settings and host guidance at first use and on change. A rename updates the next notice without changing the frozen prefix. Treat the title as data only. A `<kuku_channel>` notice precedes the first labeled user input and each channel change, including a return to unknown. Decisions use each Agent's admitted history in order. A Job delivery cannot change the user channel. Keep notices with their inputs through selection, rewind and compaction.

Context assembly renders the [recorded input source](../reference/events.md#input-sources) on admission and replay. Ordinary user text stays plain. The renderer labels host messages, external events, Job outcomes, Agent messages and question replies. It escapes quoted source markers. Delegated tasks and results carry a shared request ID. The Session routes replies by that stored identity, independently of the model-facing text. [Context rendering](../../../crates/kuku/src/context/replay.rs)

A routine Memory save leaves the committed prelude in place. When a correction, forget or undo must reach an existing context, append a scoped `<kuku_memory_update>` runtime message that supersedes the affected note. Direct edits to Memory files take effect in a fresh context. Handoff or an incompatible route establishes a successor segment. A route change removes incompatible provider-native continuation data. Provider cache hits depend on the chosen endpoint and its reports. [Module contracts](module-contracts.md) · [Reopen and tool-output tests](../../../crates/kuku/tests/context_runtime.rs)

At the provider boundary, Kuku requests automatic prompt caching on OpenRouter Chat only when the model ID starts with `anthropic/claude-`, using a top-level ephemeral marker. The Anthropic Messages adapter retains its separate top-level marker behavior. These markers request caching; model eligibility, minimum prefix size, upstream routing, and actual cache reads or writes remain provider-specific and should be checked in returned usage. This OpenRouter Chat rule does not apply to arbitrary Claude-compatible gateways, and Kuku does not add explicit breakpoints at a shared-prelude boundary. DeepSeek Chat uses provider-side automatic caching without this marker.

## Conditional Prompt templates

Use [MiniJinja](https://docs.rs/minijinja/latest/minijinja/syntax/) as the common runtime renderer for PromptCatalog assets. Built-in templates and host overrides use the same syntax in `system.md`, `agents/`, `blocks/`, `runtime/`, `tools/`, and `memory/`. Rust supplies structured facts and chooses where to place the result. The template owns model-facing wording, conditions, and layout. For `run_js`, append the available method signatures to the rendered `tools/run-js.md` introduction. A custom introduction changes the guidance without changing which actions the script can call.

The command schema and the QuickJS method list share `tools/config-cli.md`. Its `invocation` is a JSON command prefix when the host supplies a managed CLI, otherwise `none`. Restoring a pending approval uses the recorded catalog to rebuild the reviewed tool description.

Render model capabilities, project policy, tool guidance, delegation and workspace permissions after resolving their inputs. For [context compaction](../how-it-works/sessions.md#model-context-and-compaction), separate the [summary instruction](../../../crates/kuku/prompts/runtime/compaction-instruction.md) from the [checkpoint presented to the Agent](../../../crates/kuku/prompts/runtime/compaction-context.md). Restore selected Skills in the candidate context before deriving the model history for the first capacity check. Check the completed summary again before replacing the active request. An already committed segment reuses its recorded Prompt.

MiniJinja supports loading templates as strings and limiting rendering work. Tera also supports runtime templates. Askama generates Rust at build time, which fits bundled assets and would require a separate path for runtime overrides. Keep one renderer for kuku. [MiniJinja environment](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Tera](https://docs.rs/tera/latest/tera/) · [Askama](https://askama.rs/en/stable/)

### Authoring

Write all built-in Prompt instructions and examples in English, including sample filenames. Preserve the original language of user input, project instructions, memory, custom templates and tool data.

Use `{{ value }}` for interpolation and standard `if`, `elif`, `else`, and `for` blocks. Conditions can combine booleans, membership and comparisons over typed values. Use filters such as `join` for presentation, and macros or catalog includes for reused text. Use raw blocks for literal template syntax.

Keep template filenames in kebab-case and fact names in snake_case. Put control tags on their own lines for multiline branches. Write interpolation as `{{ value }}` and separate prose sections with one blank line. A format-only change preserves the wording and the runtime tags such as `<kuku_delegation>`.

Have the renderer choose capability statements. Keep behavioral guidance about the task in the selected prose. The image-input example gives the model its effective ability and puts the tool instruction only in a branch where the tool is available.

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

| Fact | Meaning |
| --- | --- |
| `agent.model.input_modalities` and `agent.model.output_modalities` | Resolved model declarations. A missing declaration is `none`. |
| `agent.image_input.supported` | Boolean for image input through the current Agent's actual adapter. It is false when support is unconfirmed or the adapter sends text only. |
| `agent.image_input.status` | Machine-readable reason such as `supported`, `unconfirmed`, `unsupported_by_model`, or `unsupported_on_route`. |
| `tools` | Final tool names after selection and policy filtering. |
| `models` | Model metadata supplied to custom context assembly. Session prompts use `list_models` on demand. |
| `step.permission_mode` | Effective permission mode for the current Step. |
| `host` | Reserved for read-only values supplied by an SDK host. |

Expose facts from their existing owners. For example, the model resolver merges manual declarations with discovered values, and the tool registry resolves the actual tool set. Add a named fact when a template needs a new runtime decision. Keep decisions involving side effects, such as authorization and dispatch, in the runtime.

Choose template data by its placement. System and prelude assets receive segment facts, such as the Agent's model, tools and workspace. A Step-local asset can also use changing facts, such as a permission mode. Put frequently changing guidance in the Step suffix. Registered model choices come from `list_models` and are validated when used; a reload does not rewrite the earlier prefix. A catalog preset receives its name, configured connection and model, tool names, and workspace when the runtime materializes its instructions. Later Steps reuse those instructions. Direct Agent instructions are inserted as text.

### Rendering and verification

- Override only the files you need. When loading your directory, kuku fills missing files from the built-in templates. The resulting catalog is complete. Once a Session saves it, the renderer uses that exact catalog and reports a missing template by name.
- Compile templates once per loaded catalog. Reuse the compiled environment and the rendered segment when its facts stay stable. At a configuration boundary, render the affected segment with the new facts. Replay committed text from existing Session records.
- Resolve includes and imports from the loaded catalog by name. Treat workspace instructions, memory contents, skill bodies, user messages and tool output as input values. Interpret template directives only in the catalog source, before inserting values.
- Render plaintext with strict undefined handling. Report the asset name and location for invalid syntax or an undefined required field before dispatch. Represent known absence explicitly with `none`, an empty collection, or `false`, according to the field contract. Bound render work and output, including loops and includes. [Environment settings](https://docs.rs/minijinja/latest/minijinja/struct.Environment.html) · [Strict undefined](https://docs.rs/minijinja/latest/minijinja/enum.UndefinedBehavior.html)
- Check both built-in and overridden templates, both sides of capability conditions, literal template syntax in inserted data and stable request prefixes across Steps.
