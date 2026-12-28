# 使用 Agent

## 把任务交给第二个 Agent

在终端启动 `kuku`，让主 Agent 分工。例如：“把测试审查委派给新 Agent，地址用 `reviewer`，标题用‘测试覆盖’。你同时检查构建说明，最后汇总两边的发现。”

在侧栏选择**测试覆盖**，或用 `/agents` 选中 `reviewer`。用 `/rename` 更改它的标题，用 `/previous` 返回刚才的对话。

`reviewer` 的答复会回到发起委派的 Agent。需要复查时，请主 Agent 再次委派给已有的 `reviewer`，沿用它自己的上下文。

## 直接指定接收方

如果希望直接收到 reviewer 的回答，记下第一条命令输出的 Session ID，替换下方的 `SESSION_ID`。所有命令都在同一工作目录执行。

```bash
kuku run "Inspect this project and summarize the test setup"
kuku run --session SESSION_ID --agent reviewer "Read the test files and identify a missing case"
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer
```

第二条命令按需创建 `reviewer` 并向它发送你的输入。之后再次指定同一地址会延续它的历史。新 Agent 从独立上下文起步，请一并提供相关路径和已有结论。

分享大段日志时，让发送方先命名保存，再用任务或补充消息的 `values` 参数传入名称。接收方会拿到固定引用。[命名会话值](../reference/tools.md#命名会话值)

## 复用 Markdown 预设

把 Agent 预设放到 `<workspace>/.kuku/agents/`（项目级）或 `~/.kuku/agents/`（个人级），同名时项目级优先。查看已发现的预设：

```bash
kuku agents list
kuku agents show NAME
```

委派给新 Agent 时，可以让模型使用指定预设。加上 `--no-agents` 可为本次运行关闭多 Agent 工具。[Agent 格式](../reference/agent-format.md) · [协作工具](../reference/tools.md#session-协作工具) · [管理 Session](manage-sessions.md)
