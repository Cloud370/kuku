# 扩展运行时

根据应用要做的决定选择扩展点。所有宿主都由 [Session 运行时](module-contracts.md)负责接纳、调度、派发、恢复和清理。

| 要改变的行为 | 扩展位置 |
|---|---|
| Agent 下一步做什么，接受哪些工具调用批次 | 打开 Session 时按 Agent 地址提供的 [Harness](../reference/sdk.md#选择下一步动作) |
| 哪些已准备的操作可以执行、应拒绝或需要审批 | 宿主的 [`ToolAuthorizer` 与权限模式](../how-it-works/permissions.md) |
| 可用的模型传输和额外工具 | 宿主注册的 [`ModelAdapter` 和 `ToolAdapter`](../reference/sdk.md#宿主适配器) |
| 如何执行可复用的流程 | Agent 选择的 [Skill](../reference/skill-format.md) |
| 何时投递外部事件或激活排队工作 | [宿主应用](host-apps.md)通过 Session 投递输入或显式推进 |

## 包中的 Skill

[包](../reference/package-format.md)只提供 Skill 目录。启用[包发现](../reference/config.md#plugin)后，Skill 注册表会将它们与独立的 Skill 收录到同一目录。加载指令不会改变 Agent 的工具和权限。

宿主可以组合使用这些扩展点。例如，审查用的 Harness 可以拒绝混合读写的批次，宿主仍可独立限制已提交的读取操作能访问哪些路径。见[公开 SDK 示例](../reference/sdk.md#审查整批工具调用)。
