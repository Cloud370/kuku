# 模块契约

本页界定 SDK 各模块的单一职责、允许依赖与禁止越界行为，保证账本模型清晰且不易误用。

## 职责与依赖矩阵

| 模块 | 职责归属 | 允许依赖 | 严禁行为 |
|---|---|---|---|
| `session/runtime/` | Agent 地址、回执、接纳、激活、Turn 结算、writer 与清理 | Step 与批次执行、`event/`、`permission/`、`config/` | 从进度流推断任务完成 |
| `session/runtime/harness.rs` | 限定作用域的 Turn 视图、下一步动作、批次审查与默认策略 | 当前 Turn 的只读事实与提议 | 派发动作或授予权限 |
| `query/` | 内部 Step 准备、模型请求尝试、工具批次调度与结果配对 | Session 操作、`context/`、`provider/`、`permission/`、`tool/` | 接纳新 Turn 或决定 Agent 工作算法 |
| `conversation/` | Session 内扁平 Agent 地址类型与格式校验（`ConversationAddress`） | — | Provider / Host 传输、事件存储、权限或运行时状态 |
| `agent/` | Agent 预设定义、加载与注册表 | `config/`、`prompt/`、发现机制 | 调度委派工作 |
| `context/` | 消息重放、来源溯源与回滚规划 | `event/`、`conversation/`、`prompt/`、`config/` | Provider 调用、权限决策 |
| `provider/` | 模型 API 线路协议转换 | 规范消息、工具 schema、`config/` | Session 状态、事件存储、权限判断 |
| `kuku-acp`（Host） | ACP v1 会话、stdio 帧边界、客户端回调与远端进程生命周期 | 公开 SDK、Host 配置 | 接管 Turn 调度、凭客户端名推定权限、转交本地授权 |
| `mcp` | 按需 stdio 连接、工具发现与调用 | SDK 工具适配器与进程清理 | 为 Agent 选工具、批准或重放动作 |
| `tool/` | 工具定义、注册表、派发、内置实现与 QuickJS 运行时 | `event/`、`conversation/`、共享 context 类型 | Provider 协议、槽位调度策略 |
| `execution/` | 工作区动作结构化事实、输出引用、图片媒体校验与动作回执类型 | `event/`、`tool::run_js` 类型 | 直接执行进程、读写工作区或裁决权限 |
| `permission/` | 运行时权限门禁裁决 | `event/`、`conversation/` | 工具执行、Provider 逻辑、Session 归属 |
| `memory/` | Markdown 笔记读写、来源哈希核验、模式策略与 `<kuku_memory_update>` 编解码 | `session/` 路径、`tool/builtin/common`、`util/` | 发起模型调用或修改冻结前缀 |
| `session/` | Session 文件、列表与公开运行时入口 | `session/runtime/`、`event/`、`config/` | Provider 逻辑、Prompt 措辞 |
| `event/` | 事件类型与 `events.jsonl` 存储 | — | Provider、工具、权限 |
| `prompt/` | Prompt 资源资产与渲染 | — | 运行时决策、Session 状态 |
| `config/` | 配置解析、校验、默认值与局部更新 | — | Provider 逻辑、工具执行 |
| `log/` | 结构化运行时日志、日志清理与 Provider Trace | `config/`、`session::validate_session_id` | 反向影响执行语义或泄露未脱敏凭据 |
| `skill/` | Skill 发现、包校验与优先级、目录注册与恢复 | 发现机制、文件系统、`prompt/`、`event/` | 执行包代码、授予权限、处理 Provider 或 Host 传输 |

## 关键架构边界

### ACP 传输

[ACP Host](../reference/acp.md) 位于核心 SDK 之外，不将协议依赖引入核心 crate。

- **帧与进程保护**：解析前先限定单帧大小，复用共享进程树完成清理；双方向均须与独立对端完成互通验证。
- **JSON 键序稳定性**：在引入任何可能改变 JSON 对象键顺序的依赖库前，必须对比独立构建与嵌入式构建下冻结工具定义字节及请求指纹是否一致。

### Session、Harness 与 Step / 批次

