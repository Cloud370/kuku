# 文件布局

## kuku 数据目录

默认位于 `~/.kuku/`，设置 `KUKU_HOME` 时位于 `$KUKU_HOME/`：

```text
$KUKU_HOME/
├── config.toml
├── tui.toml
├── credentials/
├── service/
│   ├── connection.json
│   └── instance.lock
├── client-pending/
├── input-history/
├── memory.md
├── memory.json
├── memory.lock
├── memory.mode
├── packages/
├── agents/
├── skills/
├── skill-resources/
├── logs/
│   ├── runtime/
│   ├── session/
│   ├── host/<host>/
│   └── provider-trace/
└── p/
```

- **`tui.toml`**（写入时使用 `tui.toml.lock`）：TUI 本地偏好（语言、主题、状态栏、通知与主 Agent 模型记忆）。[终端偏好](config.md#终端偏好)
- **`service/`**：本地受管服务的私有发现信息（`connection.json`）与单实例租约锁（`instance.lock`）。
- **`client-pending/`**：客户端持久化待确认命令目录，供 `kuku pending` 核对丢失回执的提交。
- **`input-history/`**：TUI 按工作区与服务连接分组的跨 Session 输入历史（每作用域上限 128 条 / 16 MiB）。[输入历史](cli.md#输入历史)
- **`skill-resources/`**：物化后的内置 Skill 归档缓存（如 `skill-resources/kuku-docs/<version>.bundle`）。
- **`logs/`**：可观测性日志，按 `runtime/`（每日运行日志）、`session/`（单 Session 日志）、`host/<host>/`（宿主日志）与 `provider-trace/`（轮转 [Provider Trace](environment-variables.md#provider-trace-日志)）分目录存放。Session 事实仅存于各 Session 的 `events.jsonl`。
- **安装脚本目录**：通过官方安装脚本安装时，还会在 `$KUKU_HOME/` 下创建 `bin/`（可执行文件）与 `cache/`（已校验的归档缓存）。
- **`credentials/`**：交互式配置写入的仅所有者明文密钥文件，配置中以 `api_key = "file:<绝对路径>"` 引用；不写入 `config.toml`，也不被 `kuku config show` 输出。共用数据目录的工作区共享此目录（同 OS 用户进程可读）。Unix 要求目录 `0700`、文件 `0600`，Windows 要求受保护 ACL 仅限当前用户；遇符号链接或不安全权限直接拒绝、不自动修复。文件未加密，修改配置时不自动删除。
- **订阅账号**：独立存于 `credentials/subscriptions/<channel>/<account>.json`，遵循相同权限规则。上级私有文件 `host.json` 存稳定 Host ID 及从已授权邮箱派生不透明账号标识的本地密钥；账号记录含脱敏邮箱、注册信息与当前令牌集。续期与退出在跨进程锁内原子发布整份记录，退出清除令牌并保留注册信息。

## 项目级目录

kuku 按工作区规范路径索引 Session、项目 Memory 与权限策略（经由符号链接进入命中同份数据）。以 `/code/my-app` 为例：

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

- **Memory 与策略**：`memory.md` 存可编辑笔记；`memory.json` 存依据与撤销信息，由 `memory.lock` 协调写入。可选 `memory.mode` 取 `auto`、`suggest` 或 `off`（项目优先于用户目录），由 `memory.mode.lock` 协调策略变更与 Agent 写入；设置不可读时禁用 Agent 写入。删除笔记后元数据与 Session 日志仍可能留有摘录，请按私密数据保管。[管理 Memory](../guides/manage-memory.md)
- **保留名转义**：上述 7 个名称均为项目数据保留名。工作区路径段在忽略前导 `~` 与 ASCII 大小写后与之一致时，存储路径该段前加一个 `~`（如 `/code/memory.mode` → `p/code/~memory.mode`，`/code/~sessions` → `p/code/~~sessions`）；工作区原名不变。

## Session 目录布局

生成的 Session ID 以本地日期时间（`YYYYMMDD-HHmm`）开头，接连字符与无分隔符随机 UUID；恢复须用完整 ID。

```text
<data-dir>/p/<workspace>/sessions/<session-id>/
├── events.jsonl
├── events.jsonl.lock
└── outputs/<output-id>.output
```

将已提交的 `events.jsonl` 复制到空 Session 目录即可恢复对话。日志含 Agent 身份、输入、已接纳上下文、[Skill 快照](skill-format.md#运行时快照)、动作、待决请求、回执与 Turn 结算，无需额外目录、缓存或索引。

- **`events.jsonl.lock`**：单写者 OS 锁，关闭后可留存磁盘。
- **`outputs/`**：有界帧存储命令捕获、下载、派生输出与命名值。需原始字节须同日志一并复制；仅复制日志可恢复名称、共享元数据与模型可见结果，缺失字节不可读。
- **内置 `kuku-docs`**：继续绑定旧版内置 `kuku-docs` Skill 的 Turn 时，须在服务数据目录保留 `skill-resources/kuku-docs/<version>.bundle`；日志仅记版本号，不含归档。
- **边界与地址**：工作区文件与凭据在 Session 目录之外；日志内 Agent 采用扁平地址，无按 Agent 拆分的子目录或隐藏别名。
- **日志压缩**：初始为纯 JSONL；[满足条件的正常关闭](../how-it-works/sessions.md#日志何时压缩)可将较早记录封存为带内嵌检查点的独立 gzip 帧，尾部继续追加 JSONL。`kuku events --file <path> --all --json` 透明读取两种布局。[Session 事件](events.md) · [Session 机制](../how-it-works/sessions.md) · [SDK](sdk.md)

## 目录创建意图文件（Unix）

Unix 下创建目录时，SDK 可能在父目录临时放置空的仅所有者锁文件 `.kuku-mkdir-v1-<sha256>.intent`（子目录原始文件名字节的 SHA-256），用于串行化创建与崩溃恢复：`mkdir` 前同步意图文件与父目录，创建后同步新目录与父目录，成功后删除。

SDK 资源可能正在打开时切勿删除 `.intent` 文件——后续打开会自动恢复中断的创建。Windows 使用写穿句柄、刷盘与原子移动，无意图文件。

## 用户与项目扩展路径

- 用户级：`<data-dir>/agents/`、`<data-dir>/skills/`、`<data-dir>/packages/`
- 项目级：`<workspace>/.kuku/agents/`、`<workspace>/.kuku/skills/`、`<workspace>/.kuku/packages/`

数据目录默认 `~/.kuku/`，可用 `KUKU_HOME` 或 `--data-dir` 覆盖。其他工具目录与同名冲突规则见[自动发现](config.md#discovery)。
