# 专项验收

日常检查按[测试指南](testing.md)选择。改动需要对应证据时再运行本页场景。使用待测 checkout，每次付费尝试使用唯一的 `--run-id`。[验收脚本](../../../scripts/acceptance/run.py)用各子命令的 `--help` 列出参数。

## TUI 试验场

运行 `kuku lab`，默认以「连续对话」自动播放离线场景 `flow`，依次演示提问、授权、后台导出、放大输出和最终结果。空格暂停或继续。F8 打开目录并定位到当前条目。Tab 切换交互组件和对话回放。按名称、ID 或工具搜索，用 Enter 或点击打开。Esc 返回当前样例。`--scene` 直达样例，只有对话回放接受 `--frame`。

```bash
cargo run --locked -p kuku-app --features ui-lab -- lab
```

用 `target/debug/kuku lab --scene review --style 4` 预览「专注」和墨色配色。用宽、窄两种窗口检查两轮对话。侧栏初始收起，F6 可打开。连续的常规调用合在一行，失败、部分完成、执行中和文件改动按原顺序单独显示。展开后核对诊断、结果和源码。用 F9 对比时检查草稿和回放帧是否保留。精简状态栏只作用于默认字段，日常客户端保持原样。

用 `target/debug/kuku lab --scene motion` 在连续对话中对比同一条 `run_js` 调用。点击「静止」「呼吸」「扫光」或「节拍」重播相同的输入和结果。默认选中「呼吸」。检查详情能否快速展开、平缓收起，脚本标题应留在原位。RGB 终端按显示列平滑扫光，较低色深的运行指示用呼吸代替。点击脚本或按 Enter 可亲自展开和收起，Ctrl+O 切换详情。样例放慢了播放节奏以便观察，不会重新执行脚本。只有该样例提供四种动效的切换。

同一次构建可以反复运行 `target/debug/kuku lab`。`flow` 自动播放，其他场景默认展示终态。加 `--frame 1` 可暂停在开头。用 `--scene review` 看调用失败与修正，`scripts` 看 `run_js` 子操作，`stream` 看未闭合的 Markdown，`agents` 看跨 Agent 的 Jobs，`decisions` 看提问与授权，`files` 看文件改动和冲突。按 `/` 搜索。

在 `--scene review` 的连续对话里按空格重播两轮排查，宽屏下按 `?` 查看帧号。输入框上方的小圆点在工具调用和流式回复之间持续呼吸，旁边的文字随进度更新。空间足够时，状态行与输入区底色之间留一行空白。暂停时呼吸也应停止。点开单条工具，先看结果再看源码，播放应继续。播放中用 Ctrl+O 展开全部，后续调用也应显示详情，回放继续。对照第一段 `run_js` 的搜索、读取失败和下一段的 CSV 分析。重播时保留该选择，方便从头查看两轮过程。

| 比较项 | 操作 |
| --- | --- |
| 回放 | `←` `→` 切场景，`R` 重播，空格播放或暂停，`[` `]` 逐帧，`Q` 退出 |
| 排版 | F9 在原栏位打开「对比样式」，暂停回放。←→ 或点击在同一帧预览，Enter 采用，Esc 取消。`--style` 的值分别为 `1` 连续对话、`2` 命令与脚本、`3` 精简过程、`4` 专注、`0` 当前客户端。 |
| 详情 | 点击工具，或用 ↑↓ 或 Tab 选择、Enter 展开和收起。用 PgUp/PgDn 或滚轮翻阅对话。Ctrl+O 展开或收起全部。`?` 在对话下方展开快捷键。 |
| 配色 | `C` 循环切换海盐、石墨和墨色。选中墨色时按 `P` 对比海盐和墨色，其他时候对比海盐和石墨。F9 保留当前配色。按 `1` 或 `2` 选用，Esc 返回。`T` 切深浅，`D` 切色深，F10 切界面语言。 |

