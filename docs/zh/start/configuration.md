# 配置 kuku

在项目目录运行 `kuku`，就能[跟着终端提示选模型](#交互式配置)。也可以[手动接入自定义服务](#provider-与凭据)、[登录 ChatGPT 订阅](#在无头主机登录订阅)，或直接[测试已有连接](#常用配置命令)。

## 交互式配置

1. 用 ↑ 和 ↓ 选界面语言，按 Enter 确认。以后可以用 `/language` 更改。
2. 选择**查找并测试模型**，再选已有连接、**新建自定义连接**或预设。预设依次为 **ChatGPT 订阅**、**DeepSeek 官方**、**OpenRouter**、**OpenAI 官方**和 **Claude**。使用 API 密钥时，核对 API 地址，选择网络连接方式，然后粘贴密钥或填写环境变量名。
3. 选中模型的完整 ID。读不到模型列表时，可以自己输入 ID。新填的是 API 根地址时，kuku 会检测模型支持的协议。如果出现 [API 类型选项](../reference/config.md#端点与代理)，按服务商提供的接口选择。
4. 查看**模型测试**结果。需要 Agent 调用工具时，试一下**设置 → 测试工具**。如果服务要求用 Responses 才能调用工具，在**设置 → API 类型**中切换到 **Responses**，再测一次。
5. 选择**保存并继续**。发送一句 `请只回复 OK`，看看状态栏显示的模型是否正确。[运行第一个任务](quickstart.md)

用 API 密钥测试可能计费。设置时会测试文本、思考档位，也可以测试图片。每项测试限时 30 秒，输出上限为 4,096 个 token。ChatGPT 订阅默认只读取账号的模型列表，是否测试生成由你决定。

想自己编辑而不发送请求，选**编辑配置文件**查看路径。在选择配置方式时按 `Ctrl+P` 可打开当前版本的指南。网址也会留在界面上，可用 PgUp/PgDn 查看，或按 Enter 复制。按 Esc 可稍后再配，用 `Ctrl+L` 或 `/model` 返回设置。

## Provider 与凭据

一个**连接**对应一套 API 地址和凭据。同一个**模型 ID** 在不同连接上可以分别设置参数。

1. 把[单模型示例](../reference/config.md#最小配置)粘贴到空的[配置文件](#配置文件位置)里。如果已有初始模板，取消顶部示例的注释即可。也可以[从命令行创建文件](../guides/run-a-task.md#从-shell-配置)。
2. 将 `your-model-id` 和 URL 换成实际值。要改连接名 `work`，两处一起改。按服务商的接口[选择协议](../reference/config.md#端点与代理)。API 根地址填 `base_url`，完整请求地址填 `endpoint_url`。使用原生 Anthropic Messages 时，记得在[模型设置](../reference/config.md#模型设置)里加上 `max_output_tokens`。
3. 在启动服务的环境中设置 `MY_GATEWAY_KEY`，文件里写 `api_key = "$MY_GATEWAY_KEY"`。如果在设置界面直接粘贴密钥，kuku 会把它存成 `credentials/` 下仅所有者可读的明文文件，配置里只写 `file:` 引用。[凭据存储位置](../reference/file-layout.md)
4. 如果网关要求[额外的请求字段](../reference/config.md#请求头与请求体)，先补上，再[检查配置并测试模型](#常用配置命令)。

### 在无头主机登录订阅

在运行服务的主机上，进入首次设置或 `/model`，选择**预设 · ChatGPT 订阅**和网络连接方式。也可在那台主机的终端运行 `kuku auth login chatgpt`。可以给账号取别名，也可沿用 `chatgpt`、`chatgpt-2` 这样的自动命名。重新登录时，在命令后加上保存过的连接名或账号别名。

1. 在浏览器中打开授权链接。也可以在 TUI 中按 `Ctrl+Y` 复制网址，到另一台机器上打开。
2. 浏览器和 kuku 在同一台机器时，授权后 kuku 会自动接收回调。如果用了另一台机器，或 kuku 仍在等待，请复制授权后地址栏中的完整网址，即使页面打不开也照样复制。粘贴回 kuku 并按 Enter，输入内容不会回显。授权码被拒绝时，使用新显示的链接。
3. 保存连接，选择模型。在命令行可用 `kuku auth models chatgpt NAME` 查看该账号的模型，再用已保存的连接名设置[默认模型](../reference/config.md#最小配置)。

添加或编辑模型时会刷新账号的模型列表，可以通过账号别名和脱敏邮箱（如有）核对身份。**设置 → 服务档位**会把列表里没有声明的档位标为待验证。**设置 → 测试模型**会消耗订阅额度，服务端回报的档位或错误见**模型测试**。[管理 ChatGPT 用量](https://chatgpt.com/settings/usage) · [登录和代理选项](../reference/cli.md#kuku-auth)

### 认证失败后的恢复

API 密钥认证失败后，如果 TUI 提示可以**修复凭据**，点击或按 `Tab` 选中该项，再按 `Enter`，粘贴新密钥，确认**保存凭据并重启本地服务**。只会更新出错连接的 `api_key`，保存时不做在线验证。服务忙时，等空闲后再重启。会话、Agent 和草稿恢复后，手动重发原来的输入。

远程服务或使用令牌认证的服务需要在服务所在主机上修复凭据。改了环境变量还要在那台机器上重启服务。订阅账号可以[重新登录](#在无头主机登录订阅)。

## 配置文件位置

`kuku config validate` 会显示配置文件的绝对路径和错误信息。`kuku config show` 会输出脱敏后的配置摘要。默认文件通常是 `~/.kuku/config.toml`。用 `kuku --config ./draft.toml config validate` 可以单独检查另一份文件，当前服务仍使用原文件。[路径选择顺序](../reference/cli.md#kuku-config)

## 常用配置命令

先在本机检查配置，以下两条命令不会联系模型服务商。

```bash
kuku config validate
kuku config models
```

检查是否返回 `"status": "valid"`，并核对连接名和完整模型 ID。`service.state` 显示本地受管服务的加载状态。首次运行前显示 `stopped` 属于正常情况。

把下面的 `work` 和 `your-model-id` 换成已保存的连接名和模型 ID。不知道模型 ID 时，先用第一条命令查看 `models[].id`，选一个加入配置后再测试。后两条命令会发送模型请求，可能消耗 API 余额或订阅额度。

```bash
kuku config models --discover --connection work
kuku config test --connection work --model your-model-id
kuku config test --connection work --model your-model-id --check tools
```

文本测试看 `evidence.text_returned`，工具测试看 `evidence.tool_round_trip`，值为 `true` 才表示对应测试通过。`"status": "tested"` 只表示拿到了测试结果。这几条命令都不会改写配置。[图片和思考档位测试](../reference/cli.md#kuku-config)

| 遇到的问题 | 怎么查 |
|---|---|
| 读不到模型列表，或接口返回 404 | 检查路径是否重复，例如 `/responses/responses`。列表地址不同就填 `models_url`，已知模型 ID 也可直接写入配置。[地址示例](../reference/config.md#端点与代理) |
| 服务商列出了模型，kuku 却说模型未注册 | 在同一连接下加上[模型表](../reference/config.md#模型设置)。查列表不会自动保存模型。 |
| 提示不支持所选思考或服务档位 | 用 `kuku config models` 查可选值。选择支持的档位，或删掉该项设置。[自定义模型能力](../reference/config.md#模型能力profile-与路由) |
| ChatGPT 文本测试提示 `cannot enforce max_output_tokens` | 删除该模型设置里的 `max_output_tokens`。如果必须限制输出，请换用支持该设置的连接。 |
| 命令行测试通过，Agent 却认证失败 | 本地测试读取当前终端的环境。核对服务进程的[环境变量](../reference/environment-variables.md#配置中的引用)。如果改过，等本地服务空闲后运行 `kuku server restart`。 |
| 保存后没看到变化 | `pending_reload` 表示还没加载，等几秒再验证。`different_path` 表示路径不同，用 `kuku server status` 核对。要切换文件，等空闲后运行 `kuku server restart --config PATH`。[配置何时生效](../reference/config.md#配置何时生效) |
| 已有 Agent 提示服务地址、协议或模型能力发生变化 | 恢复原来的设置，明确换用另一组连接和模型，或用 `/new` 新建会话。 |

## 选择模型

打开 `/model`，输入关键词筛选，按 Enter 切换当前 Agent 的模型。在主 Agent 上选的模型会用于下次启动和 `/new`。在子 Agent 里切换只影响它自己。要改公共默认模型，选中模型后按 `Alt+D` 并确认。重开已有会话仍沿用原来的设置。[终端偏好](../reference/config.md#终端偏好)

使用本地受管服务时，按 `Alt+A` 添加连接或模型，按 `Alt+E` 编辑。可在**设置**里调整思考档位、输出上限、模型能力和价格。要编辑自己添加的服务档位，进入**模型能力 → 自定义服务档位**。[思考和速度快捷键](../reference/cli.md#斜杠命令)

按 `Alt+X` 可以查看只删模型或删除整个连接会影响哪些条目。若涉及受保护的默认模型，先更换默认值。选中**确认删除**再按 Enter。删除连接会一并删除模型设置和直接写在配置中的密钥，单独存放的密钥文件和订阅凭据会保留。如果其他窗口改过配置，请重新打开 `/model` 核对后再保存。

## 其他配置分区

- 通用约定写在根目录的 `AGENTS.md`，局部规则可以放在 `src/` 或 `docs/` 等子目录里。参见[规则何时更新、如何自定义模板](../reference/config.md#prompt-文件与项目指令)。
- 用[发现路径](../reference/config.md#discovery)指定本地 Agent 预设和 Skill 目录。设置 `plugin.enabled = true` 可以启用[包里的 Skill](../reference/config.md#plugin)，用 `kuku skills list` 检查。Skill 改动会在新的一轮对话中生效。
- 还可以调整[上下文压缩](../reference/config.md#handoff)、[日志保留](../reference/config.md#logs)、[更新通道](../reference/config.md#update)和[终端偏好](../reference/config.md#终端偏好)。
