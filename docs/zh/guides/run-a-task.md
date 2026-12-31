# 运行任务

本页介绍如何在脚本或终端流水线里无头运行 `kuku run`、处理需要人工回复或授权的暂停状态，以及在 TUI 中交互式控制执行。

## 从 shell 配置

先[安装 kuku](../start/install.md)，在项目目录打开 shell。如果 TUI 里的模型已经可用，直接沿用同一数据目录并跳到[提交任务](#提交任务)。

如需为脚本单独初始化配置，先导出环境变量 `MY_GATEWAY_KEY`，再将示例中的 API 根地址与精确模型 ID 替换为实际值运行（单引号 heredoc `<<'TOML'` 会原样保留 `$MY_GATEWAY_KEY` 引用）：

```bash
export KUKU_HOME="$HOME/.kuku-script"
export MY_GATEWAY_KEY="your-api-key"

kuku config set --patch "$(cat <<'TOML'
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
TOML
)"
kuku config validate
```

受管本地服务首次拉起时会继承当前 shell 导出的密钥环境变量。全新数据目录在首次运行前会报告 `status: "valid"` 和 `service.state: "stopped"`，服务会在第一次提交任务时自动拉起。[CLI 配置命令](../reference/cli.md#kuku-config)

## 提交任务

将提示词写入 `task.txt`，在当前目录执行并提取结果：

```bash
cat > task.txt <<'EOF'
检查项目文件。
告诉我怎样运行测试。
EOF
kuku run --json --prompt-file task.txt > result.json
jq -r '.response' result.json
session_id="$(jq -er '.session_id' result.json)"
```

其他常用提交方式：

- **管道与流式 JSON Lines**：`cat task.txt | kuku run --stream-json --prompt-file -`
- **短任务直接传位置参数**：`kuku run "检查这个项目"`
- **覆盖工作区或模型**：用 `--workspace PATH` 指定目录，用 `--connection work --model your-model-id` 指定精确连接与模型。[CLI 参数与退出码](../reference/cli.md#kuku-run)

若 `main` 在执行期间保存了长期指令或经核实的发现，脚本可在事件账本中读取已提交的 `memory_updated` 操作。[Memory 机制](../how-it-works/memory.md) · [事件日志](../reference/events.md)

## 处理结果

在脚本中通过 `kuku run` 的退出码判断执行状态：

- **已完成（退出码 `0`）**：直接读取输出 JSON 中的最终 `response`。
- **等待输入或授权（`waiting`，退出码 `3`）**：从 `questions[].id` 或 `permission.id` 取出精确请求 ID，在同一工作区与数据目录调用 `kuku reply`：

  ```bash
  request_id="$(jq -er '.questions[0].id' result.json)"
  kuku reply "$session_id" "$request_id" --answer "使用项目的测试配置"
  ```

  审批请求取 `.permission.id`，传 `--allow` 放行或 `--deny` 拒绝；若请求来自非 `main` 子 Agent，从 `.questions[0].agent` 或 `.permission.conversation` 取出地址并传入 `--agent`。
- **失败（`failed`，退出码 `1`）**：读取结果的 `error` 字段与 stderr，再按[排查 CLI 运行](debug-cli.md)定位原因。

运行过程中按 `Ctrl+C` 会请求取消当前任务，并等待它启动的子命令清理完毕。

## 继续已有任务

沿用同一工作区与数据目录即可在同一 Session 上继续对话：

```bash
kuku run --session "$session_id" --json "总结刚才的发现"
kuku show "$session_id"
```

用 `kuku list` 查找已有 Session，用 `kuku events "$session_id"` 查看持久事件；在 TUI 中则用 `/resume` 打开同一 Session。[管理 Session](manage-sessions.md)

## 在 TUI 里运行

在项目目录直接运行 `kuku` 即可进入交互式终端界面：按 `Enter` 提交或在运行中插入补充输入，按 `Alt+Enter` 排入下一轮 Turn，按 `Esc` 中断并保留草稿。首次上手见[快速开始](../start/quickstart.md)，完整快捷键与斜杠命令见[终端界面](../reference/cli.md#终端界面)。
