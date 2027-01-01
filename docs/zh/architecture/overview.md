# 架构总览

本页面向维护者，界定工作区 crate 边界、SDK 模块结构、Host 入口形态、扩展点归属与核心运行时不变量。

## 工作区 Crate 边界

SDK 负责运行时事实、事件持久化、上下文重建、Provider 调用、工具派发与权限裁决；各 Host 负责展示、传输与用户交互。

| 路径 | 职责 |
|---|---|
| `crates/kuku/` | 核心 SDK，持有 `Session` 执行引擎、持久化日志、上下文装配、工具/MCP/Memory 与 Provider 协议适配 |
| `crates/kuku-cli/` | CLI 命令与脚本入口实现 |
| `crates/kuku-client/` | 共享 Rust HTTP/NDJSON 客户端（供 CLI 与 TUI 共用） |
| `crates/kuku-tui/` | 终端交互界面（主交互客户端） |
| `crates/kuku-server/` | HTTP Server，代表产品客户端持有已打开的 Session 与观察流 |
| `crates/kuku-acp/` | ACP Host 适配层（stdio JSON-RPC 服务端与远端 Agent 客户端） |
| `apps/kuku/` | 统一发布二进制组装入口 |
| `apps/web/` | 浏览器开发预览与协议夹具客户端 |

## SDK 目录形态

```text
crates/kuku/src/
|- session/       # Session 生命周期、驱动、Harness 与观察接口
|- query/         # Step 准备、模型请求重试、工具批次调度
|- context/       # 上下文段重放、来源溯源与回滚规划
|- prompt/        # Prompt 模板资产与 MiniJinja 渲染
|- provider/      # OpenAI Chat / Responses 与 Anthropic Messages 适配
|- tool/          # 内置工具定义、注册表、派发与 QuickJS 脚本运行时
|- execution/     # 工作区动作的结构化事实、输出引用、媒体校验与回执类型
|- permission/    # 运行时权限门禁裁决
|- memory/        # Markdown 笔记读写、来源哈希核验与模式策略
|- mcp/           # 按需 MCP stdio 客户端与工具绑定
|- skill/         # Skill 发现、包校验与运行时快照
|- agent/         # Agent 预设定义与注册表
|- conversation/  # Session 内扁平 Agent 地址校验（ConversationAddress）
|- event/         # 事件类型与 events.jsonl 存储
|- config/        # 配置解析、校验与局部更新
|- log/           # 运行时日志与 Provider Trace
|- util/          # 通用工具（ProcessTree 进程树清理、受限目录与私有文件）
|- adapter.rs     # Host 适配器接口定义
|- discovery.rs   # Skill 与 Agent 预设发现
|- wire.rs        # UiEvent 到流式 wire JSON 的序列化映射
`- error.rs       # 统一错误类型
```

## Host 入口与多窗口边界

| 入口 | 实现方式 |
|---|---|
| `kuku` 与 `kuku run` | TUI 与脚本命令共用 `kuku-client`；终端侧独立持有草稿、焦点与滚动位置 |
| `kuku server` | 常驻 HTTP 进程持有已打开的 Session，客户端断开不影响执行；提供命令、快照、历史、观察与保留输出接口 |
| `kuku acp` | 经 `kuku-acp` 通过 stdio 向编辑器等 ACP v1 和 v2 客户端暴露会话、权限与进度（详见 [ACP 参考](../reference/acp.md)） |
| Rust 嵌入 | 应用直接调用公开 `Session` SDK，自行提供配置、授权策略与观察方案 |

- **受管本地服务**：每个解析后的数据目录对应唯一一个受管本地服务实例。
- **独立观察游标**：各客户端窗口自行传入目标工作区、Session 与 Agent，并独立维护各自的观察游标。
- **浏览器客户端**：Web 端作为可选开发验证目标，详见 [交互客户端](interactive-clients.md) · [Web 客户端](web-client.md)。

## 扩展点归属

所有 Host 的接纳、调度、派发、恢复与清理均由 [Session 运行时](module-contracts.md)统一负责，调用方按需在对应决策点接入扩展：

| 需要定制的决策 | 归属与扩展方式 |
|---|---|
| Agent 下一步做什么、接受哪些工具调用批次 | 打开 Session 时按 Agent 地址注入 [Harness](../reference/sdk.md#选择下一步动作) |
| 已准备的操作放行、拒绝还是送审 | Host 提供的 [`ToolAuthorizer` 与权限模式](../how-it-works/permissions.md) |
| 可用的模型传输或额外工具 | Host 注册的 [`ModelAdapter` 与 `ToolAdapter`](../reference/sdk.md#宿主适配器) |
| 如何执行可复用的工作流程 | Agent 按需选用的 [Skill](../reference/skill-format.md) |
| 何时投递外部事件或激活排队工作 | Host 应用通过 Session 提交输入或显式推进 |

- **包中的 Skill**：[包](../reference/package-format.md)只贡献 Skill 目录，不注入可执行代码或策略；启用[包发现](../reference/config.md#plugin)后与独立 Skill 收入同一目录，加载 Skill 不扩张权限。Host 可正交叠加多种扩展点（如审查 Harness 与路径授权策略，见 [SDK 示例](../reference/sdk.md#审查整批工具调用)）。

## 运行时不变量与数据布局

- **磁盘即真相**：Session 的权威状态只存在于磁盘，内存视图均可丢弃重建。
- **日志只追加**：`events.jsonl` 运行期严格 append-only，不原地改写历史；仅正常关闭满足阈值时原子发布带内嵌检查点的封存压缩帧。
- **增量准备前缀**：SDK 基于 Agent 已提交的上下文前缀准备每个 Step，只增量接纳新消息。
- **Provider 无状态**：Provider 适配器只做协议格式转换，不持有运行时状态。
- **权限留在运行时**：所有权限裁决在运行时完成，绝不交给 Host UI。
- **数据布局**：默认数据根目录为 `$KUKU_HOME` 或 `~/.kuku`，存放配置、Memory、项目策略与 Session 日志；工作区存放项目指令与用户文件，Session 亦支持显式指定独立数据根目录（详见[文件布局](../reference/file-layout.md)）。

## 延伸阅读

- **请求构造与缓存**：[Prompt 装配](prompt-assembly.md)
- **模块依赖规则**：[模块契约](module-contracts.md)
- **单轮执行循环**：[Agent 核心循环架构](agent-loop.md)
- **公开运行时行为**：请查阅[工作原理](../how-it-works/index.md)，不要以架构页替代。