真实对话在目标工作区运行 `target/debug/kuku lab --live`，支持常用[连接参数](../reference/cli.md)。它沿用正式客户端、模型、权限与会话历史，发送消息可能扣费和执行工具。顶部工具栏占整行，开关侧栏时位置不变。F9 打开相同的样式选择栏。选「当前客户端」可翻阅完整历史、打开已保存的输出。实验排版下 Alt+O 切换详情。Alt+C 和 Alt+T 预览配色与深浅。确认样式不会提交草稿或重新发起请求，选择只在本次运行有效。

点击工具或按 Enter，先看结果或失败原因，下面直接接脚本或命令。工具详情与 Markdown 正文共用代码排版。「连续对话」沿用正文底色，状态紧跟工具标题。标题、结果和源码之间各空一行。只有多行代码加细框，宽度随内容和可用空间调整。短命令在正文中用提示符引出。「命令与脚本」展示工具 ID、实际命令、脚本预览和行号。「精简过程」合并常规调用，保留运行中、失败和文件变更。单行命令省略行数。标题、状态和诊断各出现一次。空间足够时保持工具行位置。可同时展开两条工具，收起第一条时第二条应保持展开。

离线回放默认显示完整工作区。F6 开关侧栏，F7 切分区域，Alt+←/→ 切换 Agent。窄屏也能按 F5 查看 Jobs。选中任务即可看输出，Enter 放大，Esc 返回。运行中、失败和已完成的任务均为示例数据，不启动实际进程。底栏可以点击展开或收起全部详情。点击输入区或按 E 试写当前 Agent 的草稿，Enter 换行，Esc 返回。草稿只留在内存中。切换 Agent、查看任务或对比排版后，草稿应保留。

### 交互组件

目录中的 `question`、`approval`、`job-view` 直接定位到 `flow` 对应的帧并暂停。`sidebar` 定位到 `agents`，`job-stop` 定位到 `jobs`。按 `[` 后退、`]` 前进。播放时演示录制好的决定，操作面板时暂停。用 ↑↓ 和 Enter 回答问题，用 Y 或 N 处理授权。与录制一致时继续播放，选择其他答案或拒绝原本允许的请求后停止演示，按 R 重播。输入答复或搜索时，字符交给输入框。底部显示的操作也可点击。

用 `--scene model` 搜索模型，用 `--scene setup` 查看首次语言和供应商选择。组件内沿用正式操作。Alt+R 复位当前样例，F10 切换界面语言，Alt+C 和 Alt+T 切换配色和深浅，Alt+P 切换色深。F8 回到目录。

离线样例不接服务、凭据、剪贴板或任务执行器，答复只留在内存。新增交互样例时，先把客户端事实和操作加入场景，再标记对应帧，在目录登记 ID 和双语名称。独立配置页也复用同一工作区和正式操作。真实对话不加载这些样例。

### 快速迭代一个组件

