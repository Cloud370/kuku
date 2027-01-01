# 术语表

## 核心运行时

| 术语 | 含义 |
|---|---|
| `Workspace` | 单次运行使用的项目根目录 |
| `kuku home` | 运行时数据目录（默认 `~/.kuku`） |
| `Session` | SDK 中运行 Agent 及重开其共享执行历史的入口 |
| `Host` | 嵌入 `Session`、提供能力/权限策略并调度外部输入与定时器的宿主程序（如 HTTP 服务、CLI、ACP 或自定义 Rust 应用） |
| `Harness` | 绑定到具体 Agent 地址的决策策略接口，依据 `Turn` 事实决定下一步动作与工具批次审查 |
| `Agent` | Session 内的具名成员，拥有独立上下文与输入队列 |
| `Turn` | Agent 接纳的一轮工作，可跨越多次或零次模型请求 |
| `Step` | 一次逻辑模型请求及其响应提出的工具调用 |
| `Receipt` | 持久化提交输入或控制命令后返回的回执，用于幂等核对与结果追踪 |
| `Delegation` | 一个 Agent 向 Session 内另一 Agent 分派任务并回收结果的委派关系 |
| `Job` | 指向运行中或已结束的后台执行及其输出的句柄 |
| `events.jsonl` | 追加写入的 Session 事实日志 |
| `Memory` | 存于 `memory.md` 文件中的跨 Session 持久记忆 |

## 模型与上下文

| 术语 | 含义 |
|---|---|
| `Provider` | 模型 API 适配器与连接配置 |
| 模型组合（Model pair） | 连接名与该连接上的精确模型 ID |
| `Think level` | 可移植的思考偏好，含 `provider-default`、`off`、`low`、`medium`、`high`；运行时 `reasoning_effort` 与 ACP 选项同时允许 Provider 原生档位 |
| `Service tier` | 服务档位（如快慢档或优先级），可在模型配置或单次请求中覆盖 |
| 上下文压缩（Compaction） | 汇总早期工作，为 Agent 的模型上下文腾出空间 |

## 扩展

| 术语 | 含义 |
|---|---|
| [Agent 预设](agent-format.md) | 定义初始指令、工具及可选模型的 Markdown 文件 |
| [Skill](skill-format.md) | Agent 可按需加载的指令与配套文件 |
| [Package](package-format.md) | 包含清单与一组 Skill 的包 |

## 工具与通信协议

| 术语 | 含义 |
|---|---|
| `Tool` | 带 JSON Schema 与风险类别的可调用能力 |
| 工具调用（Tool call） | 模型提出的调用请求，由调用 ID 标识并与结果成对记录（即使执行被拒） |
| `Risk` | 工具风险类别（`read`、`edit`、`command`、`execute`、`session` 等）；在 SDK 中对应 `ToolAccess`（`Read`、`Write`、`Execute`） |
| `Permission` | 运行时对已准备操作作出的授权决定 |
| `MCP` | Model Context Protocol，通过受信任本地 stdio 服务向 Session 暴露外部工具的协议 |
| `ACP` | [Agent Client Protocol](acp.md)，编辑器可通过 stdio JSON-RPC 使用 v1 或 v2 驱动 kuku，Rust 客户端通过 v1 调用外部 Agent |
| `Wire event` | HTTP 服务面向客户端发出的 NDJSON 事件 |
