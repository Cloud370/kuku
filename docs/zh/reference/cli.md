# CLI

[连接与工作区选项](#连接与工作区选项) · [终端界面](#终端界面) · [斜杠命令](#斜杠命令) · [`kuku run`](#kuku-run) · [`kuku config`](#kuku-config) · [`kuku server`](#kuku-server)

## 入口模式

- `kuku`：打开全屏终端界面（TUI）。
- `kuku acp`：由编辑器通过 stdio 启动 kuku。
- `kuku run ...`：运行非交互任务，适用于脚本或无头终端。

TUI 与 `kuku run` 均通过 kuku 服务执行；本地客户端按数据目录共享同一受管服务。[运行服务](../guides/run-the-server.md)

首次配置连接与模型可直接运行 `kuku` 交互完成；无头环境使用 [`kuku config set --patch`](#kuku-config)。[配置指南](../start/configuration.md)

## 连接与工作区选项

| 选项 | 说明 |
|---|---|
| `-w`、`--workspace <path>` | 文件与命令工具的工作区。本地默认取解析后的当前目录；远程 Session 须传入服务端主机上的绝对路径。 |
| `--data-dir <path>` | 本地服务的数据目录（默认 `$KUKU_HOME` 或 `~/.kuku`）。搭配 `--remote` 时指定客户端本地存储目录。 |
| `--config <path>` | 本地配置文件路径。远程配置在服务端主机上管理。 |
| `--remote <url>` | 显式连接远程服务 URL。 |
| `--token <token>` | `--remote` 使用的 Bearer Token（也可通过 `KUKU_TOKEN` 设置）。 |

使用 `kuku run` 时，所有选项须放在提示词之前，其余参数全部作为提示词。

## 顶层命令

| 命令 | 用途 |
|---|---|
| `kuku run ...` | 提交文本或提示词文件并观察执行 |
| `kuku reply <session-id> <request-id>` | 回复持久问题或授权请求 |
| `kuku show <session-id>` | 查看 Session 最终输出 |
| `kuku events <session-id>` | 查看持久 Session 事件 |
| `kuku list` | 列出 Session |
| `kuku pending ...` | 核对丢失回执的提交 |
| `kuku delete <session-id>` | 删除 Session |
| `kuku config ...` | 查看、校验或修改配置 |
| `kuku context ...` | 查看或调整 Session / Agent 输入上限 |
| `kuku auth ...` | 在服务主机上登录并管理模型订阅 |
| `kuku prompts ...` | 查看或导出 Prompt 资产 |
| `kuku agents ...` | 列出或查看 Agent 预设 |
| `kuku skills ...` | 列出或查看 Skill |
| `kuku acp [--read-only] [--allow-mcp]` | 通过本地 stdio [服务 ACP v1 和 v2 客户端](acp.md) |
| `kuku server ...` | 显式运行 HTTP 服务 |
| `kuku server status` | 查看服务身份与当前活动 |
| `kuku server restart` | 空闲时重启本地受管服务 |

## `kuku auth`

| 命令 | 用途 |
|---|---|
| `kuku auth login chatgpt [name]` | 添加账号或重新授权已保存账号 |
| `kuku auth list` | 显示账号名、脱敏邮箱与登录状态 |
| `kuku auth models chatgpt <name>` | 列出该账号可用模型 |
| `kuku auth proxy chatgpt <name> (--proxy URL \| --proxy-from-env \| --no-proxy)` | 修改已保存账号的网络模式 |
| `kuku auth logout chatgpt <name>` | 清除该账号令牌并尝试远程撤销 |

- **交互式回调**：`login` 需要交互式终端，等待授权时监听 `127.0.0.1` 临时端口接收回调；若浏览器在另一台主机或端口不可用，将完整回调 URL 粘贴回终端并按 `Enter`。[无头登录](../start/configuration.md#在无头主机登录订阅)
- **网络与代理认证**：未传网络参数时，已保存账号沿用原设置，新账号跟随环境。代理需要认证时，传入 `--proxy-user` 并搭配 `--proxy-password-env` 或 `--proxy-password-file` 之一，密码从所引来源读取。

## 终端界面

启用 `ui-lab` 的开发构建支持 `kuku lab --record FILE`（打开真实 TUI 并将观察到的 Session 数据录至新建私有文件）与 `kuku lab --replay FILE`（离线回放）。常规实时 Session 请直接运行 `kuku` 并使用 `/resume`。详见 [TUI 录制与回放](../contributing/testing-advanced.md#tui-录制与回放)。

### 发送、编辑与停止

| 操作 | 方式 |
|---|---|
| 立即发送 | 按 `Enter`。Agent 运行中时，可能在当前 Turn 接纳该消息。 |
| 排队至下一 Turn | 按 `Alt+Enter` 放入 **Pending inputs**。 |
| 编辑排队消息 | 点击该消息，或在输入框按 `Alt+↑` 选中后按 `E`；按 `Delete` 移除选中消息。 |
| 打断当前 Turn | Agent 运行时按 `Esc`。已显示输出保留；清理成功后，已排队输入按序继续，未发草稿不提交。需暂停队列时使用显式 Stop 控件。 |

- **排队显示与合并**：每个排队 Job 未选中时仅占一行。同 Agent、同投递时机的就绪消息可共享一次模型请求，但在队列中仍各自独立可选。
- **粘贴图片**：使用终端常规粘贴快捷键。终端转发 `Ctrl+V` / `Ctrl+Shift+V` 或空括号粘贴事件时，kuku 读取本地剪贴板；若终端仅转发非空文本，可用 `Ctrl+Alt+V` 直接触发剪贴板读取。粘贴单个可读 PNG/JPEG 文件路径亦可附加（WSL 下自动将 Windows 盘符解析至挂载盘）。
- **附件标记**：图片在草稿中显示为高亮 `[Image #1]`，光标一步跨过；紧邻按 `Backspace` 或 `Delete` 删除整张附件。文本粘贴继续使用终端常规快捷键。输入框上方提示图片数量及 PNG 是否保留透明度。
- **画质确认与限额**：按 `Enter` 在草稿上方确认画质。默认高亮 **Compressed**，3 秒无操作自动发送（JPEG 质量 85；含透明像素用 PNG）。用 `Tab`、方向键或点击改选 **Original** 可保留原始尺寸与像素；交互操作会取消倒计时。按 `Enter` 发送，`Esc` 继续编辑。每条消息最多 4 张图片，单张提交上限 1 MiB。
- **不支持图片时**：图片留在草稿直到发送；若当前模型不接受图片，kuku 保留草稿以便切换模型或移除附件。

### 回退与分支切换

- **浏览分支**：打开 **Messages → Conversation branches** 查看已结束 Turn 与已保存分支（按时间排序，默认选中最新 Turn，向上滚动加载更早记录）。
- **切换节点**：高亮已结束 Turn 按 `Enter`，切至该 Turn 末尾（保留回复与工具结果）；必要时暂停当前执行，保留草稿与排队输入。选择 **Saved** 条目可返回先前分支。
- **恢复工作区文件**：默认不修改工作区文件。向当前分支更早 Turn 回退时，在列表按 `Space` 预览可恢复文件与行级 diff，按 `Enter` 同步切换对话并应用文件改动。[消息回退机制](../how-it-works/sessions.md#消息回退)
- **回退与编辑旧消息**：在 **Messages** 中选中自己的消息，选 **Rewind before message** 直接回退至其之前；选 **Edit message** 将文本与附件载入草稿（原消息卡保持可见）。空闲且输入框为空时，连按两次 `Esc` 可直接在正文选择：`↑`/`↓` 选卡，滚轮或 `Page Up`/`Page Down` 滚动，`Enter` 载入草稿，`Esc` 恢复原草稿与阅读位置。发送编辑时才在所选消息前开启新分支，并提示已保存分支的位置。
- **防误发保护**：若 `Enter` 刚用于载入旧消息、选取 **Input history** 结果，或切换 Agent/Session（含 `/previous`）后恢复草稿，须先松开 `Enter` 再发送。仅上报按键按下的终端会提示 **Tab then Enter to send**（按 `Tab` 或编辑草稿后再按 `Enter`）；松开前取消同样保护原草稿。

### 常用快捷键与控件

| 按键 / 控件 | 行为 |
|---|---|
| `Ctrl+C` | 退出消息选择；文本区内清空当前草稿；空输入框时退出 TUI，服务端活跃任务继续运行。 |
| `Shift+Enter` 或 `Ctrl+J` | 在草稿中换行。 |
| `Esc` | 关闭浮层或离开聚焦控件（不提交）；聚焦输入框时打断运行中的 Turn。关闭回复编辑器保留草稿。空闲且空输入框时连按两次 `Esc` 定位历史用户消息。 |
| `Ctrl+P` | 按任务浏览快捷键与 kuku 帮助；`↑`/`↓`、`PgUp`/`PgDn` 或滚轮滚动，`Esc` 返回草稿。 |
| `/`（空草稿）或 `Ctrl+P` 后按 `/` | 在输入框上方搜索斜杠命令与 Skill；选中 Skill 插入可编辑的 `/skill:NAME` 前缀。 |
| `@` 或 `Tab` | 向草稿补全工作区相对文件路径。 |
| `Alt+←` / `Alt+→` | 按创建顺序循环切换 Agent。 |
| 暂停时按 `Enter` | 在空输入框或选中队列上继续可恢复 Session；有新文本时按常规流程发送。 |
| 输入框内 `Alt+↑` | 聚焦排队输入：`E` 编辑自己的消息，`Delete` 撤回；撤回 Agent 消息或委派任务需确认，其他来源只读。 |
| 输入框内 `Tab` | 无菜单或补全激活时，查看待审批请求或移至可用控件；`Enter` 触发聚焦控件。 |
| `Shift+Tab` | 反向切换控件。审批与问题同时待处理时，在输入框按此键[回答问题](../guides/manage-sessions.md)。 |
| `Ctrl+L` | 打开模型选择器（等同 `/model`）。 |
| `Ctrl+T` | 在下一个安全请求边界循环切换支持的思考等级。TUI 按连接与模型记住主 Agent 的选择（重启与 `/new` 沿用）；已有 Session 与 Subagent 保留各自设置。 |
| **Repair credentials** | 出现匹配的认证失败后显示，用于更新失败的本地受管连接并显式重启其服务（远程连接展示服务端修复步骤）。[认证失败后的恢复](../start/configuration.md#认证失败后的恢复) |
| **Messages**（窄屏：**Msg**） | 查看当前 Agent 的用户、助手与工具条目并选择操作（`Full output` 打开保留输出或完整内联内容；多输出 JS 脚本可单选动作）。`Esc` 返回上一面板与选中项。 |
| `Ctrl+O` | 展开或折叠工具预览、Agent 卡片与逐条时间戳。 |
| `S`（输出查看器内） | 为选中的保留输出命名（`NAME --replace` 覆盖已有名称）。 |
| 鼠标拖动 | 划选文本，松开即复制至剪贴板。 |
| 滚轮、`Page Up` / `Page Down` | 滚动对话记录。 |
| `Ctrl+End` | 跳回最新输出并恢复自动跟随（编辑草稿或存在排队输入时同样有效）。 |
| 输入框内 `↑` / `↓` | 在自动换行的草稿内移动；首行按 `↑` 召回已发输入，向下越过最新条恢复原草稿与光标。滚动正文用 `Page Up` 或滚轮；`Ctrl+↑` / `Ctrl+↓` 浏览已发历史；队列聚焦时普通方向键选择排队消息。 |
| `exit` 或 `quit` | 无附件提交纯小写 `exit` 或 `quit` 时打开 **Exit kuku?**（`Enter` 退出，`Esc` 继续编辑）。 |

- **面板与补全**：面板内 `↑`/`↓` 移动，`Enter` 执行，`Esc` 返回或关闭，`Tab`/`Shift+Tab` 切换选项或控件。操作、路径与服务档位用 `Tab` 补全；工具审批用 `Tab`/`Shift+Tab` 切换待审请求；只读输出用方向键与翻页键滚动。
- **鼠标操作**：点击接收方切换 Agent，再点关闭列表不切换；标题占用执行状态旁的可用空间。点击 **Messages** 查看对话；问题或审批点击选项再点确认按钮，或用方向键 + `Enter`。[审批一次操作](../how-it-works/permissions.md#审批一次操作)

### 输入历史

- **搜索与召回**：从操作菜单打开 **Input history** 或执行 `/input-history`，输入关键词搜索后按 `Enter` 载入草稿。输入框首行按 `↑` 召回最新输入；有草稿时用 `Ctrl+↑`/`Ctrl+↓` 浏览，越过最新条目或按 `Esc` 恢复原草稿、光标与附件。
- **存储与配额**：TUI 将已收到回执的输入存于客户端数据目录 `input-history/`，同工作区、同服务连接下跨 Session 共享。每作用域最多保留 128 条且总计不超过 16 MiB，超限淘汰旧条目。文本与图片可跨 Session 复用；已保存输出引用归属原 Session。该本地列表独立于 Session 日志，仅在发送草稿时写入 Session。

### 斜杠命令

按顺序输入若干字母即可过滤（不区分大小写），适用于命令、服务档位、模型、Agent、Session、Skill、路径、Job、工具结果、保存值与输入历史。精确匹配与前缀排在最前（如 `/uf` → `/ultrafast`，`/ih` → `/input-history`，`dsf` → `DeepSeek Flash`）。按 `Tab` 补全选中命令并保留参数，`Enter` 执行。`/reload` 保留用于配置重载。

| 命令 | 别名 | 行为 |
|---|---|---|
| `/new` | `/new-session` | 打开空白草稿（旧 Session 仍可访问）。 |
| `/resume` | `/sessions` | 浏览并切换当前工作区的已有 Session。 |
| `/messages` | | 查看或编辑消息，浏览对话分支。 |
| `/input-history` | | 搜索并召回已发送输入。 |
| `/compact` | `/compress`、`/summarize` | 空闲时压缩所选 Agent 的较早上下文（支持 `/compact retry`、`/compact undo`）。 |
| `/agents` | `/agent`、`/subagents` | 按标题、地址、模型或任务搜索；切换接收方、新建 Agent（可选标题）或重命名当前 Agent。 |
| `/previous` | | 返回本 Session 上次查看的 Agent。 |
| `/rename` | | 编辑当前 Agent 的对话标题（地址不变）。 |
| `/sidebar` | | 显示或隐藏[侧栏](#侧栏)。 |
| `/jobs` | `/job`、`/ps` | [浏览后台 Jobs](#后台-jobs)，或用 `/jobs cancel <id>` 查看取消影响。 |
| `/language` | `/语言` | **语言 / Language**。`↑`/`↓` 预览 System、简体中文或 English，`Enter` 本地保存，`Esc` 恢复原选。 |
| `/model` | `/models` | 输入过滤，`↑`/`↓` 与 `Enter` 切换当前 Agent 模型（快捷键 `Ctrl+L`；主 Agent 选择沿用至重启与 `/new`）。本地操作：`Alt+A` 新增、`Alt+E` 编辑、`Alt+D` 设为默认、`Alt+X` [复核移除](../start/configuration.md#交互式配置)。 |
| `/service-tier [tier]` | `/speed`、`/tier` | 在输入框上方选择当前 Agent 的服务档位（主 Agent 按连接与模型记忆，选 **Follow model default** 清除）。支持输入过滤与 `Tab` 补全；未知档位可添加并可选短探测。 |
| `/fast` | | 无参快捷命令：切换为 `fast` 服务档位。 |
| `/ultrafast` | `/ultra`、`/ultrfast` | 无参快捷命令：切换为 `ultrafast` 服务档位。 |
| `/thinking` | `/think`、`/effort` | 选择思考等级（同 `Ctrl+T`）。主 Agent 选 **Use default** 同时清除其 TUI 偏好；可写本地路由上按 `D` + `Enter` 保存共享模型默认值并清除该路由的 TUI 偏好。已有 Agent 的显式设置不受影响。 |
| `/statusline` | `/status-line` | 预览、开关、排序并保存状态栏字段到 `tui.toml`。 |
| `/permissions [full\|ask\|read-only]` | `/perm`、`/permission` | 打开权限选择器或直接应用模式。 |
| `/memory` | | [查看 Memory](../guides/manage-memory.md)、编辑笔记或选择 Memory 模式。 |
| `/notifications` | `/notify`、`/sound` | 开关并保存终端提示音。 |
| `/save` | `/save-value` | 发送前命名保存粘贴文本或当前草稿。 |
| `/values` | `/value`、`/saved-values` | 浏览保存值，查看或附加到草稿。 |
| `/server` | `/service` | 查看已连接服务（`Ctrl+R` 重连）。 |
| `/restart` | `/restart-service` | 确认重启本地受管服务（忙碌时延后）。 |
| `/help` | `/hotkeys` | 查看快捷键与 kuku 提问帮助。 |
| `/quit` | `/exit`、`/q` | 退出 TUI。须输入完整命令或显式选中退出项（如 `/qui` 可按 `Tab` 补全）。已接纳任务在服务端继续。 |

> 未在菜单列出但可直接输入的快捷命令：`/rewind`（别名 `/backtrack`，回退消息）与 `/tree`（别名 `/jump`，跳转对话分支）。

### 侧栏

- **布局与开关**：宽屏默认占窗口约四分之一宽度，拖动分隔线可调整；窄屏点击 `≡` 或运行 `/sidebar` 在对话上方打开。
- **切换 Agent**：点击 Agent 切换接收方，或用 `/agents` + `↑`/`↓` + `Enter`；标题可重复，注意核对地址。各 Agent 独立保留草稿与阅读位置。
- **指标与 Job**：显示所选 Agent 的上下文占用与缓存命中率，空间充足时显示[有效 TPS 与平均 TTFT](#状态与用量)。[后台 Jobs](#后台-jobs) 归属整个 Session。
- **文件变更列表**：涵盖本 Session 各 Agent 已加载历史中已确认的写入、编辑与删除（含 `run_js` 操作）；点击变更可查看记录结果。加载更早消息时列表可能变化。

### 后台 Jobs

运行 `/jobs` 或在侧栏选择 Job。预览优先显示任务名、状态与最新输出；按 `Enter` 展开预览以查看长命令更多内容。当前接收方与草稿不受影响。

| 按键 / 控件 | 操作 |
|---|---|
| `A`、`/`、`↑`/`↓` | 在本 Session 可见 Job 与当前 Agent 间切换范围、过滤当前页或选择 Job。 |
| `←`/`→` | 切换列表页。 |
| 滚轮、`PgUp`、`PgDn`、`End` | 分页查看有界输出；`End` 跟随最新输出。 |
| `Enter`、`Esc` | 展开或还原预览；展开视图中按 `Esc` 仍直接返回对话。 |
| `G` | 显式切至其他 Job 的所属 Agent 后再管理。 |
| `X` | 复核取消操作（默认高亮保持运行，选取消并按 `Enter` 确认）；注意查看终态与清理警告，已写入文件保留在磁盘。 |
| `V` | 核查未完成清理后，确认是否恢复暂停的队列。 |
| `R`、`D` | 刷新列表，或查看可用的失败详情。 |

### 阅读对话

- **工具活动**：连续的工作区调用归为一组，摘要显示读写搜索次数、诊断信息及已记录的文件变更预览；重复诊断合并显示并计次。选中组标题可审查每次调用，选中文件行可原地展开（`-` 为旧文件行，`+` 为新文件行）；顶部 **Messages** 保留单次调用与完整输出。展开脚本依次显示 **Input**（JS 行数，选中查看高亮源码）、**Actions**（完成计数与调用的操作）与 **Output**（对象输出显示字段数及最多 3 个字段名与值摘要），选中 **Input** 或 **Output** 可原地展开。
- **工具结果**：点击脚本下的 **Input** / **Output** 展开或折叠详情。命令结果显示命令、可选标题、状态、退出码与解析出的测试统计；展开后选 **View output** 打开保存输出（`run_js` 内命令同理）。选 **Read saved output** 打开本次读取记录的字节范围；展开文件行查看保存内容或 diff；展开 `run_js` 结果查看已完成的宿主操作、失败原因及保存输出链接。压缩标题显示耗时及摘要前后的估算输入 token。
- **委派与队列**：**Pending inputs**、实时消息与重开历史均标注来源（如 `Agent main · Message` 表示普通消息）。委派任务与结果共享请求 ID，结果附带终态；宿主输入、外部事件与 Job 反馈各有独立标签。点击委派卡的 **Open agent →** 跟进接收方。
- **流式与 Markdown**：增量渲染 Markdown（支持未闭合围栏、任务列表、嵌套引用/列表、行内 `<sup>`/`<sub>`/`<br>`、可点击 HTTP/HTTPS 链接与渲染的 `md`/`markdown` 代码块）。浏览器打开失败时显示链接，点 **Copy link** 或按 `Enter` 复制；Ctrl-点击链接直接查看选项而不启动浏览器。打断流式输出时在该 Turn 保留有界预览。
- **思考过程**：模型思考时在回复上方显示已公开文本开头。点击 **View thinking**（或在 **Messages** 中选 **Thinking**）打开 5 行可滚动内联阅读器；工具调用前的思考在 **Messages** 中查看。
- **跳转与统计**：翻看历史时，点击 Session 标题正下方跳至首条可见 Turn 开头，继续点击逐轮向前；输入框上方的 Turn 区域同理向更新的 Turn 末尾跳转。跳转按屏幕顺序进行（含迟到回复），返回输入框会取消仍在加载的跳转；点击 **Jump to latest** 恢复自动跟随。每条回复末尾标注耗时、token、缓存命中率与工具调用次数。

### 状态与用量

- **状态栏与待生效设置**：默认底部状态栏展示活跃模型、思考等级与服务档位（如 `gpt-6.2-sol xhigh ultrafast`）、连接提示及用量指标，待生效设置显示在 **Next model request** 下。默认字段顺序、`/statusline` 交互配置及 `KUKU_TUI_STATUSLINE` 临时覆盖语法见[终端偏好](config.md#终端偏好)。
- **缓存失效提醒**：若下条消息的模型路由或生效服务档位与该 Agent 上次请求不同，输入框上方会提示变化并警告缓存前缀可能未命中；再按 `Enter` 按原发送时机发出，`Esc` 关闭提示并保留草稿。
- **输入框状态**：切换 Agent 时按标题或地址显示接收方，同时展示投递状态（`Draft`、`Awaiting receipt`、`Input queued`、`Input accepted`）、当前 Turn 耗时与执行状态：
  - `Waiting for model`、`Thinking`、`Streaming reply`、`Writing tool arguments`、`Running tools`
  - `Waiting for reviewer`（等待 `reviewer` 委派结果）、`Waiting for answer`、`Waiting for approval`、`Failed`（执行错误）
  - `Offline`（连接中断）、`Updates unavailable`（实时流失败），附 `Last seen` 标明上次观测状态

| 指标 | 说明 |
|---|---|
| `Context` | 当前上下文最近一次上报的输入 token 数；已知该次请求输入上限时附百分比。下次请求运行期间保持可见；宽屏默认布局同时显示当前量与上限。 |
| `in`、`out` | 当前 Agent 历次请求的累计输入（含缓存）与输出 token。`≥` 表示仅部分请求上报了用量。 |
| `Cache hit …%` | 同时上报两项的请求中，累计缓存读取 token 占累计输入 token 的比例。`0%` 为实测零命中，`—` 表示尚无正实测输入。 |
| `TPS` | 有效输出速度：同一批已完成请求的总上报输出 token 除以总请求时间（含首 token 等待、网络耗时及 Provider 计入输出的推理 token）。 |
| `TTFT` | 从发出请求到 kuku 收到首个非空正文、推理文本、工具名或参数的平均等待时间。仅收到忙碌信号不计入；无可见输出的请求不产生样本。 |
| 请求费用 | Session 请求费用合计（美元）。`~` 表示含估算值，`≥` 表示下界。 |

两项耗时仅统计所选 Agent 成功的模型尝试，排除本地排队、重试延迟、工具执行与压缩；因 Provider 可能缓冲输出，读数为客户端观测值。TTFT 首次出结果前显示 **Pending**，历史无首输出计时时显示 **Not recorded**；有样本后平均值仅计实测请求，且重开 Session 后保留。

## `kuku run`

```text
kuku run [OPTIONS] <PROMPT...>
kuku run [OPTIONS] --prompt-file <PATH|->
```

| 选项 | 说明 |
|---|---|
| `--prompt-file <PATH\|->` | 从文件读取完整 UTF-8 提示词，`-` 表示从 stdin 读取；只能提供一种提示词来源。 |
| `-s`、`--session <id>` | 继续已有 Session。 |
| `-c`、`--continue` | 继续最近一次 Session。 |
| `--agent <address>` | 指定目标 Agent（默认 `main`）。 |
| `--preset <name>` | 在新 Session 中按预设创建 Agent。 |
| `--connection <name>` 与 `--model <id>` | 按精确 ID 选择已配置组合，两项须同时传入。 |
| `--reasoning-effort <value>` | 覆盖所选模型的原生推理强度。 |
| `--service-tier <value>` | 覆盖 Provider 原生服务档位。 |
| `--max-output-tokens <n>` | 限制单次模型请求的输出 token 上限。 |
| `--command-id <id>` | 为本次提交提供稳定 ID，用于精确重试。 |
| `--json` | 向 stdout 输出单个最终 JSON 结果。 |
| `--stream-json` | 向 stdout 以 JSON Lines 输出实时事件及最终结果。 |
| `--raw` / `--verbose` | 选择纯文本或详细人类可读输出。 |
| `--show-thinking` | 观察执行时包含已回报的思考内容。 |
| `--prompts-dir <path>` | 覆盖内置 Prompt 资产。 |
| `--no-agents` / `--no-skills` | 禁用委派工具，或禁用 Skill 工具与加载。 |

- **默认行为与输入**：CLI 默认为 `main` 启用 [Agent Memory 写入](../how-it-works/memory.md)。文件与 stdin 提示词按纯文本传入（保留换行）；显式[调用 Skill](../guides/use-skills.md#运行时使用-skill) 须使用位置参数。
- **`--stream-json` 关联**：在同一 Turn 内按 `conversation` 与 `tool_call_id` 匹配 `tool_call` 与 `tool_result`。结果 `output` 在可用时携带[日志的 `model_content`](tools.md#看懂工具结果)，工具特有详情位于 `structured`。
- **最终 JSON 结构**：包含 `type: "session"`、`status`、`event` 及可用时的 `session_id`、`agent`。成功含 `response`，失败含 `error`；可用路由与用量见 `connection`、`model`、`usage`。请求 ID 从 `questions[]` 与 `permission` 读取（完成结果仍可能附带可选问题）。诊断输出至 stderr；参数错误可能在产生 Session 结果前退出。
- **Turn 隔离与委派**：回执标识本次提交输入；Agent 接纳后，即使其他客户端发起后续 Turn，流式输出与最终结果仍归属该 Turn。[委派工作](../how-it-works/sessions.md#委派的工作)未完成时，进度回复不会结束本次运行；若委派任务需用户输入，CLI 以退出码 `3` 退出，运行 `kuku reply` 时将 `questions[i].agent` 或 `permission.conversation` 传给 `--agent`，结果到达后原 Agent 自动恢复。排队中的输入被撤回或替换时，运行结束并返回 `status: "cancelled"`、`input_status: "withdrawn"`。
- **幂等重试**：使用已提交的 `--command-id` 重试时，返回原 `receipt`、`replayed: true` 及已知时的当前 `input_status`。查看当前状态请用 `kuku show <SESSION_ID> --json`。

| 退出码 | 结果状态 | 说明 |
|---|---|---|
| `0` | `completed` | 运行完成。 |
| `0` | `acknowledged` | 提交已有持久回执。 |
| `3` | `waiting` | Agent 等待回答或授权。 |
| `1` | `failed` | 运行失败。 |
| `130` | `cancelled` | 运行已取消。 |
| `2` | | 命令行参数无效。 |

[运行任务](../guides/run-a-task.md)

## `kuku reply`

```text
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --allow
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --deny
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --answer "<text>"
```

- 答复持久授权请求或问题并观察后续执行；非 `main` Agent 须传 `--agent <address>`。
- 新的 `--allow` / `--deny` 回复会输出一行 `permission_decision` JSON，含 `request_id`、`conversation`、`tool`、`decision` 与 `source: "host"`。
- 返回结果标识接纳答案或恢复授权的 Turn；答复后台分离脚本的授权请求会报告对应 Job。`Ctrl+C` 作用于该次继续执行。
- 使用相同 `--command-id <id>` 重试同一答复，返回原回执并在 `state` 中附带当前 Agent 快照。

## `kuku show`

```text
kuku show <SESSION_ID> [--agent <name>] [--json]
```

打印所选 Agent（默认 `main`）最后保存的输出；加 `--json` 输出 Agent 快照。

## `kuku events`

```text
kuku events <SESSION_ID> [--agent <name>] [--kind <kind>] [--search <query>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json] [-v | --verbose]
kuku events --file <EVENTS_JSONL> [--agent <name>] [--kind <kind>] [--search <query>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json] [-v | --verbose]
```

打印持久 Session 事件。`--agent` 包含该 Agent 各 Turn 的审批请求与决定（即使原请求位于其他分页）；`--search <query>` 忽略大小写检索事件内容；`-v` / `--verbose` 展示附加事件元数据；`--limit <n>` 默认 `40`（有效范围 `1..=256`，与 `--all` 互斥）。`--json` 每行一条写往 `stdout`，分页参数输出至 `stderr`。`--file` 离线检查本地日志（透明读取已封存历史与开放尾部）。[Session 事件](events.md)

## `kuku list`

```text
kuku list [-a | --all] [-v | --verbose] [--json]
kuku list <SESSION_ID> [--json]
```

列出当前工作区的 Session，`--all` 列出全部工作区；`-v` / `--verbose` 在 Session 表格中显示修改时间（与 `<SESSION_ID>`、`--json` 互斥）。传入 Session ID 则列出其内 Agent。加 `--json` 返回含标题、模型 ID 与任务摘录的 [Agent 摘要](server-api.md#快照历史与观察)。

## `kuku pending`

```text
kuku pending [list]
kuku pending resend <COMMAND_ID> [--session <id>]
kuku pending discard <COMMAND_ID> [--session <id>]
```

核对因超时或断连丢失 HTTP 回执的提交：省略子命令默认执行 `list` 查询回执；若仍未确认，`resend` 按原意图重试，`discard` 移除本地待确认记录。

## `kuku delete`

```text
kuku delete <SESSION_ID>
```

必要时先关闭再删除 Session。存在活跃执行、清理或 Job 时禁止删除。

## `kuku config`

```text
kuku config [show] [--json]
kuku config models [--discover --connection NAME]
kuku config validate
kuku config test --connection NAME --model ID [--check text|image|tools] [--reasoning-effort LEVEL]
kuku config set <KEY> <VALUE>
kuku config set --patch <TOML>
```

省略子命令默认执行 `show`。本地配置文件按以下优先级选定：

1. `--config PATH` 指定路径。
2. 当前数据目录下运行中受管服务使用的配置路径。
3. 数据目录下的 `config.toml`。

- **输出格式**：`show` 将脱敏 TOML 写往 stdout、路径写往 stderr（`--json` 将 TOML 置于结果的 `config` 字段）。其余命令默认输出 JSON，包含 `path`、`status`、`diagnostics`（附相关字段名）与 `service.state`；校验通过为 `valid`，写入成功为 `updated`。
- **`validate`**：离线校验本地文件与模型设置，不发 Provider 请求。`service.state` 可为 `loaded`、`pending_reload`、`different_path`、`stopped` 或 `unknown`。服务停止时亦可运行；重复校验可确认已加载版本。[配置指南](../start/configuration.md)
- **`models`**：列出已配置连接与模型对（每项含 `selection` 或 `error`）。加 `--discover --connection NAME` 查询该连接模型列表端点，在 `models[].id` 返回精确 ID。
- **`test`**：对单个已注册精确连接与模型运行与交互配置相同的合成探针（可能产生 Provider 费用）：
  - `--check text`（默认）或 `--check image` 发送 1 次模型请求；`--check tools` 最多发送 2 次（先请求合成工具调用，模型返回后再送工具结果）。
  - `status: "tested"` 仅代表探针拿到证据，不代表能力通过；须检查 `evidence.text_returned`、`evidence.image_match` 或 `evidence.tool_round_trip`。
  - 文本测试默认用已配置推理设置，可用 `--reasoning-effort LEVEL` 覆盖；探针使用自身输出预算而非 Agent 上限。
  - 可用 `kuku --config ./draft.toml config test --connection NAME --model ID` 试跑草稿，不写配置也不启动服务。
- **受管 CLI 版本校验**：受管服务向 Agent 暴露配置命令时，附带可执行文件绝对路径与要求的 CLI 构建版本；过旧或构建版本不匹配的 CLI 会在分发前拒绝执行（仅核对报告版本，不校验二进制完整性）。若不可用或未公布，请在服务主机使用已核实的 CLI，勿从 `PATH` 猜测。
- **`set` 与 `--patch`**：`set KEY VALUE` 更新单个标量；路径含带引号模型 ID 时须整体加引号，如 `kuku config set 'model.work."your-model-id".max_output_tokens' 8192`。完整修改或新建缺失文件请用 `--patch`，将 TOML 作为单个参数传入。
- **`delete` 与合并规则**：可选顶层 `delete` 数组在合并补丁前删除指定 TOML 点分路径（如同时移除旧模型注册并更换默认模型）。用 `provider.NAME` 删除连接时，须在同一补丁中移除或替换其依赖的模型注册。补丁合并嵌套表，并整体替换 `default_model`；发布前校验完整结果，无效补丁或写入冲突返回非零退出码与诊断。[最小配置](config.md#最小配置) · [从 shell 配置](../guides/run-a-task.md#从-shell-配置)

```toml
delete = ['model.work."your-model-id"']
default_model = { connection = "work", model = "another-model-id" }
```

## `kuku context`

```bash
kuku context show -s|--session SESSION [--agent reviewer] [--json]
kuku context set -s|--session SESSION --limit 384k [--command-id ID]
kuku context set -s|--session SESSION --agent reviewer --limit 512k [--command-id ID]
kuku context set -s|--session SESSION --agent reviewer --limit auto [--command-id ID]
```

- `show`：报告下次新请求的设定上限、已知路由容量与生效输入上限；省略 `--agent` 时查看主 Agent 或首个 Agent。
- `set`：省略 `--agent` 修改 Session 默认值，所有未设覆盖的 Agent（含已创建 Subagent）随之生效；传入 `auto` 重置对应设置。`--limit` 支持正整数或 `k`/`K` 后缀（按十进制 `1000` 换算），`--command-id <id>` 用于安全幂等重试。改动于下次新请求生效，且仍受当前路由容量约束。[配置与压缩](config.md#handoff)
- 任务需同屏容纳更多材料时可调高上限，但更大请求耗时更长、额度消耗更多；常规任务依赖自动压缩即可。

## `kuku prompts`

```text
kuku prompts [show [NAME]]
kuku prompts export <dir>
```

查看或导出内置 Prompt 资产；省略子命令或省略 `NAME` 时输出全部。`NAME` 合法取值：`system`、`project-policy`（别名 `project-context`）、`tool-guidance`、`runtime-context`。

## `kuku agents` 与 `kuku skills`

```text
kuku agents [list]
kuku agents show <name>
kuku skills [list]
kuku skills show <name>
```

省略子命令默认执行 `list`。未配置模型前即可列出与检查本地资源。两组命令均遵循所选工作区、数据目录与[发现设置](config.md#discovery)；存在同名冲突时，用 `show` 查看胜出文件。

- `agents list` 显示各[预设](agent-format.md)工具数；`agents show` 列出精确工具名与指令。
- `skills list` 在启用包发现时包含[包内 Skill](package-format.md)；`skills show` 输出所选 Skill 来源与指令。
- 两个 `show` 命令均在存在元数据时一并输出。

## `kuku server`

```text
kuku server [--listen <addr:port>] [--password <secret>] [--max-concurrent-runs <n>]
kuku server status
kuku server restart [--config PATH]
```

- `kuku server`：须通过 `--password` 或 `KUKU_SERVER_PASSWORD` 提供令牌；`--listen` 默认 `127.0.0.1:17777`，`--max-concurrent-runs` 默认 `16`。
- `kuku server status`：以 JSON 返回服务状态（本地服务未运行时为 `{"state":"stopped"}`）。
- `kuku server restart`：忙碌时退出码 `1` 并返回 `state: "deferred"`；成功时退出码 `0` 并返回 `state: "restarted"`。

[运行服务](../guides/run-the-server.md) · [HTTP 服务 API](server-api.md)
