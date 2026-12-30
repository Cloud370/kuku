# SDK

打开 `kuku::Session`，发送 `Input`，再用 `Receipt` 跟踪这次输入。可以沿用内置循环，也可以按 Agent 指定 `Harness`，让它[不调用模型就能委派](#不调用模型的委派)或[审查整批工具调用](#审查整批工具调用)。两种做法都使用与[产品服务](server-api.md)相同的 Session 接口。

通过 [ACP](acp.md) 可以接入编辑器，也可以用 Rust 调用独立的 Agent 进程。

## 发送首个请求

装好 Rust 和 Cargo 后，新建项目，并从与本指南对应的源码检出添加 SDK。把 `/path/to/kuku` 换成你的检出路径。

```bash
cargo new kuku-first-request
cd kuku-first-request
cargo add --path /path/to/kuku/crates/kuku
cargo add tokio --features macros,rt-multi-thread
```

将[最小单模型配置](config.md#最小配置)保存为新项目里的 `config.toml`。填写连接的 URL 和模型 ID，再导出文件引用的密钥。将以下程序保存到 `src/main.rs`。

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

运行 `cargo run`。这个 Agent 使用 Session 的默认模型，不启用工具，也无需订阅事件。宿主也可在内存中构造 `kuku::config::Config` 并传给 `SessionOptions::new`。用 `ModelRef::new(connection, model)` 表示默认模型和 `Config.models` 的键，在 `Config.providers` 中设置凭据。[命令行嵌入示例](../../../crates/kuku/examples/session_task.rs)

## 跟踪一次输入

用 `Input.channel` 标明用户从哪里发送了这条消息，例如 `kuku TUI`。来源不明时留空。渠道不授予权限。宿主可以通过 `SessionOptions.host_guidance` 简要说明本次打开会话期间如何处理回复，最多 4096 字节。下次打开时可更新，或用 `None` 清除。两项都可能发送给模型并写入会话日志，请勿放入密钥。

只处理一段对话的宿主可以在等待或消息排队时调用 `session.foreground_wait("main")?`。处理一次返回的 `ForegroundWait`，答复或有新事件后再检查。它沿当前任务和匹配的委派请求查找待办。`ForegroundWait::Permission` 携带 `Box<PendingApproval>`，覆盖直接工具和前台脚本，跳过独立的后台 Job。`Blocked` 表示要先处理阻塞，`None` 表示眼下无需用户决策。例如，进程异常退出后若返回 `Blocked`，请先检查受委派的 Agent 是否需要恢复，再等下一条事件。

保存 Session ID（`session.id().to_owned()`）和这次输入的 `command_id`。重连时设置 `options.session_id = Some(session_id)`，使用同一数据目录打开 Session，再用 `session.receipt(command_id)?` 取回原回执。还需校验输入内容时用 `input_receipt(&input)`。回执包含 `command_id`、`agent` 和提交游标 `event_id`。

`input_outcome(&receipt)?` 查询这次投递的当前状态。处于排队 `Queued` 或已接纳 `Accepted { turn }` 状态时，`wait_for_input(&receipt).await?` 会继续等待，直到出现下列状态之一或 Session 关闭。关闭时返回最后已知状态。两者都不会激活排队工作。丢弃 future 只会结束本次等待。

| `InputOutcome` | 调用方可以确认的事实 |
|---|---|
| `Withdrawn` | 排队输入已撤回或被替换。 |
| `Waiting { turn }` | 本轮仍在进行。检查[问题](../how-it-works/sessions.md#等待与回复)、[委派](../how-it-works/sessions.md#委派的工作)或[待审批操作](#恢复待审批操作)。 |
| `Completed { turn, output }` | 本轮已提交答复，`output` 可以为空。 |
| `Stopped { turn }` | 本轮已停止。 |
| `Interrupted { turn, error }` | 本轮失败或执行中断，错误信息可能为空。 |

Turn 仍在等待时，重复调用 `wait_for_input` 会再次返回 `Waiting`。处理请求或等到新结果后再调用。请保留输入回执，传入创建 Agent 或回复审批的回执会报错。

回执始终对应首次接纳该输入的 Turn。多条输入可以共享同一轮的结果。后续 Turn 成功也不会覆盖之前的中断。[回执测试](../../../crates/kuku/tests/session_receipts.rs)

中断后重试时，Harness 第一次决定下一步就能看到已经接纳的输入和回信。比如审查结果已经到了，就能直接用，无需再次委派。后来排队的新消息仍按各自的投递时机处理。

## 选择下一步动作

在满足 `Debug + Send + Sync` 的类型上实现 `Harness`。其中 `next(&self, turn: &Turn<'_>)` 返回 `kuku::Result<Action>`。回调在 Session 锁外执行，等待恢复后可能再次进入，应保持简短且无副作用。

`Turn` 提供 Agent 地址 `agent`、本轮编号 `id` 和可选的候选答复 `candidate`。根据你的策略，选读需要的记录。

- `turn.inputs()?` 按接纳顺序返回本轮的 `InputWithValues`。从 `input` 读取消息，从 `values` 取得随消息附带的输出引用。
- `turn.first_pending_delegation()?` 返回最早一笔尚未收到答复的委派回执，无需复制回信正文。
- `turn.delegations()?` 按派发顺序列出委派。请求回执里有接收者和请求编号。回信被接纳后，`reply` 里有状态、正文和保留输出的引用。
- `turn.last_batch()?` 按提议顺序列出最近一批已完成的工具调用。可以只检查 `status`，也可以用 `call.result()?` 读取日志里的单项结果。
- `turn.events()?` 适合逐条核对本轮事件。如果从本轮接纳输入起的日志跨度超过 16 MiB，读取会失败。这段跨度也计入其他 Agent 写入的记录。

| 动作 | 请求运行时执行的操作 |
|---|---|
| `Action::Model` | 接纳符合条件的输入，准备一个模型 Step。 |
| `Action::Delegate { to, task, values }` | 向已有 Agent 分派工作并转交选中的输出引用。`delegate` 工具会检查权限。 |
| `Action::WaitFor(request)` | 接纳已到达的结果，或等待指定的未结委派。 |
| `Action::Deliver(text)` | 提交候选答复，由运行时检查必需的用户决定后结算。 |

### 不调用模型的委派

在首个程序中，用下方代码替换 `run`，并将打开 Session 的调用改为 `Session::open(options.with_harness("main", Arc::new(Coordinator))).await?`。协调器一次接收一项任务，最多委派一次。只有 `reviewer` 调用模型。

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

协调器先检查已有请求，再决定是否委派。用户可以[在等待期间插话](../how-it-works/sessions.md#委派的工作)，这里的策略会继续等同一份审查结果。示例使用受信任的本地策略，只有一个未启用工具的审查者，因此可以等它的当前执行结束（最多 30 秒）再查原输入回执。若宿主要求审批委派，先[处理审批](#恢复待审批操作)，再等审查者答复。

创建 Agent 时指定了外部 Harness，重开时也需要提供。若 `session.needs_harness("main")?` 为真，宿主仍可检查回执和待处理输入，但无法推进该 Agent。关闭 Session，用 `with_harness` 为同一地址提供实现后重开。若回信已入队，调用 `session.advance("main")?`，再跟踪原回执。日志记录对外部 Harness 的要求和 Turn 事实，Rust 实现由宿主提供。

### 审查整批工具调用

若只想改变处理模型提议的方式，从首个程序开始，把 `options.with_harness("main", std::sync::Arc::new(ReadOnly))` 传给 `Session::open`，设置 `tools: Some(vec!["read_file".into(), "write_file".into()])`，再让 Agent 审查文件。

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

每个 `ProposedCall` 提供 `id`、`name`、`arguments` 和 `read_only`（未知工具为 false）。对于格式正确的 `call_tool`，审查时看到的是原调用 ID、目标工具名、内层参数和目标的读写属性。[日志](events.md#跟踪一次工具调用)保留模型的原始提议。

在这个例子里，若先读后写，**两项都被拒绝**，不会进入准备、授权或派发。每项提议及其配对的 `blocked` 结果都可查询。全部只读时，整批进入[逐项授权](../how-it-works/permissions.md)，宿主仍可拒绝某项读取。默认的 `review` 会提交整批提议。[公开 Harness 接口测试](../../../crates/kuku/tests/session_harness.rs)

## 恢复待审批操作

输入进入等待时，读取 `session.pending_approvals()`。每项都包含具体的 `request`、类型 `kind`（`ApprovalKind::Tool` 或 `ApprovalKind::Script`）、可选的 `job_id` 和 `blocks_turn`。自动转为 Job 的工作仍可能阻塞当前轮次，用 `blocks_turn` 把它与独立的后台工作区分开。核对原 Agent（`conversation`）、`turn` 和审批人选中的确切请求 `id`。先展示 `tool`、`arguments`、`workspace`，有 `binding` 时也一并展示，再请审批人决定。每次决定使用新的命令 ID，仅在重试同一答复时复用。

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

这个示例也适用于重开后仍待审批的顶层调用。对于[脚本内的操作](../how-it-works/permissions.md#run_js-与后台-job)，请在脚本或 Job 运行期间查看待审批请求。同一 Turn 可以多次请求审批。

如果没收到响应，先用 `reply_permission_receipt` 核对。重复提交已保存的审批决定只会返回原回执。如果工作一直没有恢复，先检查[恢复与副作用](../how-it-works/permissions.md#恢复与副作用)，确认可以继续后调用 `advance`。

## 操作

| 操作 | 结果 |
|---|---|
| `Session::open(SessionOptions).await` | 获取 writer 并重建事实，不自动激活 |
| `SessionOptions::with_harness(address, harness)` / `session.needs_harness(address)` | 打开时提供 Harness，或检查某个 Agent 是否缺少所需实现 |
| `Session::open_for_creation(options, &input, &config).await` | 为首次发送意图认领显式指定的 Session，或在创建中断后重开同一认领 |
| `create_agent(command_id, address, AgentConfig)` | 持久幂等创建回执 |
| `create_agent_with_title(command_id, address, config, title: Option<String>)` | 新建 Agent 时可设置对话标题 |
| `rename_agent(command_id, address, title: &str)` | 只修改标题并返回持久回执，不唤醒 Agent |
| `configure_agent(command_id, address, AgentConfig)` | 下一安全边界的 Agent 局部默认值 |
| `send(Input)` / `advance(address)` | 持久投递与明确激活 |
| `send_configured(Input, AgentConfig)` | 一并提交投递和配置，用关联标识配置意图 |
| `agent(address)` / `agents()` | 不消耗输出的派生快照 |
| `agent_view(address)` | 所选 Agent 快照、排队输入和对应的已提交游标 |
| `agent_selection(address)` | 不执行的有效模型设置、能力和最终工具集合 |
| `wait_for_agent(address).await` | 最多等待当前 Agent 执行 30 秒，返回结算后的快照 |
| `receipt(command_id)` / `input_receipt(&Input)` | 查询和校验既有回执，不恢复执行 |
| `input_status(address, input_command_id)` | 查询输入已排队、已接纳或已撤回 |
| `input_outcome(&receipt)` / `wait_for_input(&receipt).await` | 跨等待和重开[跟踪一次输入](#跟踪一次输入) |
| `withdraw_input(command_id, address, input_command_id)` | 撤回排队中的消息或委派并返回其状态。已提交的问题回复和运行时结果不能撤回 |
| `advance_command(command_id, address)` | 幂等的显式推进 |
| `reply_permission_receipt(...)` / `reply_question_receipt(...)` | 校验既有回复回执，不恢复执行 |
| `events(after, limit)` / `observe(after)` | 有界分页与可续接观察 |
| `history_points(address, before, limit)` / `jump_history(command_id, address, target_event_id)` | 列出轮次，从已结算的位置继续并保留当前文件 |
| `read_output(output_id, &OutputRead)` | 按字节范围读取，或从上一页的 `next_offset` 续读 |
| `pending_approvals()` / `reply_permission(command_id, address, request_id, allow)` | 查看待审批操作或回复其中一项 |
| `reply_question(command_id, address, request_id, text)` | 以关联输入投递精确问题回复 |
| `active_execution_groups()` | 按委派关系列出仍有成员在执行的各组 Agent 地址。排在其他任务之后的委派不会加入当前任务所在的组。 |
| `advance_needs_capacity(address)` | 预估显式推进是否需要执行名额。这个判断不授予任何操作权限。 |
| `input_retry_needs_capacity(&receipt)` | 核对原输入后，判断重发是否可能唤醒 Agent。返回 `false` 时，宿主可直接返回原回执。 |
| `pending_wakes()` | 查看可唤醒 Agent 的排队输入，包括新用户消息、问题答复、匹配的委派结果和 Job 完成通知。每个 Agent 至多返回一个 `Receipt`。 |
| `wake_input(&receipt)` | 复核入箱记录并激活对应 Agent。回执失效或 Agent 当前无法运行时返回 `false` |
| `manage_memory(command_id, address, action).await` | 提交 `kuku::memory::MemoryAction`，取得持久回执 |
| `cancel(address).await` / `close().await` | 等待所属清理与持久结算 |
| `cancel_execution(command_id, address, execution_id, requester).await` | 停止所观察到的执行，等待所属清理并暂停队列 |
| `interrupt_execution(command_id, address, execution_id, requester).await` | 打断所观察到的执行，成功清理后继续已有符合条件的排队输入，不重试被打断的 Turn |
| `Session::read_agents(events_path)` | 不创建运行资源的离线恢复快照 |
| `Session::read_view(events_path, address)` / `Session::read_receipt(events_path, command_id)` | 从关闭的 Session 读取 Agent 视图或命令回执 |

从 `AgentSnapshot.title` 读取对话标题。标题须为非空白的单行文本，最多 120 个 Unicode 字符，不能含控制字符。标题属于 Agent，修改配置或重开会话后仍会保留。改名后要验证创建回执，用创建时的配置和标题调用 `create_agent_receipt_with_title(command_id, address, &config, title.as_deref())`。重试已提交的命令会返回原回执，保留后续改名。

`AgentSnapshot.assignment_task` 显示当前委派的任务摘录，委派结束时清空。后续输入可以单独更新 `admitted_task` 或 `queued_task`。执行控制操作时，用地址和对应的请求 ID 或执行 ID 定位目标。

通过 `AgentSnapshot.questions` 查找待答问题。查看 `required` 了解[任务是否需要答复才能完成](../how-it-works/sessions.md#等待与回复)。答复时使用原 Agent 和请求 ID。每个 Agent 的待答必答题、可选题和排队输入分别计数，各自的上限均为 `RuntimeLimits.max_pending_inputs`。

答复入箱后，进程可能在执行前退出。重开 Session 时，查看 `AgentView.pending_wakes` 或调用 `pending_wakes()`。为就绪的 Agent 取得执行名额后，调用 `wake_input(&receipt)`。它会复核回执、等待条件和权限，不会绕过 Job 审阅、重启已停止或已中断的工作，也不会重复投递。

默认情况下，请求唤醒的 Agent 消息、匹配的委派回信和 Job 完成通知都能唤醒符合条件的 Agent。宿主自行管理并发名额时，把控制 Agent 消息的 `SessionOptions.message_activation` 和控制结果通知的 `SessionOptions.background_activation` 都设为 `Activation::Enqueue`，拿到名额后再调用 `wake_input`。服务端采用这种方式。正在运行的 Agent 仍能在下一步接收消息。指定 `wake: false` 的消息会留在队列中，等 Agent 因其他原因运行时再处理。

如果宿主发送消息或答复问题时没有预留新名额，请使用 `session.with_deferred_input_wakes()` 返回的句柄。即使接收方在投递前刚好完成委派，新任务也会留在队列中，宿主可通过 `pending_wakes()` 找到它，取得名额后再唤醒。

设 `SessionOptions.allow_memory_writes = true` 后，`main` 的工具配置可以启用 [`update_memory`](tools.md#update_memory)。默认值为 `false`。该工具受权限模式、宿主授权和项目策略约束。用 `AgentSnapshot.memory` 读取已提供的文档、近期改动和项目模式。用 `Session::read_memory_documents(data_dir, workspace, &agent)` 读取磁盘上的当前文档，用 `kuku::memory::MemoryMode::for_workspace(data_dir, workspace)` 读取当前策略。用户通过 `manage_memory` 管理笔记时，`Edit` 与 `SetMode` 均须传入读取文档时的工作区。使用该快照的 `agent.config.workspace`，未设置时使用 Session 工作区的规范绝对路径。`Edit` 还需传入文档版本。`Accept`、`Reject` 和 `Undo` 使用稳定的变更 ID。[协议字段](server-api.md#memory-操作)

`SessionOptions::new(workspace, data_dir, config)` 接收解析完成的配置，还可设置 Prompt 资源、限额与宿主 `ToolAuthorizer`。显式选模型时，同时填写 `AgentConfig.connection` 和 `AgentConfig.model`。两项都留空时，先用预设指定的模型，再用 Session 默认值。可用 `Session::default_model()` 查询保留的初始默认值。

配置 `AgentConfig.workspace` 时，kuku 会解析符号链接并保存绝对路径。此后即使改变链接目标，待审批的操作仍指向原工作区。

`AgentConfig` 还可设置预设、思考强度、服务档位、输出 token、指令、工作目录和 Skill 选项。`AgentConfig.tools` 覆盖预设的工具选择。创建或配置 Agent 时会解析并保存预设指令、连接与模型以及工具。重新应用预设时，文件上的修改才会生效。[Session 生命周期和回执](../how-it-works/sessions.md)

`Input::new` 默认使用 `InputSource::User`。宿主输入、外部事件和普通 Agent 消息应分别将 `Input.source` 设为 `Host(name)`、`External(name)` 或 `Agent(address)`。运行时保留 `Job`、`Delegation`、`Result` 和 `QuestionReply` 用于内部投递。宿主可以单独创建 Agent，用 `Activation::Enqueue` 仅入箱，再自行决定何时推进。[输入来源](events.md#输入来源) · [委派的工作](../how-it-works/sessions.md#委派的工作)

`Input.timing` 区分默认的 `InputTiming::NextStep` 和 `InputTiming::NextTurn`。`AgentSnapshot.execution_id` 标识本次执行。`Observation::Live` 包含来源 Agent、执行标识、Turn 和发布该进度时最新的已提交游标。用 `agent_view` 取得与所选 Agent 状态对应的游标，从那里开始观察。

`AgentSnapshot.config` 是请求的配置，`active_config` 记录正在执行或等待中的配置。模型和思考设置可在下一次尚未准备的模型请求生效。工作区、行为和工具设置在下一轮生效。

`session.agent_selection(address)?.tools` 返回 `SelectedTool` 列表。`deferred` 表示顶层是否要通过 `call_tool` 调用，`scriptable` 表示这个 Agent 能否在 `run_js` 中调用。`input_schema` 说明顶层参数。脚本内的实际用法请查 `tools.methods` 或 `tools.tool_search`。

调用 `Session::save_input_image(agent, bytes).await` 为接收 Agent 保存 PNG 或 JPEG，再把返回的引用加入 `Input.images`。内置 Session 传输在选中的路由通过 `AgentSelection.image_input` 报告支持时接收图片。SDK 会校验图片内容。每张最多 1 MiB 和 32 Mi 像素，每条输入最多四张。可依次保存多张图片再提交。新暂存的附件保留一分钟，之后适用普通输出的保留策略。接近请求字节上限时，运行时优先保留本次发送的附件，再按剩余空间带上历史图片。Agent 可在队列中的附件被接纳或撤回后切换到纯文本路线。

如果知道图片来自工作区的哪个子目录，提交前可调用 `image.with_source_dir("docs/screens")?`，让 Agent 随图片收到适用的[项目指令](config.md#prompt-文件与项目指令)。来自剪贴板的图片无需指定目录。切换工作区后，旧目录线索失效，SDK 仍使用原先保存的图片内容。

通过传输接口提供可重试的创建时，`open_for_creation` 会按持久认领核对初始输入、配置和可选 Prompt 目录。宿主仍须使用稳定的命令标识创建 Agent 和提交输入。该 Session 已打开时，使用 `verify_creation(&input, &config, prompts_dir)`。

`Session::read_agents` 从日志重建离线恢复状态，将没有终结事实的 `Running` 映射为 `Interrupted`，即使另一个运行时仍然活跃。查询当前活状态应使用已打开 Session 的 `agent` 或 `agents`。

`SessionHistory::read_with_turns(events_path)` 一次读取历史可见性、Turn 编号和对应的已提交游标。用 `page_before` 分页读取事件，用 `includes` 判断事件是否属于当前历史，用 `rewind_page` 分页查看一次消息回退的内容。`Session::agents_with_cursor` 和 `Session::read_agents_with_cursor` 一次返回 Agent 列表和游标。`session_files` 从文件系统发现日志。`SessionFile::workspace` 直接返回工作区路径，无需读取日志正文。`SessionFile::listing` 读取会话选择器需要的标题、状态和等待中的 Agent。

`Session::rewind_message(command_id, address, event_id, expected_text)` 返回 `Receipt`，工作区文件保持不变。异步的 `rewind_message_command` 可省略原文，并能暂停当前执行。用 `Session::jump_history` 切换到已结束的一轮并保留当前文件。目标在当前历史中时，`Session::preview_file_rewind` 返回工作区相对路径、可用的增删行数、跳过的文件和指纹。用户确认预览后，将指纹传给 `Session::jump_history_with_file_restore`。如果方案已经变化，SDK 会在应用前拒绝。恢复只使用直接调用内置 `write_file` 和 `edit_file` 产生的可核验记录。脚本和 Shell 的改动不在恢复范围内。[Session 行为](../how-it-works/sessions.md#消息回退)

## 宿主适配器

用 `SessionOptions.model_adapter` 设置 `Arc<dyn ModelAdapter>`，并向 `SessionOptions.tools` 添加 `Arc<dyn ToolAdapter>`。这些工具进入公开 SDK 的同一执行链；[外部调用测试](../../../crates/kuku/tests/adapter_runtime.rs) 覆盖实际文件动作、宿主拒绝、保留输出，以及取消时等待清理。

`ModelAdapter` 接收冻结的 `ModelRequest`，包含选定连接、协议、端点、模型、原生设置、关联和精确请求正文，不包含认证请求头；返回由 `ModelEvent` 组成的 `ModelStream`。配置选择和 `agent_selection` 不读取环境凭据，内置 HTTP 传输只在发送前解析凭据；自定义传输自行负责认证。SDK 继续负责准备屏障、请求额度、模型并发、响应校验、用量与持久日志。丢弃适配器尚未完成的 future 或返回的流时，适配器必须释放其传输资源。

请妥善保管请求原始地址和序列化后的选择结果。调试输出会隐藏端点的私有路径和查询参数，传输层仍能拿到完整 URL。

文本回答结束时，先发 `StopReason { reason: ModelStopReason::EndTurn }`，再发 `StreamEnd`。请求调用工具时，先结束每个调用，再发 `StopReason { reason: ModelStopReason::ToolUse }`。停止原因之后还可以报告用量。最后发 `StreamEnd` 并关闭流。提前断开连接时，本次回答不完整，提议的工具不会执行。压缩请求需要返回非空摘要，并以 `EndTurn` 结束。

同一个 Agent Turn 内，所有模型 Step 的工具调用 ID 都必须唯一，恢复后也一样。不同 Agent 或 Turn 可以复用 ID。

### 注册工具

在[首个程序](#发送首个请求)的项目里运行 `cargo add serde_json`，把下面的适配器放在函数外。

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

把 `options` 声明为可变，在 `Session::open` 前加入 `options.tools.push(std::sync::Arc::new(AppVersion));`。在 `run` 中设置 `tools: Some(vec!["app_version".into(), "run_js".into()])`，然后问“宿主应用正在运行哪个版本？”

- `deferred(true)` 让模型按需查询参数定义，无需写 JavaScript 就能调用。名称里有点号或超过 64 字节时，工具总是按需发现。
- `scriptable(true)` 让选用了 `run_js` 的 Agent 也能在脚本中调用该工具。`ToolSpec::new` 默认关闭这两个选项。按精确名称选择目标工具。默认工具集已有两个发现入口。显式指定工具时，开启任一选项会添加 `tool_search`，有延迟工具时还会添加 `call_tool`。不要把这两个入口写进 `AgentConfig.tools`。用 `session.agent_selection("main")?.tools` 查看完整选择，包括延迟工具的定义。[模型调用与脚本写法](tools.md#查找和调用工具)
- 保持 `definition()` 的返回值稳定，直接从本地读取。kuku 在执行前会再次核对定义。参数必须是对象，kuku 会检查常见约束，最多嵌套 32 层、检查 65,536 次。适配器负责业务规则和完整的 schema 校验，包括引用、模式匹配和组合条件。
- 按真实影响声明权限。顶层 `ToolAccess::Read` 调用可以与其他工具并发。`Write` 和 `Execute` 与该 Agent 的工作区变更按序执行。长操作应监听 `cancellation.cancelled()`，返回前清理自己启动的工作。清理失败时设置 `ToolOutput.cleanup_incomplete`。无法确认操作结果时，单独设置 `ToolOutput.outcome_unknown`。

**注册限制。** 每个 Session 最多注册 128 个适配器，给 Agent 显式选择工具时最多填 128 个名称。名称区分大小写。普通宿主工具名由 1–128 个 ASCII 字母、数字、下划线、连字符或点号组成。不可重名、占用内置名称、使用 `mcp__` 前缀或以下保留名。

```text
tool_search call_tool methods create_output append_output finish_output
__proto__ then constructor prototype
```

描述最多 16 KiB，JSON schema 对象最多 64 KiB。`ToolSpec.max_result_bytes` 默认 16 KiB，可设为 1–64 KiB。它与 `max_preview_bytes` 中较小的值限制首次工具预览。较大的结构化结果存入保留输出。为 Agent 选用 `read_output`，即可按引用继续读取。

### 接入 MCP stdio 服务

使用支持 MCP 工具和 stdio 传输的[可信本地服务](../how-it-works/permissions.md#mcp-服务)，协议版本为 `2025-11-25`。要试用仓库里的[离线测试服务](../../../crates/kuku/tests/mcp_stdio/server.py)，请安装 Python 3 并替换下方的仓库路径。在首个程序里把 `options` 声明为可变，在 `Session::open` 前插入以下代码。

```rust
let script = "/path/to/kuku/crates/kuku/tests/mcp_stdio/server.py";
let python = if cfg!(windows) { "python" } else { "python3" };
let server = kuku::mcp::StdioServer::new(
    "repo", "team-a", python, ["-I", "-u", script, "normal", "demo"], &options.workspace,
).env("MCP_FIXTURE", "test-env-secret");
options.mcp_servers.push(server.connect().await?);
```

在 `run` 中设置 `tools: Some(vec!["mcp__repo__Second.echo".into()])`，然后问“请调用 Second.echo，operation 传 structured”。[测试服务](../../../crates/kuku/tests/mcp_stdio.rs)要求环境变量的值与示例一致，并会在工作目录写入标记文件。

接入自己的服务时，换成对应的服务标识、账号标识、可执行文件、参数和环境变量。在已连接的服务上调用 `tools()` 查看工具的精确名称。发现的工具默认都延迟提供定义，且可在脚本中使用。需要脚本时加上 `run_js`。

- `connect().await` 启动进程并获取工具清单。工作目录必须与 Agent 的工作区一致。子进程只继承已设置的 `PATH`、`HOME`、`USERPROFILE`、`SYSTEMROOT`、`TEMP`、`TMP`、`TMPDIR` 和 `LANG`。用 `.env(key, value)` 补充服务专用变量。
- 同一连接串行执行调用。发现时最多读取 64 页、128 个工具，每条消息最多 1 MiB。清单无效、有重名或不完整时，发现失败。`.timeout(duration)` 分别限制整个发现过程和每次调用，包含排队时间。默认 30 秒，必须大于零且不超过一天。清理另有宽限期。
- 文本块写入 `ToolOutput.content`，对象形式的 `structuredContent` 写入 `ToolOutput.data`。非文本块会标明已省略。工具报错和 JSON-RPC 错误都会返回错误状态。
- 如果服务声明了 `tools.listChanged`，收到 `notifications/tools/list_changed` 后，kuku 会在原连接上重新读取完整清单。读取期间再次收到通知时，会在原有页数和时间限制内重新读取。等待审批的这一轮仍保留原工具列表，派发前会核对最新定义。刷新后如果某个服务会使 Session 注册的工具超过 128 个，该服务的工具会整体停用，其他服务和宿主工具仍可用。已执行的调用不会重放。重开后，这一轮仅能调用原清单中未变更的工具。新增或修订的工具从下一轮起可用。
- 最后一个服务句柄释放后，连接关闭。断线、刷新失败或在途调用被中断后，宿主需在重开时重新连接。添加新服务或更换启动参数也由宿主显式处理。

自行实现传输时，用 `spec.mcp(server, tool, scope)` 将公开名称设为 `mcp__<server>__<tool>`，保存 `kuku::McpBinding` 并开启两个选项。适配器仍需实现执行逻辑。服务标识由 1–64 个 ASCII 字母、数字、连字符或下划线组成，不能含 `__` 或以下划线结尾。远端工具原名允许上述字符和点号，长度为 1–128 个字符。不同账号提供同名工具时，请用不同的服务标识。[账号范围](../how-it-works/permissions.md#mcp-服务)不能全为空白、超过 256 字节或含控制字符。

## 工作区执行

模型通过 Session 选定的工具调用 [`run_command` 或 `run_js`](tools.md#运行本机程序)。嵌入宿主通过 `Session::events` 或 `Session::observe` 读取 `kuku::event::EventPayload::ToolResult` 的 `structured` 字段，可以用 `kuku::execution::CommandExecutionFacts::from_structured` 解码命令结果。`invocation` 通过 `program` 和 `args` 数组保留程序名及参数边界，调用解释器时格式相同。`started`、`termination`、`exit_code` 和 `signal` 描述宿主观察到的进程结果。`capture_complete`、`cleanup_incomplete` 和 `output_ref` 描述保留证据与清理情况。可信宿主可将 `output_ref.id` 交给 `Session::read_output` 分页读取，再用 `OutputSegment::as_bytes()` 获取原始字节。`reported_tests` 包含从程序输出获得的统计。任意外部程序造成的文件变更可能仍然未知。

停止执行或取消 Job 时，直接的用户操作传入 `StopRequester::User`，宿主自动操作传入 `StopRequester::Host`。用 `JobResult.stop_source` 查看停止来源。即使收到了停止请求，原操作也可能已经成功完成。

工具返回 [Session Job](tools.md#后台任务) 时，用 `Session::jobs(agent)` 列出最近及正在运行的 Job，或用 `Session::job(agent, job_id)` 查询单个 Job。调用 `Session::wait_job(agent, job_id).await` 等待最终结果，或调用 `Session::cancel_job(agent, job_id, requester).await` 请求取消并等待清理。Job 状态包括 `running`、`completed`、`failed`、`timed_out`、`cancelled` 和 `interrupted`。终态的 `JobSnapshot.result` 包含该动作的结构化结果。命令捕获完成后，可将其 `output_id` 传给同一个输出读取器，`output_ref` 提供所捕获的字节范围。

`RuntimeLimits.job_admission_timeout_ms` 限制进程或脚本 worker 的启动等待，默认 30 秒。`RuntimeLimits.job_foreground_wait_ms` 从启动开始计算前台观察窗口。顶层工具默认总期限 300 秒，包含排队，所请求的期限由默认 3600 秒的 `RuntimeLimits.max_job_seconds` 限制。`RuntimeLimits.max_command_seconds` 可单独限制每个命令进程，包括脚本内的命令。

通过 `RuntimeLimits.max_command_memory_bytes` 给直接命令和 `run_js` 启动的命令设置操作系统内存上限，默认是 `None`。Unix 限制单个进程的地址空间，子进程继承该限制。Windows 限制现有进程 Job Object 的提交内存。命令结果的 `memory_limit_bytes` 记录请求的上限。

`run_js` 的结果类型为 `kind: "workspace_script_result"`，可以用 `kuku::WorkspaceScriptFacts::from_structured` 解码。结果包含脚本内联返回的 `value` 及已观察到的宿主 `actions`。完整 JSON 单独保留时，`value` 为空，`output_ref` 提供读取位置。每个动作记录 ID、工具、状态、摘要、截断情况及有界结果。动作状态 `unknown` 表示宿主未能确认最终结果。即使脚本失败，也可以结合整次调用的 `timed_out`、`cleanup_incomplete` 和 `not_dispatched` 核对部分完成的工作。见[脚本方法](tools.md#javascript-组合工具)。

用 `kuku::execution::WorkspaceActionReceipt::from_event` 解码[脚本内的派发和结果记录](events.md#跟踪一次工具调用)。在脚本的动作列表中，`kuku::WorkspaceScriptOperation::External(name)` 表示宿主或 MCP 调用，`ToolSearch` 表示工具发现。要取实际调用的完整名称，用 `action.tool.tool_name()`。`action.tool.name()` 是显示用的类别，外部调用统一显示为 `external`。

`kuku::execution::FileMutationFacts` 描述写入、精确编辑或移除操作，提供路径、可用的变更前后哈希、字节计数和 `commit_state`。`published_unconfirmed` 表示文件变更已经发生，最终持久化尚未得到确认。重试前应检查文件。

`RuntimeLimits.workspace_script` 限制单次调用的内存、JavaScript 执行时间、宿主请求、操作队列和结果大小。等待宿主动作的时间不计入 JavaScript 执行预算。在多个 Session 的 `SessionOptions.workspace_host` 中传入同一个 `WorkspaceExecutionHost` 的克隆即可共享容量。进程内默认允许两个脚本 worker 和八个并发工作区操作。脚本宿主动作、直接文件工具、命令和面向模型的输出读取共用操作容量。`WorkspaceExecutionHost::metrics` 可查询当前、峰值和累计启动的 worker 数，无需启动 worker。

## 命名值

调小输入限额后重开会话，用同一命令 ID 重发相同内容仍可取回原回执。队列里的输入超限时，`advance` 会指出哪条输入受阻。可以替换或撤回它，也可以调大限额后重开。

把指令留在 `Input.text`。直接输入超过 `RuntimeLimits.max_input_bytes` 会失败。要发送大文件，请把已授权、可读的 `std::fs::File` 交给 `Session::save_named_file`，再按引用发送快照。在首个程序中为 `main` 设置 `tools: Some(vec!["read_output".into()])`，把发送问候的语句换成以下代码。

```rust
let file = std::fs::File::open("build.log")?;
let saved = session.save_named_file("main", "build_log", file, false).await?;
let input = Input::new("inspect-log", "main", "Find the first error in the attached log.");
let receipt = session.send_with_values(input, &[saved.reference])?;
```

`save_named_file` 从普通文件的第零字节开始流式读取，忽略句柄当前的位置。调用返回前请保持文件稳定。快照连同存储开销必须同时满足 `max_output_bytes` 和 `max_retained_output_bytes` 的剩余额度。读取或预留空间失败时，原绑定保持不变。Agent 收到引用，输入里不会附上原路径或文件正文。

对于大段粘贴，调用 `session.save_named_value("main", "paste", kuku::NamedValueSource::Text(text), false).await?`，再按同样的方式发送返回值的 `reference`。其他来源有 `Json`、`Bytes` 和 `Output(id)`。最后一种直接绑定已有捕获，无需复制。要替换绑定，将最后一个参数设为 `true`。[命名与分享](tools.md#命名会话值)

- 每次最多传八个互不重复的完整 `OutputReference`。来源为 `InputSource::Agent(address)` 时校验发送 Agent 的访问权，否则校验接收方的访问权。接收方按 ID 读取。以后替换绑定也不会改变这次投递的内容。
- 需要同时提交配置时，用 `send_configured_with_values(input, config, &values)`，并设置非空的输入关联标识。用 `input_receipt_with_values(&input, &values)` 核对重试。
- 用 `named_value`、`named_values` 或离线的 `Session::read_named_values(events_path, agent)` 查看元数据。用 `read_agent_output(agent, output_id, &OutputRead)` 或离线的 `Session::read_saved_agent_output` 读取正文。[仅凭日志能恢复哪些内容](events.md#输入来源)

用 `Session::send_edited(input, values, event_id)` 从一条可见用户消息之前回退，并在同一次持久化操作中提交替代消息。用相同的命令 ID、替代消息和原事件重试，返回原接收回执。

## 调用程序

```bash
cargo run -p kuku --example session_task -- \
  --workspace /path/to/work --prompt-file /path/to/task.txt \
  --config /path/to/config.toml --data-dir /path/to/session-data \
  --connection work --model your-model-id \
  --output /path/to/result.json
```

使用 `--session-id` 重开。回执丢失时，使用相同的 `--command-id`、Agent 和提示词取回 `receipt` 和 `input_outcome`，不会推进其他排队工作。结果给出输入状态、首次接纳它的 Turn，以及已有的输出或错误。`agent` 快照可能对应后续 Turn。提交新任务时使用新的命令 ID。

只有该输入已完成、任务未超时且清理成功，程序才会以成功状态退出并报告 `runtime_completed: true`。等待、排队、停止、中断和撤回都会返回非零退出码。benchmark 仍需实际判定器。

结果还包含持久模型、工具和 Turn 事实数、日志路径和游标、provider 设置和报告、限额、耗时和清理状态。`--max-requests N` 可限制本次打开期间的尝试次数。省略时，示例用 `null` 报告 `max_requests`。`--max-agents` 设置保留的 Agent 上限。`--max-context-tokens` 按 token 设置配置上下文窗口的上限。`--max-request-bytes` 独立限制序列化请求字节数，省略时继承 SDK 默认值。

## 限额与用量

注册的 `ToolAdapter` 调用共用宿主动作容量。可覆盖 `ToolAdapter::execute_with_limits`，在自己的执行器中使用 Session 的 `RuntimeLimits`。SDK 对返回内容应用保留输出配额，并将较大的结构化值流式写入捕获。执行器内部的分配和进程由适配器管理。

`RuntimeLimits.workspace_io` 配置直接工具和 `run_js` 宿主动作共用的文件额度。每次操作获得自己的额度。需要共用 worker 和宿主动作容量的 Session 可使用同一 `WorkspaceExecutionHost` 的克隆。宿主容量独立于 Session 或 Agent 数量配置。

等待审批不占用 I/O 时限。直调和脚本中的文件操作共用同一规则，等待名额和工作线程合计最多 30 秒。开始后另有 30 秒协作取消期限，超时仍要等工作线程确认结果。读取或搜索保留输出的 10 秒时限包含排队。两类操作的名额都独立于命令。

| 工作区 I/O 额度 | 默认值 | 适用范围 |
| --- | ---: | --- |
| `scan_bytes` | 2 GiB | 一次搜索或文件扫描读取的源字节 |
| `scan_entries` | 1,000,000 | 一次工作区扫描或 Session 日志查询检查的条目 |
| `scan_timeout_ms` | 30,000 | 遍历、搜索和 Session 日志查询的耗时额度，在读入和目录项边界检查。宿主管理截止时间时可设为 `None`。 |
| `search_path_bytes` | 64 MiB | 一次搜索为排序保留的候选路径 |
| `search_line_bytes` | 1 MiB | 搜索单行可缓冲的源字节 |
| `text_bytes` | 8 MiB | 一次编辑的源文本和替换结果，或一次完整写入的内容 |
| `context_file_bytes` | 256 KiB | 单份记忆或项目指引文件 |

默认限额允许 64 个 Agent、每 Agent 128 条待处理输入、65,536 输入字节、四个模型流、每个 Agent 在一个 Step 内并发调用八个工具、每份保留输出 8 MiB、首次预览 8 KiB 和 128 条临时观察。宿主需要限制传输大小时，可通过 `RuntimeLimits::max_request_bytes` 设置序列化请求上限。预览至少 1 KiB，以保留完整引用和标志。

`RuntimeLimits.max_read_file_bytes` 设置[模型直读文件](tools.md#文件与-skill)的字节预算，独立于仍用于搜索分页和保留输出预览的 `max_preview_bytes`。

同一次进入模型上下文的工具结果、Job 投递和委派答复，共享 `RuntimeLimits.max_batch_evidence_bytes` 设定的 UTF-8 文本额度。默认 64 KiB，可设为 1 KiB–16 MiB。kuku 先给回执和引用留出空间，再分配预览额度，分配与完成顺序无关。必要信息可能超过这个目标。用户明确输入的指令保留原文。重试和重开沿用[已经接纳的内容](events.md#大批工具结果算几条消息)。请求本身的上限仍然生效。

`RuntimeLimits.max_requests_per_open` 可限制所有 Agent Turn 的总尝试数，重开后重置。`RuntimeLimits.max_output_tokens_per_request` 可为宿主上的每次响应设置生成上限。两者默认都是 `None`。Agent 显式设置的输出上限优先于模型配置，宿主上限适用于每个 Agent。Rust 的 `ModelConfig.max_output_tokens`、`AgentSelection.max_output_tokens` 和 `ModelSelection.max_output_tokens` 类型均为 `Option<u32>`。协议允许时，省略有效值就由供应商选择默认行为。请求准备记录给出本次请求采用的值。`session_task --max-output-tokens N` 同时设置宿主和主 Agent 的上限。[模型设置](config.md#模型设置)

`RuntimeLimits.retry_transient_provider_errors` 默认为 true。最多进行六次尝试（五次重试），所有可重试的 provider 故障共用 2/4/8/16/32 秒指数退避，并加 0–25% 抖动。有效且不超过 30 秒的 `Retry-After` 可延长等待；缺失、无效或更长的提示不会禁用重试，超过 30 秒的提示会被忽略。传输层将明确的认证、权限、额度、上下文、请求和无效响应错误视为终止条件。首个流内容前的错误可以重试；输出开始后发生的可重试错误会结束本次尝试，以免重复已发出或持久化的副作用。每次重试沿用已准备请求，只有实际派发的尝试计入调用方请求预算。可将此选项设为 false 或使用 `session_task --no-provider-retry` 关闭重试。示例在 `limits.automatic_retries` 中报告五次允许的重试（禁用时为零）。

开启 provider 重试时，如果一次完整的工具调用响应包含无效 JSON 参数，Session 可以请求模型重新生成响应。整批调用会在派发之前丢弃，重生成使用已经接纳的上下文。每步最多重生成五次，重开 Session 后也沿用这个计数。每接纳一批工具调用就进入新一步。每次重生成计入调用方的模型请求预算。日志记录失败类别、工具调用索引、可识别的已注册工具名和当前步骤的尝试次数，省去被拒绝的参数原文。

日志每记录最多 1 MiB。分页最多 256 条，达到 1 MiB 目标停止，单条超出时整页小于 2 MiB。输出读取最多 80,000 字节。保留输出配额含捕获帧及元信息。达到配额时运行时继续排空管道，并将保留结果标记为不完整。Session 默认保留总计 128 MiB 的数据与 64 个命名绑定。没有引用的普通输出保留 24 小时后可被回收。可通过 `RuntimeLimits` 中的 `max_retained_output_bytes`、`max_named_values` 和 `output_retention_secs` 调整这些限额。

`UsageTotals` 将缺失计数保留为 `None`；`unreported_requests` 标识输入／输出报告不完整。输入总量包含缓存，缓存计数是其子集。原始可选 provider 报告分别持久保存。已知清理不完整使 `cancel` 或 `close` 失败。

## 受控讨论与定时器

[`session_orchestrate.rs`](../../../crates/kuku/examples/session_orchestrate.rs) 是一个小型宿主示例，在同一 Session 中使用两个独立 Agent。它恰好准入三轮工作：writer 起草、reviewer 根据选定的 writer 结果评审，以及关闭并重开 Session、等待宿主定时器后的 writer 续作。reviewer 只接收自己的指令和选定结果；writer 在重开后保留自己的历史。

用三个文本文件分别提供任务、评审指令和续作指令。例如，让 writer 检查并修复一个小程序、运行测试，让 reviewer 检查共享文件，再让 writer 按选定评审修改并验证结果。使用[配置](config.md)中的具名连接，凭据通过环境变量引用提供。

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

宿主用 `Activation::Enqueue` 投递前两个输入，分别显式推进接收者，再通过带关联的 `InputSource::External("timer")` 投递定时器输入。每次投递都有稳定的命令 ID，并核对相同重试的回执。示例固定持有两个 Agent，禁用模型创建 Agent 和原生 Skill，分别限制两次打开期间的模型请求总数。重开会续用宿主新授权的请求额度。输出和上下文默认值为 32,768 和 131,072 tokens。使用 `--max-request-bytes` 可设置宿主请求字节上限。

宿主负责定时器的生命周期，并在重开后启动它；Session 持久化已投递的输入。观察者在执行稳定后才消费事件，因此观察订阅不会驱动工作。JSON 结果保留逐轮回执与快照、provider 和工具事实、有界的保留命令输出、休眠请求计数，以及关闭和重开证据。`runtime_completed` 要求三轮都稳定为空闲、没有待处理输入，并成功完成持久化关闭；任务产物仍需独立验证。等待中的 Agent 会报告为未完成。
