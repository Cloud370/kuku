# 配置（Config）

[配置并测试模型](../start/configuration.md) · [最小配置](#最小配置) · [模型设置](#模型设置) · [端点与代理](#端点与代理) · [配置何时生效](#配置何时生效) · [Prompt 文件与项目指令](#prompt-文件与项目指令) · [终端偏好](#终端偏好)

## 配置文件位置

服务默认读取数据目录下的 `config.toml`（优先级：`--data-dir` → `KUKU_HOME` → `~/.kuku`），传入 `--config PATH` 时优先使用指定路径。运行 `kuku server status` 查看实际路径。本地[配置命令](cli.md#kuku-config)优先沿用运行中受管服务的路径；远程服务配置须在服务端主机修改。

## 最小配置

```toml
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
```

自定义连接名（此处为 `work`），替换为精确模型 ID 与目标 URL，并在服务进程环境中设置 `MY_GATEWAY_KEY`。`default_model` 须位于首个表头之前，且自动注册该组合，无需额外 `[model]` 表。[环境变量引用](environment-variables.md#配置中的引用) · [验证连接](../start/configuration.md#常用配置命令)

## 顶层配置项

| 键名 | 作用 |
|---|---|
| `default_model` | 新 Session 必填默认组合（`connection` + `model`） |
| [`provider.<name>`](#providername) | 具名连接，含协议、URL 与凭据 |
| [`model.<connection>."<model-id>"`](#模型设置) | 单个组合的注册与可复用参数 |
| [`discovery`](#discovery) | Agent 预设与 Skill 扫描目录 |
| [`handoff`](#handoff) | 上下文自动压缩，以及切换模型或工作区时保留的历史 |
| [`logs`](#logs) | 运行日志保留策略 |
| [`plugin`](#plugin) | 用户与项目包内的 Skill 发现开关 |
| [`update`](#update) | 发布源与更新通道 |

## 配置何时生效

服务约每 3 秒检查一次配置文件；加载失败时继续沿用上一次有效配置。运行 `kuku config validate` 查看 `service.state`：`loaded` 表示该版本已生效。验证凭据与连通性须发送测试请求。[测试连接](../start/configuration.md#常用配置命令)

| 变更项 | 生效时机 |
|---|---|
| `default_model` | 新 Session 使用新默认值；已有 Session 重开后仍保留原值（含其中未选模型的新建 Agent）。 |
| Agent 的模型、思考等级或服务档位 | 该 Agent 发出下一次新模型请求前的安全边界；已准备好的请求在重试期间保持原设置。 |
| 文件中的连接或模型参数 | 每轮 Turn 开始时按已加载配置查找选中组合；Agent 显式设置优先；Turn 中切换模型会重新查找。 |
| Session/Agent 输入上限，或同路由容量更新 | 下一次准备的新请求。[上下文限制](#handoff) |
| Skill 文件、Skill 发现路径或 `plugin.enabled` | 下一个全新 Turn；运行中或恢复的 Turn 保留[已记录的 Skill 目录](skill-format.md#运行时快照)。 |
| Agent 预设 | 用更新后的预设新建 Agent 时生效；已有 Agent 保留原指令与工具。预设路径在服务打开 Session 时读取，仅重连 TUI 可能复用已打开的 Session。 |
| [项目指令](#prompt-文件与项目指令) | 下一 Turn 复查根目录及近期使用的目录；其余目录在访问时刷新。 |
| Prompt 模板或直接编辑的 Memory 文件 | 新建 Session 生效；重开 Agent 复用已记录上下文。 |
| 服务环境变量或配置文件路径 | 待本地受管服务空闲后重启；切换文件用 `kuku server restart --config PATH`。[运行服务](../guides/run-the-server.md) |

嵌入式 SDK 由 Host 提供配置，可通过 `SessionOptions::model_config_updates` 推送更新。[SDK](sdk.md)

## 模型设置

每个附加模型或需要额外参数的默认组合各占一张表；名称含 `.`、`/` 等 TOML 标点时须加引号。同一模型 ID 在不同连接下可独立配置。

```toml
[model.work."your-model-id"]
context_window = 200000
max_output_tokens = 8192

[model.work."vendor/second.v1"]
purpose = "Review small changes"
max_output_tokens = 4096
```

| 字段 | 取值与行为 |
|---|---|
| `think` | `provider-default`（默认）、`off`、`low`、`medium`、`high`。匹配已声明档位（`off` 对应 `none`），否则交由 Provider 决定。 |
| `reasoning_effort` | 精确原生值，优先于 `think`；不支持的值在分发前报错。 |
| `service_tier` | 原生服务档位，独立于思考设置；须受当前连接与模型支持。 |
| `context_window` | 正整数，总上下文窗口（token）；若该路由已知窗口更小，取较小值。 |
| `max_output_tokens` | 正整数，单次请求输出上限（含 Provider 计入输出的推理 token）。 |
| `purpose` | 模型用途描述，显示于 `list_models` 等处。 |
| `output` | `text`（默认）或 `image`。内置文本适配器拒绝图片输出；图片输入为[独立能力](#模型能力profile-与路由)。 |
| `request` | 仅作用于该组合的[请求头与请求体](#请求头与请求体)。 |

- **输出上限规则**：API 密钥方式的 Chat Completions 与 Responses 可省略 `max_output_tokens`（用 Provider 默认值）；ChatGPT 订阅拒绝显式输出上限；原生 Anthropic Messages 须指定数值（可在模型、Agent 或 Host 上设置），DeepSeek 与 OpenRouter 的 Messages Profile 允许省略。Host 限制与剩余上下文会进一步约束实际输出。
- **交互配置默认思考等级**：保存无思考偏好的模型时，交互配置依次优先选择 `medium` → 唯一选项 → 已知有序档位的中间偏低档 → 无序档位中 Provider 声明的有效默认值；否则交由 Provider 决定。[终端偏好](#终端偏好)

### 更换默认模型时保留原模型

- **手动编辑**：保留原默认模型对应的表（如空表 `[model.work."your-model-id"]`），否则仍在使用该组合的 Agent 可能需切换模型。
- **TUI 或 [CLI 补丁](cli.md#kuku-config)切换**：只要原连接仍在且未显式删除，kuku 自动保留原组合。若 CLI 修改的是本地服务已加载版本的文件，即使当前 Shell 缺少对应模型变量或解析值不同，CLI 也会按服务记录的精确 ID 保留原隐式注册。

## `provider.<name>`

连接名可自由命名（如 `[provider.work]` 与 `[provider.personal]` 可同协议但指向不同端点或账号）；模型须显式引用连接名。

| 字段 | 取值与行为 |
|---|---|
| `format` | 必填 [API 类型](#端点与代理)：`openai-responses`、`openai-chat` 或 `anthropic`。 |
| `base_url` | API 根地址，kuku 自动追加协议路径；未设 `endpoint_url` 时必填。 |
| `endpoint_url` | 完整请求 URL，优先于 `base_url`。 |
| `models_url` | 可选，列出模型的完整 URL。 |
| `api_key` | `$NAME`、`file:<absolute-path>` 或明文密钥；与 `subscription` 二选一。 |
| `subscription` | 账号引用，含 `channel` 与绝对路径 `credential_file`。[订阅登录](../start/configuration.md#在无头主机登录订阅) |
| `auth` | `bearer` 或 `x-api-key`，覆盖协议默认认证头。 |
| `proxy` | 用于模型发现、测试与推理请求的[网络设置](#端点与代理)。 |
| `profile` | `auto`（默认）、`openai`、`anthropic`、`deepseek`、`openrouter` 或 `compatible`。 |
| `reasoning_efforts`、`service_tiers` | 数组，声明该连接支持的原生值；在[模型设置](#模型设置)中选用。 |
| `model_capabilities` | 按精确模型 ID 索引的[能力声明与测试结果](#模型能力profile-与路由)。 |
| `routing` | OpenRouter 上游选择规则。 |
| `request` | 连接级附加[请求头与请求体](#请求头与请求体)。 |
| `prompt_cache_scope` | [Responses 缓存键](#prompt-缓存与凭据)范围：`workspace`（默认）、`session` 或 `off`。 |
| `model_pricing` | 按精确模型 ID 配置[美元计价](#费率与费用估算)。 |
| `model_price_catalogs` | 交互配置保存的 OpenRouter 报价。 |

### 端点与代理

以 `base_url = "https://gateway.example/v1"` 为例，按目标服务的实际请求地址选择 `format`：

| `format` | 实际请求 URL | 默认认证 |
|---|---|---|
| `openai-responses` | `https://gateway.example/v1/responses` | Bearer |
| `openai-chat` | `https://gateway.example/v1/chat/completions` | Bearer |
| `anthropic` | `https://gateway.example/v1/messages` | `x-api-key` |

- **路径与认证规则**：若 `base_url` 未以 `/v1` 结尾，`anthropic` 自动追加 `/v1/messages`。OpenRouter 下三种协议均默认 Bearer。URL 须为绝对 HTTP/HTTPS 地址，不得含内嵌凭据或片段（`#`）；含查询参数或非标准路径时使用 `endpoint_url`。
- **模型列表（`models_url`）**：标准路径下 kuku 通常将末尾协议段替换为 `/models`，可用 `models_url` 覆盖。目录请求使用该连接的凭据与代理，不包含 `X-Project` 等额外推理头；若目录不可用，直接注册已知模型 ID。
- **交互式自动探测**：自定义连接按主机名与非默认端口命名（重名加后缀）；纯域名可能对应多个候选目录路径。已有连接、预设与标准请求 URL 可直接确定协议；新填 `base_url` 时，在选定模型后探测可用协议，存在歧义时由用户选择。

完整示例（Chat Completions 自定义地址 + 独立目录 + `x-api-key`）：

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

- **代理配置**：`proxy.mode` 可选 `environment`（默认）、`direct` 或 `explicit`。`explicit` 须设 `proxy.url`，支持 `http://`、`socks5://`（本地 DNS）或 `socks5h://`（代理端 DNS）。需要认证时，设 `proxy.auth.username` 并二选一提供 `password_env`（不含 `$` 的变量名）或 `password_file`（绝对路径）。显式代理失败时请求直接中止。

```toml
[provider.work.proxy]
mode = "explicit"
url = "socks5h://127.0.0.1:1080"
```

### 费率与费用估算

在 `provider.<name>.model_pricing."<model-id>"` 下配置，费率为每百万 token 的非负美元金额。除 `usage-only` 模式外，Provider 上报的实际费用始终优先；用量缺失或费率歧义时费用记为未知。

| `mode` | 计价来源 |
|---|---|
| `automatic`（默认） | Provider 上报费用，或唯一匹配端点与服务档位的已保存 OpenRouter 报价（重跑配置可刷新）。 |
| `configured` | 直连标准档位的手动费率。 |
| `routed` | 一条或多条 `routes` 规则，按 `endpoint` 标签或 `service_tier` 匹配（直连省略 `endpoint`，标准档位省略 `service_tier`）。 |
| `usage-only` | 仅统计 token，费用保持未知。 |

支持字段：`input`、`output`、`cache_read`、`cache_write`，或拆分的 `cache_write_5m` 与 `cache_write_1h`（以下数值仅作格式示意）：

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

### 模型能力、Profile 与路由

`format` 指定通信协议；`profile = "auto"` 自动识别 OpenAI、Anthropic、DeepSeek 与 OpenRouter 域名，其余按 `compatible` 处理。自定义网关仅需声明实际支持的选项；若表已存在则合并字段。声明后选项才可选，在模型表设置 `reasoning_effort` 或 `service_tier` 才会发送请求；用 `kuku config models` 检查解析结果。

例如，为[最小配置](#最小配置)中的模型启用两档思考等级：

```toml
[provider.work.model_capabilities."your-model-id".manual]
reasoning_efforts = ["low", "high"]
reasoning_default = "low"

[model.work."your-model-id"]
reasoning_effort = "high"
```

| `model_capabilities."<model-id>"` 子项 | 说明 |
|---|---|
| `discovered` | 交互配置保存的目录数据；容量信息绑定到提供它的目录与路由。 |
| `manual` | 跨目录刷新保留的手动覆盖，含 `context_window`、`max_input_tokens`、`reasoning_efforts`、`reasoning_default`、`service_tiers`、`input_modalities`、`output_modalities`、`interfaces`。 |
| `manual.protocols.<protocol>` | 针对 `responses`、`chat_completions` 或 `anthropic_messages` 的协议级声明，含 `system_prompt_update` 等协议事实。 |
| `custom_service_tiers` | 额外原生档位名（如 `turbo = "unverified"`）；测试回报一致时，交互配置可标为 `confirmed`。 |
| `thinking_test`、`image_test_scope` | 交互配置按端点与协议保存的测试结果；CLI 测试仅返回证据不写入配置。 |

**优先级**：思考与服务档位列表遵循 `手动模型声明 > 连接级列表 > 自动发现`；在手动或发现数据内部，`协议级声明 > 模型级声明`。

- **图片输入**：手动模态声明优先于成功的图片测试。ChatGPT 账号目录声明支持图片输入时，自动为该模型启用用户附件与 `view_image`。兼容 Responses 服务可保存成功的图片测试，或在 `[provider.work.model_capabilities."your-model-id".manual.protocols.responses]` 下设 `input_modalities = ["text", "image"]`。用户附件与[工具返回图片](tools.md)需适配器分别支持。
- **DeepSeek**：可移植 `think = "medium"` 映射为 `high`；默认不声明服务档位；Messages 使用 `thinking.type` 且省略自动缓存标记；Responses 为无状态请求。
- **OpenRouter**：`routing.order` 与 `routing.only` 指定上游端点标签；`allow_fallbacks` 控制回退，`require_parameters` 默认 `true`；`routing.max_price.prompt` 与 `routing.max_price.completion` 限制每百万 token 美元单价。[Provider 路由](https://openrouter.ai/docs/guides/routing/provider-selection)

### 请求头与请求体

`request.headers` 定义字符串 HTTP 头，`request.body` 定义顶层 JSON 字段（含数组与表）。推理请求按[内置预设](../../../crates/kuku/assets/request-presets.toml) → 连接级 → 模型级依次叠加（`kuku config test` 同样应用连接与模型两层）。

- **覆盖与继承**：请求头匹配不区分大小写；请求体按键整体替换。在任一层 `request` 表设 `inherit = false` 可清空此前继承的字段。下例中 `request.body.provider` 整体替换 OpenRouter 的 `routing`，且仅指定模型启用 1 小时缓存：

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

| 完整字符串值 | 替换规则 |
|---|---|
| `"$NAME"` | 仅请求头在请求准备时读取环境变量；请求体中的 `$` 保持字面值。 |
| `"{{session_id}}"` | 同一 Session、Agent 与连接下的稳定不透明 ID。 |
| `"{{prompt_cache_key}}"` | 可用时填入 [Responses 缓存键](#prompt-缓存与凭据)。 |
| `"{{request_id}}"` | 每次 HTTP 尝试生成的新 ID，仅限请求头。 |

- **占位符行为**：支持嵌套请求体值；不可用的占位符自动省略；请求头引用的环境变量缺失时请求失败。
- **受保护字段**：认证、HTTP 传输 framing、模型与消息内容、工具、流式、回放状态、思考、服务档位与输出上限由适配器管理，在 `request` 中覆盖会报错。ChatGPT 订阅还拒绝 `metadata`、`temperature`、`prompt_cache_retention` 等请求体字段。[请求限制](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)
- **隐私提示**：完整 [Provider Trace 日志](environment-variables.md#provider-trace-日志)会记录普通自定义字段；敏感请求头请使用环境变量引用并妥善保管日志。

### Prompt 缓存与凭据

- **前缀复用**：常规请求与重开均复用 Agent 的系统指令、工具定义、开场消息与已接纳历史，新增消息与变化引导追加在末尾。切换模型、工作区或工具可能重建上下文，压缩会替换早期历史；更改服务档位或上游即使文本相同也可能未命中缓存。
- **`prompt_cache_scope`**：控制 Responses 的 `{{prompt_cache_key}}`。`workspace` 与 `session` 均包含连接、请求 URL 与模型；`workspace` 额外包含规范化工作区路径，`session` 额外包含 Session 与 Agent 地址；`off` 省略该占位符。实际缓存资格与过期由 Provider 控制。

| 连接类型 | 默认推理字段 |
|---|---|
| ChatGPT 订阅 | 稳定 `session-id` + 每次尝试独立的 `X-Client-Request-Id`；如需 `prompt_cache_key` 或 `x-session-id` 请手动添加。 |
| OpenAI API-key Responses | 可用时自动发送 `prompt_cache_key`（GPT-5.6 及更新模型 ID 除外）。[OpenAI Prompt Caching](https://developers.openai.com/api/docs/guides/prompt-caching) |
| OpenRouter | `session_id` 稳定上游路由；ID 以 `anthropic/claude-` 开头（含 `~` 别名）的 Claude 模型自动附带 `ephemeral` `cache_control`。[OpenRouter Caching](https://openrouter.ai/docs/guides/best-practices/prompt-caching) |
| 原生 Anthropic Messages | 顶层 `cache_control = { type = "ephemeral" }`。[Anthropic Caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) |

- **测试与核验**：探测请求仅在显式配置时发送 `cache_control`。核对真实命中请查看 Provider `usage`：Responses 看 `input_tokens_details.cached_tokens`，Chat 看 `prompt_tokens_details.cached_tokens` 或 `prompt_cache_hit_tokens`，Messages 分别看 `cache_read_input_tokens` 与 `cache_creation_input_tokens`（缺失即未知；前缀未变亦可能返回 0）。
- **API 密钥与订阅凭据**：`$NAME` 仅读该环境变量，`file:/absolute/path` 仅在请求时读该绝对路径文件；交互配置保存未加密、仅所有者可读的[凭据文件](file-layout.md)；`kuku config show` 脱敏明文密钥并保留引用。订阅连接以保存账号替代 `api_key`：`channel = "chatgpt"` 要求官方 OpenAI Responses 与模型列表端点并采用 Bearer 认证，登录与续期沿用连接网络模式（SOCKS 请用 `socks5h://`；浏览器走自身网络设置）。[订阅登录](../start/configuration.md#在无头主机登录订阅)

## Prompt 文件与项目指令

- **目录层级**：通用规则放工作区根目录 `AGENTS.md`，局部规则放于对应子目录（如打开 `src/auth/login.rs` 时检查 `src/` 与 `src/auth/`）。规则作用于所在目录及后代，冲突时最近目录优先；用户显式指令高于项目规则。
- **同目录优先级**：依次读取 `AGENTS.md`、`CLAUDE.md`、`GEMINI.md`（冲突时前者胜出，相同内容去重）；可读且非空白的 `AGENTS.override.md` 替换三者。区分大小写文件系统须严格按此拼写；仅按纯文本读取，不解析 `@` 导入。
- **发现与刷新**：首次请求包含根目录规则；通过内置工具或 QuickJS 读写文件后，新局部规则随下次请求送达（若首次操作即写入，提示 Agent 复核改动；强制限制须写入权限策略）。搜索命中与 Shell 命令不触发目录发现。每轮新 Turn 复查根目录及最近使用的最多 4 个目录（含上级），变更以更新送达；其余目录在下次访问时检查。详见[限制与压缩处理](../architecture/prompt-assembly.md#项目规则)。为特定角色定制指令、工具或初始模型请用 [Agent 预设](agent-format.md)。
- **自定义模板**：运行 [`kuku prompts show project-policy`](cli.md#kuku-prompts) 查看工作区与平台模板；`runtime/project-instructions.md` 控制目录规则及变更的呈现方式。导出至空目录编辑后，在新建 Session 时通过 `--prompts-dir` 启用（服务须有读权限，缺失文件回退内置版本）：

```bash
kuku prompts export ./my-prompts
kuku run --prompts-dir ./my-prompts "Summarize the project instructions"
```

- **模板组成与持久化**：`system.md` 定义通用行为，`agents/`、`blocks/`、`tools/`、`memory/` 提供可复用片段，`runtime/permission-mode.md` 等模板在权限模式变更时追加指引；Agent 重开时沿用已记录模板。[Prompt 装配与 MiniJinja 示例](../architecture/prompt-assembly.md)
- **缓存友好更新**：Agent 可调用 `list_models` 查看已配置模型而无需联系 Provider，更新列表不破坏既有 Prompt；新 Turn 追加 Skill 目录变更；常规 Memory 写入保留前缀，需立即生效的纠正以更新追加。[Memory](../how-it-works/memory.md)

## `discovery`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `auto_discover` | bool | `true` |
| `extra_user_paths` | string[] | `[]` |
| `extra_project_paths` | string[] | `[]` |

- **默认扫描**：自动在用户与项目隐藏目录及 `~/.config/` 直接子目录中查找 `agents/*.md`、`agent/*.md` 与 `skills/*/SKILL.md`（不限工具名称，如 `.my-editor/agents/` 可直接生效）；无效外部文件单独跳过。
- **关闭自动扫描**：设 `auto_discover = false` 后仍读取所选数据目录（默认 `~/.kuku/`）、`<workspace>/.kuku/` 下的 `agents/` 与 `skills/`，以及两项额外路径。额外路径须填资源目录的父目录，建议使用绝对路径以避免依赖服务工作目录。
- **同名优先级**（靠前胜出）：
  1. 项目 `.kuku/` → 用户所选数据目录。
  2. Prompt 目录中的 Agent 预设（含内置预设）。
  3. `extra_project_paths` → `extra_user_paths`（同列表靠后者胜出）。
  4. 自动发现的项目目录 → 用户目录（按路径排序后取最后匹配定义）。
- **边界规则**：[Package](#plugin) 有独立开关且优先于独立 Skill；内置 `kuku-docs` Skill 保留；`.my-editor/AGENTS.md` 等[项目指令](#prompt-文件与项目指令)仅在其目录内生效，发现其中预设不会将其扩散至整个项目。

## `handoff`

默认输入上限为 256,000 token；Session 可设定自身上限，Agent 可单独覆盖，但仍受所选模型已知容量限制。总窗口已知时，kuku 在窗口内为推理与回复预留空间。[上下文命令](cli.md#kuku-context)

| 字段 | 默认值 | 说明 |
|---|---|---|
| `enabled` | `true` | 启用自动压缩；关闭后仍可手动执行 `/compact`。 |
| `threshold` | `0.95` | 触发压缩的可用输入预算占比（`0.0` 至 `1.0`，含两端）。 |
| `keep_turns` | `2` | 切换模型路由或工作区需重建上下文时，最多保留的历史 Turn 数（整数，至少 `1`）。 |

仅当摘要腾出足够空间时才会采纳；若达阈值压缩失败但请求仍可容纳，kuku 会等待新增内容后再试。[Session 与压缩](../how-it-works/sessions.md)

## `logs`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `max_age_days` | 正整数 | `14` |
| `max_total_size_mb` | 正整数 | `512` |

运行日志始终开启；清理时先按天数，再按总大小。Session 日志（`events.jsonl`）独立存储。[Provider Trace 上限](environment-variables.md#provider-trace-日志)

## `plugin`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `enabled` | bool | 初始模板为 `true`，省略时为 `false` |

控制 `<data-dir>/packages/` 与 `<workspace>/.kuku/packages/` 下的[包内 Skill](package-format.md) 发现；普通 Skill 目录与 Agent 预设不受影响。

## `update`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `source` | string | `github` |
| `channel` | string | `stable` |
| `sources` | table | 空 |

记录[发布清单](update-manifest.md)的来源（`github` 或 `mirror`）、通道（`stable` 或 `alpha`）与自定义清单 URL。当前尚无内置 CLI 自更新命令，`[update]` 仅保存配置，不改变安装脚本行为；官方安装脚本通过命令行参数 `--source`（Unix）/ `-Source`（Windows）指定清单地址：

```toml
[update]
source = "mirror"
channel = "alpha"

[update.sources]
custom = "https://example.com/latest.json"
```

## 默认配置示例

[初始模板](../../../crates/kuku/assets/default-config.toml)包含可选配置与已注释的连接示例；启用时须一并取消 `default_model` 与连接字段的注释。

## 终端偏好

无论本地还是远程连接，TUI 均从客户端数据目录（`--data-dir` → `KUKU_HOME` → `~/.kuku`）读取 `tui.toml`；手动编辑后须重启 TUI。`tui.toml` 顶层及 `[theme]`、`[statusline]` 均严格拒绝未知字段（`deny_unknown_fields`），键名拼写错误会触发加载告警。执行相关配置仍归属 `config.toml`。

### 思考档位和语言

- **模型记忆**：在主 Agent 用 `/model` 选中模型后，重启或 `/new` 沿用；若连接或模型消失，TUI 警告并回退至配置的默认模型。用 `Alt+D` 设置共享默认会清除上次选择；切换 Subagent 或打开已有 Session 不影响新 Session 偏好。
- **存储结构**：`tui.toml` 按服务在 `[last_model]` 存储连接与模型，在 `[thinking.<service>.<connection>]` 与 `[service_tiers.<service>.<connection>]` 按精确模型 ID 存储主 Agent 的思考等级与服务档位（含 Fast），仅恢复仍受支持的选项。无法校验已存模型时保留草稿，需重试或改选模型后再发送或 `/save`；选 **Follow model default** 清除已存档位。CLI 与 SDK 忽略这些偏好。
- **作用域划分**：本地偏好按服务实际使用的配置文件分组——默认文件为 `local`，自定义路径与远程端点各自使用哈希标识。服务切换配置文件时请重开 TUI；其他窗口修改同一偏好时，再次保存前请先核对。
- **语言设置**：首次交互启动在模型配置前询问语言；`/language` 在当前窗口预览，按 `Enter` 保存。`auto` 跟随系统区域（简体中文区域用中文，其余回退英文），也可固定为 `zh-CN` 或 `en`。Agent 指令、回复、工具 ID、路径与日志保持原文。

### 主题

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

- **`base`**：`dark` 或 `light`（两套 Ink 调色板）。
- **`depth`**：字符串 `auto`、`rgb`、`256`、`16` 或 `mono`。`auto` 跟随终端[颜色信号](environment-variables.md#运行时变量)；RGB 直接应用 `#RRGGBB` 覆盖，256 色映射至相近色；基础 ANSI 与单色模式使用终端安全角色并保留焦点与状态标记。
- **可覆盖色名**：`background`、`text`、`muted`、`accent`、`input`、`agent_header`、`panel`、`sidebar`、`jobs`、`selection`、`border`、`turn`、`surface`、`success`、`warning`、`error`、`model`、`agent`、`activity`、`execution`、`thinking`、`usage`、`user`、`assistant`、`inline_code`、`emphasis`、`code_background`、`code`、`comment`、`keyword`、`string`、`literal`、`field`、`read`、`execute`、`edit`。省略 `theme.colors` 保持所选主题默认配色。

### 状态栏

- **默认与可选字段**：未设置 `tui.toml` 或 `statusline.fields` 时，内置顺序为 `model,agent,workspace,context,cache,tps,tokens_in,tokens_out,cost`。显式列出 `model` 在空间允许时显示路由；可选字段包括 `connection`（正常连接显示 local/remote）、`execution`、`input`（将输入反馈从编辑区移至状态栏）与 `permission_mode`（工作区权限模式）。[字段含义](cli.md#终端界面)
- **交互配置**：在 TUI 运行 `/statusline`，用 `Space` 开关、`←`/`→` 排序、`R` 预览默认、`Enter` 保存至 `tui.toml`（保存默认布局会移除 `statusline.fields`）。
- **隐藏与临时覆盖**：设 `fields = []` 隐藏状态栏；设置逗号分隔环境变量 `KUKU_TUI_STATUSLINE` 可做单次启动覆盖（`none` 隐藏，空值或无效值回退默认）。[环境变量](environment-variables.md)

包含全部支持字段的示例：

```toml
[statusline]
fields = [
  "model", "connection", "execution", "input", "agent", "workspace",
  "context", "tokens_in", "tokens_out", "cache", "cost", "tps", "permission_mode",
]
```

### 通知

运行 `/notifications` 用 `↑`/`↓` 选择、`Space` 开关、`Enter` 保存。`tui.toml` 的 `[notifications]` 包含 4 个布尔键（默认均为 `true`）：`question`、`permission`、`interrupted`、`completed`。

- TUI 对新事件发送 BEL（响铃、闪屏或静音由终端决定）；历史记录与重连回放保持静默。
- `completed` 提示音仅适用于主 Agent；Subagent 的提问、审批与中断各自遵循对应开关。
