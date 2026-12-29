# 文件原生执行

每个 Session 底层都是一份 `events.jsonl` 日志和一个保留命令输出的目录，工具直接读写你工作区里的真实项目文件。本地服务默认把 Session 存在 `$KUKU_HOME` 下（可用 `--data-dir` 切换），直接嵌入 Rust SDK 时由调用方自己指定存储根目录。[文件布局](../reference/file-layout.md)

## Agent 记住了什么

每个 Agent 都有自己的一份记录，能还原模型当时看到的内容。第一次请求包含 Prompt 模板、Agent 指令、工作区规则和记忆。后续请求保留前面的消息，追加新输入、工具结果和[项目规则的变化](../reference/config.md#prompt-文件与项目指令)。即使磁盘上的文件后来改过，重新打开会话也能还原原文。参见 [Prompt 装配](../architecture/prompt-assembly.md)。

## 读取、所有权与恢复

客户端可以按游标拉取已提交事件，或者直接查某个 Agent 最近已落盘的快照；实时流式文本只用来展示进行中的进度。就算客户端断开，已提交的结果都稳稳留在 Session 里。

重开 Session 时会自动修复 `events.jsonl` 尾部未写完整的行，并恢复[待处理工作](sessions.md)。只有派发记录时，副作用仍然未知。审批、脚本中断和结果缺失的处理方式见[恢复与副作用](permissions.md#恢复与副作用)。

HTTP 服务（包括 `kuku` 和 `kuku run` 自动拉起的受管本地服务）替客户端持有 Session 执行权，所以关掉终端不会打断正在跑的任务；只有直接嵌入 Rust SDK 的宿主程序才在自己进程内持有 `Session`。[Session 机制](sessions.md) · [运行服务](../guides/run-the-server.md)
