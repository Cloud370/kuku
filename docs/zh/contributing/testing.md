# 测试指南

在待测 checkout 运行[验收脚本](../../../scripts/acceptance/run.py)。脚本需要 Python 3.10+，会记录实际选择的检查和证据。

## 选择验证范围

日常开发和 CI 使用可控的 Provider 夹具。需要验证真实上游的行为时，再做[真实 Provider 验收](testing-advanced.md#真实协议验收)，例如验证认证、路由、用量回报或模型在任务中的表现。

| 改动 | 检查 |
| --- | --- |
| 仅文档 | [文档检查](#文档检查) |
| Rust 行为和公开契约 | `python3 scripts/acceptance/run.py contract --since HEAD` |
| Provider 编码、流式处理、回放或设置 | `python3 scripts/acceptance/run.py protocol` |
| 准备集成的 Rust 改动 | `python3 scripts/acceptance/run.py integration --since origin/main` |
| 交互组件、对话排版、配色或工具展示 | [TUI 录制与回放](testing-advanced.md#tui-录制与回放) |
| TUI 输入、Session 导航、服务发现、内嵌浏览器或打包 | [安装客户端验收](#安装客户端验收) |
| 验收脚本或夹具工具 | `python3 -m unittest discover -s scripts/acceptance -p 'test_*.py'` |

使用 `--since BASE` 检查从当前分支与 `BASE` 的共同祖先起的改动，包含已暂存、未暂存和未被忽略的未跟踪文件。检查本地修改用 `HEAD`，检查整批改动用目标分支。[CI 计划](../../../scripts/acceptance/ci_plan.py)对终端改动选择 TUI、CLI 和应用程序，对客户端库或服务端改动选择所有宿主 crate，对 SDK、共享文件和未分类的改动检查整个工作区。省略 `--since` 可做全工作区检查。

格式化修改过的 Rust 文件后跑一次 `integration`。它依次做只读格式检查、所选包所有目标的 Clippy 零警告检查和同范围的 `contract`。Clippy 和测试都启用 `kuku/test_support`。全工作区检查包含受该 feature 控制的运行时测试。`protocol` 使用可控 Provider 夹具，不产生付费调用。

只跑受 feature 控制的 Provider 和 Session 执行集成测试时，使用以下命令。

```bash
cargo test -p kuku --features test_support --test provider_integration --test session_execution
```

合并前，确认待合版本通过就绪 PR 选定的检查。PR 检查应能发现改动边界上的独有问题。状态和渲染变体由 Rust 测试覆盖。Linux 验证共用的 Unix 行为和有代表性的 PTY 交互。Web 客户端或共用 HTTP 契约变化时，用同一份构建验证浏览器交接。应用程序和 PTY 辅助程序沿用合约测试的 Cargo 包选择。

涉及原生文件、进程、服务启动和控制台的改动在 Windows 验证。涉及 macOS 的进程和目录实现、终端后端或平台依赖时加跑 macOS。通用验收脚本在 Linux 跑一次，桌面特有行为在对应平台验证。每周检查覆盖完整平台矩阵。[发布流程](release.md)会为候选版本运行合约测试和安装包验收。

## 性能与缓存检查

按改动影响的路径选择检查，复用现有的[验收夹具和测量方法](testing-advanced.md)。常规 CI 使用结果可重复的检查，无需访问真实模型服务。

- **[什么进入上下文](../architecture/core-direction.md#什么该进入模型上下文)。** 改动提示词或工具返回内容时，对比模型第一次看到了什么、到任务完成时上下文增长了多少，统计后续补读和模型请求次数。分别用需要汇总数据和需要查阅原文的任务验证。核对答案是否正确、遗漏是否说明、相关细节能否继续查看。 至少有一项任务不指定工具。确认缩短文件或脚本内容时不会把正文当成运行时回执。以相同目标、参数、账户、来源和策略对照直接调用与脚本调用的权限裁决。重启后复核待审批的直接调用，原脚本运行环境消失时使其审批失效。
- **上下文变化。** 捕获同一 Agent 发给供应商的连续请求。比较固定指令、工具定义及顺序、先前提交的消息和工具结果。检查后台更新后的下一轮以及重开后的续接。即使上下文段 ID 变化，无必要地改写前缀也应使测试失败。确需重建时，验证原因和保留的前缀。[缓存连续性](../architecture/core-direction.md#持久事实与缓存连续性)
- **模型成本。** 改动涉及请求时，分别统计前台和后台调用，计入子 Agent 和重试。分开记录未缓存输入、缓存读取、缓存写入和输出。比较缓存可用时的续接成本与完全未命中的成本。标明估算值和缺失的测量值。供应商的实际命中率记录在实测证据中。
- **高频路径。** 用同一工作负载做前后对比。按需测量首屏、输入延迟、大 Session 恢复、慢盘读写、峰值内存或空闲 CPU 占用。检查处理量如何随历史长度或 Agent 数量变化。保留持久化保证和权限检查。 涉及工具时，分别测量目录准备、连续 Step 和下一个 Turn。短预览、全量搜索和连续翻页既要测模型看到的字节数，也要测底层的实际工作量。

在 PR 中报告结果和仍有的取舍。依赖变更附上相关[依赖图对比](code-style.md#依赖)。

## 安装客户端验收

开发时选择相关场景。省略 `--cases` 可运行完整的可控终端场景。

```bash
# 首次检出或依赖锁文件变化后运行一次，使用 Node.js 20.15 或更高版本
npm ci --prefix scripts/acceptance --ignore-scripts --no-audit --no-fund
python3 scripts/acceptance/run.py interactive --cases statusline
python3 scripts/acceptance/run.py interactive --binary PATH_TO_BINARY --cases statusline
```

这些检查通过 PTY 或 ConPTY 驱动真实客户端与服务。普通模型回复和工具调用交给本机回环地址上的 aiMock，kuku 维护交互场景和断言。只有需要指定协议字节或模拟故障的用例才直接构造协议响应。网关只供测试使用。原生冒烟、浏览器交接、发行包、安装升级、桌面输入和回放见[安装验收操作](testing-advanced.md#安装验收操作)。

## 测试归属与证据

单元测试靠近源码，集成测试在 `tests/` 下按领域组织。复用现有夹具，在拥有该行为的层验证不变量。例如 Provider 测试验证重试时序，Session 测试验证中断和恢复。

在 `benchmarks/acceptance/<run-id>/result.json` 查看源码版本、feature、实际命令、退出状态和证据路径。检查有界日志、存在时的失败摘要，以及终端场景的 `installed-interactive.log`。采集到的构建耗时在 `target/cargo-timings/`。每个 worktree 使用独立的 Cargo target，引用安装验收前核对二进制版本。

报告实际运行、通过、失败或跳过的内容。分别说明可控场景覆盖、原生平台结果和人工体验。通过持久化记录和夹具断言核对工具效果与清理。对外分享有界证据，保护凭据、私有请求和 Session 内容。

[专项验收](testing-advanced.md)说明如何选择 Benchmark 和资源测量场景，以及如何运行已授权的真实 Provider 验收。

测试等待模拟供应商、进程或日志事件时，为准备阶段设置单独的有界等待。产品的执行期限通过操作本身或其回执验证。

## 文档检查

回读改动，检查本地链接和锚点，并核对中英文含义一致。运行 `git diff --check`。如果调整入口或导航，同时检查 [README](../../../README.md)、[文档入口](../../index.md)、[英文首页](../../en/index.md)和[中文首页](../index.md)。
