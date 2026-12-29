# 配置（Config）

[配置并测试模型](../start/configuration.md) · [最小配置](#最小配置) · [自定义接口](#端点与代理) · [配置何时生效](#配置何时生效) · [终端偏好](#终端偏好)

## 配置文件位置

服务默认读取数据目录里的 `config.toml`。数据目录按 `--data-dir`、`KUKU_HOME`、`~/.kuku` 的顺序确定，也可以用 `--config PATH` 直接指定配置文件。运行 `kuku server status` 查看服务当前使用的路径。未显式指定文件时，本地[配置命令](cli.md#kuku-config)优先使用正在运行的受管服务的配置路径。连接远程服务时，请在服务所在的主机上改配置。

## 最小配置

```toml
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
```

选一个连接名（这里用 `work`），换上完整的模型 ID 和 API 地址，在服务进程的环境中设置 `MY_GATEWAY_KEY`。`default_model` 要写在第一个表头之前。它已经注册了这组连接和模型，因此可以省略 `[model]` 表。[环境变量引用](environment-variables.md#配置中的引用) · [验证连接](../start/configuration.md#常用配置命令)

## 顶层配置项

| 配置项 | 用途 |
|---|---|
| `default_model` | 新会话的默认模型，必填 `connection` 和 `model` |
| [`provider.<name>`](#providername) | 给连接命名，设置协议、地址和凭据 |
| [`model.<connection>."<model-id>"`](#模型设置) | 在指定连接上注册模型，设置它的默认参数 |
| [`discovery`](#discovery) | Agent 预设和 Skill 的查找目录 |
| [`handoff`](#handoff) | 自动压缩上下文，以及切换模型或工作区时保留的历史 |
| [`logs`](#logs) | 日志保留期限和大小 |
| [`plugin`](#plugin) | 是否查找用户和项目扩展包里的 Skill |
| [`update`](#update) | 发布源和更新通道 |

## 配置何时生效

服务大约每 3 秒检查一次配置文件。加载失败时继续使用上一次加载成功的配置。运行 `kuku config validate`，查看 `service.state`。`loaded` 表示文件版本一致。要确认凭据能用、接口能连通，还要[测试连接](../start/configuration.md#常用配置命令)。

| 改了什么 | 何时能看到变化 |
|---|---|
| `default_model` | 新会话使用新默认值。已有会话重开后仍沿用原来的默认值，在其中新建 Agent 且未指定模型时也一样。 |
| 某个 Agent 的模型、思考或服务档位 | 在该 Agent 下一次能安全切换设置时生效。已准备好的模型请求即使重试也沿用原设置。 |
| 文件里的连接和模型参数 | 每轮（Turn）开始时，kuku 从已加载的配置中查找选中的连接和模型。Agent 显式设置的参数优先。执行中主动切换模型时会重新查找。 |
| 会话或 Agent 的输入上限，同一接口和模型的容量 | 下次准备新请求时。[上下文限制](#handoff) |
| Skill 文件、Skill 查找路径或 `plugin.enabled` | 新的一轮对话。正在进行或中断后恢复的同一轮仍用[已记录的 Skill 目录](skill-format.md#运行时快照)。 |
| Agent 预设 | 用更新后的预设创建 Agent。已有 Agent 保留原来的指令和工具。预设搜索路径在服务打开会话时读取。只重连 TUI，服务可能仍在用已打开的会话。 |
| [项目指令](#prompt-文件与项目指令) | 下一轮复查根目录和近期使用的目录。其他目录等下次访问时更新。 |
| Prompt 模板或直接编辑的记忆文件 | 新建会话即可使用新内容。重新打开原来的 Agent 会复用它已记录的上下文。 |
| 服务进程的环境变量或配置文件路径 | 等本地受管服务空闲后重启。要切换文件，运行 `kuku server restart --config PATH`。[运行服务](../guides/run-the-server.md) |

嵌入 SDK 时由宿主提供配置。宿主可以通过 `SessionOptions::model_config_updates` 发布更新。[SDK 参考](sdk.md)

## 模型设置

给其他模型各加一个表，也可以用表设置默认模型的参数。含点、斜杠或其他 TOML 特殊字符的名称要加引号。同一模型 ID 在不同连接下可以有不同设置。

```toml
[model.work."your-model-id"]
context_window = 200000
max_output_tokens = 8192

[model.work."vendor/second.v1"]
purpose = "Review small changes"
max_output_tokens = 4096
```

| 字段 | 取值与作用 |
|---|---|
| `think` | `provider-default`（默认）、`off`、`low`、`medium` 或 `high`。有对应档位就采用（`off` 对应 `none`），否则由服务商决定。 |
| `reasoning_effort` | 接口原生的思考档位，优先于 `think`。不支持的值会在发送前报错。 |
| `service_tier` | 接口原生的服务档位，与思考档位分别设置。所选连接和模型必须支持该值。 |
| `context_window` | 正整数，模型总上下文窗口的 token 数。已知接口窗口更小时取较小值。 |
| `max_output_tokens` | 正整数，每次请求的输出上限。接口把推理 token 计入输出时，这部分也占用额度。 |
| `purpose` | 模型用途说明，在 `list_models` 等模型列表里显示。 |
| `output` | `text`（默认）或 `image`。内置文本适配器会拒绝图片输出。[图片输入](#模型能力profile-与路由)单独判断。 |
| `request` | 只对这组连接和模型生效的[请求头与请求体](#请求头与请求体)。 |

使用 API 密钥的 Chat Completions 和 Responses 可以省略 `max_output_tokens`，采用上游默认值。ChatGPT 订阅不接受显式输出上限。原生 Anthropic Messages 要求明确的数值，可以在模型上设置，也可由 Agent 或宿主提供。DeepSeek 和 OpenRouter 的 Messages 接口允许省略。宿主设定的上限和剩余上下文也会限制实际输出。

交互式设置保存模型时，如果还没选思考档位，优先选 `medium`。只有一个选项时就选它，顺序已知时选中间偏低的一档。如果档位无法排序，就采用服务商声明的有效默认值。信息不足时交给服务商决定。[终端偏好](#终端偏好)

### 更换默认模型时保留原模型

手动修改时，给原默认模型保留一个表，例如 `[model.work."your-model-id"]`，空表也可以。否则仍在用它的 Agent 可能需要换模型。通过 TUI 或 [CLI 补丁](cli.md#kuku-config)切换默认值时，只要原连接还在且没有明确删除原模型，kuku 会保留它。

如果 CLI 修改的是本地服务已加载的那一版文件，就能取得服务实际使用的原默认模型。即使当前终端缺少原来的模型变量或变量值不同，CLI 也会按服务里的完整 ID 补上原本只在 `default_model` 里出现的模型。

## `provider.<name>`

连接名可以自己定。例如，`[provider.work]` 和 `[provider.personal]` 可以使用同一协议，分别连接不同的地址或账号。选择模型时要明确指定连接名。

| 字段 | 取值与作用 |
|---|---|
| `format` | 必填的 [API 类型](#端点与代理)。可选 `openai-responses`、`openai-chat` 或 `anthropic`。 |
| `base_url` | API 根地址，kuku 会追加协议路径。没填 `endpoint_url` 时必填。 |
| `endpoint_url` | 完整请求地址，优先于 `base_url`。 |
| `models_url` | 可选的模型列表完整地址。 |
| `api_key` | `$NAME`、`file:<absolute-path>` 或明文密钥。与 `subscription` 二选一。 |
| `subscription` | 账号引用，包含 `channel` 和绝对路径 `credential_file`。[订阅登录](../start/configuration.md#在无头主机登录订阅) |
| `auth` | `bearer` 或 `x-api-key`，可覆盖协议默认的认证头。 |
| `proxy` | 查询模型、测试和实际请求使用的[网络设置](#端点与代理)。 |
| `profile` | `auto`（默认）、`openai`、`anthropic`、`deepseek`、`openrouter` 或 `compatible`。 |
| `reasoning_efforts`、`service_tiers` | 两个数组，列出连接支持的原生档位。在[模型设置](#模型设置)里选用。 |
| `model_capabilities` | 按完整模型 ID 保存的[能力声明和测试结果](#模型能力profile-与路由)。 |
| `routing` | OpenRouter 上游选择规则。 |
| `request` | 此连接额外发送的[请求头与请求体](#请求头与请求体)。 |
| `prompt_cache_scope` | 控制 [Responses 缓存键](#prompt-缓存与凭据)，取值为 `workspace`（默认）、`session` 或 `off`。 |
| `model_pricing` | 按完整模型 ID 设置[美元计价方式](#费率与费用估算)。 |
| `model_price_catalogs` | 交互式设置保存的 OpenRouter 报价。 |

### 端点与代理

假设 `base_url = "https://gateway.example/v1"`，对照服务商给的请求地址选择 `format`。

| `format` | 实际请求地址 | 默认认证方式 |
|---|---|---|
| `openai-responses` | `https://gateway.example/v1/responses` | Bearer |
| `openai-chat` | `https://gateway.example/v1/chat/completions` | Bearer |
| `anthropic` | `https://gateway.example/v1/messages` | `x-api-key` |

如果根地址没有以 `/v1` 结尾，Messages 会追加 `/v1/messages`。OpenRouter 的三种协议都默认使用 Bearer。URL 必须是完整的 HTTP 或 HTTPS 地址，不能带账号、密码或锚点。请求地址带查询参数或使用自定义路径时，填 `endpoint_url`。

下面是一份完整的网关配置。它使用 Chat Completions 协议和 `x-api-key` 认证，模型列表有自己的地址。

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

使用标准路径时，kuku 通常会把请求路径末尾的协议部分替换成 `/models`。需要指定其他地址时填 `models_url`。获取列表时会使用该连接的凭据和代理，省略 `X-Project` 这类额外的推理请求头。没有列表也可以直接注册已知的模型 ID。

交互式设置会用域名和非默认端口给自定义连接命名，重名时加后缀。只填域名时，可能有多个候选的模型列表路径。已有连接、预设和标准请求地址可以确定协议。新填的是 API 根地址时，设置界面会在选定模型后检测可用的协议，无法确定时请你选择。

`proxy.mode` 可选 `environment`（默认，跟随环境）、`direct`（直连）或 `explicit`（指定代理）。指定代理时必须填 `proxy.url`，支持 `http://`、`socks5://`（本地解析域名）和 `socks5h://`（在代理端解析域名）。需要认证时，填写 `proxy.auth.username`，再选填 `password_env`（不带 `$` 的变量名）或 `password_file`（绝对路径）之一。指定的代理连接失败时，请求会停止。

```toml
[provider.work.proxy]
mode = "explicit"
url = "socks5h://127.0.0.1:1080"
```

### 费率与费用估算

费率写在 `provider.<name>.model_pricing."<model-id>"` 下，以每百万 token 的美元数计，须为非负值。除 `usage-only` 外，服务商返回的实际费用优先。用量缺失或费率无法唯一确定时，费用可能显示为未知。

| `mode` | 计价依据 |
|---|---|
| `automatic`（默认） | 服务商回报，或与上游端点和服务档位唯一匹配的 OpenRouter 报价。重新运行设置可刷新报价。 |
| `configured` | 为直连的标准档位手动设置费率。 |
| `routed` | 用一条或多条 `routes` 按 `endpoint` 标签或 `service_tier` 设置费率。直连可省略 `endpoint`，标准档位可省略 `service_tier`。 |
| `usage-only` | 只统计 token，费用显示为未知。 |

费率字段有 `input`、`output`、`cache_read` 和 `cache_write`，缓存写入也可以分成 `cache_write_5m` 和 `cache_write_1h` 两档。以下数字仅作示例。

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

`format` 选择通信协议。`profile = "auto"` 会识别 OpenAI、Anthropic、DeepSeek 和 OpenRouter 的 API 域名，其他域名按 `compatible` 处理。自定义网关只需声明它实际支持的选项。例如，要让[最小配置](#最小配置)里的模型可选两档思考强度，可以加上以下两张表。

```toml
[provider.work.model_capabilities."your-model-id".manual]
reasoning_efforts = ["low", "high"]
reasoning_default = "low"

[model.work."your-model-id"]
reasoning_effort = "high"
```

表已存在时，把字段加进原表。声明可用档位后，在模型上设置 `reasoning_effort` 或 `service_tier` 就能选用。用 `kuku config models` 查看解析出的选项。

| `model_capabilities."<model-id>"` 下的字段 | 用途 |
|---|---|
| `discovered` | 设置时保存的模型目录信息。容量数据只适用于提供它的目录和模型接口。 |
| `manual` | 手动设置，刷新模型列表后保留。可填 `reasoning_efforts`、`reasoning_default`、`service_tiers`、`input_modalities`、`output_modalities` 和 `interfaces`。 |
| `manual.protocols.<protocol>` | 只对 `responses`、`chat_completions` 或 `anthropic_messages` 生效的声明，也能记录 `system_prompt_update` 等协议信息。 |
| `custom_service_tiers` | 额外的原生档位名，例如 `turbo = "unverified"`。测试回报的档位与请求一致时，设置界面可以把它标为 `confirmed`。 |
| `thinking_test`、`image_test_scope` | 设置时为特定接口和协议保存的测试结果。CLI 测试只返回结果，不写配置。 |

解析思考和服务档位列表时，优先用模型的手动声明，其次用连接级列表，再看自动发现的结果。手动声明和自动发现各自都优先用对应协议的值，再用模型通用值。

- **图片输入。** 手动声明的输入类型优先于成功的图片测试。如果 ChatGPT 账号的模型列表声明支持图片输入，kuku 就为该模型启用图片附件和 `view_image`。兼容 Responses 的服务可在设置中保存成功的图片测试结果，也可在 `[provider.work.model_capabilities."your-model-id".manual.protocols.responses]` 下写 `input_modalities = ["text", "image"]`。用户上传图片和[工具返回图片](tools.md)分别取决于适配器是否支持。
- **DeepSeek。** `think = "medium"` 映射为 `high`。该 Profile 默认没有声明服务档位。Messages 使用 `thinking.type`，不自动添加缓存标记。Responses 使用无状态请求。
- **OpenRouter。** `routing.order` 和 `routing.only` 填上游端点标签列表。`allow_fallbacks` 决定是否允许改用其他上游，`require_parameters` 默认为 `true`。`routing.max_price.prompt` 和 `routing.max_price.completion` 分别限制输入和输出的单价，单位为美元／百万 token。[上游选择规则](https://openrouter.ai/docs/guides/routing/provider-selection)

### 请求头与请求体

`request.headers` 填字符串形式的 HTTP 请求头。`request.body` 填 JSON 顶层字段，值可以是数组或表。推理请求按[内置预设](../../../crates/kuku/assets/request-presets.toml)、连接、模型的顺序应用这些字段。`kuku config test` 也会使用连接和模型两层自定义设置。

请求头名称不区分大小写。请求体按顶层字段整体替换。在任一层的 `request` 表里设置 `inherit = false`，可清空这一层继承的字段。下面的示例适用于已有的 OpenRouter 连接。`request.body.provider` 会整体替换 `routing`，只有指定模型会收到一小时的缓存设置。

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

| 完整的字符串值 | 实际发送的值 |
|---|---|
| `"$NAME"` | 请求头在准备请求时读取环境变量。请求体里的美元符号原样保留。 |
| `"{{session_id}}"` | 在同一会话、Agent 和连接下保持不变的标识。 |
| `"{{prompt_cache_key}}"` | 可用时填入 [Responses 缓存键](#prompt-缓存与凭据)。 |
| `"{{request_id}}"` | 每次 HTTP 尝试都生成新标识，只能用在请求头。 |

请求体的嵌套值也可以使用占位符。无法取得占位符对应的值时会省略该项。请求头引用的环境变量缺失时，请求会失败。

认证头、HTTP 传输控制字段、模型、消息、工具、流式传输、回放状态、思考档位、服务档位和输出上限由适配器管理。在 `request` 里覆盖这些字段会报错。ChatGPT 订阅还会拒绝 `metadata`、`temperature`、`prompt_cache_retention` 等请求体字段。[请求限制](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)

完整的 [Provider Trace 日志](environment-variables.md#provider-trace-日志)可能保留普通自定义字段。敏感请求头请引用环境变量，妥善保管日志。

### Prompt 缓存与凭据

正常对话和重开时，kuku 会复用该 Agent 的系统指令、工具定义、开场内容和已接纳的历史，把新消息和变化的引导信息加在末尾。切换模型、工作区或可用工具可能需要重建上下文。压缩也可能替换较早的历史。即使文本相同，换了服务档位或上游也可能无法命中缓存。

`prompt_cache_scope` 控制 Responses 的 `{{prompt_cache_key}}` 占位符。两种范围都计入连接、请求地址和模型。`workspace` 还计入规范化的工作区路径，`session` 还计入会话和 Agent 地址。`off` 会省略这个占位符对应的值。是否缓存、何时过期仍由服务商决定。

| 连接 | 推理请求的默认字段 |
|---|---|
| ChatGPT 订阅 | 稳定的 `session-id`，以及每次尝试都不同的 `X-Client-Request-Id`。需要 `prompt_cache_key` 或 `x-session-id` 时手动添加。 |
| 使用 API 密钥的 OpenAI Responses | 有可用缓存键时，kuku 默认发送 `prompt_cache_key`，GPT-5.6 及更新的模型 ID 除外。[OpenAI 缓存](https://developers.openai.com/api/docs/guides/prompt-caching) |
| OpenRouter | `session_id` 有助于保持上游稳定。ID 以 `anthropic/claude-` 开头的 Claude 模型（含 `~` 别名）还会收到 `ephemeral` 类型的 `cache_control`。[OpenRouter 缓存](https://openrouter.ai/docs/guides/best-practices/prompt-caching) |
| 原生 Anthropic Messages | 顶层 `cache_control = { type = "ephemeral" }`。[Anthropic 缓存](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) |

模型测试只有在显式配置时才会发送 `cache_control`。要核对一次实际请求，查看服务商返回的 `usage`。Responses 看 `input_tokens_details.cached_tokens`，Chat 看 `prompt_tokens_details.cached_tokens` 或 `prompt_cache_hit_tokens`，Messages 分别用 `cache_read_input_tokens` 和 `cache_creation_input_tokens` 表示读取和写入。字段缺失表示未知。前缀保持不变时也可能出现零命中。

`api_key` 填 `$NAME` 时只读该环境变量，填 `file:/absolute/path` 时只在请求时读取指定文件。`file:` 后填文件系统绝对路径。交互式设置保存的[凭据文件](file-layout.md)是仅所有者可读的明文。`kuku config show` 会遮盖直接写入的密钥，保留变量或文件引用。

订阅连接使用已保存的账号，无需填写 `api_key`。`channel = "chatgpt"` 要求使用 OpenAI 官方 Responses 和模型列表地址，并采用 Bearer 认证。登录和续期也沿用连接的网络设置。使用 SOCKS 代理时请填 `socks5h://`。浏览器使用自己的网络设置。[订阅登录](../start/configuration.md#在无头主机登录订阅)

## Prompt 文件与项目指令

通用约定写在工作区根目录的 `AGENTS.md`。只对部分文件生效的约定，写在对应子目录里。例如，Agent 打开 `src/auth/login.rs` 时，kuku 会沿途检查 `src/` 和 `src/auth/`。规则适用于所在目录及其子目录，冲突时以离目标文件最近的为准。你在对话中明确提出的要求优先于项目规则。

在同一目录里，kuku 依次读取 `AGENTS.md`、`CLAUDE.md`、`GEMINI.md`。内容相同的只保留一份，规则冲突时排在前面的文件优先。如果有可读且非空白的 `AGENTS.override.md`，这一层只用它。文件系统区分大小写时，请按这里的写法命名。kuku 按原文读取，不会继续加载 `@` 引用的文件。

第一次请求就会带上根目录规则。Agent 通过原生工具或 QuickJS 读取或修改文件后，新发现的规则随下一次请求送达。如果第一次操作就是写入，kuku 会提醒 Agent 按规则复核刚才的改动。必须强制执行的限制请放在权限策略里。搜索命中和 Shell 命令不会触发目录规则加载。

每轮开始时，kuku 会复查根目录、最近使用的最多四个目录及其上级目录。规则新增、修改或删除时会追加通知。其他目录等下次访问时再检查。参见[容量限制和压缩处理](../architecture/prompt-assembly.md#项目规则)。需要为某个角色单独设置指令、工具或初始模型时，用 [Agent 预设](agent-format.md)。

用 [`kuku prompts show project-policy`](cli.md#kuku-prompts) 查看工作区和平台信息的模板。目录规则和变更提示由 `runtime/project-instructions.md` 控制。要自定义模板，先导出到一个新目录，编辑后再新建会话。

```bash
kuku prompts export ./my-prompts
kuku run --prompts-dir ./my-prompts "概括这个项目的工作约定"
```

`--prompts-dir` 在创建会话时指定，目录需要能被服务读取。缺少的文件沿用内置版本。`system.md` 定义通用行为，`agents/`、`blocks/`、`tools/` 和 `memory/` 提供可组合的内容。权限模式变化时，kuku 会用 `runtime/permission-mode.md` 追加提示。重开后，Agent 沿用已经记录的模板。[Prompt 装配与 MiniJinja 示例](../architecture/prompt-assembly.md)

Agent 可以调用 `list_models` 查看已配置的模型，无需访问服务商。模型列表更新后，前面的 Prompt 保持不变。Skill 目录的变化会在新一轮对话中追加。日常写入记忆也会保留前缀，需要立即让 Agent 知道的纠正可以另行追加。[记忆机制](../how-it-works/memory.md)

## `discovery`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `auto_discover` | bool | `true` |
| `extra_user_paths` | string[] | `[]` |
| `extra_project_paths` | string[] | `[]` |

默认情况下，kuku 会在用户主目录和项目根目录的隐藏目录、`~/.config/` 的直接子目录里查找 `agents/*.md`、`agent/*.md` 和 `skills/*/SKILL.md`。工具叫什么都可以。例如，`.my-editor/agents/` 里格式兼容的预设可以直接用，无需复制。外部文件格式有误时只跳过该文件。

设为 `auto_discover = false` 可关闭这部分扫描。kuku 仍会读取所选数据目录（默认 `~/.kuku/`）和 `<workspace>/.kuku/` 下的 `agents/`、`skills/`，以及上表两项额外路径。额外路径填资源目录的上级目录。建议用绝对路径，避免受服务进程工作目录的影响。

同名时，按以下顺序优先选用排在前面的定义。

1. 项目里的 `.kuku/`，其次是用户所选的数据目录。
2. Prompt 目录中的 Agent 预设，包括内置预设。
3. 额外项目路径，其次是额外用户路径。同一列表里后写的优先。
4. 自动发现的项目目录，其次是用户目录。kuku 按路径排序目录和预设文件，取最后一个同名定义。

[包](#plugin)有独立开关，包内 Skill 优先于独立 Skill。内置的 `kuku-docs` 始终保留。`.my-editor/AGENTS.md` 这样的[项目指令](#prompt-文件与项目指令)只在对应目录及其子目录生效。发现其中的预设不会把局部规则应用到整个项目。

## `handoff`

默认输入上限为 256,000 个 token。会话可以设置自己的上限，Agent 也可以单独覆盖。实际可用容量仍受所选模型限制。总窗口已知时，kuku 会为推理和回复预留空间。[上下文命令](cli.md#kuku-context)

| 字段 | 默认值 | 含义 |
|---|---|---|
| `enabled` | `true` | 开启自动压缩。关闭后仍可以用 `/compact` 手动压缩。 |
| `threshold` | `0.95` | 已用输入占可用输入预算的比例达到该值时尝试压缩。取值为 `0.0` 到 `1.0`，含两端。 |
| `keep_turns` | `2` | 切换模型连接、模型或工作区需要重建上下文时，最多带入多少轮先前的对话。须为不小于 `1` 的整数。 |

摘要能腾出足够空间时，kuku 才会采用它。如果达到阈值后压缩失败，但请求仍能放下，kuku 会等内容增加后再试。[会话与压缩](../how-it-works/sessions.md)

## `logs`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `max_age_days` | 正整数 | `14` |
| `max_total_size_mb` | 正整数 | `512` |

运行日志始终开启，先按保留天数清理，再按总大小清理。会话日志（`events.jsonl`）单独保存，不受影响。[Provider Trace 上限](environment-variables.md#provider-trace-日志)

## `plugin`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `enabled` | bool | 初始模板中为 `true`，省略时为 `false` |

控制是否从 `<data-dir>/packages/` 和 `<workspace>/.kuku/packages/` 查找[包里的 Skill](package-format.md)。普通 Skill 目录与 Agent 预设不受影响。

## `update`

| 字段 | 类型 | 默认值 |
|---|---|---|
| `source` | string | `github` |
| `channel` | string | `stable` |
| `sources` | table | 空 |

[发布清单](update-manifest.md)设置包括来源（`github` 或 `mirror`）、通道（`stable` 或 `alpha`）以及自定义名称和对应的清单地址。

```toml
[update]
source = "mirror"
channel = "alpha"

[update.sources]
custom = "https://example.com/latest.json"
```

## 默认配置示例

[初始模板](../../../crates/kuku/assets/default-config.toml)里有可选设置和一组已注释的连接示例。手动配置时，请一起取消 `default_model` 和连接字段的注释。

## 终端偏好

连接本地或远程服务时，TUI 都从客户端数据目录（`--data-dir` → `KUKU_HOME` → `~/.kuku`）读取 `tui.toml`。手动编辑后重开 TUI 即可生效。执行配置仍在 `config.toml` 中。

### 思考档位和语言

在主 Agent 用 `/model` 选过模型后，重启 TUI 或执行 `/new` 会优先用它。连接或模型已删除时会提示并回到配置的默认模型。用 `Alt+D` 设定公共默认模型也会清除上次选择。子 Agent 的选择只对自己生效，打开已有会话也不会改变新会话的偏好。

`tui.toml` 的 `[last_model]` 按服务保存连接和模型。主 Agent 的思考等级、服务档位（含 Fast）分别保存在 `[thinking.<service>.<connection>]` 和 `[service_tiers.<service>.<connection>]`，按精确模型 ID 匹配，只恢复仍受支持的选项。如果无法核实上次选择的模型，TUI 会保留草稿。请重试或重选模型，再发送或执行 `/save`。选“跟随模型默认值”会清除对应档位。CLI 和 SDK 不读取这些偏好。

TUI 按本机服务实际使用的配置文件区分偏好。默认文件使用 `local`，自定义路径和远程地址各有独立的标识。重连时如果服务换了配置文件，请重新打开 TUI。如果其他窗口刚改过同一个选项，请核对后再保存。

首次交互启动先选语言，再配置模型。通过 `/language` 在当前窗口预览，按 Enter 保存。`auto` 跟随系统，简体中文区域显示中文，其他语言回退到英文。也可指定 `zh-CN` 或 `en`。Agent 指令、回复、工具 ID、路径和日志保持原文。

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

墨色主题的 `base` 可选 `dark`（深色）和 `light`（浅色）。`depth` 使用字符串，可选 `auto`、`rgb`、`256`、`16` 和 `mono`。自动模式会读取[终端颜色设置](environment-variables.md#运行时变量)。RGB 直接使用 `#RRGGBB`，256 色选择相近的颜色。基础 ANSI 和无色模式使用终端安全的样式，保留焦点和状态标记。

可覆盖的颜色有 `background`、`text`、`muted`、`accent`、`input`、`agent_header`、`panel`、`sidebar`、`jobs`、`selection`、`border`、`turn`、`surface`、`success`、`warning`、`error`、`model`、`agent`、`activity`、`execution`、`thinking`、`usage`、`user`、`assistant`、`inline_code`、`emphasis`、`code_background`、`code`、`comment`、`keyword`、`string`、`literal`、`field`、`read`、`execute`、`edit`。省略 `theme.colors` 即使用主题默认值。

### 状态栏

未设置 `tui.toml` 或 `statusline.fields` 时，默认顺序为 `model,agent,workspace,context,cache,tps,tokens_in,tokens_out,cost`。显式列出 `model` 可在空间允许时显示路由。可选字段 `connection` 也会在连接正常时显示本地或远程连接状态。其他可选字段有 `execution`、`input` 和 `permission_mode`，最后一项显示当前工作区的权限模式。

在 TUI 中运行 `/statusline` 可用 `Space` 开关、`←`/`→` 排序、`R` 预览默认并按 `Enter` 保存到 `tui.toml`（保存默认布局会移除 `statusline.fields`）。

下面的示例包含全部可用字段。

```toml
[statusline]
fields = [
  "model", "connection", "execution", "input", "agent", "workspace",
  "context", "tokens_in", "tokens_out", "cache", "cost", "tps", "permission_mode",
]
```

设 `fields = []` 可隐藏状态栏。加入 `input` 会把输入状态反馈从输入框移至状态栏。[字段含义](cli.md#终端界面)

设置 `KUKU_TUI_STATUSLINE` 为逗号分隔列表可做单次覆盖（`none` 隐藏，空值或无效值回退默认布局）。[环境变量](environment-variables.md)

### 通知

用 `/notifications` 打开声音设置。↑ 和 ↓ 选择，空格切换，Enter 保存。`tui.toml` 的 `[notifications]` 下有 `question`、`permission`、`interrupted` 和 `completed` 四个开关，默认都为 `true`。TUI 对新事件发送 BEL，由终端决定响铃、闪屏或静音。完成提示音只用于主 Agent。子 Agent 的提问、授权和中断仍分别遵循对应开关。历史记录和重连回放保持安静。
