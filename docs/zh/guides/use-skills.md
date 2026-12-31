# 使用 Skill

Skill 用于将可复用的任务工作流与操作指引按需加载到当前 Session 的上下文中。

## 询问 kuku 用法

配置好模型后，可以直接向 Agent 提问，例如：`怎么恢复上一次会话？`。内置的 `kuku-docs` Skill 涵盖模型配置、Session 恢复、Skill、CLI 与 Rust SDK：Agent 会先加载该 Skill 获取指引和真实目录，再用常规文件工具读取随运行服务打包的文档。随时可按 `Ctrl+P` 或输入 `/help` 找回入口。

如需显式调用：

- **在 TUI 中**：打开 `/` 菜单并选择 `kuku-docs`，在可编辑的 `/skill:kuku-docs` 前缀后输入问题并发送。
- **在终端或脚本中**：直接在位置参数中使用相同前缀：

```bash
kuku run "/skill:kuku-docs 怎样确认服务加载了哪份配置？"
```

Skill 只提供说明与出处；当你要求 Agent 执行实际操作时，仍受当前运行时的工具集与权限模式约束。[内置资料](../reference/skill-format.md#skill-资料) · [工具权限](../how-it-works/permissions.md)

## 添加 Skill

在以下任一路径新建包含 `SKILL.md` 的目录：

- `~/.kuku/skills/<name>/`：个人通用工作流
- `<workspace>/.kuku/skills/<name>/`：仓库专用工作流

开启自动发现后，kuku 还会扫描其他用户级与项目级点目录下的 `skills/`（例如 `.claude/skills/`）。若需打包分发多个 Skill，可将它们放入[包](../reference/package-format.md)的 `skills/` 目录，并在包根目录放置 `kuku.toml` 清单。[Skill 格式](../reference/skill-format.md)

## 检查是否被发现

```bash
kuku skills list
kuku skills show <name>
```

若未出现在列表中：单独安装的 Skill 请核对[目录发现配置](../reference/config.md#discovery)，包内 Skill 请核对 [`plugin.enabled`](../reference/config.md#plugin)。

## 运行时使用 Skill

模型会通过 `list_skills` / `search_skills` 浏览当前可用的名称与简介，再调用 `use_skill` 加载正文。只有当 Agent 主动加载或你显式指定时，Skill 指令才会进入模型上下文。

在 `kuku run` 中也可以直接用斜杠前缀指定 Skill——kuku 会先加载它，再把后面的文本作为你的提示词传入：

```bash
kuku run "/skill:tdd implement login"
```

单次运行如需彻底禁用所有 Skill 工具与斜杠加载：

```bash
kuku run --no-skills "task"
```

> **注意**：Skill 仅用于指导模型的工作方式，永远不会扩大权限，也无法绕过工具审批规则。
