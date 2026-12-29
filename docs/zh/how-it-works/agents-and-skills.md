# Agent 与 Skill

- 同一个 Agent 需要按某套固定流程做事时，用 **Skill**。
- 子任务需要独立的上下文、模型或执行状态时，拆给另一个 **Agent**。

## 和另一个 Agent 协作

CLI 默认使用 `main`。你可以按扁平地址（如 `reviewer`）新建 Agent，可用预设提供初始指令、连接与精确模型、工具，然后发给它任务材料。再次向同一地址发消息会延续它的历史。多个 Agent 可以在同一个工作区并发执行。

Agent 可以有自己的对话标题，例如“Windows 启动器”。换了任务或重开会话后，可以凭标题找到同一段对话。标题仅供显示，不授予任何权限。改名不影响地址、指令和当前工作。发送消息和命令时仍用地址。

需要收取结果的工作用 `delegate`，补充信息用 `send_message`。例如，`main` 创建了 `reviewer`，随后由 `developer` 委派它做审查，回答就会回到 `developer`。每次请求决定结果的接收方。[使用 Agent](../guides/use-agents.md) · [协作工具](../reference/tools.md#session-协作工具)

`list_agents()` 查看当前 Session 中的 Agent 状态。CLI 里用 `kuku list SESSION_ID` 列出这些 Agent，用 `kuku agents list` 查看可用预设。

## 加载 Skill

模型用 `list_skills` 和 `search_skills` 找 Skill，再用 `use_skill` 加载到当前上下文。CLI 的位置参数以 `/skill:NAME` 开头时会在首次请求加载所选 Skill。所有操作都遵循 Agent 当前的权限模式。[使用 Skill](../guides/use-skills.md) · [工具权限](permissions.md)
