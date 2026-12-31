# Package 格式

启用[包发现](config.md#plugin)后，kuku 将用户包与项目包中的 [Skill](skill-format.md) 纳入目录。当前 Package 仅分发 Skill，清单不支持 `[hooks]`、`[tools]` 等其他顶层表。

## 目录位置与结构

扫描 `<data-dir>/packages/`（默认 `~/.kuku/packages/`）与 `<workspace>/.kuku/packages/` 下的直接子目录；每包含一份 `kuku.toml` 清单，每个 Skill 占一个子目录：

```text
.kuku/packages/reviews/
├── kuku.toml
└── skills/
    └── review-tests/
        └── SKILL.md
```

## `[package]`

```toml
[package]
name = "reviews"
version = "1.2.0"
```

| 字段 | 要求 |
|---|---|
| `name` | 必填。以 ASCII 小写字母开头，≤ 64 个 ASCII 小写字母、数字或连字符。 |
| `version` | 必填。字符串。 |

- 顶层仅允许 `[package]`，表内可附描述性元数据。无清单目录跳过；清单无效导致包发现失败。
- 同 `name` 项目包整体替换用户包（即使不含 Skill）；跨包同名 Skill 项目优先。运行 `kuku skills list` 查看最终目录。
