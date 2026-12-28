# Module Contracts

本页定义 SDK 各模块分别拥有什么、可以依赖什么，以及不能做什么。

## Core Rule

每个模块都应该只有一个清晰职责。依赖规则的目标，是让账本模型保持可理解且不易被误用。

## Ownership Map

| Module | Owns | May depend on | Must not |
|---|---|---|---|
| `session/runtime/` | Agent 地址、回执、接纳、激活、Turn 结算、日志写入与清理 | Step 和批次执行、`event/`、`permission/`、`config/` | 通过进度流推断完成状态 |
| `session/runtime/harness.rs` | 限定作用域的 Turn 视图、下一步动作、批次审查和默认策略 | 本轮的只读事实与提议 | 派发动作或授予权限 |
| `query/` | 内部 Step 准备、模型请求尝试、工具批次调度和结果配对 | Session 操作、`context/`、`provider/`、`permission/`、`tool/` | 接纳新 Turn 或选择 Agent 的工作算法 |
| `conversation/` | conversation address、binding、reducer、conversation 作用域状态 | `event/`, `context/` | provider 逻辑、host 传输 |
| `agent/` | Agent 预设的定义、加载与注册 | `config/`、`prompt/`、发现机制 | 调度委派工作 |
| `context/` | message replay、provenance、rollback 规划 | `event/`, `conversation/`, `prompt/`, `config/` | provider 调用、权限决策 |
| `provider/` | 模型 API 协议转换 | canonical messages、tool schemas、config | session 状态、event store、permissions |
| `kuku-acp`（宿主） | ACP v1 会话、stdio 消息边界、客户端回调与对端进程生命周期 | 公开 SDK、宿主配置 | 接管 Turn 调度、根据客户端名称推定权限、转交本地授权 |
| `mcp` | 按需建立 stdio 连接、发现和调用工具 | SDK 工具适配器与进程清理 | 为 Agent 选工具、批准或重放动作 |
| `tool/` | 定义、registry、dispatch、built-ins | `event/`, `conversation/`, 共享 context 类型 | provider 协议、slot 调度策略 |
| `permission/` | 运行时 gate 决策 | `event/`, `conversation/` | tool 执行、provider 逻辑、session 归属 |
| `session/` | Session 文件、列表和公开运行时入口 | `session/runtime/`、`event/`、`config/` | provider 逻辑、Prompt 措辞 |
| `event/` | 事件类型与 `events.jsonl` 存储 | — | provider、tools、permissions |
| `prompt/` | prompt 资源与渲染 | — | 运行时决策、session 状态 |
| `config/` | 配置解析、校验、默认值、patch | — | provider 逻辑、tool 执行 |
| `skill/` | 发现 Skill、校验包清单、处理优先级、建立和恢复 Skill 目录 | 发现机制、文件系统、`prompt/`、`event/` | 执行包内代码、授予权限、处理 Provider 请求或宿主传输 |

## Important Boundaries

### ACP 传输

[ACP 宿主](../reference/acp.md)在解析前限制单条消息大小，复用进程树清理逻辑。两个方向都要用独立的对端验证。核心 SDK 不依赖 ACP 协议库。引入会改变 JSON 对象键顺序的库之前，先核对独立构建和嵌入式构建的冻结工具定义字节与请求指纹。

### Session 与 Harness

`Session` 是 SDK 的执行入口。它在[接纳边界](../../../crates/kuku/src/session/runtime/boundary.rs)确定 Turn，在 Harness 首次决策前记录已接纳的输入。[执行驱动](../../../crates/kuku/src/session/runtime/driver.rs)区分已提交的暂停、完成、失败和取消。恢复时沿用原 Turn，分配新的执行 ID。Session 在接受写入前检查执行归属。

[默认 Harness 与应用提供的 Harness](../../../crates/kuku/src/session/runtime/harness.rs) 使用相同的借用式 Turn 视图。决策、模型和工具 I/O 都在 Session 提交锁外进行。Session 串行提交等待和收件箱的变更，避免遗漏决策期间到达的回复。[输入结果](../../../crates/kuku/src/session/runtime/receipts.rs)跟踪接纳该输入的 Turn，独立于执行任务和观察者的生命周期。

