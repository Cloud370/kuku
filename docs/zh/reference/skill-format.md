# Skill 格式

## 目录位置与结构

- 用户级：`<data-dir>/skills/<name>/`（默认 `~/.kuku/skills/<name>/`）
- 项目级：`<workspace>/.kuku/skills/<name>/`

```text
<skill>/
├── SKILL.md
├── references/
├── scripts/
├── examples/
└── assets/
```

仅 `SKILL.md` 必需，配套文件留在磁盘按需读取。其他工具目录与同名解析顺序见[自动发现](config.md#discovery)。

## `SKILL.md` 格式

YAML frontmatter 后接 Markdown 指令：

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
| `name` | 默认取目录名且须一致；1–64 个 ASCII 小写字母或数字，组间可用单个连字符。 |
| `description` | 必填非空字符串，说明用途与适用时机。 |
| `license` | 可选许可说明。 |
| `compatibility` | 可选环境要求。 |
| `metadata` | 可选描述映射，其键优先于顶层同名扩展字段。 |

其余扩展字段保留为元数据。模型选择、执行预算与工具授权仍由 Agent 配置、运行时限额和 Host 策略控制。缺少 frontmatter、`name` 非法、缺少 `description` 或文件不可读的 `SKILL.md` 会向 stderr 输出警告并静默跳过，不会阻断其余 Skill 加载。

## 运行时快照

每个新 Turn 开始时发现 Skill（`plugin.enabled = true` 时含包内 Skill）。[Session 日志](file-layout.md#session-目录布局)对每个不同目录仅存一份不可变快照，同目录 Turn 共用 `events.jsonl` 同一引用。

- **初始目录**：默认 Session 首次模型上下文列出全部可用 Skill 名称；描述共享约 8,192 tokens 估算预算（放得下保原文，缩短必标注，绝不省略名称）；指令正文按需加载。
- **增量通知**：新 Turn 首个请求追加相对上次模型可见目录的新增、修订与移除通知，不改冻结前缀；同 Turn 目录不变。仅重排或压缩后恢复原目录不重复通知；手动压缩将修订通知延至下次任务请求；修订通知提示先前指令已过期。
- **快照语义**：`list_skills`、`search_skills`、`use_skill` 均读当前 Turn 快照；恢复 Turn 还原原快照；磁盘编辑在下一次新 Turn 生效。
- **中途插话**：投递前按当前 Turn 目录校验；选中本轮启动后安装的 Skill 时仅拒绝该输入、不中断当前 Turn，须以新 Turn 发送。
- **复用、压缩与体积上限**：仅精确正文在上下文中时算已加载；同版本已在上下文中时 `use_skill` 报告复用不重发，文件变更或正文离开上下文后可重载。首次加载时完整正文加修订头超过 80,000 个字符（`MAX_SKILL_BODY_CHARS`）会被 `use_skill` 报错拒绝，须精简 `SKILL.md` 或改用 `read_file` 分段读取。输入显式选中的 Skill 在压缩中保留该精确版本供本轮后续使用，不自动重载先前 Turn 的选择。

## 路径解析

加载时在正文前插入位置标记：

```markdown
<!-- loaded: /home/user/.kuku/skills/tdd -->
```

据此定位配套文件。工作区文件工具的相对路径从 Agent 工作区解析，遵循常规路径授权。

## Skill 资料

内置 Skill 安装在服务数据目录本地，版本号覆盖 `SKILL.md` 与 `references/docs/` 内置文档。运行或恢复中的 Turn 沿用原目录，新 Turn 可发现新版本。

- 本轮首次加载内置 Skill 时校验资料并从同版本归档恢复缺失或损坏文件；浏览目录不扫描内置资料，普通文件工具沿用常规路径与授权规则。
- 先用 `use_skill` 取指引和真实目录，再用 `read_file` 读取或 `find_files`、`search_text` 查找（已知绝对路径可直接读）。相对脚本与资源按 Skill 目录解析，命令默认在 Agent 工作区执行；内置文件对编辑工具只读。
