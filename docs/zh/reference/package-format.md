# Package 格式

启用[包发现](config.md#plugin)后，kuku 会将用户包和项目包中的 [Skill](skill-format.md) 纳入目录。

## 目录位置与结构

kuku 扫描 `<data-dir>/packages/`（默认 `~/.kuku/packages/`）和 `<workspace>/.kuku/packages/` 下的直接子目录。每个包都有一份 `kuku.toml` 清单，每个 Skill 各占一个目录。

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

清单顶层只接受 `[package]`，可以在表内添加描述信息。上面两个字段都必填。`name` 以 ASCII 小写字母开头，最多 64 个字符，只能使用 ASCII 小写字母、数字和连字符。`version` 为字符串。kuku 会跳过没有清单的目录。清单无效会导致包发现失败。

清单中的 `name` 相同时，项目包会整体替代用户包，即使项目包没有提供任何 Skill。不同包提供同名 Skill 时，项目包优先于用户包。运行 `kuku skills list` 可查看最终目录。
