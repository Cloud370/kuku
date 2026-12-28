# 术语表

## 核心运行时

| 术语 | 含义 |
|---|---|
| `Workspace` | 一次执行对应的项目根目录 |
| `kuku home` | 运行时数据目录，默认 `~/.kuku` |
| `Session` | SDK 中运行 Agent 和重新打开其共享执行历史的入口 |
| `Agent` | 同一 Session 内拥有固定地址、独立上下文和输入队列的成员 |
| `Turn` | Agent 接纳的一轮工作，可包含多次模型请求 |
| `Step` | 一次逻辑模型请求及其响应提出的工具调用 |
| `Job` | 指向运行中或已结束的后台执行及其输出的句柄 |
| `events.jsonl` | 追加式 Session 事实日志 |
| `Memory` | 存在 `memory.md` 中的跨 Session 长期记忆 |

## 模型与上下文

| 术语 | 含义 |
|---|---|
| `Provider` | 模型 API 适配器与连接配置 |
| 模型选择 | 由连接名和该连接上的精确模型 ID 组成 |
| `Think level` | 可移植的思考偏好，包括 `provider-default`、`off`、`low`、`medium` 和 `high` |
| 上下文压缩 | 把早期工作汇总成摘要，为 Agent 的模型上下文腾出空间 |

## 扩展机制

| 术语 | 含义 |
|---|---|
| [Agent 预设](agent-format.md) | 定义初始指令、工具和可选模型的 Markdown 文件 |
| [Skill](skill-format.md) | Agent 可按需加载的指令和配套文件 |
| [Package](package-format.md) | 包含清单和一组 Skill 的包 |

## 工具与通信协议

| 术语 | 含义 |
|---|---|
| `Tool` | 带参数 Schema 和风险等级的可调用能力 |
| 工具调用 | 模型提出的调用请求，通过调用 ID 关联结果。即使执行被拒绝也有对应结果 |
| `Risk` | 工具风险类别，如 `read`、`edit`、`command`、`session` |
| `Permission` | 运行时针对已准备好的操作作出的授权决定 |
| `Wire event` | HTTP 服务向客户端推送的 NDJSON 事件 |
