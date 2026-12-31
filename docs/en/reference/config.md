# Config

[Set up and test a model](../start/configuration.md) · [Minimal config](#minimal-config) · [Model settings](#model-settings) · [Endpoints and proxies](#endpoints-and-proxies) · [When changes take effect](#when-changes-take-effect) · [Prompt files and project instructions](#prompt-files-and-project-instructions) · [Terminal preferences](#terminal-preferences)

## Location

The service reads `config.toml` from the data directory (`--data-dir` → `KUKU_HOME` → `~/.kuku`), unless overridden with `--config PATH`. Check the active path with `kuku server status`. Local [config commands](cli.md#kuku-config) prefer the running managed service's path; edit remote configs on the server host.

## Minimal config

```toml
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
```

Choose a connection name (`work` here), replace the exact model ID and target URL, and set `MY_GATEWAY_KEY` in the service process environment. Place `default_model` above the first table header; it registers the pair automatically, so no `[model]` table is needed. [Config references](environment-variables.md#config-references) · [Verify the connection](../start/configuration.md#common-config-commands)

## Top-level keys

| Key | Purpose |
|---|---|
| `default_model` | Required default pair (`connection` + `model`) for new Sessions |
| [`provider.<name>`](#providername) | Named connection including protocol, URL, and credentials |
| [`model.<connection>."<model-id>"`](#model-settings) | Registration and reusable parameters for a single pair |
| [`discovery`](#discovery) | Scan directories for Agent presets and Skills |
| [`handoff`](#handoff) | Automatic context compaction and history retained across model or workspace changes |
| [`logs`](#logs) | Runtime log retention policy |
| [`plugin`](#plugin) | Skill discovery toggle for user and project packages |
| [`update`](#update) | Release source and update channel |

## When changes take effect

The service checks the config file roughly every 3 seconds; on load failure, it keeps the last working configuration. Run `kuku config validate` and inspect `service.state` (`loaded` means the version is active). Verify credentials and reachability with a test request. [Test a connection](../start/configuration.md#common-config-commands)

| Change | When it takes effect |
|---|---|
| `default_model` | New Sessions use the new default. Existing Sessions keep theirs across reopens (including new Agents without an explicit model). |
| Agent's model, thinking level, or service tier | Next safe boundary before that Agent sends a new model request; already-prepared requests keep their settings across retries. |
| Connection or model parameters in the file | Start of each Turn, looking up the selected pair in the loaded config; explicit Agent settings take precedence; switching models mid-Turn triggers a fresh lookup. |
| Session/Agent input limit, or same-route capacity update | Next newly prepared request. [Context limits](#handoff) |
| Skill files, Skill discovery paths, or `plugin.enabled` | Next fresh Turn; running or resumed Turns keep their [recorded Skill catalog](skill-format.md#runtime-snapshotting). |
| Agent preset | New Agents created from the updated preset; existing Agents keep their original instructions and tools. Preset paths are read when the service opens the Session; reconnecting the TUI may reuse an open Session. |
| [Project instructions](#prompt-files-and-project-instructions) | Next Turn rechecks the root and recently used directories; other directories refresh on access. |
| Prompt templates or directly edited Memory files | New Sessions; reopened Agents reuse recorded context. |
| Service environment variables or config file path | Restart the managed local service when idle; switch files with `kuku server restart --config PATH`. [Run the server](../guides/run-the-server.md) |

Embedded SDK hosts supply configuration directly and can push updates via `SessionOptions::model_config_updates`. [SDK](sdk.md)

## Model settings

Use one table per additional model or default pair needing extra parameters; quote names containing TOML punctuation such as `.` or `/`. The same model ID can be configured independently under different connections.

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
| `think` | `provider-default` (default), `off`, `low`, `medium`, or `high`. Matches declared levels (`none` for `off`); otherwise leaves the choice to the provider. |
| `reasoning_effort` | Exact native value; overrides `think`. Unsupported values fail before dispatch. |
| `service_tier` | Native service tier, independent of thinking; must be supported by the connection and model. |
| `context_window` | Positive integer total context window (tokens); if the route reports a smaller known window, the smaller value wins. |
| `max_output_tokens` | Positive integer per-request output cap (including reasoning tokens counted as output by the provider). |
| `purpose` | Description shown in `list_models` and similar places. |
| `output` | `text` (default) or `image`. Built-in text adapters reject image output; image input is a [separate capability](#capabilities-profiles-and-routing). |
| `request` | [Headers and body fields](#request-headers-and-body) scoped to this pair. |

- **Output-limit rules**: API-key Chat Completions and Responses can omit `max_output_tokens` (provider default). ChatGPT subscriptions reject explicit output limits. Native Anthropic Messages requires a numeric limit (on the model, Agent, or host); DeepSeek and OpenRouter Messages profiles allow omission. Host limits and remaining context further cap actual output.
- **Interactive setup thinking default**: When saving a model without a thinking preference, interactive setup prefers `medium` → the only option → lower-middle of known ordered levels → provider-declared valid default for unordered levels; otherwise leaves the choice to the provider. [Terminal preferences](#terminal-preferences)

### Change the default without losing a model

- **Manual edits**: Keep a table for the old default (even an empty `[model.work."your-model-id"]`), or Agents still using that pair may need to switch models.
- **TUI or [CLI patch](cli.md#kuku-config) switches**: kuku preserves the old pair automatically while its connection remains and is not explicitly deleted. When patching the file version loaded by the local service, the CLI preserves the previous implicit registration by exact ID even if the current shell lacks that model variable or resolves it differently.

## `provider.<name>`

Connection names are arbitrary (for example, `[provider.work]` and `[provider.personal]` can share a protocol with different endpoints or accounts); models reference connections explicitly.

| Field | Values and behavior |
|---|---|
| `format` | Required [API type](#endpoints-and-proxies): `openai-responses`, `openai-chat`, or `anthropic`. |
| `base_url` | API root to which kuku appends protocol paths; required unless `endpoint_url` is set. |
| `endpoint_url` | Full request URL; takes precedence over `base_url`. |
| `models_url` | Optional full URL for listing models. |
| `api_key` | `$NAME`, `file:<absolute-path>`, or literal key; mutually exclusive with `subscription`. |
| `subscription` | Account reference containing `channel` and absolute `credential_file`. [Headless sign-in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host) |
| `auth` | `bearer` or `x-api-key`, overriding the protocol default header. |
| `proxy` | [Network settings](#endpoints-and-proxies) for discovery, tests, and inference requests. |
| `profile` | `auto` (default), `openai`, `anthropic`, `deepseek`, `openrouter`, or `compatible`. |
| `reasoning_efforts`, `service_tiers` | Arrays declaring supported native values for this connection; selected in [model settings](#model-settings). |
| `model_capabilities` | [Capability declarations and test results](#capabilities-profiles-and-routing) keyed by exact model ID. |
| `routing` | OpenRouter upstream selection rules. |
| `request` | Connection-level [headers and body fields](#request-headers-and-body). |
| `prompt_cache_scope` | [Responses cache key](#prompt-caching-and-credentials) scope: `workspace` (default), `session`, or `off`. |
| `model_pricing` | [USD pricing](#pricing-and-cost-estimation) keyed by exact model ID. |
| `model_price_catalogs` | OpenRouter quotes saved by interactive setup. |

### Endpoints and proxies

With `base_url = "https://gateway.example/v1"`, pick `format` matching your target service's actual request URL:

| `format` | Request URL | Default auth |
|---|---|---|
| `openai-responses` | `https://gateway.example/v1/responses` | Bearer |
| `openai-chat` | `https://gateway.example/v1/chat/completions` | Bearer |
| `anthropic` | `https://gateway.example/v1/messages` | `x-api-key` |

- **Path and auth rules**: If `base_url` does not end with `/v1`, `anthropic` appends `/v1/messages`. On OpenRouter, all three protocols default to Bearer. URLs must be absolute HTTP/HTTPS without embedded credentials or fragments (`#`); use `endpoint_url` for query strings or nonstandard paths.
- **Model listing (`models_url`)**: For standard paths, kuku typically replaces the trailing protocol segment with `/models`; override with `models_url`. Catalog requests use the connection's credentials and proxy without extra inference headers such as `X-Project`. If listing is unavailable, register known model IDs directly.
- **Interactive auto-detection**: Custom connections are named from hostname and non-default port (with a suffix on collision); a bare domain may match multiple candidate catalog paths. Existing connections, presets, and standard request URLs determine the protocol directly; for a new `base_url`, setup probes eligible protocols after model selection and prompts if ambiguous.

Complete example (Chat Completions custom URL + separate catalog + `x-api-key`):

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

- **Proxy settings**: `proxy.mode` accepts `environment` (default), `direct`, or `explicit`. `explicit` requires `proxy.url` using `http://`, `socks5://` (local DNS), or `socks5h://` (proxy DNS). For authentication, set `proxy.auth.username` and either `password_env` (variable name without `$`) or `password_file` (absolute path). Requests abort if an explicit proxy fails.

```toml
[provider.work.proxy]
mode = "explicit"
url = "socks5h://127.0.0.1:1080"
```

### Pricing and cost estimation

Configure under `provider.<name>.model_pricing."<model-id>"` with nonnegative USD rates per million tokens. Except in `usage-only` mode, provider-reported actual cost always takes priority; missing usage or ambiguous rates leave cost unknown.

| `mode` | Pricing source |
|---|---|
| `automatic` (default) | Provider-reported cost, or a saved OpenRouter quote matching one endpoint and service tier (rerun setup to refresh). |
| `configured` | Manual rates for a direct connection's standard tier. |
| `routed` | One or more `routes` entries matching by `endpoint` tag or `service_tier` (omit `endpoint` for direct, `service_tier` for standard tier). |
| `usage-only` | Token counts only; cost stays unknown. |

Supported fields: `input`, `output`, `cache_read`, `cache_write`, or split `cache_write_5m` and `cache_write_1h` (illustrative values below):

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

`format` selects the wire protocol; `profile = "auto"` recognizes OpenAI, Anthropic, DeepSeek, and OpenRouter hosts and treats others as `compatible`. For custom gateways, declare only the options actually supported; existing tables merge fields. Declaring an option makes it selectable, and setting `reasoning_effort` or `service_tier` on the model sends it. Inspect resolved options with `kuku config models`.

For example, enable two thinking levels on the model from [Minimal config](#minimal-config):

```toml
[provider.work.model_capabilities."your-model-id".manual]
reasoning_efforts = ["low", "high"]
reasoning_default = "low"

[model.work."your-model-id"]
reasoning_effort = "high"
```

| Under `model_capabilities."<model-id>"` | Meaning |
|---|---|
| `discovered` | Catalog data saved by interactive setup; capacity is bound to the catalog and route that supplied it. |
| `manual` | Overrides retained across catalog refreshes, including `context_window`, `max_input_tokens`, `reasoning_efforts`, `reasoning_default`, `service_tiers`, `input_modalities`, `output_modalities`, and `interfaces`. |
| `manual.protocols.<protocol>` | Protocol-specific declarations for `responses`, `chat_completions`, or `anthropic_messages`, including protocol facts such as `system_prompt_update`. |
| `custom_service_tiers` | Extra native tier names (for example, `turbo = "unverified"`); interactive setup can mark a tier `confirmed` when a probe reports it back. |
| `thinking_test`, `image_test_scope` | Test results saved by interactive setup per endpoint and protocol; CLI tests return evidence without writing config. |

**Precedence**: Thinking and service-tier lists follow `manual model declaration > connection-level list > discovered`. Within manual or discovered data, `protocol-level > model-level`.

- **Image input**: Manual modality declarations take precedence over a passing image test. When the ChatGPT account catalog lists image input, kuku enables both user attachments and `view_image` for that model. For compatible Responses services, save a passing image test or set `input_modalities = ["text", "image"]` under `[provider.work.model_capabilities."your-model-id".manual.protocols.responses]`. User attachments and [tool-returned images](tools.md) require separate adapter support.
- **DeepSeek**: Portable `think = "medium"` maps to `high`; no service tiers are declared by default; Messages uses `thinking.type` and omits automatic cache markers; Responses is stateless.
- **OpenRouter**: `routing.order` and `routing.only` name upstream endpoint tags; `allow_fallbacks` controls fallback and `require_parameters` defaults to `true`; `routing.max_price.prompt` and `routing.max_price.completion` cap USD per million tokens. [Provider routing](https://openrouter.ai/docs/guides/routing/provider-selection)

### Request headers and body

`request.headers` sets string HTTP headers and `request.body` sets top-level JSON fields (including arrays and tables). Inference requests layer [bundled presets](../../../crates/kuku/assets/request-presets.toml) → connection → model (`kuku config test` applies both connection and model layers).

- **Overrides and inheritance**: Headers match case-insensitively; body keys replace their entire value. Set `inherit = false` in any `request` table to clear previously inherited fields. Below, `request.body.provider` replaces OpenRouter's `routing` wholesale, and only the named model enables 1-hour caching:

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
| `"$NAME"` | Headers only, read from the environment during request preparation; `$` in body strings stays literal. |
| `"{{session_id}}"` | Stable opaque ID for the Session, Agent, and connection. |
| `"{{prompt_cache_key}}"` | [Responses cache key](#prompt-caching-and-credentials) when available. |
| `"{{request_id}}"` | Fresh ID per HTTP attempt; headers only. |

- **Placeholder behavior**: Works inside nested body values; unavailable placeholders are omitted; missing header environment variables fail the request.
- **Protected fields**: Authentication, HTTP transport framing, model and message content, tools, streaming, replay state, reasoning, service tier, and output limits are adapter-managed and error if overridden in `request`. ChatGPT subscriptions also reject body fields such as `metadata`, `temperature`, and `prompt_cache_retention`. [Request restrictions](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)
- **Privacy note**: Full [provider traces](environment-variables.md#provider-trace-logs) capture ordinary custom fields; use environment references for sensitive headers and keep traces private.

### Prompt caching and credentials

- **Prefix reuse**: Ordinary requests and reopens reuse the Agent's system instructions, tool definitions, opening messages, and accepted history; new messages and changing guidance append at the end. Changing models, workspaces, or tools can rebuild context, and compaction replaces earlier history. Changing service tier or upstream may still miss cache even with identical text.
- **`prompt_cache_scope`**: Controls Responses `{{prompt_cache_key}}`. Both `workspace` and `session` include the connection, request URL, and model; `workspace` adds the canonical workspace path, `session` adds the Session and Agent address; `off` omits the placeholder. Actual caching eligibility and expiry remain provider-controlled.

| Connection type | Default inference fields |
|---|---|
| ChatGPT subscription | Stable `session-id` + fresh `X-Client-Request-Id` per attempt; add `prompt_cache_key` or `x-session-id` explicitly if needed. |
| OpenAI API-key Responses | Sends `prompt_cache_key` when available, except for GPT-5.6 and newer model IDs. [OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching) |
| OpenRouter | `session_id` stabilizes upstream routing; Claude models with IDs starting with `anthropic/claude-` (including `~` aliases) automatically receive `ephemeral` `cache_control`. [OpenRouter caching](https://openrouter.ai/docs/guides/best-practices/prompt-caching) |
| Native Anthropic Messages | Top-level `cache_control = { type = "ephemeral" }`. [Anthropic caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) |

- **Verification**: Probes send `cache_control` only when explicitly configured. Check real hits in provider `usage`: `input_tokens_details.cached_tokens` (Responses), `prompt_tokens_details.cached_tokens` or `prompt_cache_hit_tokens` (Chat), and separate `cache_read_input_tokens` / `cache_creation_input_tokens` (Messages). Missing means unknown; an unchanged prefix can still return `0`.
- **API keys and subscription credentials**: `$NAME` reads only that environment variable, and `file:/absolute/path` reads only that file at request time. Interactive setup writes unencrypted, owner-only [credential files](file-layout.md); `kuku config show` masks inline keys and preserves references. Subscription connections replace `api_key` with a saved account: `channel = "chatgpt"` requires the official OpenAI Responses and model-list endpoints with Bearer auth; sign-in and renewal use the connection's network mode (use `socks5h://` for SOCKS; browsers use their own network settings). [Subscription sign-in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host)

## Prompt files and project instructions

- **Directory hierarchy**: Place shared rules in `AGENTS.md` at the workspace root and narrower rules in subdirectories (opening `src/auth/login.rs` checks `src/` and `src/auth/`). Rules apply to their directory and descendants; the closest directory wins on conflicts. Explicit user instructions override project rules.
- **Same-directory precedence**: Reads `AGENTS.md`, `CLAUDE.md`, and `GEMINI.md` in order (first wins on conflicts; identical content is deduplicated). A readable, nonblank `AGENTS.override.md` replaces all three. Use these exact spellings on case-sensitive filesystems. Files are read as plain text without following `@` imports.
- **Discovery and refresh**: The first request includes root rules. File reads or writes via built-in tools or QuickJS deliver new local rules on the next request (if the first action was a write, the Agent is asked to review its change; put mandatory limits in permission policy). Search hits and shell commands do not trigger directory discovery. Every new Turn rechecks the root and up to 4 recently used directories (including parents), delivering changes as updates; other directories refresh on next visit. See [limits and compaction](../architecture/prompt-assembly.md#project-instructions). For role-specific instructions, tools, or starting models, use an [Agent preset](agent-format.md).
- **Custom templates**: Run [`kuku prompts show project-policy`](cli.md#kuku-prompts) to inspect workspace and platform templates; `runtime/project-instructions.md` controls how directory rules and changes are rendered. Export to an empty directory, edit, and pass `--prompts-dir` when starting a new Session (the service must be able to read it; missing files fall back to bundled defaults):

```bash
kuku prompts export ./my-prompts
kuku run --prompts-dir ./my-prompts "Summarize the project instructions"
```

- **Template layout and persistence**: `system.md` defines shared behavior; `agents/`, `blocks/`, `tools/`, and `memory/` supply reusable fragments; templates such as `runtime/permission-mode.md` append guidance when permission modes change. Reopened Agents keep their recorded templates. [Prompt assembly and MiniJinja examples](../architecture/prompt-assembly.md)
- **Cache-friendly updates**: Agents can call `list_models` to inspect configured models without contacting providers; updating that list preserves the existing Prompt. Fresh Turns append Skill catalog changes. Ordinary Memory writes keep the prefix intact; urgent corrections append as updates. [Memory](../how-it-works/memory.md)

## `discovery`

| Field | Type | Default |
|---|---|---|
| `auto_discover` | bool | `true` |
| `extra_user_paths` | string[] | `[]` |
| `extra_project_paths` | string[] | `[]` |

- **Default scan**: Automatically searches user and project dot-directories and immediate children of `~/.config/` for `agents/*.md`, `agent/*.md`, and `skills/*/SKILL.md` (tool name does not matter — for example, `.my-editor/agents/` works directly). Invalid external files are skipped individually.
- **Disabling auto-scan**: With `auto_discover = false`, kuku still reads `agents/` and `skills/` inside the selected data directory (default `~/.kuku/`) and `<workspace>/.kuku/`, plus both extra path lists. Extra paths must point to the parent of the resource directories; prefer absolute paths to avoid depending on the service working directory.
- **Name precedence** (first match wins):
  1. Project `.kuku/` → user's selected data directory.
  2. Agent presets in the Prompt catalog (including built-in presets).
  3. `extra_project_paths` → `extra_user_paths` (later entries win within each list).
  4. Automatically discovered project directories → user directories (sorted by path; last matching definition wins).
- **Boundaries**: [Packages](#plugin) have their own toggle and take precedence over standalone Skills. The built-in `kuku-docs` Skill is reserved. [Project instructions](#prompt-files-and-project-instructions) such as `.my-editor/AGENTS.md` apply only within their directory; discovering a preset there does not propagate them project-wide.

## `handoff`

The default input limit is 256,000 tokens. A Session can set its own limit and an Agent can override it, still constrained by the selected model's known capacity. When the total window is known, kuku reserves room for reasoning and the reply. [Context commands](cli.md#kuku-context)

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Enables automatic compaction; manual `/compact` stays available when disabled. |
| `threshold` | `0.95` | Fraction of the available input budget triggering compaction (`0.0` to `1.0` inclusive). |
| `keep_turns` | `2` | Maximum prior Turns retained when rebuilding context across model-route or workspace changes (integer ≥ `1`). |

A summary is adopted only when it frees enough space; if threshold-triggered compaction fails while the request still fits, kuku waits for new material before retrying. [Sessions and compaction](../how-it-works/sessions.md)

## `logs`

| Field | Type | Default |
|---|---|---|
| `max_age_days` | positive integer | `14` |
| `max_total_size_mb` | positive integer | `512` |

Runtime logs are always on; pruning applies age first, then total size. Session journals (`events.jsonl`) are stored separately. [Provider trace limits](environment-variables.md#provider-trace-logs)

## `plugin`

| Field | Type | Default |
|---|---|---|
| `enabled` | bool | `true` in starter template, `false` when omitted |

Controls [packaged Skill](package-format.md) discovery under `<data-dir>/packages/` and `<workspace>/.kuku/packages/`. Ordinary Skill directories and Agent presets are unaffected.

## `update`

| Field | Type | Default |
|---|---|---|
| `source` | string | `github` |
| `channel` | string | `stable` |
| `sources` | table | empty |

Records the [release manifest](update-manifest.md) source (`github` or `mirror`), channel (`stable` or `alpha`), and custom manifest URLs. There is currently no built-in CLI self-update command; `[update]` only stores config and does not alter install-script behavior. Official install scripts accept the manifest URL via `--source` (Unix) / `-Source` (Windows):

```toml
[update]
source = "mirror"
channel = "alpha"

[update.sources]
custom = "https://example.com/latest.json"
```

## Default config example

The [starter template](../../../crates/kuku/assets/default-config.toml) contains optional settings and commented connection examples; uncomment `default_model` together with the connection fields when enabling one.

## Terminal preferences

For both local and remote connections, the TUI reads `tui.toml` from the client data directory (`--data-dir` → `KUKU_HOME` → `~/.kuku`); restart the TUI after manual edits. `tui.toml` strictly rejects unknown fields (`deny_unknown_fields`) at the top level and under `[theme]` and `[statusline]` — misspelled keys emit a load warning. Execution settings remain in `config.toml`.

### Thinking and language

- **Model memory**: Selecting a model with `/model` on the main Agent persists across restarts and `/new`; if the connection or model disappears, the TUI warns and falls back to the configured default. Setting a shared default with `Alt+D` clears the last selection; switching a subagent or opening an existing Session leaves new-Session preferences untouched.
- **Storage shape**: `tui.toml` stores the connection and model per service in `[last_model]`, and the main Agent's thinking level and service tier (including Fast) by exact model ID in `[thinking.<service>.<connection>]` and `[service_tiers.<service>.<connection>]`. Only still-supported choices are restored. If a saved model cannot be verified, the draft is preserved — retry or switch models before sending or running `/save`. **Follow model default** clears the saved tier. CLI and SDK ignore these preferences.
- **Scope**: Local preferences are grouped by the service's actual config file — `local` for the default file, and separate hashed identifiers for custom paths and remote endpoints. Reopen the TUI if the service switches config files; check changes made in other windows before saving again.
- **Language**: The first interactive launch asks for a language before model setup; `/language` previews changes in place and saves on `Enter`. `auto` follows the system locale (Simplified Chinese locales use Chinese; others fall back to English), or pin `zh-CN` / `en`. Agent instructions, replies, tool IDs, paths, and logs keep their original text.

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

- **`base`**: `dark` or `light` (the two Ink palettes).
- **`depth`**: String `auto`, `rgb`, `256`, `16`, or `mono`. `auto` follows terminal [color signals](environment-variables.md#runtime-variables); RGB applies `#RRGGBB` overrides directly, 256-color maps to nearby colors; basic ANSI and mono use terminal-safe roles while preserving focus and status markers.
- **Overridable colors**: `background`, `text`, `muted`, `accent`, `input`, `agent_header`, `panel`, `sidebar`, `jobs`, `selection`, `border`, `turn`, `surface`, `success`, `warning`, `error`, `model`, `agent`, `activity`, `execution`, `thinking`, `usage`, `user`, `assistant`, `inline_code`, `emphasis`, `code_background`, `code`, `comment`, `keyword`, `string`, `literal`, `field`, `read`, `execute`, `edit`. Omit `theme.colors` to keep the selected theme defaults.

### Status line

- **Default and optional fields**: When `tui.toml` or `statusline.fields` is absent, the built-in order is `model,agent,workspace,context,cache,tps,tokens_in,tokens_out,cost`. Explicit `model` shows the route when space permits; optional fields include `connection` (shows healthy connections as `local`/`remote`), `execution`, `input` (moves input feedback from the editor to the status line), and `permission_mode` (workspace permission mode). [Field meanings](cli.md#terminal-interface)
- **Interactive setup**: Run `/statusline` in the TUI, use `Space` to toggle, `←`/`→` to reorder, `R` to preview defaults, and `Enter` to save to `tui.toml` (saving defaults removes `statusline.fields`).
- **Hide and one-shot override**: Set `fields = []` to hide the status line; set comma-separated `KUKU_TUI_STATUSLINE` for a single launch (`none` hides it; blank or invalid values fall back to defaults). [Environment variables](environment-variables.md)

Example listing all supported fields:

```toml
[statusline]
fields = [
  "model", "connection", "execution", "input", "agent", "workspace",
  "context", "tokens_in", "tokens_out", "cache", "cost", "tps", "permission_mode",
]
```

### Notifications

Run `/notifications`, select with `↑`/`↓`, toggle with `Space`, and save with `Enter`. `[notifications]` in `tui.toml` has 4 boolean keys (all default to `true`): `question`, `permission`, `interrupted`, and `completed`.

- The TUI emits BEL for new events (sound, flash, or silence is controlled by the terminal); history and reconnect replay remain silent.
- `completed` applies only to the main Agent; subagent questions, approvals, and interruptions follow their own toggles.
