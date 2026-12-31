# 专项验收

日常检查按[测试指南](testing.md)选择，仅在改动需要对应证据时再运行本页配方。所有命令均在待测 checkout 下执行，每次付费尝试使用唯一的 `--run-id`；各子命令参数通过[验收脚本](../../../scripts/acceptance/run.py)的 `--help` 查看。

| 验收场景 | 跳转章节 |
| --- | --- |
| TUI 动态流录制回放 / 双人 tmux 联调 | [TUI 录制与回放](#tui-录制与回放) · [共同观察 TUI 运行（可选）](#共同观察-tui-运行可选) |
| 安装版终端、浏览器交接、在线升级、桌面 IME 与付费交接 | [安装验收操作](#安装验收操作) |
| 工作区日志夹具、命令输出规则与长任务 Job | [工作区执行验收](#工作区执行验收) · [命令输出与长任务验收](#命令输出与长任务验收) |
| 原始 Benchmark、FrontierHarness 与竞品严格对照 | [原始 Benchmark 任务](#原始-benchmark-任务) |
| 资源占用、大型会话压测、真实协议与预算账本 | [资源测量](#资源测量) · [真实协议验收](#真实协议验收) · [凭据与运行产物](#凭据与运行产物) |

## TUI 录制与回放

在工作区打开 `kuku`，用 `/resume` 即可观察运行中的 Session 或回看历史会话。正式 TUI 会实时跟随新输出，打开会话不发起模型请求；但持久化历史只保留完成后的结果，不含临时流式文本与过程进度。

若需在 UI 改动前后对比同一段动态流，先构建可选的 `ui-lab` 开发特性并录制一小段交互（每次录制使用新文件）：

```bash
cargo build --locked -p kuku-app --features ui-lab --bin kuku
target/debug/kuku lab --record target/session.jsonl
target/debug/kuku lab --replay target/session.jsonl
```

- **录制方式**：启动真实 TUI 并沿用常规[连接与工作区选项](../reference/cli.md#连接与工作区选项)，用 `/resume` 接入或发送测试 Prompt，正常退出即可落盘（真实提交可能产生费用或执行工具）。
- **隐私边界**：录制文件含客户端快照、近期历史与带时间戳的增量更新（含流式输出和工具结果）。Memory 快照会剔除笔记正文与编辑记录，但对话、工具结果及切换过的其他 Session/Agent 仍可能携带隐私数据——请私有保管，未经审查切勿提交或分享。

离线回放使用同一套 TUI 按当前终端尺寸渲染：按 **Space** 暂停/继续，按 **R** 重播，按 **Esc** 退出，播完停在最后一帧。回放只展示 Session 事件，无法还原未发送草稿、按键输入或本地菜单，这些交互需直接在正式客户端验证。跨版本对比时固定同一份录制文件和终端尺寸，再缩窄窗口核对换行。

默认构建不含录制与回放，仅显式录制才启动写入线程；若写盘跟不上，录制会自动停止，真实会话不受影响。用以下测试验证受控本地服务、流式输出与离线回放：

```bash
cargo test --locked -p kuku-tui --features ui-lab --lib recording
python3 scripts/acceptance/run.py interactive --cases ui-lab
```

## 共同观察 TUI 运行（可选）

在待测 checkout 启动专用 tmux server，以启用颜色、允许 kuku 通过终端剪贴板复制，并隔离个人 tmux 配置的按键绑定：

```sh
cargo build --locked -p kuku-app --bin kuku
review_dir="$(mktemp -d "$PWD/target/kuku-review.XXXXXX")"
ln "$PWD/target/debug/kuku" "$review_dir/kuku"
tmux -L kuku-review -f /dev/null new-session -d -s kuku-review -c "$PWD"
tmux -L kuku-review set-option -g default-terminal tmux-256color
tmux -L kuku-review set-environment -gu NO_COLOR
tmux -L kuku-review set-option -t kuku-review mouse on
tmux -L kuku-review set-option -s escape-time 10
tmux -L kuku-review set-option -s set-clipboard on
```

在专用 server 层设置色彩，新窗口也会自动继承。若外层真彩色终端报告 `xterm-256color`，在 tmux 内启动客户端前追加：

```sh
tmux -L kuku-review set-option -as terminal-features ',xterm-256color:RGB'
tmux -L kuku-review set-environment -g COLORTERM truecolor
```

启动预览，先检查颜色转义序列，再接入会话：

```sh
tmux -L kuku-review respawn-pane -k -t kuku-review \
  "$review_dir/kuku" --workspace "$PWD"
tmux -L kuku-review capture-pane -pe -t kuku-review
tmux -L kuku-review attach -t kuku-review
```

硬链接用于固定可执行文件，防止后续 Cargo 重建覆盖 `target/debug/kuku` 后导致运行中的客户端无法启动受管服务。客户端与服务退出前保留该路径；下一轮重建时新建固定路径。

- **联调与排查**：等待 `Ready`（或完成自动打开的模型配置）后，一方操作复现，另一方读取同一 pane 并用 `kuku events SESSION_ID --limit 40` 核对事件。前后对照须隔离窗口、夹具副本、数据目录与显式服务配置并固定终端尺寸；颜色或 Alt 键异常时排查 `TERM`、`NO_COLOR` 及 `tmux -L kuku-review list-keys -T root`（[终端操作](../reference/cli.md#终端界面) · [远程连接](../guides/run-the-server.md#显式启动服务)）。
- **复制与剪贴板**：普通终端文本选择用 tmux 复制模式（`Ctrl+B [`）。若希望鼠标拖选直接进入复制模式，运行 `tmux -L kuku-review bind-key -T root MouseDrag1Pane copy-mode -M`；开启 Windows 互操作的 WSL 可用 `tmux -L kuku-review set-option -s copy-command 'iconv -f UTF-8 -t UTF-16LE | clip.exe'` 写入 Windows 剪贴板。验证 kuku 自身选区行为时保持默认绑定不变。

## 安装验收操作

未指定 `--binary` 或 `--archive` 时，[安装客户端验收入口](testing.md#安装客户端验收)会一并构建调试版客户端与 PTY 辅助程序。仅浏览器场景需要仓库指定的 Node.js 24（见 `apps/web/.nvmrc`）与内嵌 Web 资源。验收会在 checkout 之外建立独立的安装目录、服务数据目录和工作区（可用 `--scratch-base` 指定），运行记录包含二进制哈希、终端类型与所选场景。

| 验收目标 | 运行 `python3 scripts/acceptance/run.py interactive` 时附加的参数 |
| --- | --- |
| 聚焦原生终端冒烟 | `--binary PATH_TO_BINARY --native-smoke` |
| 可选开发构建的浏览器交接 | `--binary PATH --browser`（需启用 `embedded-web-assets` 构建的二进制） |
| 工具运行期间升级 | `--archive NEW_ARCHIVE --upgrade-from OLD_ARCHIVE` |
| Linux 桌面与 IBus | `--archive ARCHIVE --desktop` |
| Windows Terminal | `--archive ARCHIVE --desktop --windows-terminal WINDOWS_TERMINAL_EXE` |

仅跑图形场景时用 `--desktop-only` 替代 `--desktop`。若需在托管桌面重跑 Windows Terminal 验收，手动触发 CI 并传 `platform=windows-desktop`（使用调试版客户端运行桌面场景）。

各项环境前置条件如下（[安装场景](../../../scripts/acceptance/interactive.py) · [桌面夹具](../../../scripts/acceptance/desktop)）：

- **浏览器检查**：按 [CI](../../../.github/workflows/ci-platform.yml) 准备 Playwright Chromium。
- **升级检查**：升级前后的包均须支持持久化 Session，核对重启延后、工具仅完成一次、替换后的新服务能重开同一 Session。
- **图形与 IME 检查**：Linux 需 Docker，运行于隔离的 Xvfb / Xfce Terminal 与 IBus；Windows 需专用活动桌面、独立剪贴板、Pillow、预期键盘布局/快捷键及 Microsoft Pinyin（覆盖中文组合输入）。缺失的 IME 覆盖须与通过项分开记录。

跨版本对比画面时固定夹具输入与终端网格尺寸：先生成多 Turn 结算用例，再用另一二进制回放（不发模型请求）：

```bash
python3 scripts/acceptance/interactive.py --binary PATH_TO_BINARY --bridge PATH_TO_PTY_HELPER \
  --directory REVIEW_RUN --cases release-review
python3 scripts/acceptance/interactive.py --binary PATH_TO_OTHER_BINARY --bridge PATH_TO_PTY_HELPER \
  --replay-review REVIEW_RUN/release-review --renderings comparison.json
```

测量流式延迟与排版时，各构建使用独立临时目录和同一夹具。原生剖析记录首个可见文本与突发输入回显，Rust 剖析直接测量 Markdown 排版（[流式夹具](../../../scripts/acceptance/interactive_stream.py)）：

```bash
python3 scripts/acceptance/interactive.py --stream-profile --binary KUKU_BINARY --bridge NATIVE_PTY_HELPER --directory SCRATCH_DIR
cargo test --release -p kuku-tui stream_layout_profile -- --ignored --nocapture
```

### 付费安装验收

用 `--expected-revision` 锁定 Git 提交（`--intent` 必填），用 `--expected-version` 锁定发行版本号。两种付费模式都会在预留预算前核验安装二进制与指定值一致。

需使用已授权的[账本与凭据文件](#凭据与运行产物)。真实交接场景验证实际文件修改与测试结果、工具运行中更换客户端，以及终端、浏览器与脚本客户端间的交接，结果见 `live-result.json`（[真实场景](../../../scripts/acceptance/interactive_live.py)）。**注意**：`--archive` 必须是**启用 `embedded-web-assets` 构建的包**（标准 GitHub Release 包不含前端资源，会直接报错），且须预先安装 Playwright Chromium：

```bash
python3 scripts/acceptance/run.py --run-id LIVE_RUN_ID interactive \
  --archive ARCHIVE --live --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

用 `--intent deepseek` 或 `--intent openrouter` 通过真实模型验证原生回复、代码编辑与独立委派。选定场景、锁定路由并在预留预算前核对安装版本；验收发行包时将 `--binary` 替换为 `--archive`：

```bash
python3 scripts/acceptance/run.py --run-id INTENT_RUN_ID interactive \
  --intent openrouter --intent-case delegation --binary PATH_TO_BINARY \
  --intent-model MODEL --intent-effort EFFORT --intent-upstream UPSTREAM \
  --expected-revision EXPECTED_GIT_COMMIT --scratch-base PATH_OUTSIDE_CHECKOUT \
  --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

- **产物与限额**：`intent/result.json` 记录用例检查、画面捕获、用量及已确认路由；运行器限制请求数与输出（含重试）。
- **付费 `release-review` 与回放**：须显式传入授权的 `--intent-max-requests` 和 `--intent-max-output-tokens`。如需保留 Session 供回放，直接调用[原生 intent 脚本](../../../scripts/acceptance/interactive_intent.py)并传入 `--case release-review --keep-session --scratch-base PATH_OUTSIDE_CHECKOUT` 及对应限额（`--scratch-base` 为必填项，且须位于源码树之外；其余路径与路由必填参数见 `python3 scripts/acceptance/interactive_intent.py --help`），输出中的 `scratch_path` 即为回放输入。

人工实操结果须单独记录：在源码树外安装候选版本，验证真实文件修改与测试结果，再于浏览器和另一终端重开同一 Session，并按实际体验过的平台记录 IME、粘贴、复制与缩放表现。

## 工作区执行验收

通过 SDK 或已安装 TUI 运行同一原生日志夹具，核对精确报告、命令事实及重开后可复现该报告的命名值。默认采用可控 Provider 与隔离的产品 `PATH`（[工作区夹具](../../../scripts/acceptance/workspace.py)）：

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py workspace --sdk target/debug/examples/session_task
python3 scripts/acceptance/run.py workspace --binary PATH_TO_BINARY
```

- **本地包与交接**：验收本地发行包用 `--archive`；配合 `--sdk` 加 `--handoff-only` 验证命名报告向独立审查者的交付（Windows 上使用 `.exe` 路径）。
- **真实模型运行**：选 `--provider deepseek` 或 `--provider openrouter`，传入配套 `--secrets`、`--ledger`、目标模型与推理等级（OpenRouter 需精确端点时加 `--upstream`）。`workspace/result.json` 中未确认的实际路由与推理等级保持未知，已确认路由不符则直接失败。

### 命令输出与长任务验收

遵循[命令输出契约](../architecture/workspace-execution.md#命令输出处理)，复用现有工具、Session 和安装客户端夹具：

| 边界 | 验证要点 |
| --- | --- |
| 原生命令调用 | 参数中的空格、引号和 Unicode 保持字面值；对照授权调用、实际效果与 TUI 标题 |
| 输出形态与失败 | 对比模型可见视图与完整保留输出；大结果暴露可用检索路径，失败结果保留关键诊断与采集完整性 |
| 搜索与输出规则 | 覆盖跨帧匹配、授权、取消、截断与通用回退；对照原始采集解析诊断引用，并验证重开后的接纳视图 |
| Job 与长任务 | 覆盖快速结束、后台晋升、取消与单一终态结果；包含一个持续推进的慢 Job 和一个存在明确阻塞的静默 Job |

真实任务评估遵循以下控制变量与记录口径（可控夹具测“模型能收到什么”，带预算的真实任务测“模型如何选择”）：

- **固定变量与拆解对比**：保持模型、推理等级、工具、预算、环境与判定器一致；先独立变动 Prompt 与输出视图，再对比组合改动。
- **任务组合与泛化**：对比短直出任务、适合 `run_js` 的任务及较长 Job/验证任务，并另留两项未参与 Prompt 调优的任务用于检验泛化。
- **必录指标**：记录原始判定器结果、重试、重复检查、Provider 用量与缓存读取、延迟、峰值 RSS 及保留输出字节数。

## 原始 Benchmark 任务

[用例清单](../../../scripts/acceptance/cases.json)维护用例 ID、源码版本与上游镜像。一律使用原始任务指令、环境与判定器，在具备 Git 和 Docker 的 Linux 环境中运行。消耗模型预算前先跑预检，检查未改动环境和原始 oracle；判定器依赖或镜像出错归类为基础设施失败。

```bash
python3 scripts/acceptance/run.py list
python3 scripts/acceptance/run.py --run-id cancel-environment benchmark --case cancel-async-tasks --mode preflight
```

真实运行 Legacy Terminal-Bench 前构建 `session_task`，传入 `--sdk-binary`、`--config`、`--connection`、`--model` 及[预算参数](#凭据与运行产物)。任务成败以原始判定器为准，判定结果须与 SDK 退出状态、产物和清理结果分开记录；排查超时时分别检查 Agent 时限、监控进程结果、持久化 Session 证据与判定结果。

本地离线验证持久化证据使用 `inspect`：

```bash
python3 scripts/acceptance/run.py inspect --sdk-result SDK_REPORT --session-data SESSION_DATA
```

容器产出的报告通过 `--container-data` 指定挂载前缀。检查器核验有序记录、调用/结果配对、接纳视图、保留输出引用与关闭证据。若检查要求非空且无积压的 SDK 流式观测，在 `inspect`、`live` 或真实 benchmark 命令上加 `--require-streaming`。

### FrontierHarness 公开样本

对锁定的 `frontier` 套件运行预检，确认未改动提交无法通过原始评分器（准备 Docker 镜像与评分依赖可能需要联网）：

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py --run-id smoke-regex benchmark --suite frontier --case regex-log --mode preflight
```

真实运行从 `--sdk-binary`、`--pi-prefix`、`--codex-prefix` 中择一。脚本会生成配置，并用宿主计量器和 `--case-cap-usd` 控费。固定上游，记录模型、推理等级、输出/请求/时间上限及授权共享账本；每个用例使用新运行 ID。历史样本与复现细节见[样本报告](../../../scripts/acceptance/results/frontier-sample.md)。

### 本地严格 Kuku–Pi 对照

使用支持 cgroup v2 与 `memory.peak` 的 Linux Docker。双边保持全新容器、原始任务与判定器、相同的锁定模型/推理等级，以及一致的请求、时间、CPU、内存和花费上限（严格默认：1 CPU、2 GiB 内存、无 swap）。比较耗时须在同一空闲宿主机运行，多次重复时交替启动顺序；TUI 观察另行记录。

准备隔离的 Pi npm 前缀（使用 `--save-exact --ignore-scripts --no-audit --no-fund` 安装目标版本 `@earendil-works/pi-coding-agent` 并保留 `package-lock.json`，需兼容的 Linux Node.js 22.19+）与 release 版 `session_task`，对同一用例配对运行并导出：

```sh
cargo build --release --locked -p kuku --example session_task

python3 scripts/acceptance/run.py --run-id KUKU_RUN_ID benchmark \
  --suite frontier --case CASE_ID --mode live --provider deepseek --require-resource-evidence \
  --max-output-tokens 131072 --case-cap-usd AUTHORIZED_CASE_CAP_USD \
  --ledger PATH_TO_AUTHORIZED_LEDGER --secrets PATH_TO_CREDENTIAL_FILE \
  --sdk-binary target/release/examples/session_task

python3 scripts/acceptance/run.py --run-id PI_RUN_ID benchmark \
  --suite frontier --case CASE_ID --mode live --provider deepseek --require-resource-evidence \
  --max-output-tokens 131072 --case-cap-usd AUTHORIZED_CASE_CAP_USD \
  --ledger PATH_TO_AUTHORIZED_LEDGER --secrets PATH_TO_CREDENTIAL_FILE \
  --pi-prefix PATH_TO_ISOLATED_PI_PREFIX

python3 scripts/acceptance/benchmark_compare.py \
  --kuku benchmarks/acceptance/KUKU_RUN_ID --pi benchmarks/acceptance/PI_RUN_ID \
  > benchmarks/acceptance/comparison.json
```

导出工具会先校验双边输入匹配，再报告判定结果、耗时、请求与花费、Harness RSS、容器峰值内存、CPU 及 OOM 事件。缺失的测量值保持未知；随导出结果记录资源限制、构建 profile、SDK 哈希与全部尝试。

### 本地严格 Kuku–Codex 对照

准备隔离且锁版的 `@openai/codex` npm 安装前缀（保留 `package-lock.json`），并将选定的 `deepseek-flash` 模型目录条目放入该前缀下的 `deepseek-flash-models.json`（见 [DeepSeek 的 Codex 接入指南](https://api-docs.deepseek.com/quick_start/agent_integrations/codex/#option-2-edit-the-configuration-file-manually)）。

沿用上述对照参数，两组均附加 `--wire openai-responses`；Kuku 传 `--sdk-binary`，Codex 传 `--codex-prefix PATH_TO_ISOLATED_CODEX_PREFIX`。用 `benchmark_compare.py --kuku RUN_DIRECTORY --codex RUN_DIRECTORY` 导出对比，并记录二进制、npm lockfile 和模型目录的哈希。

| 对比维度 | 唯一变更输入 | 导出参数 |
| --- | --- | --- |
| Prompt | `--prompts-dir` | `--baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| 推理等级 | 直连 DeepSeek 的 `--reasoning-effort` | `--compare-effort --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| SDK 构建 | `--sdk-binary` | `--compare-sdk --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |

其余设置保持一致。测试命令时限或请求字节上限时，对照双方须固定相同的 `--max-command-seconds` 与 `--max-request-bytes`。只有核实了已提交的容量切换与保留输出引用，才能报告该次运行实际触发了上下文恢复（[对照导出脚本](../../../scripts/acceptance/benchmark_compare.py)）。

## 资源测量

```bash
python3 scripts/acceptance/run.py metrics --profile release
python3 scripts/acceptance/run.py metrics --profile release --cpu-count 1 --address-space-mib 512
```

[资源测量程序](../../../crates/kuku/examples/resource_probe.rs)在可控 Provider 下运行公开 SDK 负载，覆盖空闲 Agent、队列追加、重开、输出保留与共享脚本 worker 压力，具体负载见 `metrics --help`。Linux 上可选的 CPU 亲和度覆盖调用方及其子进程，地址空间上限按单进程生效；进程采样支持 Linux 与 Windows。

通过 `caller.json` 对比构建配置、阶段、进程限制与负载。将 SDK 指标与工具子进程、文件系统字节分开统计；准备阶段耗时取自持久化准备事实，未采样值保持未知。除任务结果外，还须检查 `measurements_complete`。

### 大型会话压测

```bash
python3 scripts/acceptance/run.py metrics --profile release --long-session-mib 500
```

该合成负载不产生付费请求：生成大型日志后于另一进程重开，以验证历史读取、锚点与回退行为（调试夹具时先用较小规模）。在匹配的负载、缓存条件、构建 profile 与进程限制下对比 `fixture.json` 和 `caller.json`。运行会保留生成数据，开跑前先检查磁盘剩余空间。

## 真实协议验收

选择能回答测试问题且已获授权的连接、模型与协议，用最小负载确认该路由行为：例如验证真实续接只需一次流式工具调用并回传结果；验证跨 Provider 委派时，再在相关连接上添加独立 Agent。[连接配置](../reference/config.md)

流式参数组装、错误处理、回放与协议原生工具续接均先由可控 `protocol` 套件验证。真实调用须记录已确认上游、请求参数以及 Provider 回报的参数和用量，未回报值保持未知。比较路由时固定模型、推理等级、负载与预算，并分开测量冷请求和持续 Session。

运行 `live` 时传入 `--config`、`--sdk-result`、`--session-data`，在 `--` 后附带 SDK/CLI 调用方，同时用 `--secrets` 传凭据文件、用 `--ledger` 传授权账本。选择脚本会核验调用方记录的持久化证据；付费规则见[凭据与运行产物](#凭据与运行产物)。

## 凭据与运行产物

凭据使用 Git 仓库外的独立私有文件。维护者本地默认路径为 `/code/.secrets/kuku-acceptance.env`（目录权限 `700`，文件权限 `600`），其他机器可通过 `--secrets` 指定任意仓库外私有路径。其中 `KUKU_TEST_DEEPSEEK_API_KEY` 与 `KUKU_TEST_OPENROUTER_API_KEY` 归属各自服务；加载时不得打印内容或启用 shell 跟踪。[凭据配置](../reference/config.md)

发起付费尝试前，先记录授权花费、请求与输出上限、超时和重试策略（重试同样受限）。使用对应服务的授权账本，不同授权独立建账；每次授权只初始化一次账本并保留完整历史：

```bash
python3 scripts/acceptance/run.py budget init --ledger LEDGER \
  --authorization AUTHORIZATION_REF --limit-usd AUTHORIZED_USD --opening-spent-usd 0
python3 scripts/acceptance/run.py budget show --ledger LEDGER
```

`live` 与 Terminal-Bench 真实运行必须提供 `--reserve-usd` 和 `--reservation-reason`，预留额按保守单价覆盖所有获准尝试；Frontier 真实运行使用宿主计量器与 `--case-cap-usd`；付费 `interactive` 与 `workspace` 必须显式传入凭据和账本。调用方 SDK 与中转计量器各自执行硬限制——单靠花费上限无法约束生成长度。

失败、未完成或未回报用量的尝试保留全额预留，直到有证据支持结算，缺失用量保持未知。核对证据后再释放未用预留额，并写明结算依据：

```bash
python3 scripts/acceptance/run.py budget settle --ledger LEDGER --entry RUN_ID \
  --cost-usd AMOUNT --basis provider_reported --evidence PATH_TO_EVIDENCE
```

按需选用 `--basis token_estimate` 或 `conservative_upper_bound`。发起下一次请求前核查剩余授权，每次复跑使用新运行 ID；Provider 请求内容、凭据和 Session 日志一律保持私有。
