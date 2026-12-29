# Config

[Set up and test a model](../start/configuration.md) · [Minimal config](#minimal-config) · [Custom endpoints](#endpoints-and-proxies) · [When changes take effect](#when-changes-take-effect) · [Terminal preferences](#terminal-preferences)

## Location

The service reads `config.toml` in the data directory (`--data-dir`, then `KUKU_HOME`, then `~/.kuku`), unless you specify `--config PATH`. Check the running path with `kuku server status`. Local [config commands](cli.md#kuku-config) follow the managed service's path when available. For a remote service, edit the file on the service host.

## Minimal config

```toml
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
```

Choose a connection name (`work` here), enter the exact model ID and change the URL. Set `MY_GATEWAY_KEY` in the service environment. Keep `default_model` above the first table header. It registers the pair, so this example needs no `[model]` table. [Environment references](environment-variables.md#config-references) · [Verify the connection](../start/configuration.md#common-config-commands)

## Top-level keys

| Key | What it controls |
|---|---|
| `default_model` | Required pair of `connection` and `model` for new Sessions |
| [`provider.<name>`](#providername) | A named connection, including protocol, URL and credentials |
| [`model.<connection>."<model-id>"`](#model-settings) | Registration and reusable settings for one pair |
| [`discovery`](#discovery) | Directories for Agent presets and Skills |
| [`handoff`](#handoff) | Automatic context compaction and history carried across model or workspace changes |
| [`logs`](#logs) | Log retention |
| [`plugin`](#plugin) | Skill discovery in user and project packages |
| [`update`](#update) | Release source and channel |

## When changes take effect

The service checks its file about every three seconds. If loading fails, it keeps the last working configuration. Run `kuku config validate` and check `service.state`. The value `loaded` confirms the file version. To verify credentials and reachability, send a test request. [Test a connection](../start/configuration.md#common-config-commands)

| Change | When you see it |
|---|---|
| `default_model` | New Sessions use the new default. Existing Sessions retain theirs across reopens, including for new Agents without a model choice. |
| An Agent's model, thinking level or service tier | The next safe point before that Agent sends a new model request. An already prepared request keeps its settings through retries. |
| Connection or model settings in the file | At the start of a Turn, kuku looks up the selected pair in the loaded configuration. Explicit Agent settings take precedence. Switching models during a Turn triggers a new lookup. |
| Session or Agent input limit, or updated capacity for the same route | The next request kuku prepares. [Context limits](#handoff) |
| Skill files, Skill discovery paths or `plugin.enabled` | The next fresh Turn. A running or resumed Turn keeps its [recorded Skill catalog](skill-format.md#runtime-snapshotting). |
| Agent preset | Create an Agent with the updated preset. Existing Agents keep the instructions and tools they received. The service reads preset search paths when it opens the Session. Reconnecting the TUI can reuse an already open Session. |
| [Project instructions](#prompt-files-and-project-instructions) | The next Turn checks the root and recently used directories. Other directories refresh on access. |
| Prompt templates or direct edits to Memory files | Start a new Session to see fresh content. Reopening an Agent reuses its recorded context. |
| Service environment or config path | Restart the managed service when idle. Use `kuku server restart --config PATH` to switch files. [Server guide](../guides/run-the-server.md) |

For an embedded SDK, the host supplies the configuration. It can publish updates through `SessionOptions::model_config_updates`. [SDK](sdk.md)

## Model settings

Use one table per additional model, or to set options on the default pair. Quote names with dots, slashes or other TOML punctuation. The same model ID can have different settings on different connections.

```toml
[model.work."your-model-id"]
context_window = 200000
max_output_tokens = 8192

[model.work."vendor/second.v1"]
purpose = "Review small changes"
max_output_tokens = 4096
```

| Field | Values and behavior |
|---|---|
| `think` | `provider-default` (default), `off`, `low`, `medium` or `high`. Uses a matching declared effort (`none` for `off`), otherwise leaves the choice to the provider. |
| `reasoning_effort` | Exact native value. Overrides `think`. Unsupported values fail before dispatch. |
| `service_tier` | Native service option, independent of reasoning. Must be supported by this connection and model. |
| `context_window` | Positive integer. Total context window in tokens. A lower known window for this route wins. |
| `max_output_tokens` | Positive integer. Per-request output ceiling, including reasoning when counted as output. |
| `purpose` | Description shown with the model, including in `list_models`. |
| `output` | `text` (default) or `image`. The built-in text adapters reject image output. Image input is [a separate capability](#capabilities-profiles-and-routing). |
| `request` | [Headers and body fields](#request-headers-and-body) for just this pair. |

For API-key Chat Completions and Responses, omit `max_output_tokens` to use the provider default. ChatGPT subscriptions reject explicit output limits. Native Anthropic Messages requires a number. Set it on the model, or supply an Agent or host limit. The DeepSeek and OpenRouter profiles allow omission on Messages. A host limit and available context can further restrict output.

When saving a model without a thinking preference, interactive setup prefers `medium`, then the only choice or the lower middle of known ordered levels. For unordered levels it uses a valid provider-declared default if available. Otherwise it leaves the choice to the provider. [TUI preferences](#terminal-preferences)

### Change the default without losing a model

If you edit by hand, keep a table such as `[model.work."your-model-id"]` for the old default, even if empty. Otherwise an Agent still using that pair may need another model. Switching the default in the TUI or with a [CLI patch](cli.md#kuku-config) preserves the old pair while its connection remains, unless you explicitly remove it.

When patching the same file version the local service loaded, the CLI knows the previous resolved default. If its model variable is missing or resolves differently in your shell, the CLI preserves the old implicit registration by exact ID.

## `provider.<name>`

Choose any connection name. For example, `[provider.work]` and `[provider.personal]` can use the same protocol with different endpoints or accounts. A model names its connection explicitly.

| Field | Values and behavior |
|---|---|
| `format` | Required [API type](#endpoints-and-proxies). Choose `openai-responses`, `openai-chat` or `anthropic`. |
| `base_url` | API root to which kuku appends the protocol path. Required unless `endpoint_url` is set. |
| `endpoint_url` | Full request URL. Takes precedence over `base_url`. |
| `models_url` | Optional full URL for listing models. |
| `api_key` | `$NAME`, `file:<absolute-path>` or a literal key. Supply this or `subscription`. |
| `subscription` | Account reference with `channel` and absolute `credential_file`. [Sign in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host) |
| `auth` | `bearer` or `x-api-key`. Overrides the default header for the protocol. |
| `proxy` | [Network settings](#endpoints-and-proxies) for discovery, trials and requests. |
| `profile` | `auto` (default), `openai`, `anthropic`, `deepseek`, `openrouter` or `compatible`. |
| `reasoning_efforts`, `service_tiers` | Arrays of supported native values for the connection. Choose a value in [model settings](#model-settings). |
| `model_capabilities` | [Declarations and test results](#capabilities-profiles-and-routing) keyed by exact model ID. |
| `routing` | OpenRouter upstream selection rules. |
| `request` | Extra [headers and body fields](#request-headers-and-body) for this connection. |
| `prompt_cache_scope` | `workspace` (default), `session` or `off` for the [Responses cache key](#prompt-caching-and-credentials). |
| `model_pricing` | [USD accounting](#pricing-and-cost-estimation) by exact model ID. |
| `model_price_catalogs` | OpenRouter price quotes saved during setup. |

### Endpoints and proxies

With `base_url = "https://gateway.example/v1"`, choose the row that matches your service's request URL.

| `format` | Request URL | Default authentication |
|---|---|---|
| `openai-responses` | `https://gateway.example/v1/responses` | Bearer |
| `openai-chat` | `https://gateway.example/v1/chat/completions` | Bearer |
| `anthropic` | `https://gateway.example/v1/messages` | `x-api-key` |

Messages adds `/v1/messages` if the base does not already end in `/v1`. OpenRouter defaults to Bearer for all three protocols. Use absolute HTTP or HTTPS URLs without embedded credentials or fragments. For a query string or a nonstandard path, use `endpoint_url`.

This complete example uses Chat Completions at a custom URL with a separate catalog and `x-api-key` authentication.

```toml
default_model = { connection = "lab", model = "vendor/chat.v2" }

[provider.lab]
format = "openai-chat"
endpoint_url = "https://gateway.example/deployments/chat?version=2"
models_url = "https://gateway.example/catalog/models"
auth = "x-api-key"
api_key = "$LAB_KEY"

[provider.lab.request.headers]
"X-Project" = "team-a"
```

For standard paths, kuku usually replaces the request suffix with `/models`. Set `models_url` to override it. The catalog uses the connection's credential and proxy. Extra inference headers such as `X-Project` are omitted. If listing is unavailable, register known IDs directly.

In interactive setup, a custom connection takes its name from the host and non-default port, with a suffix for duplicates. A bare address can have several candidate catalog paths. Saved connections, presets and standard request URLs identify the protocol. For a new base URL, setup checks eligible protocols after model selection and asks you to choose if the result is ambiguous.

`proxy.mode` accepts `environment` (default), `direct` or `explicit`. Explicit mode requires `proxy.url` using `http://`, `socks5://` (local DNS) or `socks5h://` (proxy DNS). For authentication, set `proxy.auth.username` and exactly one of `password_env` (variable name without `$`) or `password_file` (absolute path). A failed explicit proxy stops the request.

```toml
[provider.work.proxy]
mode = "explicit"
url = "socks5h://127.0.0.1:1080"
```

### Pricing and cost estimation

Use `provider.<name>.model_pricing."<model-id>"`. Rates are nonnegative USD amounts per million tokens. Except in `usage-only` mode, a provider-reported cost takes priority. Missing usage or ambiguous rates can leave cost unknown.

| `mode` | Pricing source |
|---|---|
| `automatic` (default) | Provider report or a saved OpenRouter quote matching one endpoint and service tier. Run setup again to refresh quotes. |
| `configured` | Manual rates for a direct connection's standard tier. |
| `routed` | One or more `routes` rows with rates by `endpoint` tag or `service_tier`. Omit `endpoint` for a direct connection and `service_tier` for the standard tier. |
| `usage-only` | Token counts only. Cost stays unknown. |

Use `input`, `output`, `cache_read` and `cache_write`, or separate `cache_write_5m` and `cache_write_1h` rates. These numbers illustrate the format.

```toml
[provider.work.model_pricing."your-model-id"]
mode = "configured"
input = 0.2
output = 1.0
cache_read = 0.05

[provider.work.model_pricing."vendor/second.v1"]
mode = "routed"

[[provider.work.model_pricing."vendor/second.v1".routes]]
service_tier = "priority"
input = 0.4
output = 2.0
cache_read = 0.1
```

### Capabilities, profiles, and routing

`format` selects the wire protocol. `profile = "auto"` recognizes the OpenAI, Anthropic, DeepSeek and OpenRouter API hosts. Other hosts use `compatible`. For a custom gateway, declare only the options it supports. For example, to offer two thinking levels on the model in the [minimal config](#minimal-config), add the following tables.

```toml
[provider.work.model_capabilities."your-model-id".manual]
reasoning_efforts = ["low", "high"]
reasoning_default = "low"

[model.work."your-model-id"]
reasoning_effort = "high"
```

If a table exists, merge the fields into it. Declaring a choice makes it selectable. Setting `reasoning_effort` or `service_tier` on the model requests it. Check `kuku config models` for the resolved choices.

| Under `model_capabilities."<model-id>"` | Meaning |
|---|---|
| `discovered` | Catalog data saved by setup. Capacity is tied to the catalog and route that supplied it. |
| `manual` | Overrides retained across catalog refreshes. Fields include `reasoning_efforts`, `reasoning_default`, `service_tiers`, `input_modalities`, `output_modalities` and `interfaces`. |
| `manual.protocols.<protocol>` | More specific declarations for `responses`, `chat_completions` or `anthropic_messages`, including protocol facts such as `system_prompt_update`. |
| `custom_service_tiers` | Extra native names, for example `turbo = "unverified"`. Setup can mark a tier `confirmed` when a test reports it back. |
| `thinking_test`, `image_test_scope` | Results saved by setup for a particular endpoint and protocol. CLI tests report evidence without saving it. |

For thinking and tier lists, a manual model declaration wins over a connection-wide list, which wins over discovery. Within manual or discovered data, a protocol-specific value wins over the model-wide value.

- **Images.** Manual modalities take precedence over a successful image test. When the ChatGPT account catalog lists image input, kuku enables both user attachments and `view_image` for that model. For a compatible Responses service, save a successful image test or set `input_modalities = ["text", "image"]` under `[provider.work.model_capabilities."your-model-id".manual.protocols.responses]`. User attachments and [images from tools](tools.md) require separate adapter support.
- **DeepSeek.** Portable `think = "medium"` maps to `high`. The profile declares no service tiers. Messages uses `thinking.type` and omits the automatic cache marker. Responses is stateless.
- **OpenRouter.** `routing.order` and `routing.only` list upstream endpoint tags. `allow_fallbacks` controls fallback and `require_parameters` defaults to `true`. `routing.max_price.prompt` and `routing.max_price.completion` cap USD per million tokens. These limits apply to unit prices. [Provider routing](https://openrouter.ai/docs/guides/routing/provider-selection)

### Request headers and body

Use `request.headers` for string HTTP headers and `request.body` for top-level JSON fields, including arrays and tables. For inference, kuku applies [bundled presets](../../../crates/kuku/assets/request-presets.toml), then connection fields, then matching model fields. `kuku config test` also applies both custom layers.

Headers match without regard to case. Each body key replaces its entire value. Set `inherit = false` in either `request` table to clear the fields inherited at that point. For an existing OpenRouter connection, the following `request.body.provider` object replaces `routing` in full. Only the named model gets the one-hour cache setting.

```toml
[provider.openrouter.request.headers]
"X-Title" = "My workspace"

[provider.openrouter.request.body.provider]
order = ["anthropic"]
allow_fallbacks = false
require_parameters = true
data_collection = "deny"
zdr = true

[model.openrouter."anthropic/claude-haiku-4.5".request.body]
cache_control = { type = "ephemeral", ttl = "1h" }
```

| Complete string value | Substitution |
|---|---|
| `"$NAME"` | Environment variable in a header, read during request preparation. Dollar signs in body strings stay literal. |
| `"{{session_id}}"` | Opaque ID stable for the Session, Agent and connection. |
| `"{{prompt_cache_key}}"` | [Responses cache key](#prompt-caching-and-credentials) when available. |
| `"{{request_id}}"` | Fresh ID for each HTTP attempt, headers only. |

Placeholders also work inside nested body values. Unavailable placeholders are omitted. Missing header environment variables fail the request.

The adapter manages authentication, HTTP framing, model and message content, tools, streaming, replay state, reasoning, service tier and output limits. Overriding those fields in `request` causes an error. ChatGPT sign-in also rejects body fields such as `metadata`, `temperature` and `prompt_cache_retention`. [Request restrictions](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)

Full [provider traces](environment-variables.md#provider-trace-logs) can include ordinary custom fields. Use an environment reference for a sensitive header and keep traces private.

### Prompt caching and credentials

kuku reuses the Agent’s system instructions, tool definitions, introductory messages and accepted history across ordinary requests and reopens. New messages and changing guidance go at the end. Changing models, workspaces or available tools can rebuild context. Compaction can replace earlier history. A different service tier or upstream may also miss the cache even when the text matches.

`prompt_cache_scope` controls the `{{prompt_cache_key}}` placeholder on Responses. Both key scopes include the connection, request URL and model. `workspace` adds the canonical workspace path. `session` adds the Session and Agent address. `off` omits the placeholder value. The provider still controls caching, eligibility and expiry.

| Connection | Default inference fields |
|---|---|
| ChatGPT subscription | Stable `session-id` and a fresh `X-Client-Request-Id` per attempt. Add `prompt_cache_key` or `x-session-id` explicitly if needed. |
| OpenAI API-key Responses | kuku supplies `prompt_cache_key` when available, except for GPT-5.6 and newer model IDs. [OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching) |
| OpenRouter | `session_id` helps keep the upstream stable. Claude models with IDs starting with `anthropic/claude-`, including `~` aliases, also get an ephemeral `cache_control`. [OpenRouter caching](https://openrouter.ai/docs/guides/best-practices/prompt-caching) |
| Native Anthropic Messages | Top-level `cache_control = { type = "ephemeral" }`. [Anthropic caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) |

Trials send `cache_control` only when explicitly configured. To check an actual request, read the provider's `usage`. Responses reports `input_tokens_details.cached_tokens`, Chat reports `prompt_tokens_details.cached_tokens` or `prompt_cache_hit_tokens`, and Messages reports `cache_read_input_tokens` and `cache_creation_input_tokens` separately. An absent count is unknown. A zero can occur even with an unchanged prefix.

For API keys, `$NAME` reads only that variable and `file:/absolute/path` reads only that file at request time. Use an absolute filesystem path after `file:`. Setup saves unencrypted, owner-only [credential files](file-layout.md). `kuku config show` masks inline keys and shows references.

A subscription connection uses its saved account in place of `api_key`. `channel = "chatgpt"` requires the official OpenAI Responses and model-list endpoints with Bearer authentication. The connection's network mode also applies to sign-in and renewal. For SOCKS, use `socks5h://`. Your browser has its own network settings. [Subscription sign-in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host)

## Prompt files and project instructions

Put shared rules in `AGENTS.md` at the workspace root. Put narrower rules next to the files they govern. For example, when an Agent opens `src/auth/login.rs`, kuku checks `src/` and `src/auth/`. Rules apply to each directory and its descendants. When rules conflict, the closest directory wins. Your explicit instructions take precedence over project rules.

Within one directory, kuku reads `AGENTS.md`, `CLAUDE.md` and `GEMINI.md` in that order. The first file wins on conflicts. Identical content appears once. A readable, nonblank `AGENTS.override.md` replaces all three in that directory. Use the spellings shown here on case-sensitive filesystems. kuku reads the files as text and does not follow `@` imports.

The first request includes root rules. A file read or change through a built-in tool or QuickJS brings new local rules into the next request. If the first action was a write, the Agent is asked to check its edit. Put mandatory restrictions in your permission policy. Search hits and shell commands do not trigger directory discovery.

Each new Turn checks the root and up to four recently used directories, including their parents. Edits, additions and removals appear as updates. Other directories are checked on the next visit. See [how kuku handles limits and compaction](../architecture/prompt-assembly.md#project-instructions). To give a role its own instructions, tools or starting model, use an [Agent preset](agent-format.md).

Use [`kuku prompts show project-policy`](cli.md#kuku-prompts) to inspect the workspace and platform template. The file `runtime/project-instructions.md` controls how directory rules and changes are presented. To customize a template, export the files to an unused directory, edit them and start a new Session.

```bash
kuku prompts export ./my-prompts
kuku run --prompts-dir ./my-prompts "Summarize the project instructions"
```

Choose `--prompts-dir` when creating a Session. The service must be able to read that directory. Missing files use the bundled versions. `system.md` sets shared behavior. `agents/`, `blocks/`, `tools/` and `memory/` supply reusable parts. Templates such as `runtime/permission-mode.md` add guidance when the permission mode changes. The Agent keeps its recorded templates on reopen. [Prompt assembly and MiniJinja examples](../architecture/prompt-assembly.md)

The Agent can call `list_models` to see configured models without contacting providers. Updating that list leaves the earlier Prompt intact. A fresh Turn appends changes to the Skill catalog. Ordinary Memory writes also leave the prefix in place. Corrections that need to reach the Agent immediately can be appended as updates. [Memory](../how-it-works/memory.md)

## `discovery`

| Field | Type | Default |
|---|---|---|
| `auto_discover` | bool | `true` |
| `extra_user_paths` | string[] | `[]` |
| `extra_project_paths` | string[] | `[]` |

By default, kuku looks for `agents/*.md`, `agent/*.md` and `skills/*/SKILL.md` under user and project dot-directories and the immediate children of `~/.config/`. The tool's name does not matter. For example, a compatible preset in `.my-editor/agents/` works without copying it. An invalid external file is skipped individually.

Set `auto_discover = false` to stop that scan. kuku still reads `agents/` and `skills/` in the selected data directory (default `~/.kuku/`) and `<workspace>/.kuku/`, plus both lists of extra paths. Give each extra path as the parent of the resource directories. Use absolute paths to avoid depending on the service's working directory.

For duplicate names, the first match in this list wins.

1. Project `.kuku/`, then the user's selected data directory.
2. Agent presets in the Prompt catalog, including the built-in presets.
3. Extra project paths, then extra user paths. Later entries in each list win.
4. Automatically discovered project directories, then user directories. kuku sorts directories and preset files by path and uses the last matching definition.

[Packages](#plugin) have their own switch and take precedence over standalone Skills. The built-in `kuku-docs` Skill is reserved. [Project instructions](#prompt-files-and-project-instructions) such as `.my-editor/AGENTS.md` apply within their directory. Discovering a preset there leaves those rules local.

## `handoff`

The default input limit is 256,000 tokens. A Session can set its own limit and an Agent can override it. The selected model's known capacity still applies. kuku reserves space for reasoning and the reply within a known total window. [Context commands](cli.md#kuku-context)

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Enables automatic compaction. Manual `/compact` remains available when disabled. |
| `threshold` | `0.95` | Fraction of the available input budget that triggers a compaction attempt, from `0.0` to `1.0` inclusive. |
| `keep_turns` | `2` | Maximum previous Turns carried over when a model route or workspace change requires rebuilding context. Integer of at least `1`. |

kuku keeps the summary when it frees enough space. If a threshold-triggered attempt fails while the request still fits, kuku waits for more material before trying again. [Sessions and compaction](../how-it-works/sessions.md)

## `logs`

| Field | Type | Default |
|---|---|---|
| `max_age_days` | positive integer | `14` |
| `max_total_size_mb` | positive integer | `512` |

Runtime logs are always on. Pruning applies age first, then total size. Session journals (`events.jsonl`) are separate. [Provider trace limits](environment-variables.md#provider-trace-logs)

## `plugin`

| Field | Type | Default |
|---|---|---|
| `enabled` | bool | `true` in the starter template, `false` when omitted |

Controls [Skills in packages](package-format.md) under `<data-dir>/packages/` and `<workspace>/.kuku/packages/`. Ordinary Skill directories and Agent presets are independent.

## `update`

| Field | Type | Default |
|---|---|---|
| `source` | string | `github` |
| `channel` | string | `stable` |
| `sources` | table | empty |

The [release manifest](update-manifest.md) settings describe a source (`github` or `mirror`), a channel (`stable` or `alpha`) and named manifest URLs.

```toml
[update]
source = "mirror"
channel = "alpha"

[update.sources]
custom = "https://example.com/latest.json"
```

## Default config example

The [starter template](../../../crates/kuku/assets/default-config.toml) contains optional settings and a commented example connection. Uncomment `default_model` and the connection fields together.

## Terminal preferences

For both local and remote connections, the TUI reads `tui.toml` from the client’s data directory (`--data-dir`, then `KUKU_HOME`, then `~/.kuku`). Restart the TUI after editing that file by hand. Execution settings stay in `config.toml`.

### Thinking and language

Choose a model with `/model` on the main Agent to use it again on restart or `/new`. If the connection or model disappears, the TUI warns you and uses the configured default. Setting a shared default with `Alt+D` clears the last selection. Switching a subagent or opening an existing Session leaves new Session preferences alone.

In `tui.toml`, `[last_model]` stores the connection and model per service. The main Agent’s thinking level and service tier (including Fast) are stored by exact model ID in `[thinking.<service>.<connection>]` and `[service_tiers.<service>.<connection>]`. Only supported choices are restored. If the TUI cannot verify the saved model, it keeps your draft. Retry or choose a model before sending or using `/save`. **Follow model default** clears the saved tier. The CLI and SDK ignore these preferences.

The TUI groups local preferences by the configuration file the service actually uses. The default file uses `local`. Custom paths and remote endpoints use separate hashed identifiers. If the service switches files, reopen the TUI. If another window changed the same preference, check its choice before saving again.

The first interactive launch asks for a language before model setup. `/language` previews a change in this window and saves it on Enter. `auto` follows the system locale, with Simplified Chinese for mainland Chinese locales and English as the fallback. Use `zh-CN` or `en` for a fixed language. Agent instructions, replies, tool IDs, paths and logs keep their original text.

### Theme

```toml
language = "auto"

[theme]
base = "dark"
depth = "auto"

[theme.colors]
accent = "#79cbc4"
input = "#323f4a"
selection = "#405969"
```

Set `base` to `dark` or `light` for the two Ink palettes. `depth` accepts `auto`, `rgb`, `256`, `16` or `mono` as a string. Automatic selection follows the terminal's [color signals](environment-variables.md#runtime-variables). RGB applies `#RRGGBB` overrides directly. The 256-color renderer maps them to nearby colors. Basic ANSI and monochrome use terminal-safe roles and retain focus and status markers.

Available color names are `background`, `text`, `muted`, `accent`, `input`, `agent_header`, `panel`, `sidebar`, `jobs`, `selection`, `border`, `turn`, `surface`, `success`, `warning`, `error`, `model`, `agent`, `activity`, `execution`, `thinking`, `usage`, `user`, `assistant`, `inline_code`, `emphasis`, `code_background`, `code`, `comment`, `keyword`, `string`, `literal`, `field`, `read`, `execute` and `edit`. Omit `theme.colors` to use the selected theme unchanged.

### Status line

If `tui.toml` or `statusline.fields` is absent, the built-in order is `model,agent,workspace,context,cache,tps,tokens_in,tokens_out,cost`. An explicit `model` can show its route when space permits. The optional `connection` field includes healthy connections as local or remote. The other optional fields are `execution`, `input` and `permission_mode` for the workspace permission mode.

Run `/statusline` in the TUI to toggle (`Space`), reorder (`←`/`→`), preview defaults (`R`), and save (`Enter`) directly to `tui.toml` (saving defaults removes `statusline.fields`).

This example includes all supported fields.

```toml
[statusline]
fields = [
  "model", "connection", "execution", "input", "agent", "workspace",
  "context", "tokens_in", "tokens_out", "cache", "cost", "tps", "permission_mode",
]
```

Set `fields = []` to hide the status line. Including `input` moves input feedback from the editor to the status line. [Field meanings](cli.md#terminal-interface)

Set `KUKU_TUI_STATUSLINE` to a comma-separated list to override `tui.toml` for one launch (`none` hides it, blank or invalid settings use defaults). [Environment variables](environment-variables.md)

### Notifications

Use `/notifications` to select with ↑ and ↓, toggle with Space and save with Enter. The `[notifications]` keys in `tui.toml` are `question`, `permission`, `interrupted`, and `completed`. Each defaults to `true`. The TUI sends BEL for new events. The completion sound applies only to the main Agent. Subagent questions, approval requests and interruptions use their own settings. The terminal controls whether BEL produces sound, a flash or silence. History and replay on reconnect stay quiet.