- **唯一执行入口与锁外决策**：`Session` 独占输入接纳、身份核验、等待/收件箱串行提交与 Turn 结算；默认与自定义 Harness 共享只读借用视图，决策与模型/工具 I/O 均在提交锁外运行（完整执行边界见 [Agent 核心循环架构](agent-loop.md)）。
- **单 Step 与受控批次**：单 Step 持有已准备请求及技术重试，仅经 Harness 审查提交的批次进入调度，运行时负责准备、授权、有序派发、结果配对与 Job 移交（详见 [Agent 核心循环架构](agent-loop.md) · [工作区执行](workspace-execution.md#宿主事实与模型证据) · [恢复与副作用](../how-it-works/permissions.md#恢复与副作用)）。

### `event/`

唯一允许写入 `events.jsonl` 的模块。只要恢复逻辑能正确解释部分写入的前缀，相关记录可共享一次落盘屏障；上下文接纳仅在对应的 Step 准备记录或压缩成功记录提交后生效。

### `context/` 与 `prompt/`

`prompt/` 负责模板渲染，`context/` 负责请求组装与历史重放，二者分离以杜绝文本模板混入运行时状态决策。

- **流式恢复与有界投影**：Session writer 在同一遍流式恢复中重建事件偏移与已提交段锚点，上下文游标读取最新已提交段及其后缀；Session 仅在内存维护有界的文件快照与近期执行元数据投影并按新日志增量更新，Agent 历史与文件回退数据均源自日志。
- **冻结提交与确认边界**：原始 Prompt 资产与已渲染静态材料在模型派发前随段提交，重开不依赖当前磁盘模板、指令或记忆文件。新选输入与精确工具结果视图只接纳一次，每个 Step 仅记段 / 消息边界、源事实水位、有效限额与线路哈希。未确认段绝不决定冻结资产，接纳后缀仅由源事实水位与连续序号边界均匹配的已准备 Step 确认（重试可替换未确认候选）。交接或不兼容路由变更建立含完整选中 Turn 的后继段，跨连接 / 协议 / 模型 / 端点时清除 Provider 原生重放状态。
- **工具结果保真**：已接纳工具结果完整保留调用 ID、状态与精确 `model_content`（含空文本）；游标仅留存渲染图片或二次缩短预览所需的少量结构化事实（如输出引用或下一页偏移），完整诊断留在 `tool.result`。Provider 绝不以元数据替代已接纳正文；Messages 协议依据状态设置 `is_error`。

### `provider/`

Provider 适配器只做协议转换、端点能力校验、认证与传输关联，严禁渗入账本、conversation 或权限逻辑。

- **延迟解析凭据与按名选路**：连接 / 模型 / 设置检视只保留 Host 未解析的凭据来源，仅默认 HTTP 传输在派发前即时解析。连接严格按配置名称选择，绝不按线路协议挑第一条匹配项；请求设置、实际线路设置与可选 Provider 回报分立保存。
- **一次编码与容量前置**：运行时传入稳定的 Session / Agent / 连接关联与已准备上下文；须先获取模型执行配额再构建并编码请求体（避免等待中 Agent 持有编码缓冲），单次编码供准入、持久哈希、传输与重试共用，重放时不重新渲染行为 Prompt 资产。
- **原生推理重放与流解码上限**：原生推理重放数据随 assistant 消息保存，仅由匹配协议消费——Messages 保留 thinking 签名与块序，Responses 保留推理 / 输出项，Chat 保留 reasoning details，协议不兼容即建后继段。流解码跨分块保真 UTF-8、兼容 SSE 换行与多行 `data`，消费端丢弃时立即关闭 HTTP 读取任务。硬上限为单条 SSE 事件 `2 MiB`、保留原生重放 `512 KiB`、原始 usage `512 KiB`，超限须在依赖工具派发前显式报错。
- **统一用量口径**：所有协议下 `ProviderUsage.input_tokens` 均指包含可用缓存读 / 写的总输入（缓存计数为其子集）；原始 usage 对象及可选回报的模型、上游、服务、思考与费用单独保留，缺失确认即保持未知。

## 相关页面

- [Prompt 装配](prompt-assembly.md)
- [架构总览与扩展点](overview.md#扩展点归属)
- [代码规范](../contributing/code-style.md)
