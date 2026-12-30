# 文件布局

## kuku 数据目录

默认位于 `~/.kuku/`，设置 `KUKU_HOME` 后位于 `$KUKU_HOME/`：

```text
$KUKU_HOME/
├── config.toml
├── credentials/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── packages/
├── agents/
├── skills/
├── logs/
└── p/
```

- **`logs/`** — 可观测性日志，以及 `logs/provider-trace/` 下的轮转 [Provider Trace](environment-variables.md#provider-trace-日志)。Session 事实只保存在各 Session 的 `events.jsonl` 中。
- **`credentials/`** — 交互式配置写入的仅所有者可读明文密钥文件，配置中以 `api_key = "file:<绝对路径>"` 引用，密钥不会写进 `config.toml`，也不会被 `kuku config show` 打印。共用同一数据目录的工作区共享此目录（同一系统用户下的进程可读取）。Unix 下目录权限为 `0700`、文件为 `0600`；Windows 下要求受保护 ACL 仅允许当前用户访问。遇到符号链接或权限不安全的路径会直接拒绝，不自动修复。文件未加密，修改配置时也不会自动删除旧文件。

订阅账号独立保存到 `credentials/subscriptions/<渠道>/<账号>.json`。上级私有文件 `host.json` 保存稳定的主机 ID，以及从已授权邮箱派生不透明账号标识的本地密钥。每份账号记录保存脱敏邮箱、注册信息和当前令牌。凭据以仅所有者可访问的明文保存，遵循与已保存密钥相同的平台权限规则。续期和退出在跨进程锁内原子发布整份记录。退出清除令牌并保留注册信息。

## 项目级目录

kuku 按工作区解析后的规范路径定位 Session、项目 Memory 和权限策略（经由符号链接进入同一目录会命中同一份数据）。以 `/code/my-app` 为例：

```text
$KUKU_HOME/p/code/my-app/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── memory.mode.lock
├── permission-mode.json
└── sessions/
```

`memory.md` 是可直接编辑的笔记。kuku 用 `memory.json` 保存依据和撤销信息，通过 `memory.lock` 协调写入。可选的 `memory.mode` 填写 `auto`、`suggest` 或 `off`，项目设置优先于用户目录设置。项目下的 `memory.mode.lock` 协调策略变更和 Agent 写入。设置异常时关闭 Agent 写入。删除笔记后，元数据和 Session 日志仍可能保留摘录，请按私密数据保管。[管理 Memory](../guides/manage-memory.md)

上图七个名称都保留给项目数据。保存工作区路径时，如果某一段去掉开头的 `~` 后与其中一个名称相同（忽略 ASCII 大小写），kuku 会在这一段前再加一个 `~`。例如，`/code/memory.mode` 对应 `p/code/~memory.mode`，`/code/~sessions` 对应 `p/code/~~sessions`。工作区本身的名字不变。

## Session Layout

kuku 自动生成的 Session ID 以本地日期和时间（`YYYYMMDD-HHmm`）开头，接一个连字符和一串不带分隔符的随机 UUID。恢复会话时请使用完整 ID。

```text
<data-dir>/p/<workspace>/sessions/<session-id>/
├── events.jsonl
├── events.jsonl.lock
└── outputs/<output-id>.output
```

恢复会话时，将已提交的 `events.jsonl` 复制到空的 Session 目录即可。日志包含 Agent 身份、输入、已接纳的上下文、[Skill 快照](skill-format.md#运行时快照)、动作、待决请求、回执和 Turn 结算结果。恢复这些记录无需额外的目录快照、缓存或索引。

- `events.jsonl.lock` 用于单写者操作系统锁，关闭后锁文件可留在磁盘。
- `outputs/` 以有界帧格式保存命令输出、下载内容、派生输出和命名值。如需原始字节，请将此目录与日志一起复制。只复制日志仍可恢复名称、共享元数据和模型见过的结果，缺失的输出字节则无法读取。
- 继续使用其他版本内置 `kuku-docs` Skill 的 Turn 时，请在服务数据目录下保留对应的 `skill-resources/kuku-docs/<version>.bundle`。日志记录了版本号，不包含参考文档归档。
- 工作区文件和凭据保存在 Session 目录之外。
- Agent 在日志内使用扁平地址，没有按 Agent 拆分的子目录或隐藏别名。
- 日志默认以纯 JSONL 写入。[满足条件的正常关闭](../how-it-works/sessions.md#日志何时压缩)会把较早历史封存为带内嵌检查点的独立 gzip 帧，新事件继续以 JSONL 追加到同一文件尾部。`kuku events --file <path> --all --json` 对两种布局透明读取。[Session 事件](events.md) · [Session 机制](../how-it-works/sessions.md) · [SDK](sdk.md)

## 目录创建意图文件（Unix）

在 Unix 上创建目录时，SDK 可能在父目录临时放置一个空的仅所有者可读写锁文件 `.kuku-mkdir-v1-<sha256>.intent`（摘要取自子目录原始文件名字节），用于串行化目录创建与崩溃恢复。SDK 在 `mkdir` 前同步意图文件与父目录，创建后同步新目录与父目录，完成后删除意图文件。

SDK 资源可能正在打开时不要手动删除 `.intent` 文件——后续打开会自动完成被中断的创建。Windows 使用写穿句柄、完整刷盘和原子移动，不使用意图文件。

## 用户与项目扩展路径

约定目录：

- 用户级：`<data-dir>/agents/`、`<data-dir>/skills/`、`<data-dir>/packages/`
- 项目级：`<workspace>/.kuku/agents/`、`<workspace>/.kuku/skills/`、`<workspace>/.kuku/packages/`

数据目录默认为 `~/.kuku/`。可以通过 `KUKU_HOME` 或 `--data-dir` 更改。其他工具的目录和同名优先级见[自动发现](config.md#discovery)。
