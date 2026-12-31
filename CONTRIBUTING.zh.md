# 参与 kuku 开发

[English](CONTRIBUTING.md)

欢迎以下类型的贡献：

- 修复 Bug
- 支持新的 LLM Provider
- 修复 Windows、macOS 或 Linux 平台专属问题
- 补齐缺失的标准行为
- 改进文档
- 补充测试覆盖

新增功能、较大重构或 API 变更，请先提交 Issue 与维护者对齐方案，再动手写代码。

Issue 和 PR 优先使用中文，英文同样欢迎。Commit 信息请遵循 [Conventional Commits](docs/zh/contributing/development.md#git-与平台规则) 规范。

## 代码风格

遵循[代码风格](docs/zh/contributing/code-style.md)，在编辑结束后一次性格式化改动过的 Rust 文件。

## 开发

```bash
# 构建
cargo build

# 运行工作区契约测试
python3 scripts/acceptance/run.py contract

# 运行 CLI
cargo run -- run say hello
```

## Pull Request

- **每个 PR 都必须关联一个 Issue。** 如尚无对应 Issue，请先新建；未关联 Issue 的 PR 会被直接关闭。
- 保持 PR 聚焦，每个 PR 只做一处逻辑完整的改动。
- 推送前按[测试指南](docs/zh/contributing/testing.md)完成必要验证。
- 按 PR 模板完整填写说明。

忽略上述规范的 PR 可能会被直接关闭。