1. 记录版本、场景 ID、帧、排版、配色、色深、语言和终端尺寸。写清问题以及应保持不变的内容。对照时停在同一帧。
2. 在[场景目录](../../../crates/kuku-tui/src/transcript/lab/scenes.rs)补事实，复用正式会话记录处理、Markdown、代码高亮和工具详情。保留稳定 ID、真实参数、结构化结果和可见断言。按需覆盖进行中、部分完成、失败和恢复。禁止把密钥、私有推理和真实用户记录放进样例。
3. 修改[排版](../../../crates/kuku-tui/src/transcript/lab/layout.rs)、[语义色](../../../crates/kuku-tui/src/theme/lab.toml)或对应正式组件。交互和视觉方案独立比较。复查宽窄屏、中英文、基础色和无色终端。复用实验配色时，把对应小节的内容复制到 `[theme.colors]` 下，设置相应的[深浅底色](../reference/config.md#终端偏好)。
4. 按改动选择下面的短测。回放验证呈现和本地交互，实际投递、权限执行和工具运行用安装客户端验收。

```bash
cargo test --locked -p kuku-tui --features ui-lab --lib transcript::lab
python3 scripts/acceptance/run.py interactive --cases ui-lab
```

第一条检查注册的会话工具、输入字段和脚本操作是否有对应样例。第二条构建试验版，验收离线操作，再用本地模拟 Provider 执行真实 `run_js`，暂停在流式回复中途，检查切换时草稿保留、请求不重复、最终回答一致。常规构建和日常验收不包含试验场。

## 安装验收操作

未指定 `--binary` 或 `--archive` 时，[安装验收入口](testing.md#安装客户端验收)一次构建调试版客户端和 PTY 辅助程序。仅浏览器场景需要仓库指定的 Node 版本和内嵌 Web 资源。安装位置、服务数据目录和工作区都在 checkout 之外，可通过 `--scratch-base` 选择位置。运行记录包含二进制哈希、终端类型和实际选择的场景。

| 目标 | 运行 `python3 scripts/acceptance/run.py interactive` 时附加的参数 |
| --- | --- |
| 原生终端冒烟 | `--binary PATH_TO_BINARY --native-smoke` |
| 可选开发构建的浏览器交接 | `--binary PATH --browser`，使用通过 `embedded-web-assets` 构建的二进制 |
| 工具执行期间升级 | `--archive NEW_ARCHIVE --upgrade-from OLD_ARCHIVE` |
| Linux 桌面和 IBus | `--archive ARCHIVE --desktop` |
| Windows Terminal | `--archive ARCHIVE --desktop --windows-terminal WINDOWS_TERMINAL_EXE` |

用 `--desktop-only` 替换 `--desktop` 可以只运行图形场景。需要在托管桌面上重跑 Windows Terminal 验收时，手动触发 CI 并选择 `platform=windows-desktop`。该任务使用调试版客户端运行桌面场景。

浏览器验收按 [CI](../../../.github/workflows/ci-platform.yml) 准备 Playwright Chromium。升级前后的包都要支持持久化 Session。核对重启延后、工具只完成一次，以及新服务能重新打开 Session。图形验收在 Linux 上需要 Docker，使用隔离的 Xvfb、Xfce Terminal 和 IBus。Windows 需要专用活动桌面、独立剪贴板、Pillow，以及夹具预期的键盘布局和快捷键。启用 Microsoft Pinyin 以覆盖拼音组合输入。分别记录实际通过的检查与缺失的 IME 覆盖。[安装场景](../../../scripts/acceptance/interactive.py) · [桌面夹具](../../../scripts/acceptance/desktop)

比较终端画面时保持夹具输入和窗口尺寸一致。生成一个多轮结算场景，再用另一个二进制回放，回放不发模型请求。

```bash
python3 scripts/acceptance/interactive.py --binary PATH_TO_BINARY --bridge PATH_TO_PTY_HELPER \
  --directory REVIEW_RUN --cases release-review
python3 scripts/acceptance/interactive.py --binary PATH_TO_OTHER_BINARY --bridge PATH_TO_PTY_HELPER \
  --replay-review REVIEW_RUN/release-review --renderings comparison.json
```

测量流式延迟和布局时，各构建使用不同临时目录和相同夹具。原生终端测量记录首个可见文本和突发输入回显，Rust 测量直接记录 Markdown 布局。[流式夹具](../../../scripts/acceptance/interactive_stream.py)

```bash
python3 scripts/acceptance/interactive.py --stream-profile --binary KUKU_BINARY --bridge NATIVE_PTY_HELPER --directory SCRATCH_DIR
cargo test --release -p kuku-tui stream_layout_profile -- --ignored --nocapture
```

### 付费安装验收

使用已授权的[账本与凭据文件](#凭据与运行产物)。发行包真实交接场景核对实际文件修改和测试结果、工具执行期间更换客户端，以及终端、浏览器和脚本客户端之间的交接。证据见 `live-result.json`。[真实场景](../../../scripts/acceptance/interactive_live.py)

```bash
python3 scripts/acceptance/run.py --run-id LIVE_RUN_ID interactive \
  --archive ARCHIVE --live --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

通过 `--intent deepseek` 或 `--intent openrouter` 验证真实模型在原生终端的回复、编辑和独立委派。选择场景，固定需要的路由，并在预留预算前核对安装版本。用 `--archive` 替换 `--binary` 可验收发行包。

```bash
python3 scripts/acceptance/run.py --run-id INTENT_RUN_ID interactive \
  --intent openrouter --intent-case delegation --binary PATH_TO_BINARY \
  --intent-model MODEL --intent-effort EFFORT --intent-upstream UPSTREAM \
  --revision EXPECTED_GIT_COMMIT --scratch-base PATH_OUTSIDE_CHECKOUT \
  --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

`intent/result.json` 记录场景检查、画面、用量和已确认的路由。脚本限制请求数和输出，重试也计入。付费 `release-review` 显式设置授权的 `--intent-max-requests` 和 `--intent-max-output-tokens`。如需保留 Session 用于回放，用[原生 intent 脚本](../../../scripts/acceptance/interactive_intent.py)运行 `--case release-review --keep-session`，并传入对应的 `--max-requests` 和 `--max-output-tokens`。以结果中的 `scratch_path` 作为回放输入。

单独记录人工验收。在源码树外安装候选版本，核对一次真实文件改动和测试结果，再从浏览器和另一终端恢复同一 Session。按实际体验的平台记录 IME、粘贴、复制及缩放。

## 工作区执行验收

用 SDK 或已安装 TUI 跑同一个原生日志夹具。核对精确报告、命令事实，以及重开后能复现报告的命名值。默认使用可控 Provider，产品进程使用隔离的 `PATH`。[工作区夹具](../../../scripts/acceptance/workspace.py)

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py workspace --sdk target/debug/examples/session_task
python3 scripts/acceptance/run.py workspace --binary PATH_TO_BINARY
```

用 `--archive` 验收本地发行包。与 `--sdk` 一起使用 `--handoff-only`，可验证如何把命名报告交给独立审查者。Windows 上使用 `.exe` 路径。真实运行选择 `--provider deepseek` 或 `--provider openrouter`，传入对应的 `--secrets` 和 `--ledger`，并选择模型和思考等级。需要精确 OpenRouter 上游时设置 `--upstream`。在 `workspace/result.json` 中，Provider 未确认的实际路由和思考等级保持未知。确认的路由与预期不符时验收失败。

### 命令输出与长任务验收

按[命令输出契约](../architecture/workspace-execution.md#命令输出处理提案)，复用工具、Session 和安装客户端夹具。

| 边界 | 核对 |
| --- | --- |
| 原生命令 | 参数里的空格、引号和 Unicode 保持字面值。对照授权参数、实际效果和 TUI 标题。 |
| 输出形态与失败 | 比较模型实际看到的视图和保留输出。大结果要有可用的检索入口，失败结果要保留关键诊断和采集完整性。 |
| 搜索与输出规则 | 验证跨帧匹配、授权、取消、截断和通用回退。从原始输出读取诊断引用，并验证重开后的接纳视图。 |
| Job 与长任务 | 覆盖快速结束、后台晋升、取消和唯一的最终结果。检查一个持续推进的慢 Job 和一个因具体阻碍而安静的 Job。 |

用可控夹具验证模型能收到什么，用有预算的真实任务验证模型如何选择。固定模型、思考等级、工具、预算、环境和判定器。对比短的直接任务、适合 `run_js` 的任务和较长的 Job 或检查任务。保留两种不同任务用于检验 Prompt 调整的泛化。先分别改变 Prompt 和输出视图，再比较组合改动。记录原始判定结果、重试、重复检查、Provider 用量与缓存读取、延迟、峰值 RSS 和保留输出字节。

## 共同观察 TUI 运行（可选）

在待测 checkout 使用独立的 tmux server。以下配置启用颜色，允许 kuku 使用终端剪贴板复制，并避免个人 tmux 配置中的快捷键冲突。

```sh
cargo build --locked -p kuku-app --bin kuku
review_dir="$(mktemp -d "$PWD/target/kuku-review.XXXXXX")"
ln "$PWD/target/debug/kuku" "$review_dir/kuku"
tmux -L kuku-review -f /dev/null new-session -d -s kuku-review -c "$PWD"
tmux -L kuku-review set-option -g default-terminal tmux-256color
tmux -L kuku-review set-option -t kuku-review mouse on
tmux -L kuku-review set-option -s escape-time 10
tmux -L kuku-review set-option -s set-clipboard on
tmux -L kuku-review respawn-pane -k -t kuku-review \
  env -u NO_COLOR "$review_dir/kuku" --workspace "$PWD"
tmux -L kuku-review capture-pane -p -t kuku-review
tmux -L kuku-review attach -t kuku-review
```

硬链接固定了可执行文件，避免后续 Cargo 构建替换 `target/debug/kuku` 时，运行中的客户端失去启动受管服务所需的文件。在对应客户端和服务退出前保留固定路径。为下一轮联调重新构建时创建新的固定路径。

等待 `Ready`，或完成需要时自动打开的模型配置。一方操作复现，另一方读取同一个 pane，并用 `kuku events SESSION_ID --limit 40` 核对相关事件。对比前后版本时分别使用独立窗口、夹具副本、数据目录和明确的服务配置，保持终端尺寸一致。颜色或 Alt 键异常时检查 `TERM`、`NO_COLOR` 和 `tmux -L kuku-review list-keys -T root`。[终端操作](../reference/cli.md#终端界面) · [远程连接](../guides/run-the-server.md#显式启动服务)

使用 tmux 复制模式（`Ctrl+B [`）选取普通终端文本。如希望在所有页面直接用鼠标拖选进入复制模式，运行 `tmux -L kuku-review bind-key -T root MouseDrag1Pane copy-mode -M`。WSL 启用了 Windows 互操作时，可用 `tmux -L kuku-review set-option -s copy-command 'iconv -f UTF-8 -t UTF-16LE | clip.exe'` 将 tmux 选中的内容直接复制到 Windows 剪贴板。验证 kuku 自身的文本选择行为时，保留默认拖选绑定。

## 原始 benchmark 任务

[用例清单](../../../scripts/acceptance/cases.json)负责记录用例 ID、源码版本和上游镜像。使用原始任务指令、环境和判定器。Linux 上需要 Git 和 Docker。花费模型预算前，用原始判定器检查未修改环境和官方解答。判定器依赖或镜像出错归为基础设施失败。

```bash
python3 scripts/acceptance/run.py list
python3 scripts/acceptance/run.py --run-id cancel-environment benchmark --case cancel-async-tasks --mode preflight
```

运行真实 Terminal-Bench 前构建 `session_task`，然后传入 `--sdk-binary`、`--config`、`--connection` 和[预算参数](#凭据与运行产物)。任务成败由原始判定器决定，分别记录判定结果、SDK 退出状态、产物和清理结果。分析超时时分别核对 Agent 时限、监控进程结果、持久化 Session 证据和判定结果。

用 `inspect` 核对已有持久化证据，该步骤不发起网络请求。

```bash
python3 scripts/acceptance/run.py inspect --sdk-result SDK_REPORT --session-data SESSION_DATA
```

容器生成的报告可通过 `--container-data` 指定报告里的挂载前缀。检查器核对有序记录、调用与结果配对、接纳视图、保留输出引用和关闭证据。若验收要求 SDK 观察到非空且无积压的流式输出，在 `inspect`、`live` 或真实 benchmark 上加 `--require-streaming`。

### FrontierHarness 公开小样本

用固定的 `frontier` 套件预检，验证未修改的提交无法通过原始判定器。准备 Docker 镜像和判定器依赖可能需要联网。

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py --run-id smoke-regex benchmark --suite frontier --case regex-log --mode preflight
```

真实试跑从 `--sdk-binary`、`--pi-prefix`、`--codex-prefix` 中选一个。验收脚本生成配置，用宿主计量器和 `--case-cap-usd` 限制花费。固定上游并记录模型、思考等级、输出、请求与时间上限，以及授权的共享账本。每个用例用新运行 ID。历史小样本和复现方式见[样本报告](../../../scripts/acceptance/results/frontier-sample.md)。

### 严格的本地 Kuku–Pi 对照

使用支持 cgroup v2 和 `memory.peak` 的 Linux Docker。用全新容器、原始任务和判定器，固定模型和思考等级，并对齐请求、时间、CPU、内存与花费上限。严格对照默认使用一个 CPU、2 GiB 内存且无交换分区。比较时间时在同一空闲主机运行，多次试验交替启动顺序。单独记录 TUI 观察运行。

示例使用锁定的 Pi 1.5.2、兼容的 Linux Node.js（22.19+）和已有的授权账本。保留 npm 锁文件，使用新运行 ID，开跑前填入单次授权上限。

```sh
pi_ref="$PWD/benchmarks/tools/pi-1.5.2"
npm install --prefix "$pi_ref" --registry=https://registry.npmjs.org --save-exact \
  --ignore-scripts --no-audit --no-fund @earendil-works/pi-coding-agent@1.5.2
cargo build --release --locked -p kuku --example session_task

case_id=large-scale-text-editing
ledger=PATH_TO_AUTHORIZED_LEDGER
keys=PATH_TO_CREDENTIAL_FILE
case_cap=AUTHORIZED_CASE_CAP_USD

paired_run() {
  run_id="$1"
  shift
  python3 scripts/acceptance/run.py --run-id "$run_id" benchmark \
    --suite frontier --case "$case_id" --mode live --provider deepseek --require-resource-evidence \
    --max-output-tokens 131072 --case-cap-usd "$case_cap" --ledger "$ledger" --secrets "$keys" "$@"
}
paired_run vim-kuku --sdk-binary target/release/examples/session_task
paired_run vim-pi --pi-prefix "$pi_ref"

python3 scripts/acceptance/benchmark_compare.py \
  --kuku benchmarks/acceptance/vim-kuku --pi benchmarks/acceptance/vim-pi \
  > benchmarks/acceptance/vim-comparison.json
```

导出工具先核对匹配的输入，再报告判定结果、时间、请求和花费、harness RSS、容器峰值内存、CPU 及 OOM 事件。缺失的测量保持未知。随结果记录资源限制、构建 profile、SDK 哈希和全部尝试。

### 本地严格 Kuku–Codex 对照

固定一个隔离的 Codex npm 安装。把选定的 `deepseek-flash` 模型目录条目放到该安装前缀中的 `deepseek-flash-models.json`。[DeepSeek 的 Codex 接入说明](https://api-docs.deepseek.com/quick_start/agent_integrations/codex/#option-2-edit-the-configuration-file-manually)

```sh
codex_ref="$PWD/benchmarks/tools/codex-0.164.0"
npm install --prefix "$codex_ref" --registry=https://registry.npmjs.org --save-exact \
  --ignore-scripts --no-audit --no-fund @openai/codex@0.164.0
```

沿用对照参数，并给两组都加 `--wire openai-responses`。Kuku 选 `--sdk-binary`，Codex 选 `--codex-prefix "$codex_ref"`。用 `benchmark_compare.py --kuku RUN_DIRECTORY --codex RUN_DIRECTORY` 导出。记录二进制、npm 锁文件和模型目录的哈希。

| 比较内容 | 只改变一个输入 | 导出参数 |
| --- | --- | --- |
| Prompt | `--prompts-dir` | `--baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| 思考等级 | 直连 DeepSeek 的 `--reasoning-effort` | `--compare-effort --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| SDK 构建 | `--sdk-binary` | `--compare-sdk --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |

其余设置保持一致。测试命令时限或请求字节上限时，对照组固定相同的 `--max-command-seconds` 或 `--max-request-bytes`。只有核对已提交的上下文容量切换和保留输出引用，才报告该运行实际触发了上下文恢复。[对照导出脚本](../../../scripts/acceptance/benchmark_compare.py)

## 资源测量

```bash
python3 scripts/acceptance/run.py metrics --profile release
python3 scripts/acceptance/run.py metrics --profile release --cpu-count 1 --address-space-mib 512
```

[资源测量程序](../../../crates/kuku/examples/resource_probe.rs)使用可控 Provider 运行公开 SDK 负载，覆盖空闲 Agent、入队、重开、输出保留和共享脚本 worker 压力。可用负载见 `metrics --help`。Linux 上可将 CPU 亲和度限制应用于调用方和子进程，地址空间限制按进程生效。进程采样支持 Linux 和 Windows。

用 `caller.json` 比较构建、阶段、进程限制和负载。分别报告 SDK、工具子进程和磁盘占用。请求准备耗时取自持久化的准备事实。未采样的数值保持未知。除了任务结果，还要看 `measurements_complete`。

### 大型会话压测

```bash
python3 scripts/acceptance/run.py metrics --profile release --long-session-mib 500
```

合成负载不产生付费请求。它生成大型日志，再用另一个进程重开以验证历史、锚点和回退。调试夹具时先用较小规模。在相同负载、文件系统缓存条件、构建 profile 和进程限制下比较 `fixture.json` 与 `caller.json`。压测会保留生成的数据，先确认剩余磁盘空间。

## 真实协议验收

选择能回答验证问题且已授权的连接、模型和协议。每条路由用能确认行为的最小负载。例如，检查真实工具续接时，可以只做一次流式工具调用并回传结果。验证跨 Provider 委派时，再在相关连接上使用独立 Agent。[连接配置](../reference/config.md)

用可控的 `protocol` 套件验证流式参数组装、错误处理、回放和协议原生工具续接。真实调用记录已确认的上游、请求设置，以及 Provider 回报的设置和用量。缺少回报的值保持未知。比较路由时固定模型、思考等级、负载和预算，分别测量冷请求与持续 Session。

使用 `live` 时传入 `--config`、`--sdk-result`、`--session-data`，在 `--` 后运行 SDK 或 CLI 调用方。用 `--secrets` 传入凭据文件，用 `--ledger` 传入授权账本。验收脚本核对调用方记录的持久化证据。遵循[付费运行前提](#凭据与运行产物)。

## 凭据与运行产物

凭据使用 Git 外的独立私有文件。本地约定是 `/code/.secrets/kuku-acceptance.env`，目录权限为 `700`，文件权限为 `600`。`KUKU_TEST_DEEPSEEK_API_KEY` 和 `KUKU_TEST_OPENROUTER_API_KEY` 分别属于相应服务。载入凭据时避免打印内容或打开 shell 跟踪。[凭据配置](../reference/config.md)

付费尝试前记录已授权的花费、请求数、输出上限、超时和重试策略。重试也受同样限制。使用该服务的授权账本，不同授权使用不同账本。每次授权只初始化一次账本，保留花费历史。

```bash
python3 scripts/acceptance/run.py budget init --ledger LEDGER \
  --authorization AUTHORIZATION_REF --limit-usd AUTHORIZED_USD --opening-spent-usd 0
python3 scripts/acceptance/run.py budget show --ledger LEDGER
```

`live` 和 Terminal-Bench 真实运行要求 `--reserve-usd` 和 `--reservation-reason`。预留额按保守费率覆盖所有获准请求。Frontier 真实运行使用宿主计量器和 `--case-cap-usd`。付费 `interactive` 和 `workspace` 要显式传入凭据和账本。SDK 和转发计量器负责执行各自的限制，花费上限本身不能限制生成长度。

失败、未完成或缺少用量回报的尝试保留全部预留额，直到有证据可以结算。缺少用量不代表花费为零。核对证据后再释放未用的预留额，并记录结算依据。

```bash
python3 scripts/acceptance/run.py budget settle --ledger LEDGER --entry RUN_ID \
  --cost-usd AMOUNT --basis provider_reported --evidence PATH_TO_EVIDENCE
```

适用时用 `--basis token_estimate` 或 `conservative_upper_bound`。再次请求前确认剩余授权，每次复跑使用新的运行 ID。Provider 请求内容、凭据和 Session 日志保持私有。
