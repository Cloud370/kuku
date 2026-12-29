# Skill 格式

## 目录位置与结构

- 用户级：`<data-dir>/skills/<name>/`（默认为 `~/.kuku/skills/<name>/`）
- 项目级：`<workspace>/.kuku/skills/<name>/`

```text
<skill>/
├── SKILL.md
├── references/
├── scripts/
├── examples/
└── assets/
```

只有 `SKILL.md` 是必需的。其他文件留在磁盘上，按需读取。其他工具的目录和同名优先级见[自动发现](config.md#discovery)。

## `SKILL.md` 格式

使用 YAML frontmatter 加 Markdown 指令：

```markdown
---
name: tdd
description: Write tests before implementation. Follow red-green-refactor.
---

# TDD

Before writing any code:

1. Write a failing test
2. Write minimal code to pass
3. Refactor
```

## Frontmatter 字段

| 字段 | 规则 |
|---|---|
| `name` | 默认使用目录名，填写时必须与目录名一致。长度为 1–64 个字符，可用 ASCII 小写字母和数字，组间可用单个连字符分隔。 |
| `description` | 必填的非空字符串，说明 Skill 的用途与适用时机。 |
| `license` | 可选的许可说明。 |
| `compatibility` | 可选的运行环境要求。 |
| `metadata` | 可选的描述性字段。此映射中的键优先于 frontmatter 中的同名扩展字段。 |

加载器将额外的 frontmatter 字段保留为元数据。Agent 配置、运行时限额和宿主权限策略决定模型选择、执行预算和工具权限。

## 运行时快照

每个新 Turn 开始时，kuku 重新发现 Skill，`plugin.enabled = true` 时也会纳入包内的 Skill。[Session 日志](file-layout.md#session-layout)中每个不同的 Skill 目录只存一次。使用相同目录的 Turn 都引用 `events.jsonl` 中的同一份不可变快照。

- 默认 Session 的首次模型上下文列出所有可用 Skill 的完整名称。描述共用约 8,192 tokens 的预算；放得下就保留完整描述，缩短时会标记，不会为了预算省略名称。正文仍按需加载。
- 新 Turn 的首个请求会追加一条相对上次模型可见目录的新增、版本变更和移除通知，不回写已冻结的前缀。同一 Turn 沿用当前目录。只调整顺序，或在压缩后恢复相同目录，都不会重复通知。手动压缩会把新的修订通知留给下一次任务请求。通知会提醒 Agent 已经读过的指令是否过期。
- `list_skills`、`search_skills` 与 `use_skill` 均读取当前 Turn 的快照，不中途重读磁盘。
- 恢复既有 Turn 时沿用其持久化的快照。
- 磁盘上的修改在下一次新 Turn 生效。

追加到当前 Turn 的输入，在交付前用这个 Turn 的目录校验。如果选择了本轮开始后安装的 Skill，只拒绝这条追加，不中断正在运行的 Turn。可改为在新 Turn 发送。

只有对应版本的正文实际在 Agent 的上下文中时，才算已加载。`use_skill` 遇到已经可见的同一版本，只报告复用，不重复返回正文。如果文件更新或正文已经不在上下文中，Agent 可以重新加载适用的版本。

输入显式选择 Skill 时，压缩会保留该版本的完整正文供本轮后续步骤使用，不会自动重载此前 Turn 选中的 Skill。

## 路径解析

加载 Skill 时，运行时会在正文前插入目录标记：

```markdown
<!-- loaded: /home/user/.kuku/skills/tdd -->
```

可通过目录标记定位用户或项目 Skill 的配套文件。工作区文件工具的相对参数从 Agent 的工作区解析，并遵循正常的路径授权规则。

## Skill 资料

kuku 将内置 Skill 安装为服务数据目录中的真实目录。版本包含 `SKILL.md` 和 `references/docs/` 下的内置文档。正在执行或恢复的 Turn 沿用原目录，新 Turn 可发现新版本。

每个 Turn 首次加载内置 Skill 时都会校验资料文件，并从同一版本的归档恢复缺失或损坏的文件。普通文件工具仍遵循原有路径和授权规则；浏览 Skill 目录不会扫描内置资料。

通过 `use_skill` 取得指引和真实目录；用 `read_file` 读取资料，或用 `find_files` 和 `search_text` 找文件。已知绝对路径时也可以直接读。相对脚本和资源路径以 Skill 目录为基准，命令仍默认在 Agent 工作区执行。内置文件对文件编辑工具只读。
