# 工作原理

理解 kuku 的底层心智模型与公开运行时行为——为什么把 Session 落盘、单轮如何推进，以及权限、记忆与性能的真实边界。

- [文件原生执行](file-native-model.md) — `events.jsonl` 日志、只追加上下文重放、断连恢复与 Rust SDK
- [Agent 执行循环](agent-loop.md) — Harness 如何推进 Turn/Step、审查工具批次并交付答复
- [Session 机制](sessions.md) — 消息投递、委派、后台 Job、日志封存、压缩、回退与清理
- [Memory 机制](memory.md) — 项目与全局笔记的作用域、来源哈希核验、容量上限与写入审阅策略
- [Agent 与 Skill](agents-and-skills.md) — 何时加载 Skill，何时拆给独立 Agent
- [工具权限](permissions.md) — 权限模式、`ToolAuthorizer`、MCP 绑定、`run_js` 与副作用恢复
- [性能实测](performance.md) — 空闲内存、大型 Session 重开延迟、ARM64 与安装包实测

初次了解内部机制，建议按[文件原生执行](file-native-model.md) → [Agent 执行循环](agent-loop.md) → [Session 机制](sessions.md)的顺序阅读。
