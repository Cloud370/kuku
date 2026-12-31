# 文件原生执行

kuku 不把会话藏在黑盒数据库里：每个 Session 底层都是一份只追加的 `events.jsonl` 日志和一个保留命令输出的目录，工具直接读写工作区里的真实文件；TUI、CLI、浏览器与嵌入宿主共用同一套 Rust 运行时。本地服务默认存放在 `$KUKU_HOME`（可用 `--data-dir` 覆盖），直接嵌入 Rust SDK 时由宿主指定根目录；随时可用 `kuku show SESSION_ID` 查最近答复、用 `kuku events SESSION_ID` 逐条核对输入、请求、工具调用与结果。[文件布局](../reference/file-layout.md) · [管理 Session](../guides/manage-sessions.md)

## 上下文如何记录与重放

为保证 Prompt 前缀可复现且缓存持续命中，每个 Agent 单独记录“模型当时看到的内容”，严格只追加、不改写旧消息。[Prompt 装配](../architecture/prompt-assembly.md)

- **首次请求**：装入 Prompt 模板、Agent 指令、初始 Memory（随上下文段冻结），并按需接纳当前工作区规则。
- **后续请求**：保留先前消息原文，只在尾部追加新输入、工具结果与[项目规则的变化](../reference/config.md#prompt-文件与项目指令)（工作区规则独立进入已接纳消息，并在新 Turn 复查）。
- **重开还原**：即使磁盘文件后来被修改，重开 Session 仍按日志精确还原历史上下文。

## 所有权、断连与恢复

执行权归服务端或宿主进程，不绑死在终端连接上，多个 Agent 可在同一 Session 内并发操作同一工作区（各自持有独立地址、收件箱与上下文）。[Session 机制](sessions.md) · [运行服务](../guides/run-the-server.md)

- **断连不中断**：关闭 TUI、CLI 或浏览器后，HTTP 服务继续跑完已接下的工作；重开任意 Session，上下文、待处理请求与保留输出都在。
- **游标观察**：客户端按游标拉取已提交事件或读取 Agent 最近快照，实时流增量仅展示进行中进度；客户端断开不丢失已提交数据。
- **崩溃修复与副作用**：重开会自动修复 `events.jsonl` 尾部残缺行并重建待处理工作。仅有派发记录时操作结果未知，审批、脚本中断与结果缺失见[恢复与副作用](permissions.md#恢复与副作用)。
- **直接嵌入 Rust SDK**：应用可在进程内直接调用 SDK 运行 Agent 并持久化 Session——先[发送首个请求](../reference/sdk.md#发送首个请求)，再按需[提供 Harness](../reference/sdk.md#选择下一步动作)；终端、脚本与浏览器均通过 [HTTP 服务](../reference/server-api.md)复用同一运行时。
