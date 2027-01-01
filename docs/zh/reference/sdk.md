# SDK

打开 `kuku::Session`，发送 `Input` 并通过 `Receipt` 跟踪执行状态。既可使用内置 Agent 循环，也可按 Agent 提供 `Harness`，实现[不调用模型的委派](#不调用模型的委派)或[审查整批工具调用](#审查整批工具调用)；二者与[产品服务](server-api.md)共用同一套 Session 接口。

如需对接编辑器或从 Rust 调用独立 Agent 进程，见 [ACP](acp.md)。

## 发送首个请求

安装 Rust 与 Cargo 后，新建项目并引入对应检出版本的 SDK（将 `/path/to/kuku` 替换为本地路径）：

```bash
cargo new kuku-first-request
cd kuku-first-request
cargo add --path /path/to/kuku/crates/kuku
cargo add tokio --features macros,rt-multi-thread
```

将[最小单模型配置](config.md#最小配置)保存为项目根目录的 `config.toml`，填入连接 URL 与模型 ID，并导出其中引用的密钥。将以下程序写入 `src/main.rs`：

```rust
use std::{env, path::Path};

use kuku::{AgentConfig, Input, InputOutcome, Receipt, Session, SessionOptions};

async fn run(session: &Session) -> kuku::Result<InputOutcome> {
    let config = AgentConfig { tools: Some(vec![]), ..Default::default() };
    session.create_agent("create-main", "main", config)?;
    let receipt: Receipt = session.send(Input::new("greet", "main", "Say hello."))?;
    session.wait_for_input(&receipt).await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = env::current_dir()?;
    let data_dir = workspace.join(".kuku-sdk-data");
    let config = kuku::config::load_config(Path::new("config.toml"))?.resolve()?;
    let options = SessionOptions::new(workspace, data_dir, config);
    let session = Session::open(options).await?;
    let result = run(&session).await;
    session.close().await?;

    match result? {
        InputOutcome::Completed { output: Some(text), .. } => println!("{text}"),
        other => return Err(format!("Expected a text answer, got {other:?}").into()),
    }
    Ok(())
}
```

执行 `cargo run`。该 Agent 使用 Session 默认模型、不启用工具且无需订阅事件。如需内存配置，直接向 `SessionOptions::new` 传入 `kuku::config::Config`：用 `ModelRef::new(connection, model)` 指定默认模型与 `Config.models` 键，并在 `Config.providers` 中配置凭据。[命令行嵌入示例](../../../crates/kuku/examples/session_task.rs)

## 跟踪一次输入

通过回执与结果查询跟踪单次输入从排队、等待到结算的完整状态，跨重连与中断恢复有效。

- **来源标注与 Host 指引**：`Input.channel` 标注用户发送渠道（如 `kuku TUI`），未知时留空，不授予任何权限。`SessionOptions.host_guidance` 描述本次打开期间 Host 处理回复的方式（最多 4096 字节），重开时可替换或以 `None` 清除。两项均可能进入模型上下文与 Session 日志，严禁写入密钥。
- **客户端审批**。如果 Host 将待审批请求转交客户端，设置 `SessionOptions.client_handles_approvals = true` 可让模型在 Ask 模式下了解这一流程。该提示默认关闭，Host 仍需逐项处理待审批请求。
- **重连与回执核对**：保存 `session.id().to_owned()` 与输入的 `command_id`。重连时设置 `options.session_id = Some(session_id)` 并使用同一数据目录打开，通过 `session.receipt(command_id)?` 取回原回执；需同时核对输入正文时调用 `input_receipt(&input)`。回执包含 `command_id`、`agent` 与提交游标 `event_id`。
- **查询与等待**：`input_outcome(&receipt)?` 读取当前投递状态；`wait_for_input(&receipt).await?` 会跳过 `Queued` 与 `Accepted { turn }`，等待至下表任一状态或 Session 关闭（关闭时返回最后已知状态）。两者均不激活排队工作，丢弃 future 仅终止等待。

| `InputOutcome` | 调用方确认的状态 |
|---|---|
| `Withdrawn` | 排队输入已撤回或被替换。 |
| `Waiting { turn }` | 当前 Turn 仍在等待；检查[问题](../how-it-works/sessions.md#等待与回复)、[委派](../how-it-works/sessions.md#委派的工作)或[待审批操作](#恢复待审批操作)。 |
| `Completed { turn, output }` | Turn 已提交答复；`output` 可选。 |
| `Stopped { turn }` | Turn 已停止。 |
| `Interrupted { turn, error }` | Turn 失败或执行中断；`error` 可能缺失。 |

- **等待重入与回执类型**：Turn 已处于 `Waiting` 时，`wait_for_input` 立即返回；须先处理请求或等待新证据再调用。仅接受输入回执，传入创建 Agent 或审批回执会被拒绝。
- **单对话前台等待（`foreground_wait`）**：仅处理单条对话的 Host 可在等待或排队后调用 `session.foreground_wait("main")?`，每次处理一个 `ForegroundWait`，答复或收到新证据后再检查。该方法仅跟踪当前活跃任务及其匹配委派，独立后台 Job 不在此等待范围内。`Option<ForegroundWait>` 返回 `None` 表示当前无需决策，`Some` 含 4 种变体：`Permission(Box<PendingApproval>)`（直调工具或前台脚本的待审批请求）、`Question { request, execution_id }`（阻塞当前执行的必答问题）、`Wake(Receipt)`（预留名额后可唤醒的匹配投递）与 `Blocked`（需先处理阻塞，如崩溃后检查受委派 Agent 是否需恢复再等待下一事件）。
- **归属与中断重试**：回执始终绑定首次接纳该输入的 Turn；多条投递可共享同一结果，后续成功的 Turn 不会覆盖先前的 `Interrupted`。[回执测试](../../../crates/kuku/tests/session_receipts.rs) 重试中断的 Turn 时，Harness 首次决策即可看到已接纳的输入与回信（可直接复用已有审查结果，无需重复委派），后续新排队消息仍保持各自投递时机。

## 选择下一步动作

在满足 `Debug + Send + Sync` 的类型上实现 `Harness`，通过 `next(&self, turn: &Turn<'_>) -> kuku::Result<Action>` 控制执行策略。回调在 Session 锁外运行，等待后可能重入，须保持简短且无副作用。

`Turn` 暴露 Agent 地址 `agent`、Turn ID `id` 与可选候选答复 `candidate`，按需读取以下证据：

- `turn.inputs()?`：按接纳顺序返回 `InputWithValues`（消息 `input` 与附带输出引用 `values`）。
- `turn.first_pending_delegation()?`：返回最早一笔未结委派回执，不复制回信正文。
- `turn.delegations()?`：按派发顺序列出任务；请求回执含接收者与请求 ID，回信接纳后 `reply` 含状态、正文与保留输出引用。
- `turn.last_batch()?`：按提议顺序列出最近一批已完成的工具调用；可检查 `status` 或通过 `call.result()?` 读取完整日志结果。
- `turn.events()?`：读取本 Turn 已提交事件用于精细检查；若自接纳起的日志跨度（含其他 Agent 写入）超过 16 MiB 则失败。

| Action | 向运行时请求的动作 |
|---|---|
| `Action::Model` | 使用符合条件的输入准备一次模型 Step。 |
| `Action::Delegate { to, task, values }` | 向已有 Agent 分派任务并共享选定输出引用；由 `delegate` 工具校验访问权。 |
| `Action::WaitFor(request)` | 接纳已就绪结果，或等待指定未结委派。 |
| `Action::Deliver(text)` | 提交候选答复进入结算（受必需用户决策约束）。 |

### 不调用模型的委派

在首个程序中，用下方代码替换 `run`，并将打开调用改为 `Session::open(options.with_harness("main", Arc::new(Coordinator))).await?`。该协调器一次只接收一项任务且最多委派一次，仅 `reviewer` 调用模型：

```rust
use std::sync::Arc;
use kuku::{Action, DelegationStatus, Harness, Turn};

#[derive(Debug)]
struct Coordinator;

impl Harness for Coordinator {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        if let Some(review) = turn.delegations()?.pop() {
            let Some(reply) = review.reply else {
                return Ok(Action::WaitFor(review.request.command_id));
            };
            return Ok(Action::Deliver(match reply.status {
                DelegationStatus::Completed => reply.text,
                other => format!("Review {other}. {}", reply.text),
            }));
        }
        let inputs = turn.inputs()?;
        let [task] = inputs.as_slice() else {
            return Ok(Action::Deliver("Send one task at a time.".into()));
        };
        Ok(Action::Delegate {
            to: "reviewer".into(),
            task: task.input.text.clone(),
            values: task.values.clone(),
        })
    }
}

async fn run(session: &Session) -> kuku::Result<InputOutcome> {
    let main = AgentConfig { tools: Some(vec!["delegate".into()]), ..Default::default() };
    let reviewer = AgentConfig { tools: Some(vec![]), ..Default::default() };
    session.create_agent("create-main", "main", main)?;
    session.create_agent("create-reviewer", "reviewer", reviewer)?;
    let input = Input::new("review", "main", "Review 10 / n in Rust when n is zero.");
    let receipt: Receipt = session.send(input)?;
    let outcome = session.wait_for_input(&receipt).await?;
    if matches!(outcome, InputOutcome::Waiting { .. }) {
        session.wait_for_agent("reviewer").await?;
        return session.wait_for_input(&receipt).await;
    }
    Ok(outcome)
}
```

- **插话与等待策略**：协调器先查已有委派再派发；用户可[在等待期间插话](../how-it-works/sessions.md#委派的工作)，此策略会继续等待同一份评审。示例使用受信任本地策略且 `reviewer` 无工具，故可直接 `wait_for_agent`（最多 30 秒）后再查原回执；若 Host 要求审批委派，须先处理[审批](#恢复待审批操作)。
- **外部 Harness 重开契约**：使用外部 Harness 创建的 Agent 重开时必须重新挂载。若 `session.needs_harness("main")?` 为 `true`，Host 仍可查看回执和排队输入，但无法推进该 Agent；须关闭后以 `with_harness` 为同一地址重开。若回信已入队，调用 `session.advance("main")?` 并跟踪原回执。日志持久化该需求与 Turn 事实，Rust 实现由 Host 提供。

### 审查整批工具调用

仅需定制模型工具提议的审查逻辑时，基于首个程序传入 `options.with_harness("main", std::sync::Arc::new(ReadOnly))`，设置 `tools: Some(vec!["read_file".into(), "write_file".into()])` 并请求文件审查：

```rust
use kuku::{Action, BatchDecision, DefaultHarness, Harness, ProposedCall, Turn};

#[derive(Debug)]
struct ReadOnly;

impl Harness for ReadOnly {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        DefaultHarness.next(turn)
    }

    fn review(
        &self,
        _turn: &Turn<'_>,
        calls: &[ProposedCall<'_>],
    ) -> kuku::Result<BatchDecision> {
        Ok(if calls.iter().all(|call| call.read_only) {
            BatchDecision::Submit
        } else {
            BatchDecision::Decline("Review permits only read-only plans.".into())
        })
    }
}
```

- **提议视图**：每个 `ProposedCall` 暴露 `id`、`name`、`arguments` 与 `read_only`（未知工具为 `false`）。对于合法 `call_tool`，`review` 在原 ID 下看到解包后的目标工具名、内层参数与目标读写属性；[日志](events.md#跟踪一次工具调用)保留模型原始提议。
- **整批拒绝与后续授权**：含读写混合的批次会在准备、授权与派发前**全部拒绝**，每项提议保留各自的 `blocked` 结果供检查；纯只读批次进入[逐项授权](../how-it-works/permissions.md)，Host 仍可拒绝单次读取。默认 `review` 提交整批。[公开 Harness 测试](../../../crates/kuku/tests/session_harness.rs)

## 恢复待审批操作

输入进入等待时，通过 `session.pending_approvals()` 检查待决请求。每条记录包含已准备的 `request`、`kind`（`ApprovalKind::Tool` 或 `ApprovalKind::Script`）、可选 `job_id` 与 `blocks_turn`（用于区分自动转为 Job 但仍阻塞当前 Turn 的工作与独立后台 Job）。

向审批人展示 `tool`、`arguments`、`workspace` 以及存在时的 `binding`，核对原 Agent（`conversation`）、`turn` 与选中的精确 `id` 后提交决定。每次决定使用新命令 ID，仅在重试同一答复时复用：

```rust
async fn respond(
    session: &Session,
    input: &Receipt,
    decision_id: &str,
    request_id: &str,
    allow: bool,
) -> kuku::Result<InputOutcome> {
    session.reply_permission(decision_id, &input.agent, request_id, allow)?;
    session.wait_for_input(input).await
}
```

- **适用范围**：上述流程同样适用于重开后恢复的顶层待审批请求；[脚本内操作](../how-it-works/permissions.md#run_js-与后台-job)须在脚本或 Job 运行期间检查待决请求，同一 Turn 可多次请求审批。
- **丢包恢复**：未收到响应时先查 `reply_permission_receipt`（重放已保存决定仅返回原回执，不启动 worker）；若执行未自动恢复，核对[恢复与副作用](../how-it-works/permissions.md#恢复与副作用)后在可安全继续时调用 `advance`。

## 操作

下表汇总 `Session` 核心公开方法及其持久化/并发契约：

| 操作 | 结果 |
|---|---|
| `Session::open(SessionOptions).await` | 获取写者所有权并重建事实，不自动激活 |
| `SessionOptions::with_harness(address, harness)` / `session.needs_harness(address)` | 打开时挂载 Harness，或检测缺失的必需 Harness |
| `Session::open_for_creation(options, &input, &config).await` | 为首次发送意图认领显式命名 Session，或在创建中断后重开同一认领 |
| `permission_mode()` / `set_permission_mode(mode)` | 读取或切换当前 Session 的 `PermissionMode`（`SessionOptions::new` 默认 `PermissionMode::Full`） |
| `create_agent(command_id, address, AgentConfig)` | 持久幂等创建回执 |
| `create_agent_with_title(command_id, address, config, title: Option<String>)` | 创建 Agent 并附带可选对话标题 |
| `rename_agent(command_id, address, title: &str)` | 仅修改标题并返回持久回执，不唤醒 Agent |
| `configure_agent(command_id, address, AgentConfig)` | 设置下一安全边界生效的 Agent 局部默认值 |
| `send(Input)` / `advance(address)` | 持久投递与显式激活 |
| `send_configured(Input, AgentConfig)` | 合并提交投递与配置；要求 `Input.correlation` 非空以标明配置意图，否则返回 `Error::InvalidArgument` |
| `agent(address)` / `agents()` | 读取派生快照，不消耗输出 |
| `agent_view(address)` | 返回指定 Agent 快照、排队输入与对应的已提交游标 |
| `agent_selection(address)` | 不触发派发，检查有效模型设置、能力与最终工具 schema |
| `wait_for_agent(address).await` | 最多等待当前执行 30 秒并读取结算后的快照 |
| `receipt(command_id)` / `input_receipt(&Input)` | 查询或校验已有回执，不恢复工作 |
| `input_status(address, input_command_id)` | 查询输入处于排队、已接纳或已撤回状态 |
| `input_outcome(&receipt)` / `wait_for_input(&receipt).await` | 跨等待与重开[跟踪一次输入](#跟踪一次输入) |
| `withdraw_input(command_id, address, input_command_id)` | 撤回排队中的消息或委派并返回其状态；已提交的问题回复与运行时结果不可撤回 |
| `replace_queued(...)` / `replace_queued_input(...)` | 替换排队中的输入内容并返回新回执 |
| `advance_command(command_id, address)` | 幂等的显式推进 |
| `compact_command(command_id, address)` / `restore_context_command(command_id, address)` | 手动触发上下文压缩，或恢复压缩前的上下文视图 |
| `reply_permission_receipt(...)` / `reply_question_receipt(...)` | 校验已有答复回执，不恢复工作 |
| `events(after, limit)` / `events_before(before, limit)` | 向前或向后有界分页读取已提交事件 |
| `observe(after)` / `observe_agent(after, address)` | 可续接的全 Session 或单 Agent 事件观察流 |
| `history_points(address, before, limit)` / `jump_history(command_id, address, target_event_id)` | 列出 Turn 并从已结算点继续，保留当前文件 |
| `read_output(output_id, &OutputRead)` | 按字节范围读取，或从上一页 `next_offset` 续读 |
| `pending_approvals()` / `reply_permission(command_id, address, request_id, allow)` | 查看待审批请求或回复单项已准备操作 |
| `reply_question(command_id, address, request_id, text)` | 以关联输入投递精确问题答复 |
| `active_execution_groups()` | 列出每个含运行中 worker 的委派树中的 Agent 地址；排在无关任务之后的任务不加入该组 |
| `advance_needs_capacity(address)` | 探测显式推进是否可能启动 worker；仅作提示，不构成操作授权 |
| `input_retry_needs_capacity(&receipt)` | 核对原输入后判断重发是否可能唤醒 Agent；为 `false` 时 Host 可直接返回回执 |
| `pending_wakes()` | 查找可唤醒 Agent 的排队输入（新用户消息、问题答复、匹配委派结果、Job 完成），每 Agent 至多返回一条 `Receipt` |
| `wake_input(&receipt)` | 复核排队投递并激活对应 Agent；回执失效或 Agent 不可运行时返回 `false` |
| `manage_memory(command_id, address, action).await` | 提交 `kuku::memory::MemoryAction` 并返回持久回执 |
| `cancel(address).await` / `close().await` | 等待所属清理完成并持久结算 |
| `cancel_execution(command_id, address, execution_id, requester).await` | 停止指定观测到的执行，等待所属清理并暂停队列 |
| `interrupt_execution(command_id, address, execution_id, requester).await` | 打断指定观测到的执行，清理成功后继续已有符合条件的排队输入，不重试被打断的 Turn |
| `Session::read_agents(events_path)` | 离线重建恢复快照，不占用运行时资源 |
| `Session::read_view(events_path, address)` / `Session::read_receipt(events_path, command_id)` | 从关闭的 Session 读取指定 Agent 视图或命令回执 |
| `kuku::list_sessions(kuku_home, workspace)` / `kuku::delete_session(kuku_home, workspace, session_id)` | 按数据目录列出 Session 摘要，或在持有写锁时安全删除非活跃 Session |

### 标题、任务与问题

- **对话标题**：从 `AgentSnapshot.title` 读取；须为非空白单行文本，最多 120 个 Unicode 字符且不含控制字符，跨配置变更与重开持久保留。改名后校验创建回执须使用原配置和原标题调用 `create_agent_receipt_with_title(command_id, address, &config, title.as_deref())`；重试已提交命令返回原回执，不覆盖后续改名。
- **任务字段**：`AgentSnapshot.assignment_task` 在当前委派结束前展示任务摘要，后续输入可独立更新 `admitted_task` 或 `queued_task`；控制操作须配合 Agent 地址及对应请求 ID 或执行 ID。
- **待答问题**：从 `AgentSnapshot.questions` 读取，按 `required` 判断[是否必须答复](../how-it-works/sessions.md#等待与回复)，回复时须提供原 Agent 与请求 ID。必答题、可选题与排队提交在每个 Agent 上分别独立计数，各自上限均为 `RuntimeLimits.max_pending_inputs`。

### 唤醒与并发控制

- **崩溃后补唤醒**：答复到达后进程可能在 Agent 恢复前退出。重开后检查 `AgentView.pending_wakes` 或 `pending_wakes()`，预留名额后调用 `wake_input(&receipt)`；该方法会复核回执、等待状态与权限，不会启动已停止/已中断 Agent、绕过 Job 审阅或重复投递。
- **显式名额调度**：默认情况下，请求唤醒的 Agent 消息、匹配委派回信与已完成 Job 可自动唤醒就绪 Agent。由 Host 管理并发槽位时（服务端采用此模式），将 `SessionOptions.message_activation`（Agent 消息）与 `SessionOptions.background_activation`（结果通知）均设为 `Activation::Enqueue`，预留槽位后再调用 `wake_input`。
- **延迟唤醒句柄**：不预留新槽位即发送消息或答复问题时，使用 `session.with_deferred_input_wakes()` 返回的句柄；即使接收方在投递前刚好结束委派，新工作仍保留在 `pending_wakes()` 中等待 Host 放行。活跃 Agent 仍会在下一 Step 拾取消息；`wake: false` 的消息保持排队，直到 Agent 因其他原因运行。

### Memory 管理

- **写入开关与读取接口**：设 `SessionOptions.allow_memory_writes = true`（默认 `false`）且工具列表选中时，`main` 可使用 [`update_memory`](tools.md#update_memory)，仍受权限模式、Host 授权与项目策略约束。通过 `AgentSnapshot.memory` 读取已提供文档、近期变更与项目模式；磁盘实时状态分别读取 `Session::read_memory_documents(data_dir, workspace, &agent)` 与 `kuku::memory::MemoryMode::for_workspace(data_dir, workspace)`。
- **用户指令管理**：通过 `manage_memory` 执行 `Edit` 与 `SetMode` 时，须传入读取文档时使用的工作区（取快照中的 `agent.config.workspace`，未设置时取 Session 规范工作区）；`Edit` 另须传入文档版本，`Accept`、`Reject`、`Undo` 使用稳定变更 ID。[协议字段](server-api.md#memory-操作)

### 配置、预设与输入语义

- **初始化、默认权限与模型解析**：`SessionOptions::new(workspace, data_dir, config)` 接收已解析配置，可附加 Prompt 资源、限额与 Host `ToolAuthorizer`。**默认 `permission_mode` 为 `PermissionMode::Full`、`authorizer` 为 `TrustedLocal`**（如需拦截写入或命令审批，打开前显式设为 `PermissionMode::Ask` 或 `ReadOnly`，或运行期调用 `set_permission_mode`）。显式选模型须同时设置 `AgentConfig.connection` 与 `AgentConfig.model`；两者均缺省时依次回退至预设配置、Session 默认值（通过 `Session::default_model()` 读取）。
- **工作区固化与预设快照**：`AgentConfig.workspace` 在配置时即解析为绝对路径，后续修改符号链接目标不会重定向待审批操作。`AgentConfig` 还可配置预设、思考强度、服务档位、输出 token、指令、工作目录与 Skill 选项（`AgentConfig.tools` 覆盖预设工具）。预设的指令、模型组合与工具在创建或配置时解析固化，磁盘修改需重新应用预设才生效。[Session 生命周期和回执](../how-it-works/sessions.md)
- **生效边界与工具视图**：`AgentSnapshot.config` 为请求配置，`active_config` 为当前运行或等待中的实际配置；模型与思考设置可在下一次未准备模型请求生效，工作区、行为与工具设置在下一次 Turn 生效。`session.agent_selection(address)?.tools` 返回 `SelectedTool` 列表：`deferred` 表示顶层经 `call_tool` 调用，`scriptable` 表示可在 `run_js` 调用，`input_schema` 为顶层参数（脚本内查 `tools.methods` 或 `tools.tool_search`）。
- **输入来源、时机与游标**：`Input::new` 默认 `InputSource::User`，`Input.source` 可设为 `Host(name)`、`External(name)` 或 `Agent(address)`；`Job`、`Delegation`、`Result`、`QuestionReply` 为运行时保留。Host 可独立创建 Agent、以 `Activation::Enqueue` 投递并按需推进。[输入来源](events.md#输入来源) · [委派的工作](../how-it-works/sessions.md#委派的工作) `Input.timing` 区分 `InputTiming::NextStep`（默认）与 `InputTiming::NextTurn`。`AgentSnapshot.execution_id` 标识当前执行；`Observation::Live` 携带来源 Agent、执行 ID、Turn 与发布时的最新已提交游标，通过 `agent_view` 获取对齐游标启动观察。

### 图片附件

- **保存与限制**：调用 `Session::save_input_image(agent, bytes).await` 保存 PNG/JPEG 并将返回引用加入 `Input.images`；当选定路由在 `AgentSelection.image_input` 报告支持时，内置传输接收图片。SDK 校验内容，单图上限 1 MiB 且不超过 32 Mi 像素，单条输入最多 4 张。未提交输入可组合多张已保存图片；新暂存附件保留 1 分钟后转入普通输出保留策略。触发请求字节上限时优先保留当前附件，剩余空间再纳入历史图片组；排队附件被接纳或撤回后，Agent 可切换至纯文本路由。
- **目录线索**：已知图片来自工作区子目录时，提交前调用 `image.with_source_dir("docs/screens")?` 以便附带适用的[项目指令](config.md#prompt-文件与项目指令)；剪贴板图片省略该设置。切换工作区会使目录线索失效，但 SDK 仍继续使用已保存的图片字节。

### 可重试创建、离线读取与历史回退

- **认领核验**：通过传输层暴露可重试创建时，`open_for_creation` 针对持久认领核对初始输入、配置与可选 Prompt 目录（Host 仍须用稳定命令 ID 创建 Agent 并提交输入）；Session 已打开时调用 `verify_creation(&input, &config, prompts_dir)`。
- **离线查询与发现**：`Session::read_agents` 从日志重建离线状态，将未终结的 `Running` 映射为 `Interrupted`（即使另一运行时仍活跃），查询实时状态请用已打开 Session 的 `agent`/`agents`。`SessionHistory::read_with_turns(events_path)` 一次返回历史可见性、Turn 编号与已提交游标，配合 `page_before`（有界分页）、`includes`（活跃历史判定）、`rewind_page`（回退分页）使用。`Session::agents_with_cursor` 与 `Session::read_agents_with_cursor` 同步返回列表与游标；`session_files` 发现日志，`SessionFile::workspace` 无需读日志即可获取工作区，`SessionFile::read_summary()` 读取轻量摘要，`SessionFile::listing(&self, open: Option<&Session>)` 为选择器读取标题、状态与等待中的 Agent。
- **消息回退与文件恢复**：`Session::rewind_message(command_id, address, event_id, expected_text)` 返回 `Receipt` 且不改动文件；异步版本 `rewind_message_command` 支持省略原文并暂停活跃执行。`Session::jump_history` 切换至已结束 Turn 且保留当前文件。对当前历史中的节点，可调用关联函数 `Session::preview_file_rewind(events_path, workspace, address, target_event_id)`（无需打开 Session）获取相对路径、可用增删行数、跳过路径与指纹；用户确认后将指纹作为 `file_restore: Option<&str>` 传给 `Session::jump_history_with_file_restore(command_id, address, target_event_id, file_restore)` 或异步版本 `Session::jump_history_command(...)`（计划过期会在应用前被拒绝）。文件恢复仅基于内置 `write_file` 与 `edit_file` 的直接可核验记录，不包含脚本与 Shell 修改。[Session 行为](../how-it-works/sessions.md#消息回退)

## 宿主适配器

通过 `SessionOptions.model_adapter`（`Arc<dyn ModelAdapter>`）注入自定义模型传输，通过 `SessionOptions.tools` 追加 `Arc<dyn ToolAdapter>` 注册扩展工具。[外部调用测试](../../../crates/kuku/tests/adapter_runtime.rs)通过公开 SDK 覆盖真实文件动作、Host 拒绝、保留输出与取消清理。

- **`ModelAdapter` 契约**：接收冻结的 `ModelRequest`（连接、协议、端点、模型、原生设置、关联标识与精确请求体，不含认证头），返回由 `ModelEvent` 组成的 `ModelStream`。配置选择与 `agent_selection` 不解析环境凭据，内置 HTTP 传输仅在发送前解析；自定义传输自行处理认证。SDK 保留相同的准备屏障、请求配额、模型并发、响应校验、用量统计与日志路径；丢弃待决 future 或返回流时必须释放底层传输资源。
- **隐私脱敏**：原始请求 URL 与序列化选择属于私密数据；`Debug` 输出会隐藏私有端点路径与查询参数，传输层仍接收完整 URL。
- **流结束序列**：纯文本响应依次发送 `StopReason { reason: ModelStopReason::EndTurn }`、`StreamEnd`；工具请求须先结束全部调用，再发送 `StopReason { reason: ModelStopReason::ToolUse }`；用量事件可紧随停止原因之后；最后发送 `StreamEnd` 并关闭流。提前断连会导致响应不完整且不执行任何提议动作。压缩请求须返回非空文本并以 `EndTurn` 结束。
- **工具调用 ID 唯一性**：同一 Agent Turn 内所有模型 Step（含恢复后）的工具调用 ID 必须全局唯一；不同 Agent 或不同 Turn 可复用。

### 注册工具

在[首个程序](#发送首个请求)中执行 `cargo add serde_json`，并在模块级添加如下适配器：

```rust
use kuku::{AdapterFuture, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec};
use kuku::permission::ToolAuthorization;

#[derive(Debug)]
struct AppVersion;

impl ToolAdapter for AppVersion {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            "app_version", "Read the host application version",
            serde_json::json!({"type":"object","additionalProperties":false}),
            ToolAccess::Read,
        ).deferred(true).scriptable(true)
    }

    fn execute(&self, _: ToolAuthorization, _: ToolCancellation) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async { Ok(ToolOutput::success(env!("CARGO_PKG_VERSION"))) })
    }
}
```

将 `options` 声明为可变，在 `Session::open` 前添加 `options.tools.push(std::sync::Arc::new(AppVersion));`；在 `run` 中设置 `tools: Some(vec!["app_version".into(), "run_js".into()])`，提问“宿主应用正在运行哪个版本？”

- **发现与脚本开关**：`deferred(true)` 允许模型无需 JavaScript 按需查询 schema 并调用（名称含 `.` 或超过 64 字节时强制按需发现）；`scriptable(true)` 允许选用 `run_js` 的 Agent 在脚本中调用。`ToolSpec::new` 默认关闭两项。显式选择目标工具精确名时，启用任一选项会自动补入 `tool_search`，启用延迟发现还会补入 `call_tool`（切勿手动将两者写入 `AgentConfig.tools`）；默认工具集已包含两者。通过 `session.agent_selection("main")?.tools` 查看含延迟定义在内的完整选择。[模型调用与脚本写法](tools.md#查找和调用工具)
- **定义稳定性与校验边界**：保持 `definition()` 本地读取且稳定，kuku 执行前会再次核验。kuku 校验对象参数及常见约束（最多 32 层嵌套、65,536 次检查），引用、正则模式与组合 schema 及业务规则由适配器自行校验。
- **并发与取消**：如实声明 `ToolAccess`——顶层 `ToolAccess::Read` 可并发执行，`Write` 与 `Execute` 与工作区变更按序串行。长耗时操作须监听 `cancellation.cancelled()` 并在返回前完成清理；清理失败设 `ToolOutput.cleanup_incomplete`，结果无法确认则另设 `ToolOutput.outcome_unknown`。
- **注册限额与保留名**：每 Session 最多 128 个适配器，显式工具选择最多 128 个名称；名称区分大小写，普通 Host 工具名为 1–128 个 ASCII 字母、数字、`_`、`-` 或 `.`，禁止重复、占用内置名、`mcp__` 前缀及以下保留名：

```text
tool_search call_tool methods create_output append_output finish_output
__proto__ then constructor prototype
```

- **大小限额**：描述上限 16 KiB，JSON schema 上限 64 KiB；`ToolSpec.max_result_bytes` 默认 16 KiB（范围 1–64 KiB），其与 `max_preview_bytes` 中的较小值限制首次预览；较大结构化结果转存保留输出，选中 `read_output` 后 Agent 可按引用续读。

### 接入 MCP stdio 服务

使用支持 MCP 工具且经由 stdio 通信的[可信本地服务](../how-it-works/permissions.md#mcp-服务)。初始化时，kuku 请求 `2025-11-25`，也接受服务端选择的 `2025-06-18`。服务端返回其他协议版本时，工具发现失败。

试用仓库内置的[离线测试服务](../../../crates/kuku/tests/mcp_stdio/server.py)时，安装 Python 3、替换下方检出路径，并将代码插入 `Session::open` 之前（`options` 声明为可变）：

```rust
let script = "/path/to/kuku/crates/kuku/tests/mcp_stdio/server.py";
let python = if cfg!(windows) { "python" } else { "python3" };
let server = kuku::mcp::StdioServer::new(
    "repo", "team-a", python, ["-I", "-u", script, "normal", "demo"], &options.workspace,
).env("MCP_FIXTURE", "test-env-secret");
options.mcp_servers.push(server.connect().await?);
```

在 `run` 中设置 `tools: Some(vec!["mcp__repo__Second.echo".into()])`，提问“请调用 Second.echo，operation 传 structured”。[测试服务](../../../crates/kuku/tests/mcp_stdio.rs)要求上述环境变量字面值，并会在工作目录写入标记文件。接入自有服务时替换标识、账号标签、程序、参数与环境变量，调用 `tools()` 查看精确工具名；所有发现的工具默认启用延迟发现与脚本调用（需在脚本中使用时同时添加 `run_js`）。

- **进程与环境**：`connect().await` 拉起进程并拉取工具列表；工作目录须与 Agent 工作区一致。子进程仅继承已设置的 `PATH`、`HOME`、`USERPROFILE`、`SYSTEMROOT`、`TEMP`、`TMP`、`TMPDIR` 与 `LANG`，其余变量通过 `.env(key, value)` 显式注入。
- **串行与超时**：单连接串行执行调用。发现阶段最多 64 页、128 个工具，单消息上限 1 MiB；清单非法、重名或不完整时发现失败。`.timeout(duration)` 同时约束整个发现过程与单次调用（含排队），默认 30 秒（须大于 0 且不超过 1 天），清理另享宽限期。
- **输出映射**：文本块写入 `ToolOutput.content`，对象形式的 `structuredContent` 写入 `ToolOutput.data`，非文本块标记为已省略；工具错误与 JSON-RPC 错误均返回错误状态。
- **动态刷新（`tools.listChanged`）**：服务端声明该能力时，收到 `notifications/tools/list_changed` 会在原连接重拉完整列表（期间再收通知则在原页数与时限内重启拉取）。等待审批的当前 Turn 保留原列表，派发前核对实时定义。若刷新后导致 Session 总注册工具超过 128 个，该服务全部工具整体停用，不影响其他服务与 Host 工具。已执行调用永不重放；重开后仅能调用本轮未变更的工具，新增或修订工具在下一次 Turn 生效。
- **关闭与重连**：释放最后一个服务句柄即关闭连接；断连、刷新失败或在途调用中断后，重开时须由 Host 显式重连或提供变更后的启动配置。
- **自定义传输绑定**：`spec.mcp(server, tool, scope)` 将公开名设为 `mcp__<server>__<tool>`，记录 `kuku::McpBinding` 并启用延迟与脚本选项，执行逻辑仍由适配器实现。`server` 为 1–64 个 ASCII 字母、数字、`-` 或 `_`（禁含 `__` 或以 `_` 结尾）；`tool` 为 1–128 个上述字符加 `.`；不同账号暴露同名工具须用不同 `server` 键；[账号范围](../how-it-works/permissions.md#mcp-服务)须非空白、≤ 256 字节且无控制字符。

## 工作区执行

模型通过选定工具调用 [`run_command` 或 `run_js`](tools.md#运行本机程序)，Host 通过 `Session::events` 或 `Session::observe` 读取 `kuku::event::EventPayload::ToolResult` 的 `structured` 字段获取结构化事实。

- **命令执行解码**：用 `kuku::execution::CommandExecutionFacts::from_structured` 解码。`invocation` 记录 `program` 与字面 `args` 数组（调用解释器时同理）；`started`、`termination`、`exit_code`、`signal` 描述 Host 观测到的进程结果；`capture_complete`、`cleanup_incomplete`、`output_ref` 描述证据留存与清理；`reported_tests` 记录输出中观测到的测试计数。可信 Host 可用 `Session::read_output` 配合 `output_ref.id` 分页并用 `OutputSegment::as_bytes()` 读取原始字节；任意外部程序的文件副作用可能未知。
- **停止归属与 Session Job**：停止执行或取消 Job 时，用户操作传 `StopRequester::User`，自动化操作传 `StopRequester::Host`，结果记于 `JobResult.stop_source`（若操作恰在停止请求到达时完成，仍可能成功）。返回 [Session Job](tools.md#后台任务) 时，用 `Session::jobs(agent: Option<&str>, before: Option<u64>) -> Result<JobPage>` 分页列出最近及运行中的 Job，用 `Session::job(agent, job_id)` 查询单项（离线读取对应 `Session::read_jobs` / `Session::read_job`），用 `Session::wait_job(agent, job_id).await` 等待终态，用 `Session::cancel_job(agent, job_id, requester).await` 取消并等待清理。状态包括 `running`、`completed`、`failed`、`timed_out`、`cancelled`、`interrupted`；终态 `JobSnapshot.result` 含结构化结果，捕获完成后可通过 `output_id` 与 `output_ref` 经同一读取器读取字节。
- **超时与内存上限**：`RuntimeLimits.job_admission_timeout_ms` 限制进程或脚本 worker 启动等待（默认 30 秒）；`RuntimeLimits.job_foreground_wait_ms` 自准入起计算前台观察窗口（默认 `10,000 ms`）；顶层调用默认总期限 300 秒（含准入），请求超时受 `RuntimeLimits.max_job_seconds` 封顶（默认 3600）；`RuntimeLimits.max_command_seconds` 可单独约束每个进程（含脚本内嵌套命令）。`RuntimeLimits.max_command_memory_bytes`（默认 `None`）设置直接命令及 `run_js` 启动命令的 OS 内存上限：Unix 限制地址空间（子进程继承），Windows 限制现有进程 Job Object 提交内存，命令结果的 `memory_limit_bytes` 记录所请求的上限。
- **脚本结果解码（`run_js`）**：结果具 `kind: "workspace_script_result"`，用 `kuku::WorkspaceScriptFacts::from_structured` 解码，含内联返回 `value`（完整 JSON 另行保留时为 `null`，由 `output_ref` 定位）与已观测 Host `actions`（每项含 ID、工具、状态、摘要、截断与有界结果；`unknown` 表示最终结果未确认）。脚本级的 `timed_out`、`cleanup_incomplete`、`not_dispatched` 用于核对部分完成工作（含失败后）。见[脚本方法](tools.md#javascript-组合工具)。
- **嵌套动作与文件变更事实**：用 `kuku::execution::WorkspaceActionReceipt::from_event` 解码[嵌套派发与结果记录](events.md#跟踪一次工具调用)。动作列表中 `kuku::WorkspaceScriptOperation::External(name)` 对应 Host/MCP 调用，`ToolSearch` 对应发现；精确工具名取 `action.tool.tool_name()`，显示标签 `action.tool.name()` 将所有外部调用归为 `external`。`kuku::execution::FileMutationFacts` 描述写入、精确编辑或删除（路径、可用前后哈希、字节数、`commit_state`）；出现 `published_unconfirmed` 表示变更已发生但最终持久化未确认，重试前须检查文件。
- **脚本配额与共享执行宿主**：`RuntimeLimits.workspace_script` 约束单次调用的内存、JavaScript 执行时间、Host 请求数、操作队列与结果大小（等待 Host 动作不消耗 JS 执行时间）。跨 Session 共享容量时，向 `SessionOptions.workspace_host` 传入同一个 `WorkspaceExecutionHost` 的克隆。进程默认允许 2 个脚本 worker 与 8 个并发工作区操作；命令、文件 I/O 与保留输出读取各自拥有独立操作池，并由直调工具与脚本 Host 动作共享。`WorkspaceExecutionHost::metrics` 可在不启动 worker 的情况下查询当前活跃、峰值与累计启动的 worker 数。

## 命名值

调小输入限额重开后，以同一命令 ID 和载荷重试仍返回原回执；若排队工作超限，`advance` 会报告受阻输入，可替换、撤回或调大限额重开。

将指令放在 `Input.text`（直接输入超 `RuntimeLimits.max_input_bytes` 会失败）。大文件应先将已授权、可读的 `std::fs::File` 传给 `Session::save_named_file`，再按引用发送。在首个程序中将 `main` 设为 `tools: Some(vec!["read_output".into()])`，并替换问候发送代码：

```rust
let file = std::fs::File::open("build.log")?;
let saved = session.save_named_file("main", "build_log", file, false).await?;
let input = Input::new("inspect-log", "main", "Find the first error in the attached log.");
let receipt = session.send_with_values(input, &[saved.reference])?;
```

- **文件快照规则**：`save_named_file` 忽略句柄当前偏移，从常规文件第 0 字节流式读取；返回前须保持文件稳定。快照加帧开销须同时满足 `max_output_bytes` 与剩余 `max_retained_output_bytes`；读取或预留失败保留原绑定不变。Agent 仅获引用，不暴露原路径或内联正文。
- **内存与复用来源**：大段粘贴调用 `session.save_named_value("main", "paste", kuku::NamedValueSource::Text(text), false).await?` 并发送 `reference`；另支持 `Json`、`Bytes` 与 `Output(id)`（直接绑定已有捕获，不复制）。末参数传 `true` 覆盖已有绑定。[命名与分享](tools.md#命名会话值)
- **附带与核对**：单次最多附带 8 个互异完整 `OutputReference`；来源为 `InputSource::Agent(address)` 时校验发送方权限，否则校验接收方权限；接收方按 ID 访问，后续替换绑定不影响已投递内容。合并提交配置使用 `send_configured_with_values(input, config, &values)`（须非空关联标识），重试校验用 `input_receipt_with_values(&input, &values)`。
- **元数据与正文读取**：元数据用 `named_value`、`named_values` 或离线 `Session::read_named_values(events_path, agent)`；字节用 `read_agent_output(agent, output_id, &OutputRead)` 或离线 `Session::read_saved_agent_output`。[仅凭日志能恢复哪些内容](events.md#输入来源)
- **原子编辑重发**：`Session::send_edited(input, values, event_id)` 在单次持久操作中回退至可见用户消息并提交替代消息；以相同命令 ID、替代内容与原事件重试返回原回执。

## 限额与用量

已注册 `ToolAdapter` 共享 Host 操作容量，可覆写 `ToolAdapter::execute_with_limits` 在自有执行器内读取 `RuntimeLimits`；SDK 对返回内容施加保留输出配额并将大结构化值流式写入捕获，执行器内部分配与进程由适配器自行管理。

`RuntimeLimits.workspace_io` 配置直调工具与 `run_js` Host 动作的文件预算（每次操作独享一份）；跨 Session 共享 worker 与操作容量时传入克隆的 `WorkspaceExecutionHost`（容量配置独立于 Session 或 Agent 数量）。等待审批不计入 I/O 时限；文件操作与保留输出读取两类操作池均独立于命令容量。

| 工作区 I/O 限额（`WorkspaceIoLimits`） | 默认值 | 适用范围 |
| --- | ---: | --- |
| `queue_timeout_ms` | 30,000 | 直调与脚本文件操作获取容量与 worker 的排队等待上限（ms） |
| `file_timeout_ms` | 30,000 | 文件操作启动后的协作取消期限（ms）；超时后 worker 仍须确认结果 |
| `output_timeout_ms` | 10,000 | 保留输出读取与搜索的总时限（含排队，ms） |
| `scan_bytes` | 2 GiB | 单次搜索或文件扫描读取的源字节 |
| `scan_entries` | 1,000,000 | 单次工作区扫描或 Session 日志查询检查的条目 |
| `scan_timeout_ms` | 30,000 | 遍历、搜索与 Session 日志查询的耗时上限（于读取与目录项边界检查）；由 Host 管理截止时间时设为 `None` |
| `search_path_bytes` | 64 MiB | 单次搜索为排序暂存的候选路径字节 |
| `search_line_bytes` | 1 MiB | 搜索单行可缓冲的源字节 |
| `text_bytes` | 8 MiB | 单次编辑的源文本与替换文本，或完整写入载荷 |
| `context_file_bytes` | 256 KiB | 单份 Memory 或项目指令文件 |

- **默认运行时限额**：64 个 Agent、每 Agent 128 条待处理输入、65,536 输入字节、4 个并发模型流、每 Agent 单 Step 8 个并发工具调用、单份保留输出 8 MiB、首次预览 8 KiB（下限 1 KiB 以确保完整引用与标志）、128 条临时观察。需要传输层大小封顶时设置 `RuntimeLimits::max_request_bytes`。
- **直读与批次证据预算**：`RuntimeLimits.max_read_file_bytes`（默认 `32 KiB`）独立控制[模型直读文件](tools.md#文件与-skill)字节预算（`max_preview_bytes` 仍控制搜索分页与保留输出预览）。`RuntimeLimits.max_batch_evidence_bytes` 为同批进入上下文的新工具结果、Job 投递与委派答复设定共享 UTF-8 文本预算（默认 64 KiB，范围 1 KiB–16 MiB）：优先预留回执与引用，再与完成顺序无关地分配预览空间；必要信息可超出目标，用户显式指令保持原文；[已接纳视图](events.md#大批工具结果算几条消息)在重试与重开间固定；请求自身上限仍然生效。
- **请求数与输出 Token**：`RuntimeLimits.max_requests_per_open`（跨全部 Agent Turn，重开重置）与 `RuntimeLimits.max_output_tokens_per_request`（Host 级响应上限）默认均为 `None`。Agent 显式输出设置覆盖模型配置，Host 上限作用于所有 Agent。`ModelConfig.max_output_tokens`、`AgentSelection.max_output_tokens` 与 `ModelSelection.max_output_tokens` 均为 `Option<u32>`；有效值缺失且协议允许时交由 Provider 默认处理；准备记录保留本次采用值。`session_task --max-output-tokens N` 同时设置 Host 上限与主 Agent 配置。[模型设置](config.md#模型设置)
- **Provider 瞬态重试**：`RuntimeLimits.retry_transient_provider_errors` 默认为 `true`。最多尝试 6 次（5 次重试），所有可重试故障共用 2/4/8/16/32 秒指数退避加 0–25% 抖动；有效且不超过 30 秒的 `Retry-After` 可延长等待（缺失、无效或超 30 秒不禁用重试，超 30 秒提示会被忽略）。明确的认证、权限、额度、上下文、请求与无效响应错误视为终态。仅首个流内容前的错误可重试，输出开始后失败直接结束尝试以防重复副作用。每次重试复用已准备请求，仅实际派发计入请求预算；设为 `false` 或传入 `session_task --no-provider-retry` 可禁用（`limits.automatic_retries` 报告 5 或 0）。
- **畸形工具参数重生成**：启用 Provider 重试时，若完整工具调用响应包含无效 JSON 参数，Session 在派发前丢弃整批并基于已接纳上下文重生成。每 Step 最多重生成 5 次（跨重开保持计数），每接纳一批新工具调用开启新 Step；每次重生成计入模型请求预算。日志仅记录失败类别、工具调用索引、可用时的已注册工具名与 Step 尝试次数，不记录被拒参数原文。
- **日志与保留输出配额**：单条日志上限 1 MiB；分页上限 256 条并于 1 MiB 目标处停止（单条超限时整页小于 2 MiB）；输出单次读取上限 80,000 字节。保留输出配额含捕获帧与元数据，达上限时继续排空管道并将结果标记为不完整。默认每 Session 保留 128 MiB 数据与 64 个命名绑定，无引用普通输出 24 小时后可回收；通过 `RuntimeLimits` 的 `max_retained_output_bytes`、`max_named_values` 与 `output_retention_secs` 调整。
- **用量核算与清理失败**：`UsageTotals` 将缺失计数保留为 `None`，`unreported_requests` 标识输入/输出报告不完整；输入总量包含缓存输入（缓存计数为其子集），原始可选 Provider 报告单独保存。已知清理不完整会导致 `cancel` 或 `close` 失败。

## 调用程序

```bash
cargo run -p kuku --example session_task -- \
  --workspace /path/to/work --prompt-file /path/to/task.txt \
  --config /path/to/config.toml --data-dir /path/to/session-data \
  --connection work --model your-model-id \
  --output /path/to/result.json
```

- **重开与幂等恢复**：传入 `--session-id` 重开；重复相同 `--command-id`、Agent 与提示词可取回丢失的 `receipt` 与 `input_outcome`，不推进其他排队工作。`input_outcome` 报告状态、首次接纳 Turn 与可用输出/错误，`agent` 快照可能反映后续 Turn；提交新任务须换新命令 ID。
- **退出码判定**：仅当该输入完成、未超期限且清理成功时返回 0 退出码并报告 `runtime_completed: true`；等待、排队、停止、中断或撤回均返回非零状态。基准测试仍需独立判定器。
- **结果字段与选项**：输出包含持久模型/工具/Turn 计数、日志路径与游标、Provider 设置与报告、限额、耗时及清理状态。`--max-requests N` 限制本次打开的总尝试次数（省略时 `max_requests` 报 `null`）；`--max-agents` 限制保留 Agent 数；`--max-context-tokens` 限制配置上下文窗口 token 数；`--max-request-bytes` 独立限制序列化请求字节数（省略时继承 SDK 默认值）。

## 受控讨论与定时器

[`session_orchestrate.rs`](../../../crates/kuku/examples/session_orchestrate.rs) 展示在同一 Session 中编排两个独立 Agent，固定执行三轮：writer 起草 → reviewer 基于选定结果评审 → 关闭重开并等待 Host 定时器后由 writer 续作。reviewer 仅接收自身指令与选定结果，writer 跨重开保留完整历史。

通过三个文本文件分别提供任务、评审指令与续作指令（如让 writer 修复小程序并跑测试、reviewer 审查共享文件、writer 应用评审意见并验证），并使用[配置](config.md)中带环境变量凭据引用的具名连接：

```bash
cargo run -p kuku --example session_orchestrate -- \
  --workspace /path/to/work --config /path/to/config.toml \
  --prompt-file /path/to/draft.txt \
  --review-prompt-file /path/to/review.txt \
  --continue-prompt-file /path/to/continue.txt \
  --writer-connection direct --writer-model writer-model-id \
  --reviewer-connection openrouter-openai-responses --reviewer-model reviewer-model-id \
  --max-requests 16 --timer-ms 250 \
  --max-output-tokens 32768 --max-context-tokens 131072 \
  --data-dir /path/to/session-data --output /path/to/result.json
```

- **投递与配额边界**：前两轮输入使用 `Activation::Enqueue` 并显式推进，定时器事件以带关联的 `InputSource::External("timer")` 投递；每次投递使用稳定命令 ID 并核对相同重试回执。示例固定持有两个 Agent，禁用模型创建 Agent 与 Skill，显式关闭 Provider 自动重试（`retry_transient_provider_errors = false`），并对两次打开分别施加请求数上限（重开刷新该配额）；输出与上下文默认上限分别为 32,768 与 131,072 tokens，可用 `--max-request-bytes` 限制请求字节大小。
- **定时器、观察与判定**：Host 管理定时器生命周期并在重开后启动，Session 持久化已投递输入；观察者在执行稳定后排空，订阅消费不驱动工作。JSON 结果保存逐轮回执与快照、Provider 与工具事实、有界保留命令输出、休眠请求计数及关闭/重开证据。`runtime_completed` 要求三轮全部空闲结算、无待处理输入且持久关闭成功（任务产物需另行验证，处于等待状态的 Agent 视为未完成）。
