# 管理 Session

Session 记录完整的对话上下文、分支历史、待决请求与保存值。在 TUI 中，用 `/resume` 重开当前工作区的历史会话，用 `/agents` 选择下条消息的接收 Agent；每个终端窗口各自维护独立草稿。[终端界面](../reference/cli.md#终端界面)

在 `/resume` 选择器中，直接输入关键词过滤并按 `Enter` 打开高亮项。仅打开 Session 不会触发模型请求。

## 回溯或从历史节点继续

Agent 处于空闲状态时，在 TUI 中选择 **消息 → 会话分支**（Messages → Conversation branches）即可查看对话历史节点。例如从第 100 轮回退到第 90 轮另起分支后，随时可再次打开该列表切回原先保存的第 100 轮——两条分支都会完整保留在同一个 Session 中。[回退与分支切换](../reference/cli.md#回退与分支切换)

## 列出 Session 与 Agent

```bash
kuku list                                  # 仅当前工作区
kuku list --all                            # 所有工作区
kuku list --workspace /path/to/workspace   # 指定工作区
kuku list <session-id>                     # 查看某 Session 内各 Agent 的地址、状态与排队数
```

## 继续 Session 或回复待决请求

在命令行继续已有会话：

```bash
kuku run --session <session-id> "continue"
kuku run --continue "continue"
```

传入 `--agent reviewer` 可在同一 Session 内新建或续接其他 Agent：新 Agent 以独立上下文启动，已存在的地址则会保留自身的上下文与模型配置。

### 在 TUI 中回复提问与审批

- **聚焦请求**：提问与审批出现时不会抢走当前输入焦点。点击对应请求或在输入框按 `Tab` 聚焦；若同时存在待审批操作与提问，`Tab` 打开审批，`Shift+Tab` 打开提问。继续按 `Tab` / `Shift+Tab` 可在多个 Agent 的请求间切换，作答前请核对提问者与[是否必答](../how-it-works/sessions.md#等待与回复)。
- **审批操作**：决定前先核对请求中的 **Agent、具体操作、工作目录与原因**，然后按对应键或选中确认：
  - `y`：**仅允许这次**（放行当前这一次调用）
  - `n`：**拒绝**
  - `a`：**信任此工作区并允许**（询问模式下将工作区切为完全访问并放行；宿主自定义策略发起的审批始终逐次决定）
- **回答提问**：答复框为空时，可点击选项或按 `↑` / `↓` 选择，也可直接输入自定义答复（点击选项不会覆盖已输入文字）。点击**回复**或按 `Enter` 提交，按 `Esc` 收起。
- **草稿隔离**：未提交的文字按请求独立缓存在当前客户端，与普通消息草稿互不干扰，切换其他问题也会保留。

> **注意**：若另一客户端已抢先提交答复，本地未发出的草稿无法覆盖既有决定；如需更正，请另发一条消息。

### 在 CLI 中回复

CLI 回复问题或审批时，必须指定精确的请求 ID 与对应 Agent：

```bash
kuku reply <session-id> <request-id> --agent reviewer --answer "the requested information"
kuku reply <session-id> <request-id> --agent reviewer --allow
```

拒绝授权传 `--deny`。发送普通后续消息绝不会被视为授权。每条回复均携带命令 ID 以支持幂等重试，过期的请求 ID 会被直接拒绝。

## 读取 Session 数据

```bash
kuku show <session-id>
kuku show <session-id> --agent review
kuku show <session-id> --agent review --json
kuku events <session-id>
kuku events <session-id> --agent review
```

- `kuku show`：输出指定 Agent 最近一次持久回复。
- `kuku events`：默认显示最近 40 条已提交记录；可用 `--agent` 或 `--kind` 过滤，或传 `--all --json` 导出完整账本。[事件查询](../reference/cli.md#kuku-events)
- 当 Session 位于其他目录时，两条命令均支持 `--workspace` 和 `--data-dir`。

## 保存与复用值

- **在首次模型请求前暂存长文本**：在 TUI 中输入 `/save`，粘贴文本并命名。
- **留存命令输出日志**：在对话中展开命令结果选择**查看输出**（View output），或经**消息**（`/messages`）→ 选中对应工具条目 → **完整输出**（Full output），再在输出查看器里按 `S` 保存。
- **重开后复用**：用 `/resume` 回到 Session 后，通过 `/values` 查阅已保存的值，或将其引用附入下一条消息。[终端界面](../reference/cli.md#终端界面)

## 删除 Session

```bash
kuku delete <session-id>
```

删除其他工作区的 Session 时加上 `--workspace`。

> **注意**：关闭 Session 不会丢弃已提交上下文与待决请求；排队中的输入在被 Agent 接纳进入某个 Turn 前都可以撤回。需要手动查看或调整 Session / Agent 的上下文输入上限时，可使用 [`kuku context`](../reference/cli.md#kuku-context)。[Session 模型](../how-it-works/sessions.md) · [CLI 参考](../reference/cli.md) · [文件布局](../reference/file-layout.md) · [事件参考](../reference/events.md)