### Step 与批次

一个 Step 负责准备好的请求及其技术性重试。审查前先记录模型提议，只有已提交的批次进入调度。运行时负责准备、授权、按序派发、结果配对和取消未完成的调用。Job 可以接管正在运行的操作。见[工作区执行](workspace-execution.md#宿主事实与模型证据)与[恢复规则](../how-it-works/permissions.md#恢复与副作用)。

### `conversation/`

`conversation/` 保留事件编解码与历史归约表示。Session 对外使用扁平的 Agent 地址，由 `session/runtime/` 校验并管理。

### `event/`

`event/` 是唯一写入 `events.jsonl` 的模块。当恢复过程能处理批次的部分前缀时，相关记录可共用一次持久化同步。上下文纳入在对应的 Step 准备记录或压缩成功记录提交后生效。

### `context/` and `prompt/`

`prompt/` 负责渲染资源。`context/` 负责组装请求并回放 conversation 历史。把它们拆开，可以避免把文本模板和运行时状态决策混在一起。

Session 写入器在同一遍流式恢复中重建事件偏移和已提交的上下文段定位点。上下文 cursor 读取最新的已提交段及其后续记录。Session 保留有界的文件快照和近期执行元数据视图，并按新日志记录增量更新。Agent 历史和文件回退数据来自日志。原始 Prompt 资源与已渲染的静态材料在模型派发前随段提交，因此重开不依赖今天的模板、指令或记忆文件。新选中的输入与精确工具结果视图只接纳一次，每个 Step 仅记录段／消息边界、源事实水位、有效限额和线路哈希。未确认的段不决定冻结资源，接纳后缀仅由源事实水位与连续序号边界均匹配的已准备 Step 确认；重试可以替换未确认候选。Handoff 与不兼容路由变化通过后继段选择完整 Turn；跨连接、协议、模型或端点时移除供应商原生重放状态。

接纳工具结果时，保留调用 ID、状态和准确的 `model_content`，包括空字符串。上下文只保留展示图片或再次缩短预览所需的少量结构化信息，例如输出引用和下一页偏移。完整诊断留在 `tool.result`。供应商适配器不会用元数据填补空正文。Messages 协议根据状态设置 `is_error`。

### `provider/`

Provider 适配器负责协议转换、端点能力校验、认证和传输关联，不应增长账本、conversation 或 permission 行为。连接／模型／设置检查只保留宿主未解析的凭据来源，仅默认 HTTP 传输在派发前解析它。按配置名称选择连接；线路协议不用于选择第一条匹配连接。请求设置、实际发送的设置与可选 provider 回报保持为不同事实。运行时提供稳定的 Session／Agent／连接关联和已准备的上下文；适配器在派发前冻结线路请求，重放时不渲染行为 Prompt 资源。请求体编码一次，供准入、持久化哈希、传输和重试共用。获得模型执行配额后再构建和编码请求体。供应商原生的推理重放数据附在 assistant 消息上，只供匹配协议使用。

原生重放保留 Messages 的 thinking 签名和块顺序、Responses 的推理／输出项以及 Chat 的 reasoning details。不兼容的协议需要后继上下文段。流解码保持跨网络块的 UTF-8，接受 SSE 行结束形式和多行 data，并在调用方丢弃流后关闭 HTTP 读取任务。单个 SSE 事件限制为 2 MiB；保留的原生重放和原始 usage 分别限制为 512 KiB。超限在依赖工具派发前明确失败。各协议的 `ProviderUsage.input_tokens` 均表示包含可获得缓存读／写计数的总输入；缓存计数是其子集，原始 usage 对象及可选的模型、上游、服务、思考和费用回报分别保留。未获 provider 确认的内容保持未知。

## Related Pages

- [Prompt Assembly](prompt-assembly.md)
- [Extension Runtime](extension-runtime.md)
- [Code Style](../contributing/code-style.md)
