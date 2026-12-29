# 使用 Skill

Skill 把可复用的工作流指令按需加载到当前 Session 中。

## 询问 kuku 用法

配好模型后，可以直接问 Agent「怎么恢复上一次会话？」。内置的 `kuku-docs` Skill 覆盖模型配置、会话恢复、Skills、CLI 和 Rust SDK。Agent 可先加载该 Skill 获取使用指引和真实目录，再用普通文件工具读取随服务打包的资料。按 `Ctrl+P` 或输入 `/help` 可再次找到入口。

要显式调用，从 `/` 菜单选择 `kuku-docs`，在可编辑的 `/skill:kuku-docs` 前缀后输入问题并发送。从脚本或终端运行时，可在位置参数里使用同一前缀。

```bash
kuku run "/skill:kuku-docs 怎样确认服务加载了哪份配置？"
```

Skill 提供用法和出处。你要求执行操作时，Agent 使用运行时提供的工具和权限模式。[内置资料](../reference/skill-format.md#skill-资料) · [工具权限](../how-it-works/permissions.md)

## 添加 Skill

在以下任一路径建一个包含 `SKILL.md` 的目录：

- `~/.kuku/skills/<name>/` — 个人工作流
- `<workspace>/.kuku/skills/<name>/` — 仓库专用工作流

开启自动发现后，kuku 还会扫描其他用户级和项目级点目录下的 `skills/`（例如 `.claude/skills/`）。要一起分发多个 Skill，可将各自的目录放到[包](../reference/package-format.md)内的 `skills/` 下，并在包根目录添加 `kuku.toml` 清单。[Skill 格式](../reference/skill-format.md)

## 检查是否被发现

```bash
kuku skills list
kuku skills show <name>
```

如果列表里没看到单独安装的 Skill，请检查[目录发现配置](../reference/config.md#discovery)。如果缺少包内的 Skill，请检查 [`plugin.enabled`](../reference/config.md#plugin)。

## 运行时使用 Skill

模型用 `list_skills` 或 `search_skills` 查阅当前的名称与简介，用 `use_skill` 加载指令。Agent 加载或用户明确选用后，Skill 正文才进入模型上下文。

也可以在 `kuku run` 里直接用斜杠前缀指定某个 Skill——kuku 会加载它，并把后面的文本作为你的提示词：

```bash
kuku run "/skill:tdd implement login"
```

单次运行想彻底关闭 Skill 工具和斜杠加载：

```bash
kuku run --no-skills "task"
```

Skill 只用来指导模型怎么做事，不会扩大权限，也不能绕过工具审批规则。
