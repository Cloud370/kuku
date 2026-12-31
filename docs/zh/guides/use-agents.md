# 使用 Agent

在同一个 Session 中，你可以把子任务委派给多个独立上下文的 Agent 并行推进，也可以通过 CLI 直连某个 Agent，或用 Markdown 预设沉淀固定角色。

## 把任务交给第二个 Agent

在终端启动 `kuku`，直接让主 Agent 分工。例如：

> “把测试审查委派给新 Agent，地址用 `reviewer`，标题用‘测试覆盖’。你同时检查构建说明，最后汇总两边的发现。”

执行期间的常用切换方式：

- 在侧栏点击**测试覆盖**，或输入 `/agents` 选择 `reviewer` 查看其进展。
- 用 `/rename` 修改该 Agent 的标题，用 `/previous` 切回上一个对话。

`reviewer` 完成后，结果会回传给发起委派的 Agent。需要继续复查时，请主 Agent 再次委派给已有的 `reviewer`，即可沿用它先前的上下文。

## 直接指定接收方

如果想直接与 `reviewer` 对话并获取答复，先记下第一条命令输出的 Session ID 替换下方 `SESSION_ID`，并在同一工作区执行：

```bash
kuku run "Inspect this project and summarize the test setup"
kuku run --session SESSION_ID --agent reviewer "Read the test files and identify a missing case"
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer
```

- 第二条命令会按需创建 `reviewer` 并发送输入；后续继续指定该地址即可延续其对话历史。
- 新 Agent 以独立上下文启动，首次委派或提问时请附上相关文件路径与已有结论。
- 传递大段日志时，让发送方先将其命名保存，再通过任务或补充消息的 `values` 参数传入名称，接收方会拿到固定引用。[命名会话值](../reference/tools.md#命名会话值)

## 复用 Markdown 预设

将 Agent 预设保存为 Markdown 文件，放在以下任一目录（同名时项目级覆盖个人级）：

- `<workspace>/.kuku/agents/`：项目级预设
- `~/.kuku/agents/`：个人级预设

查看当前发现的预设与内容：

```bash
kuku agents list
kuku agents show NAME
```

让主 Agent 委派任务时，可以直接要求它使用某个预设。若希望单次运行禁用多 Agent 工具，传入 `--no-agents`。[Agent 格式](../reference/agent-format.md) · [协作工具](../reference/tools.md#session-协作工具) · [管理 Session](manage-sessions.md)
