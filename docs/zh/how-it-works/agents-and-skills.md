# Agent 与 Skill

选 Skill 还是拆 Agent，看任务是否需要独立上下文与执行状态：

- **用 Skill**：同一 Agent 按可复用的固定流程做事。
- **用另一个 Agent**：子任务需要独立上下文、不同模型或独立执行状态。

## 和另一个 Agent 协作

多个 Agent 可在同一工作区并发，各自独立上下文，结果按请求回传。[使用 Agent](../guides/use-agents.md) · [协作工具](../reference/tools.md#session-协作工具)

- **地址与预设**：CLI 默认用 `main`。可按任意扁平地址（如 `reviewer`）新建 Agent，可选预设提供指令、连接与模型组合及工具，再发所需上下文。复用同一地址延续其历史。
- **对话标题**：可设显示标题（如“Windows 启动器”）方便跨任务和重开时识别。标题仅供显示，不授权限；改名不改地址、指令与当前工作，消息和命令仍用地址。
- **委派与传话**：需回收结果用 `delegate`，同步信息用 `send_message`。谁发起请求谁收答复——例如 `main` 创建 `reviewer`，`developer` 委派其审查，答复回给 `developer`。
- **查看状态**：运行时用 `list_agents()` 查各 Agent 状态；CLI 用 `kuku list SESSION_ID` 列会话内 Agent，`kuku agents list` 看可用预设。

## 加载 Skill

- **检索与载入**：模型用 `list_skills`、`search_skills` 浏览目录，用 `use_skill` 载入当前上下文；CLI 位置参数以 `/skill:NAME` 开头时在首轮直接加载。
- **权限边界**：Skill 触发的所有操作均受当前 Agent 权限模式约束。[使用 Skill](../guides/use-skills.md) · [工具权限](permissions.md)
