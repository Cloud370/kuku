# 配置 kuku

在项目目录运行 `kuku` 即可通过[交互式配置](#交互式配置)完成上手。也可以按需直接跳转：[手动接入自定义 API](#provider-与凭据)、[在无头主机登录 ChatGPT 订阅](#在无头主机登录订阅)或[用 CLI 检查与测试已有连接](#常用配置命令)。

## 交互式配置

1. 用 `↑` / `↓` 选择界面语言，按 `Enter` 确认（后续可用 `/language` 随时修改）。
2. 选择**查找并测试模型**，再选已有连接、**新建自定义连接**或内置预设。预设顺序为：**ChatGPT 订阅**、**DeepSeek 官方**、**OpenRouter**、**OpenAI 官方**、**Claude**。使用 API 密钥时，核对地址、选择网络模式，然后粘贴密钥或填入环境变量名。
3. 选择精确的模型 ID；若拉取列表失败，可直接手动输入。填写自定义 API 根地址时，kuku 会自动探测该模型支持的协议；若弹出提示，按服务商接口选择 [API 类型](../reference/config.md#端点与代理)。
4. 查看**模型测试**结果。若 Agent 需要调用工具，运行**设置 → 测试工具**；若服务商要求走 Responses 协议才能调用工具，在**设置 → API 类型**切换到 **Responses** 后重测。
5. 选择**保存并继续**，发送一句短测试（例如 `请只回复 OK`），确认状态栏显示的模型正确。[快速开始](quickstart.md)

> **注意**：
> - **测试计费与限额**：API 密钥测试可能消耗余额。文本、思考档位与可选的图片测试单项上限均为 4,096 token、超时 30 秒。ChatGPT 订阅默认只读取账号模型列表，是否执行生成测试由你决定。
> - **跳过请求与快捷操作**：想直接看路径而不发网络请求，选**编辑配置文件**；配置过程中按 `Ctrl+P` 可打开当前构建版本的指南（网址会留在屏上，支持 `PgUp` / `PgDn` 滚动和 `Enter` 复制）；按 `Esc` 可暂缓配置，之后用 `Ctrl+L` 或 `/model` 随时返回。

## Provider 与凭据

在 kuku 里，**连接（connection）**代表一套 API 地址和凭据；同一个**模型 ID** 在不同连接下可以独立配置参数。

1. 将[单模型示例](../reference/config.md#最小配置)写入空的[配置文件](#配置文件位置)（已有初始模板时取消注释即可），或者[从 shell 直接生成](../guides/run-a-task.md#从-shell-配置)。
2. 替换 `your-model-id` 与 URL；如果修改连接名 `work`，两处同步替换。按服务商接口[选择协议](../reference/config.md#端点与代理)：API 根地址填 `base_url`，完整请求地址填 `endpoint_url`。使用原生 Anthropic Messages 时，需在[模型设置](../reference/config.md#模型设置)里补上 `max_output_tokens`。
3. 在启动服务的环境中设置 `MY_GATEWAY_KEY`，配置文件保持 `api_key = "$MY_GATEWAY_KEY"`。若在交互引导中直接粘贴密钥，kuku 会将它保存为 `credentials/` 下仅所有者可读的明文文件，并在配置中写入 `file:` 引用。[凭据存储位置](../reference/file-layout.md)
4. 如果网关要求[额外请求字段](../reference/config.md#请求头与请求体)，一并补齐后再前往[常用配置命令](#常用配置命令)做验证。

## 在无头主机登录订阅

在运行服务的主机上，进入首次引导或 `/model`，选择**预设 · ChatGPT 订阅**和网络模式；也可以直接在该主机终端运行 `kuku auth login chatgpt`。你可以指定账号别名，或接受 `chatgpt`、`chatgpt-2` 这类默认名称。需要重新登录时，在命令后传入已保存的连接名或别名。

1. 在浏览器中打开授权链接。在 TUI 里可按 `Ctrl+Y` 复制 URL，再放到另一台机器的浏览器里打开。
2. 浏览器与 kuku 同机时，授权完成后会自动回调。若跨机授权或 kuku 仍在等待，即便回调页面打不开，也请复制地址栏中的完整 URL，粘贴进 kuku 的隐藏输入框并按 `Enter`。若授权码被拒，请换用新生成的链接。
3. 保存连接并选择模型。在 shell 中可用 `kuku auth models chatgpt NAME` 查看该账号下的模型列表，再用已保存的连接名设置[默认模型](../reference/config.md#最小配置)。

> **注意**：添加或编辑模型时会自动刷新账号模型列表，可通过别名和脱敏邮箱（如有）核对身份。**设置 → 服务档位**会把列表未声明的速度档位标为待验证；**设置 → 测试模型**会消耗订阅额度，服务端返回的实际档位或错误见**模型测试**。[管理 ChatGPT 用量](https://chatgpt.com/settings/usage) · [登录与代理选项](../reference/cli.md#kuku-auth)

## 认证失败后的恢复

- **本地 API 密钥失效**：TUI 弹出**修复凭据**提示时，点击或按 `Tab` 聚焦并按 `Enter`，粘贴新密钥后确认**保存凭据并重启本地服务**。该操作只更新出错连接的 `api_key` 且不做在线测试；服务忙碌时等待空闲再重试重启。待 Session、Agent 与草稿恢复后，手动重发原输入。
- **远程服务或令牌认证**：直接在服务所在主机上修复凭据；若修改了环境变量，需在服务端主机重启服务。
- **订阅账号**：按上方流程[重新登录](#在无头主机登录订阅)。

## 配置文件位置

默认配置文件通常位于 `~/.kuku/config.toml`。[路径选择顺序](../reference/cli.md#kuku-config)

- `kuku config validate`：输出当前生效配置文件的绝对路径与校验错误。
- `kuku config show`：打印脱敏后的配置摘要。
- `kuku --config ./draft.toml config validate`：单独校验另一份文件，不影响运行中的服务。

## 常用配置命令

先离线校验配置与已注册模型（不向服务商发请求）：

```bash
kuku config validate
kuku config models
```

确认输出包含 `"status": "valid"` 且连接名、模型 ID 精确无误。首次运行任务前，`service.state` 显示为 `stopped` 属于正常状态。

再按需拉取远端模型列表并测试连通性（将 `work` 和 `your-model-id` 替换为实际值）：

```bash
kuku config models --discover --connection work
kuku config test --connection work --model your-model-id
kuku config test --connection work --model your-model-id --check tools
```

- 不确定模型 ID 时，先运行第一条命令从 `models[].id` 中选取，写入配置后再测试。
- 后两条命令会真实发起模型请求，可能消耗 API 余额或订阅额度，但不会改写配置文件。
- 判断通过与否以 `evidence.text_returned`（文本）和 `evidence.tool_round_trip`（工具）为 `true` 为准；仅看 `"status": "tested"` 只代表测试已执行。[图片与思考档位测试](../reference/cli.md#kuku-config)

### 常见排查速查

| 现象 | 排查方式 |
|---|---|
| 拉取模型列表失败，或接口返回 404 | 检查 URL 路径是否拼重（例如 `/responses/responses`）。列表接口地址不同时配置 `models_url`，或跳过发现直接注册已知模型 ID。[地址示例](../reference/config.md#端点与代理) |
| 服务商列出了模型，kuku 提示未注册 | 在同一连接下补充对应的[模型表](../reference/config.md#模型设置)。模型发现本身不会写入配置。 |
| 提示不支持所选思考档位或服务档位 | 运行 `kuku config models` 查看受支持的值，改选有效档位或删去该覆盖项。[自定义模型能力](../reference/config.md#模型能力profile-与路由) |
| ChatGPT 文本测试报错 `cannot enforce max_output_tokens` | 删除该模型下的 `max_output_tokens`。若必须限制输出长度，换用支持该参数的连接。 |
| 命令行测试通过，但 Agent 认证失败 | 本地测试读取当前 shell 的环境变量。核对服务进程的[环境变量](../reference/environment-variables.md#配置中的引用)，修改后等本地服务空闲执行 `kuku server restart`。 |
| 保存配置后未生效 | `pending_reload` 表示等待重载，稍等几秒再校验；`different_path` 表示路径不一致，用 `kuku server status` 核对。需要切换文件时，待服务空闲后执行 `kuku server restart --config PATH`。[配置何时生效](../reference/config.md#配置何时生效) |
| 已有 Agent 提示服务路由或模型能力变化 | 恢复原设置、明确切到另一组连接与模型，或用 `/new` 新建 Session。 |

## 选择模型

在 TUI 输入 `/model` 打开模型面板，输入关键词筛选后按 `Enter` 即可切换当前 Agent 模型（主 Agent 的选择会沿用到下次启动与 `/new`，Subagent 仅在自身生效）。

选中模型按 `Alt+D` 并确认可修改所有新 Session 的公共默认模型（已有 Session 保持原配置）。使用本地受管服务时，还可在面板中按 `Alt+A` / `Alt+E` 新增或编辑连接与模型（含**设置**与**模型能力 → 自定义服务档位**），或按 `Alt+X` 预览删除（删连接会清除其模型配置与内联密钥，独立密钥文件与订阅凭据仍保留在磁盘）。完整快捷键及思考/速度控制见[斜杠命令](../reference/cli.md#斜杠命令)与[终端偏好](../reference/config.md#终端偏好)。

> **注意**：如果其他终端窗口修改过配置文件，先重新打开 `/model` 核对当前状态再保存。

## 其他配置分区

- **项目指令**：通用规则写在仓库根目录的 `AGENTS.md`，子目录局部规则放在 `src/`、`docs/` 等目录下。详见[规则生效时机与模板自定义](../reference/config.md#prompt-文件与项目指令)。
- **Agent 与 Skill 发现**：通过[发现路径](../reference/config.md#discovery)指定本地预设与 Skill 目录；设置 `plugin.enabled = true` 启用[包内 Skill](../reference/config.md#plugin)，并用 `kuku skills list` 检查。Skill 改动会在新的一轮 Turn 中生效。
- **运行与偏好**：按需调整[上下文压缩](../reference/config.md#handoff)、[日志保留](../reference/config.md#logs)、[更新通道](../reference/config.md#update)和[终端偏好](../reference/config.md#终端偏好)。
