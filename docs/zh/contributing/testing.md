# 测试指南

在待测 checkout 下运行[验收选择脚本](../../../scripts/acceptance/run.py)。脚本需要 Python 3.10+，并会自动记录所选检查与验收证据。

## 选择验证范围

日常开发和 CI 统一使用可控 Provider 夹具。仅当待测行为依赖真实上游（如认证、路由、用量回报或模型实际任务表现）时，再运行[真实协议验收](testing-advanced.md#真实协议验收)。

| 改动范围 | 对应检查 |
| --- | --- |
| 仅修改文档 | [文档检查](#文档检查) |
| Rust 行为与公开契约 | `python3 scripts/acceptance/run.py contract --since HEAD` |
| Provider 编码、流式处理、回放或设置 | `python3 scripts/acceptance/run.py protocol` |
| 准备集成的 Rust 改动 | `python3 scripts/acceptance/run.py integration --since origin/main` |
| 交互组件、对话排版、配色或工具展示 | [TUI 录制与回放](testing-advanced.md#tui-录制与回放) |
| TUI 输入、Session 导航、服务发现、内嵌浏览器或打包 | [安装客户端验收](#安装客户端验收) |
| 验收脚本或夹具工具 | `python3 -m unittest discover -s scripts/acceptance -p 'test_*.py'` |

`--since BASE` 检查当前分支与 `BASE` 共同祖先以来的所有改动（含已暂存、未暂存与未忽略的未跟踪文件）：检查本地改动传 `HEAD`，检查整批改动传目标分支。[CI 计划](../../../scripts/acceptance/ci_plan.py)的选包规则为：终端改动选 TUI、CLI 和应用；客户端库或服务端改动选所有 Host crate；SDK、共享文件或未分类输入检查全工作区。省略 `--since` 则直接运行全工作区检查。

格式化改动过的 Rust 文件后，运行一次 `integration`：它依次执行格式只读检查、所选包全目标的 Clippy 零警告检查以及同范围的 `contract`，后两者均开启 `kuku/test_support`。全工作区检查包含受该 feature 控制的运行时套件。`protocol` 基于可控 Provider 夹具运行，不产生付费调用。

定向运行受 feature 控制的 Provider 与 Session 执行套件：

```bash
cargo test -p kuku --features test_support --test provider_integration --test session_execution
```

合并前，确认待合版本已通过所有就绪 PR 检查。增删 PR 检查项的原则是：只在能在改动边界捕获独立故障时保留。Rust 测试覆盖状态与渲染变体，Linux 覆盖共用 Unix 行为及代表性 PTY 交互，Web 与共享 HTTP 改动在同一份构建上追加浏览器交接检查。应用和 PTY 辅助程序复用契约测试的 Cargo 包选择。

涉及原生文件、进程、服务与控制台的改动须跑 Windows；涉及 macOS 进程/目录实现、终端后端或平台依赖时追加 macOS。可移植验收脚本在 Linux 验证一次即可，桌面特有行为在对应平台验证。每周定时任务跑全平台矩阵，[发布流程](release.md)另行对候选版本执行合约测试和发行包验收。

## 性能与缓存检查

按改动触及的路径选择检查项，复用现有[验收夹具与测量方法](testing-advanced.md)。常规 CI 对模型服务保持确定性且离线。

- **[进入上下文的内容](../architecture/core-direction.md#什么该进入模型上下文)**（改动 Prompt 或工具结果时）：
  - **上下文增长与查验**：对比模型首见内容与任务完成前的上下文增长，统计后续补读与模型请求次数；分别用“需要汇总”与“需要查阅原文”的任务验证答案准确性、已披露的遗漏及下钻查看能力，且至少包含一项不指定工具的任务。
  - **边界与权限对齐**：确认缩短文件或脚本内容不会伪装成运行时回执；以相同目标、参数、账户、来源与策略对照直接调用与脚本调用的权限裁决；重启后复核待审批的直接调用，并使失活脚本 VM 持有的审批请求过期。
- **上下文变化**（[缓存连续性](../architecture/core-direction.md#持久事实与缓存连续性)）：
  - 捕获同一 Agent 发给 Provider 的连续请求，对比固定指令、有序工具定义及先前提交的消息（含工具结果），实测后台更新后的下一 Turn 与重开后的续接。
  - 即使上下文段 ID 变化，无必要的前缀改写也必须判失败；确需重置时，验证其原因与保留前缀。
- **模型成本**：
  - 统计前台和后台调用总数（含子 Agent 与重试），分项记录未缓存输入、缓存读取、缓存写入与输出，对比热续接与冷未命中的成本差异。
  - 标明估算值与缺失测量项；真实 Provider 命中率记录在实测证据中。
- **热路径开销**：
  - 以同一工作负载做前后对比，按需测量首屏渲染、输入延迟、大 Session 恢复、慢盘读写、峰值内存或空闲 CPU，观察开销随历史长度或 Agent 数量的增长，同时不得削弱持久化与权限检查。
  - 工具改动须将目录准备与重复 Step、下一 Turn 分开度量；短预览、全量搜索与连续翻页既要测展示给模型的字节数，也要测底层实际工作量。

在 PR 中报告测量结果与残余权衡；涉及依赖变更时附上[依赖图对比](code-style.md#依赖)。

## 安装客户端验收

开发期按需挑选单个场景；省略 `--cases` 运行完整的可控终端套件。`aiMock` 终端夹具需 Node.js 20.15+；涉及 `--browser` 或构建 `apps/web` 时需 Node.js 24（见 `apps/web/.nvmrc`）。

```bash
# 首次检出或 lockfile 变更后运行一次（Node.js 20.15+）
npm ci --prefix scripts/acceptance --ignore-scripts --no-audit --no-fund
python3 scripts/acceptance/run.py interactive --cases statusline
python3 scripts/acceptance/run.py interactive --binary PATH_TO_BINARY --cases statusline
```

这类检查通过 PTY 或 ConPTY 驱动真实客户端与服务：常规模型回复和工具调用交给本机回环的 aiMock，交互场景与断言维护在 kuku 仓内；仅当用例需要精确控制协议字节或注入故障时才用原始协议夹具。该网关仅为测试依赖。原生冒烟、浏览器交接、发行包、包升级、桌面输入与回放见[安装验收操作](testing-advanced.md#安装验收操作)。

## 测试归属与证据

单元测试紧邻源码，集成测试在 `tests/` 下按领域组织，优先复用现有夹具。每条不变量落在拥有该行为的层验证，例如 Provider 测试验证重试时序，Session 测试验证中断与恢复。

在 `benchmarks/acceptance/<run-id>/result.json` 中查看源码版本、features、所选命令、退出状态与证据路径；排查细节看有界命令日志、失败摘要（如有）或终端场景的 `installed-interactive.log`。构建耗时报告（如已采集）位于 `target/cargo-timings/`。每个 worktree 保持独立的 Cargo target，将安装版二进制作为证据前先核对其源码版本。

如实报告实际执行、通过、失败或跳过的内容，分别说明确定性覆盖、原生平台结果与人工实操体验。通过持久化记录和夹具断言核对工具副作用与清理结果。对外只分享有界证据，严禁泄露凭据、私有请求及 Session 内容。

Benchmark 选取、资源测量以及已授权真实调用流程见[专项验收](testing-advanced.md)。

测试等待夹具 Provider、进程或日志事件时，为准备阶段设置独立的有界等待；产品自身的超时逻辑，须通过该操作的返回结果或持久化回执断言，并与测试准备阶段的等待上限分开。

## 文档检查

回读所有改动页面，检查本地链接与锚点有效，确认中英文含义一致，并运行 `git diff --check`。若涉及入口或导航变更，一并核对 [README](../../../README.md)、[文档入口](../../index.md)、[英文索引](../../en/index.md)与[中文索引](../index.md)。
