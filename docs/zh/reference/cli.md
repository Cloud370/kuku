# CLI

## 入口模式

- `kuku` 在交互终端打开全屏客户端（TUI）。
- `kuku acp` 让编辑器通过标准输入输出使用 kuku。
- `kuku run ...` 执行非交互任务，适用于脚本或无 TTY 环境。

TUI 和 `kuku run` 都通过 kuku 服务提交任务。本地客户端复用所选数据目录的受管服务。[运行服务](../guides/run-the-server.md)

直接运行 `kuku`，交互配置第一个连接和模型。无头配置可用 [`kuku config set --patch`](#kuku-config)。[配置 kuku](../start/configuration.md)

## 连接与工作区选项

| 选项 | 含义 |
|---|---|
| `-w`、`--workspace <path>` | 命令和文件工具的工作区。本地默认用解析后的当前目录；远程 Session 需指定服务端机器上的绝对路径。 |
| `--data-dir <path>` | 本地服务的数据目录（默认 `$KUKU_HOME` 或 `~/.kuku`）。搭配 `--remote` 时用于客户端本地存储目录。 |
| `--config <path>` | 指定本地配置文件。远程配置在服务端机器上管理。 |
| `--remote <url>` | 显式连接远程服务地址。 |
| `--token <token>` | 显式连接的服务访问令牌，也可通过 `KUKU_TOKEN` 设置。 |

使用 `kuku run` 时把选项放在提示词前面，其余参数会拼作提示词。

## 顶层命令

| 命令 | 用途 |
|---|---|
| `kuku run ...` | 提交文本或提示词文件并观察执行 |
| `kuku reply <session-id> <request-id>` | 回复持久问题或授权请求 |
| `kuku show <session-id>` | 查看 Session 的最终输出 |
| `kuku events <session-id>` | 查看持久 Session 事件 |
| `kuku list` | 列出 Session |
| `kuku pending ...` | 核对丢失回执的提交 |
| `kuku delete <session-id>` | 删除 Session |
| `kuku config ...` | 查看、验证或修改配置 |
| `kuku context ...` | 查询或调整 Session 或 Agent 的输入上限 |
| `kuku prompts ...` | 查看或导出 Prompt 资产 |
| `kuku agents ...` | 列出或查看 Agent 预设 |
| `kuku skills ...` | 列出或查看 Skill |
| `kuku acp [--read-only] [--allow-mcp]` | 通过本地标准输入输出[接入 ACP v1 客户端](acp.md) |
| `kuku server ...` | 显式启动 HTTP 服务 |
| `kuku server status` | 查看服务身份与当前活动 |
| `kuku server restart` | 空闲时重启受管本地服务 |

## `kuku auth`

| 命令 | 用途 |
|---|---|
| `kuku auth login chatgpt [名称]` | 添加账号或重新授权已保存的账号 |
| `kuku auth list` | 查看账号名称、脱敏邮箱和登录状态 |
| `kuku auth models chatgpt <名称>` | 列出该账号可用的模型 |
| `kuku auth proxy chatgpt <名称> (--proxy URL \| --proxy-from-env \| --no-proxy)` | 修改已保存账号的网络模式 |
| `kuku auth logout chatgpt <名称>` | 清除该账号的令牌并尝试远程撤销 |

`login` 需要交互式终端。等待授权时，kuku 会在 `127.0.0.1` 的临时端口接收回调。如果浏览器在另一台机器上，或者本机无法监听端口，请把完整的回调网址粘贴回终端并按 Enter。[无头登录流程](../start/configuration.md#在无头主机登录订阅)

执行 `login` 时省略网络选项，则已保存的账号沿用原设置，新账号跟随环境。代理需要认证时，传入 `--proxy-user` 和 `--proxy-password-env` 或 `--proxy-password-file` 之一。密码从引用的来源读取。

## 终端界面

启用 `ui-lab` 的开发构建支持 `kuku lab --record FILE`，在真实 TUI 中把观察到的 Session 数据录到新建的私有文件。使用 `kuku lab --replay FILE` 离线回放。日常查看真实会话直接打开 `kuku` 并使用 `/resume`。详见 [TUI 录制与回放](../contributing/testing-advanced.md#tui-录制与回放)。

### 发送、编辑与停止

| 操作 | 方式 |
|---|---|
| 立即发送 | 按 `Enter`。Agent 正在工作时，可能在当前 Turn 收到这条消息。 |
| 排队到下一轮 | 按 `Alt+Enter` 放进 **Pending inputs** 队列。 |
| 编辑自己排队中的消息 | 点击消息，或在输入框按 `Alt+↑` 选中最近一条，然后按 `E` 编辑。按 `Delete` 将所选消息移出队列。 |
| 打断当前 Turn | Agent 运行时按 `Esc`，已显示的内容会保留；成功清理后，已排队输入按原顺序继续，未提交的草稿不会发送。需要暂停队列时使用明确的 Stop 控件。 |

排队中的后台任务默认各占一行，选中后可查看更多内容。发给同一个 Agent、投递时机相同的消息可以一起送给模型，队列里仍能逐条选择。

在输入框使用终端的常规粘贴快捷键。终端转发 `Ctrl+V` 或 `Ctrl+Shift+V` 按键时，kuku 会读取本地剪贴板。接收到空的括号粘贴事件时，kuku 也会尝试读取图片。如果终端自行处理快捷键且只转发非空文本，可以用 `Ctrl+Alt+V` 直接触发剪贴板读取。图片在草稿中显示为有颜色的 `[Image #1]`。光标会一次跨过整个标记，在标记旁按退格键或 Delete 可以移除整张附件。文本仍可使用终端的常规粘贴快捷键。粘贴一个可读取的 PNG 或 JPEG 文件路径也会添加图片附件。在 WSL 中，kuku 会将 Windows 盘符路径解析到已挂载的磁盘。输入框上方会显示图片张数，以及是否使用 PNG 保留透明度。

按 `Enter` 后，草稿上方出现画质选择。默认高亮 **压缩**，三秒无操作就按默认发送。压缩模式用质量 85 的 JPEG，含透明像素的图片用 PNG。用 `Tab`、方向键或鼠标选择 **原图** 可以保留源尺寸和像素。操作面板会取消倒计时。按 `Enter` 确认发送，或按 `Esc` 保留草稿。每条消息最多四张，每张提交图片上限 1 MiB。

图片随草稿一起发送。当前模型无法接收图片时，kuku 会保留草稿，可以切换模型或移除附件后再发送。

### 回退与分支切换

从 **Messages → Conversation branches** 选择已结束的 Turn 或保存的分支。当前主线和已保存分支按时间排列，默认选中最新一轮，向上翻可加载更早记录。

选中已结束的 Turn 后按一次 `Enter`，直接切回该轮结束时的对话，保留回答和工具结果。切换会暂停当前执行，并保留草稿和排队输入。选中标有 **Saved** 的条目可切回先前分支。

默认保留当前工作区文件。往回切到当前主线的较早 Turn 时，可在列表里按 `Space` 预览可恢复文件与增删行数，再按 `Enter` 一并切换对话并恢复文件。[消息回退机制](../how-it-works/sessions.md#消息回退)

打开 **Messages** 并选中自己的消息。选 **Rewind before message** 可直接回退到该消息之前。选 **Edit message** 后，原文和附件会载入草稿，原消息卡保持可见。空闲且输入框为空时，也可双按 `Esc`，直接在正文用上下键选消息。滚轮或 Page Up / Page Down 滚动正文，`Enter` 载入草稿。按 `Esc` 恢复原草稿和阅读位置。发送新版时才从所选消息之前切分支，并提示到哪里找保存的原分支。

按 `Enter` 载入旧消息、选择 **Input history** 的搜索结果，或切换 Agent、Session 后恢复草稿（包括 `/previous`）时，请先松开按键再发送。终端只上报按键按下时，草稿会提示 **Tab then Enter to send**。按 `Tab` 或编辑草稿，再按 `Enter` 发送。如果在松开前取消，恢复的原草稿也受同样保护。

### 常用快捷键与控件

| 按键或控件 | 行为 |
|---|---|
| `Ctrl+C` | 在消息选择中返回。编辑时清空当前输入框。输入框为空时退出 TUI，服务端工作继续。 |
| `Shift+Enter` 或 `Ctrl+J` | 草稿中换行。 |
| `Esc` | 关闭弹窗或退出聚焦控件，不提交消息；输入框聚焦时打断正在运行的 Turn。关闭答复编辑器保留草稿；空闲且草稿为空时连按两次 `Esc` 在对话中定位旧消息。 |
| `Ctrl+P` | 按任务查看快捷键和用法帮助。用 ↑↓、PgUp/PgDn 或滚轮浏览，Esc 返回原草稿。 |
| 空草稿按 `/`，或 `Ctrl+P` 后按 `/` | 搜索斜杠命令和 Skill；选中 Skill 会填入可编辑的 `/skill:NAME` 前缀。 |
| `@` 或 `Tab` | 补全工作区相对路径。 |
| `Alt+←` / `Alt+→` | 按创建顺序循环切换 Agent。 |
| 暂停时按 `Enter` | 在空输入框或选中的队列上继续可恢复的会话。输入了新消息时，按正常流程发送。 |
| 输入框内按 `Alt+↑` | 选中排队输入。用 `E` 编辑自己的消息，或用 `Delete` 撤回。撤回 Agent 消息或委派任务需要确认。其他来源只读。 |
| 输入框内按 `Tab` | 没有菜单或补全时，查看待审批的操作或移到可用控件。按 `Enter` 执行选中的操作。 |
| `Shift+Tab` | 移到上一个控件。审批和问题同时出现时，在输入框按此键[回答问题](../guides/manage-sessions.md)。 |
| `Ctrl+T` | 切换当前模型支持的思考等级，下次安全请求时生效。TUI 按连接和模型记住主 Agent 的选择，重开或 `/new` 后沿用。旧会话和子 Agent 各自保留原设置。 |
| **Repair credentials** | 出现匹配的认证失败后显示，用于更新受管本地连接并明确重启其服务；远程连接显示服务端修复步骤。[认证失败后的恢复](../start/configuration.md#认证失败后的恢复) |
| **Messages**（窄屏 **Msg**） | 浏览当前 Agent 的用户、助手和工具条目并执行操作（`Full output` 打开保留输出或完整内联内容；多输出 JS 脚本可进一步选择单个动作）。按 `Esc` 返回上一层并保留选中项。 |
| `Ctrl+O` | 展开或收起工具预览、Agent 卡片和逐条时间。 |
| 在输出查看器中按 `S` | 给选中的保留输出命名（`NAME --replace` 覆盖已有名称）。 |
| 鼠标左键拖动 | 选中文字，松开即复制到剪贴板。 |
| 滚轮、`Page Up` / `Page Down` | 滚动对话。 |
| `Ctrl+End` | 跳回最新输出并恢复自动跟随，编辑草稿和有待发消息时也可使用。 |
| 编辑区 `↑` / `↓` | 在草稿的视觉行内移动。首行再按 ↑ 召回旧输入，向下翻过最新一条会恢复原草稿和光标。用 Page Up 或滚轮浏览对话。`Ctrl+↑` / `Ctrl+↓` 浏览已发送历史。队列聚焦时用普通方向键选择排队消息。 |
| `exit` 或 `quit` | 单行草稿只有这一个词且无附件时，发送会提示 **Exit kuku?**（`Enter` 退出，`Esc` 继续编辑）。 |

面板内用 `↑` / `↓` 选择，`Enter` 确认当前操作，`Esc` 返回上一步或关闭。`Tab` / `Shift+Tab` 在选项或控件间移动。操作、路径和服务档位补全使用 `Tab` 补全输入。工具审批内用 `Tab` / `Shift+Tab` 切换待审批请求。只读输出用方向键和 Page Up / Page Down 滚动。

输入框上方的接收方标题会随窗口宽度调整。点击标题选择 Agent，再点一次就能收起列表。点击**消息**可查看对话。回答问题或审批时，点击选项后再点确认按钮，也可以用方向键选择，按 `Enter` 提交。[审批一次操作](../how-it-works/permissions.md#审批一次操作)

### 输入历史

从操作菜单打开 **Input history**，或运行 `/input-history`。输入关键词搜索已发输入，按 `Enter` 把选中项填入草稿。输入框首行按 ↑ 召回最新一条，有草稿时可用 `Ctrl+↑` / `Ctrl+↓` 浏览。向下翻过最新一条或按 `Esc`，会恢复原草稿、光标和附件。

TUI 在客户端数据目录的 `input-history/` 保存已收到接收回执的输入，同一工作区、同一服务连接下跨 Session 共享。每个范围最多保留 128 条，总量限制为 16 MiB，超过限额时淘汰旧条目。文字和图片可以跨 Session 复用。命名输出引用归原 Session。召回的内容按发送后才会写入当前 Session。

### 斜杠命令

搜索时按顺序输入几个字母即可，不区分大小写。命令、服务档位、模型、Agent、会话、技能、路径、后台任务、工具结果、保存的值和输入历史都支持这种写法。完整匹配和前缀匹配优先。例如 `/uf` 能找到 `/ultrafast`，`/ih` 能找到 `/input-history`，`dsf` 能找到 `DeepSeek Flash`。按 `Tab` 补全选中的主命令名并保留参数，按 `Enter` 执行。`/reload` 保留给配置重载。

| 命令 | 别名 | 行为 |
|---|---|---|
| `/new` | `/new-session` | 打开空白草稿，旧 Session 仍可打开。 |
| `/resume` | `/sessions` | 查找并切换当前工作区的已有 Session。 |
| `/messages` | | 查看或编辑消息，也可浏览对话分支。 |
| `/input-history` | | 搜索并召回已发送的输入。 |
| `/compact` | `/compress`、`/summarize` | 空闲时压缩当前 Agent 的较早上下文（支持 `/compact retry` 与 `/compact undo`）。 |
| `/agents` | `/agent`、`/subagents` | 按标题、地址、模型或任务搜索，切换接收方或为当前 Agent 改名。新建 Agent 时可填写标题。 |
| `/previous` | | 返回本 Session 中上一个查看过的 Agent。 |
| `/rename` | | 编辑当前 Agent 的对话标题，地址不变。 |
| `/sidebar` | | 显示或隐藏[侧栏](#侧栏)。 |
| `/jobs` | `/job`、`/ps` | [浏览后台 Jobs](#后台-jobs)，也可用 `/jobs cancel <id>` 查看取消影响。 |
| `/language` | | **语言 / Language**。用 ↑/↓ 预览跟随系统、简体中文或 English，Enter 保存到本地，Esc 恢复原设置。 |
| `/model` | `/models` | 直接输入筛选，用 ↑/↓ 和 Enter 为当前 Agent 切换模型。主 Agent 的选择会用于下次启动和 `/new`。本地操作包括 `Alt+A` 新增、`Alt+E` 编辑、`Alt+D` 设为默认和 `Alt+X` [核对删除范围](../start/configuration.md#交互式配置)。 |
| `/service-tier [档位]` | `/speed`、`/tier`、`/fast`、`/ultra`、`/ultrafast`、`/ultrfast` | 在会话输入框上方选择当前 Agent 的服务档位。快捷命令选择 `fast` 或 `ultrafast`。主 Agent 按连接和模型记住档位，选择 **Follow model default** 清除偏好。输入可筛选已有档位，按 Tab 补全选中的档位。添加未知档位时可以选择是否探测。 |
| `/thinking` | `/think`、`/effort` | 选择等级与 `Ctrl+T` 作用相同。主 Agent 选择“使用默认值”会一并清除该模型的 TUI 偏好。可写本地路由上按 `D` + `Enter` 保存公共模型默认值，同时清除该路由的 TUI 偏好，已有 Agent 的显式设置不变。 |
| `/statusline` | `/status-line` | 预览、开关、排序并保存状态栏字段到 `tui.toml`。 |
| `/permissions [full\|ask\|read-only]` | `/perm`、`/permission` | 打开权限菜单或直接设定模式。 |
| `/memory` | | [查看 Memory](../guides/manage-memory.md)，编辑笔记或选择记忆模式。 |
| `/notifications` | `/notify`、`/sound` | 开关并保存终端声音设置。 |
| `/save` | `/save-value` | 发送前为粘贴内容或草稿命名保存。 |
| `/values` | `/value`、`/saved-values` | 浏览保存值，读取或附到草稿。 |
| `/server` | `/service` | 查看已连接的服务（`Ctrl+R` 重连）。 |
| `/restart` | `/restart-service` | 确认重启受管本地服务（有任务运行时会延后）。 |
| `/help` | `/hotkeys` | 查看键盘快捷键和用法帮助入口。 |
| `/quit` | `/exit`、`/q` | 输入完整命令或主动选中退出项，才会退出 TUI。只输入 `/qui` 时可按 Tab 补全。已接纳的任务会在服务端继续。 |

### 侧栏

宽屏时侧栏默认占窗口宽度的四分之一左右，拖动分隔线可调整分区大小。窄屏时点击 `≡` 或输入 `/sidebar`，即可在对话上方打开工作台。

点击 Agent 即可切换接收方，也可以用 `/agents` 打开列表，按 ↑/↓ 选择，按 `Enter` 切换。标题可以重复，注意核对地址。各 Agent 分别保留草稿和阅读位置。

侧栏显示当前 Agent 的上下文占用和缓存命中率。空间充足时还显示[有效 TPS 和平均 TTFT](#状态与用量)。[后台任务](#后台-jobs)按整个会话展示。

文件列表只显示本 Session 各 Agent 已加载历史中确认的写入、编辑和删除，包括 `run_js` 中的操作。点击一条变更即可查看当时记录的结果。加载较早的消息时，列表可能随之变化。

### 后台 Jobs

输入 `/jobs` 或在侧栏选择 Job，先看任务名、状态和最近输出。按 `Enter` 放大预览，可以看到长命令的更多内容。当前接收方和草稿保持不变。

| 操作 | 作用 |
|---|---|
| `A`、`/`、↑/↓ | 在本 Session 可见任务与当前 Agent 之间切换范围，筛选当前页，或选择任务。 |
| ←/→ | 切换列表页。 |
| 滚轮、`PgUp`、`PgDn`、`End` | 分页回看输出，按 End 恢复跟随最新内容。 |
| `Enter`、`Esc` | 放大或还原预览。在放大视图下也能按一次 Esc 返回对话。 |
| `G` | 主动切到任务所属的 Agent，再管理它的任务。 |
| `X` | 核对取消影响。默认保持运行，选中取消后按 Enter 确认。请查看实际终态和清理提示，已写入的文件会保留。 |
| `V` | 检查未确认清理的进程和文件后，决定是否恢复暂停的队列。 |
| `R`、`D` | 刷新，或按需查看可用的错误详情。 |

### 阅读对话

- **工具活动**：连续的工作区调用归在一组。概览显示读取和搜索次数、诊断及每项已记录的文件变更，有内容时附上简短预览。重复诊断只显示一次并附次数。选择组标题查看各项调用，也可以选择文件行原位展开。减号表示原文件中的行，加号表示新文件中的行。顶部的 **Messages** 可查看单次调用及其完整输出。脚本展开后依次显示 **Input**、**Actions** 和 **Output**。输入行显示 JavaScript 行数，选择后查看高亮源码。操作区显示调用记录和完成计数。对象输出先显示字段总数和最多三个字段的名称与值摘要。选择 **Input** 或 **Output** 即可在对应位置展开。
- **工具结果**：点击脚本下方的 **输入** 或 **输出** 展开、收起详情。命令结果显示命令、可选标题、状态、退出码及识别出的测试统计。展开命令后，选择 **View output** 打开这条命令保存的输出，`run_js` 内的命令也一样。选择 **Read saved output** 可打开这次读取记录的字节范围。展开文件行可查看写入内容或 diff。展开 `run_js` 结果可查看已完成的宿主操作、已知的失败原因和保留输出。压缩标题显示已记录的耗时及摘要前后的估算输入 token。
- **委派与队列** — **Pending inputs**、实时消息和重开后的历史都标明来源。例如，`Agent main · Message` 表示普通消息。委派任务和结果显示相同的请求 ID，结果还会标明终态。宿主输入、外部事件和 Job 反馈各有标识。选择委派卡的 **Open agent →** 可跟进接收方的工作。
- **流式与 Markdown**：边输出边排版（支持未闭合围栏、任务列表、嵌套引用/列表、行内 `<sup>`/`<sub>`/`<br>`、可点击 HTTP/HTTPS 链接以及默认渲染的 `md`/`markdown` 围栏）。浏览器打不开时，kuku 会显示链接地址，点击 **复制链接** 或按 Enter 即可复制。按住 Ctrl 点击链接也能直接查看和复制地址。打断流式输出时会在原 Turn 保留有界预览。
- **思考过程**：模型思考时在回复顶部显示已公开思考的开头。点击 **View thinking**（或在 **Messages** 里选 **Thinking**）可就地展开 5 行可滚动阅读区；工具调用前的思考也在 **Messages** 中查看。
- **跳转与统计**。阅读历史时，点击会话标题下方的导航行，跳到屏幕上第一轮的开头。在原处继续点击，每次往前跳一轮。点击输入框上方的轮次区域，跳到屏幕上最后一轮的末尾，继续点击则逐轮往后跳。跳转以屏幕上的显示顺序为准，包括迟到的回复。回到输入框会取消尚在加载的跳转。点击 **回到最新** 恢复跟随。每轮回复末尾汇总耗时、token、缓存命中率与工具次数。

### 状态与用量

底部状态栏默认显示生效模型、思考等级和已配置的服务档位，例如 `gpt-6.2-sol xhigh ultrafast`、连接提示、当前 Agent、工作区、上下文用量、缓存命中率、有效 TPS、累计输入和输出 token 以及请求费用。待生效的设置显示在 **Next model request**。

如果下一条消息的模型路由或生效服务档位与该 Agent 上一次请求不同，输入框上方会显示变化并提醒缓存可能无法复用。再按一次 Enter，按原先的时机发送。Esc 收起提示并保留草稿。

切换 Agent 时，输入区显示接收方的标题或地址。这里还会显示输入投递状态（`Draft`、`Awaiting receipt`、`Input queued`、`Input accepted`）、当前 Turn 耗时和 Agent 的执行状态。

- `Waiting for model`、`Thinking`、`Streaming reply`、`Writing tool arguments`、`Running tools`
- `Waiting for reviewer`（等待 `reviewer` 返回委派结果）、`Waiting for answer`（等待答复）、`Waiting for approval`（等待授权）、`Failed`（执行出错）
- `Offline`（连接异常）、`Updates unavailable`（实时流订阅失败），此时以 `Last seen` 标明上次观察状态

可用 `/statusline` 交互编辑字段（写入 `tui.toml`），或用 `KUKU_TUI_STATUSLINE` 做单次覆盖。[终端偏好](config.md#终端偏好)

| 字段 | 读数含义 |
|---|---|
| `Context` | 当前上下文中最近一次上报的输入 token 数。已知该次请求的输入上限时显示百分比。后续请求运行时保留读数，宽屏默认布局同时显示输入量和上限。 |
| `in`、`out` | 当前 Agent 历次请求的累计输入（含缓存）与输出 token。`≥` 表示仅部分请求上报了读数。 |
| `Cache hit …%` | 同时上报两项计数的请求中，累计缓存读取 token 占累计输入 token 的比例。`0%` 为实测零命中，无正输入读数时显示 `—`。 |
| `TPS` | 有效输出速度。把有计时和输出计数的请求放在一起，用总输出 token 除以这些请求的总耗时。耗时包含首 token 等待和网络传输。推理 token 按提供商的上报口径计入。 |
| `TTFT` | 从发出请求到收到第一段非空正文、推理文字、工具名或参数的平均等待时间。单纯的“思考中”信号不算输出。没有可观察输出的请求不计入平均值。 |
| 请求费用 | Session 请求费用合计，单位为美元。`~` 表示合计包含估算，`≥` 表示费用下界。 |

这两项时间统计只算当前 Agent 成功的模型请求，不含本地排队、重试等待、工具执行和压缩。服务端可能集中回传内容，所以这里显示的是客户端实际观测值。首次请求返回前，TTFT 显示 **待测**。历史里有请求结果却没有首段计时，显示 **未记录**。有了实测值，平均时间只计入有样本的请求，重新打开会话后仍可查看。

## `kuku run`

```text
kuku run [OPTIONS] <PROMPT...>
kuku run [OPTIONS] --prompt-file <PATH|->
```

| 选项 | 含义 |
|---|---|
| `--prompt-file <PATH\|->` | 读取完整的 UTF-8 提示词，用 `-` 从标准输入读取。只能选一种输入来源。 |
| `-s`、`--session <id>` | 继续已有 Session |
| `-c`、`--continue` | 继续最近的 Session |
| `--agent <address>` | 指定目标 Agent，默认 `main` |
| `--preset <name>` | 在新 Session 中按预设创建 Agent |
| `--connection <name>` 与 `--model <id>` | 按精确 ID 选择已配置模型，两个选项同时传入 |
| `--reasoning-effort <value>` | 覆盖选中模型的原生思考强度 |
| `--service-tier <value>` | 覆盖 Provider 原生服务档位 |
| `--max-output-tokens <n>` | 每次模型请求的输出 token 上限 |
| `--command-id <id>` | 为本次提交指定稳定 ID，以便原样重试 |
| `--json` | 向标准输出写入一个最终 JSON 结果 |
| `--stream-json` | 向标准输出写入逐行 JSON 事件，末行为最终结果 |
| `--raw` / `--verbose` | 选择纯文本输出或详细的可读输出 |
| `--show-thinking` | 观察运行时展示已回报的思考内容 |
| `--prompts-dir <path>` | 覆盖随附的 Prompt 资产 |
| `--no-agents` / `--no-skills` | 关闭委派工具或关闭 Skill 工具与加载 |

CLI 默认为 `main` 开启 [Agent 记忆写入](../how-it-works/memory.md)。从文件或标准输入读取的内容会按文本传入，包括其中的换行。若要[显式调用 Skill](../guides/use-skills.md#运行时使用-skill)，请使用位置参数传入提示词。

使用 `--stream-json` 时，在同一 Turn 内按 `conversation` 和 `tool_call_id` 关联 `tool_call` 与 `tool_result` 行。结果中的 `output` 对应[日志里的 `model_content`](tools.md#看懂工具结果)（若有）。工具特有的细节见 `structured`。

最终 JSON 对象包含 `type: "session"`、表示结果的 `status` 和 `event`，以及可用的 `session_id` 和 `agent`。运行完成后返回最终 `response`，运行失败时返回 `error`。已知的实际连接、模型和用量分别见 `connection`、`model` 和 `usage`。从 `questions[]` 和 `permission` 读取请求 ID。已完成的结果仍可能包含可选问题。诊断写往 stderr。参数无效时可能在生成 Session 结果前退出。

回执标识本次提交的输入。Agent 接纳输入后，即使另一客户端开启了后续 Turn，流式输出和最终结果也只来自接纳该输入的 Turn。[委派的工作](../how-it-works/sessions.md#委派的工作)还有结果未到时，进度回复不会结束本次运行。若委派任务需要你答复或授权，CLI 以状态码 `3` 退出。执行 `kuku reply` 时，将 `questions[i].agent` 或 `permission.conversation` 作为 `--agent` 的值。委派者收到结果后会自动继续。结果会在用量信息可用时返回该 Turn 的用量。排队中的输入被撤回或替换后，本次运行结束，返回 `status: "cancelled"` 和 `input_status: "withdrawn"`。

用已提交的 `--command-id` 重试时，返回原始 `receipt`、`replayed: true` 和已知的当前 `input_status`。用 `kuku show <SESSION_ID> --json` 查看 Agent 的当前状态。

| 退出码 | 结果状态 | 含义 |
|---|---|---|
| `0` | `completed` | 运行完成 |
| `0` | `acknowledged` | 已有持久提交回执 |
| `3` | `waiting` | Agent 等待答复或授权 |
| `1` | `failed` | 运行失败 |
| `130` | `cancelled` | 运行已取消 |
| `2` | | 命令行参数无效 |

[运行任务](../guides/run-a-task.md)

## `kuku reply`

```text
kuku reply <SESSION_ID> <REQUEST_ID> --allow
kuku reply <SESSION_ID> <REQUEST_ID> --deny
kuku reply <SESSION_ID> <REQUEST_ID> --answer "<text>"
```

答复持久授权请求或问题，并观察后续运行。要回复 `main` 之外的 Agent，请传 `--agent <address>`。首次用 `--allow` 或 `--deny` 答复时，CLI 输出一行 `permission_decision` JSON，包含 `request_id`、`conversation`、`tool`、`decision` 和 `source: "host"`。

结果标识接纳答案或恢复授权操作的 Turn。答复后台脚本的授权请求会返回对应 Job 的结果。Ctrl-C 针对本次答复的后续执行。用相同的 `--command-id <id>` 原样重试时，返回原回执及 `state` 中的当前 Agent 快照。

## `kuku show`

```text
kuku show <SESSION_ID> [--agent <name>] [--json]
```

打印所选 Agent（默认 `main`）最后保存的输出。传入 `--json` 时打印 Agent 快照。

## `kuku events`

```text
kuku events <SESSION_ID> [--agent <name>] [--kind <kind>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json]
kuku events --file <EVENTS_JSONL> [--agent <name>] [--kind <kind>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json]
```

查看持久 Session 事件。`--agent` 会列出该 Agent 各轮的审批请求与决定，即使原请求在另一页也能找到。`--json` 每行输出一条记录到 `stdout`，翻页参数输出到 `stderr`。`--file` 离线读取本地日志（对已封存历史与开放尾部透明）。[Session 事件](events.md)

## `kuku list`

```text
kuku list [-a | --all] [--json]
kuku list <SESSION_ID> [--json]
```

列出所选工作区的 Session，也可用 `--all` 查看所有工作区。传入 Session ID 可列出其中的 Agent。加上 `--json` 可查看包含标题、模型 ID 和任务摘录的 [Agent 摘要](server-api.md#快照历史与观察)。

## `kuku pending`

```text
kuku pending list
kuku pending resend <COMMAND_ID> [--session <id>]
kuku pending discard <COMMAND_ID> [--session <id>]
```

查看因超时或断连而丢失回执的提交。`list` 查询回执。提交仍未确认时，用 `resend` 原样重试，或用 `discard` 移除本地待确认记录。

## `kuku delete`

```text
kuku delete <SESSION_ID>
```

删除 Session，必要时先关闭。执行、清理或 Job 尚未结束时无法删除。

## `kuku config`

```text
kuku config show [--json]
kuku config models [--discover --connection NAME]
kuku config validate
kuku config test --connection NAME --model ID [--check text|image|tools] [--reasoning-effort LEVEL]
kuku config set <KEY> <VALUE>
kuku config set --patch <TOML>
```

这些命令按同一顺序选择本地配置：

1. `--config PATH` 指定的文件。
2. 该数据目录下正在运行的受管服务所用的配置文件。
3. 数据目录下的 `config.toml`。

`show` 将脱敏 TOML 写到 stdout，将路径写到 stderr。加 `--json` 可在 JSON 结果的 `config` 字段中读取 TOML。其他命令默认输出 JSON，包含 `path`、`status`、`diagnostics`（适用时带字段名）和 `service.state`。校验成功时状态为 `valid`，写入成功时为 `updated`。

`validate` 本地检查文件和模型设置，无需发出 Provider 请求。通过 `service.state` 判断本文件版本是否已加载（`loaded`）、有待重载（`pending_reload`）、指向不同路径（`different_path`）、服务已停止（`stopped`）或状态未知（`unknown`）。服务停止时也能运行配置命令。再次校验可核对已加载的版本。[配置 kuku](../start/configuration.md)

`models` 列出已配置的连接和模型，每项包含 `selection` 或 `error`。加上 `--discover --connection NAME` 后查询指定连接的模型列表，在 `models[].id` 中返回精确 ID。

`test` 对已注册的一组连接和精确模型 ID 执行与交互式设置相同的合成探针。`--check text`（默认）和 `--check image` 各发送一次模型请求。`--check tools` 最多发送两次：先请求合成工具调用，模型确实返回调用时再提交工具结果。这些请求可能产生 Provider 费用。`tested` 只表示探针返回了证据，不表示能力通过验证；请分别查看 `evidence.text_returned`、`evidence.image_match` 或 `evidence.tool_round_trip`。

文本探针使用已配置的推理设置，也可用 `--reasoning-effort LEVEL` 临时覆盖。探针使用自身的输出预算，不使用 Agent 的输出限制。运行 `kuku --config ./draft.toml config test --connection NAME --model ID` 可以试验草稿；该命令不写入配置，也不启动服务。

受管服务向 Agent 提供配置命令时，会给出 CLI 的绝对路径和要求的构建版本。过旧或报告不同构建版本的 CLI 会在执行命令前拒绝调用。这里核对的是报告的版本，不校验二进制完整性。找不到 CLI，或服务未提供受管 CLI 时，请在服务主机上使用已核实的 CLI，不要从 `PATH` 猜测。

`set KEY VALUE` 可修改一个标量。TOML 路径含带引号的模型 ID 时，请给整个路径加引号，例如 `kuku config set 'model.work."your-model-id".max_output_tokens' 8192`。要提交完整改动或创建缺失文件，用 `--patch` 将 TOML 文本作为一个参数传入。

可选的顶层 `delete` 数组指定应用补丁前要删除的 TOML 路径。例如，可同时删除一条模型注册并将默认值改为另一个已配置模型。

```toml
delete = ['model.work."your-model-id"']
default_model = { connection = "work", model = "another-model-id" }
```

用 `provider.NAME` 删除连接时，在同一补丁中一并删除或替换依赖它的模型注册。补丁合并嵌套表，并整体替换 `default_model`。命令校验完整结果后才写入。补丁无效或并发写入冲突时返回非零退出码和诊断。[最小配置](config.md#最小配置) · [从 shell 配置](../guides/run-a-task.md#从-shell-配置)

## `kuku context`

```bash
kuku context show --session SESSION --agent reviewer --json
kuku context set --session SESSION --limit 384k
kuku context set --session SESSION --agent reviewer --limit 512k
kuku context set --session SESSION --agent reviewer --limit auto
```

`show` 显示下一次新请求的设定值、已知路由容量和生效输入上限。省略 Agent 时查看主 Agent 或第一个 Agent。`set` 省略 Agent 时修改 Session 默认值，已经创建且没有单独设置的子 Agent 也会跟随。用 `auto` 恢复所选范围的默认行为。调整从下一次新请求生效，可用空间仍受当前路由约束。[配置与压缩](config.md#handoff)

如果任务需要同时保留更多材料，可以调高该 Agent 的上限。更大的请求可能更慢、更耗用量。日常工作可以靠自动压缩旧历史继续。

## `kuku prompts`

```text
kuku prompts
kuku prompts show [NAME]
kuku prompts export <dir>
```

查看或导出内置 Prompt 资产。

## `kuku agents` 与 `kuku skills`

```text
kuku agents list
kuku agents show <name>
kuku skills list
kuku skills show <name>
```

还没设置模型时，也可以列出和查看本地资源。两组命令都使用所选工作区、数据目录和[自动发现设置](config.md#discovery)。遇到同名资源，用 `show` 查看最终选中了哪个文件。

`agents list` 显示每个[预设](agent-format.md)的工具数量。`agents show` 列出具体工具名和指令。启用包发现后，`skills list` 会列出[包内的 Skill](package-format.md)。`skills show` 显示所选 Skill 的来源和指令。两个 `show` 命令都会在有元数据时一并显示。

## `kuku server`

```text
kuku server [--listen <addr:port>] [--password <secret>] [--max-concurrent-runs <n>]
kuku server status
kuku server restart [--config PATH]
```

- `kuku server` 需指定 `--password` 或 `KUKU_SERVER_PASSWORD`。
- `kuku server status` 返回 JSON 格式的服务状态（本地服务未运行时为 `{"state":"stopped"}`）。
- `kuku server restart` 忙碌时退出码为 `1` 并输出 `state: "deferred"`，重启成功输出 `state: "restarted"`。

[运行服务](../guides/run-the-server.md) · [HTTP 服务 API](server-api.md)
