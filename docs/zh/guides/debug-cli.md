# 排查 CLI 运行

当脚本执行结果与预期不符时，按以下四步由浅入深定位：核对生效配置、检查 Agent 快照与事件链、核对模型用量与缓存命中，必要时抓取原始 Provider 请求。

## 核对运行所用的配置

```bash
kuku config validate
kuku server status
kuku config show --json
```

对照校验结果中的 `path`、`service.state` 与运行中服务的状态。即便文件显示 `valid`，仍可能处于等待重载状态，或与服务实际加载的路径不同。排查时请沿用任务对应的 `--data-dir`，显式指定过配置时也加上相同的 `--config`。[CLI 配置命令](../reference/cli.md#kuku-config)

## 查看 Agent 快照与事件

在同一工作区中将 `SESSION_ID` 与 Agent 地址（`reviewer`）替换为实际值：

```bash
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer --json
kuku events SESSION_ID --kind runtime.step_prepared --limit 20 --json
```

- **确认结果与快照**：`kuku run --json` 或 `--stream-json` 末行给出运行结果；凭 Session ID 查询持久快照，可读取最近回复、累计用量、待决问题或授权，以及 `config` 中请求的 Agent 覆盖设置。
- **串联完整调用链**：先看 `runtime.step_prepared` 核对实际解析的连接、精确模型 ID 与请求参数，再按 Agent、Turn 及请求或调用 ID 对照 `model.response`、`tool.call` 与 `tool.result`。
- **翻页**：`kuku events` 会将下一页游标输出到 stderr。[事件参考](../reference/events.md)

## 核对模型用量

```bash
kuku events SESSION_ID --kind runtime.model_usage --json |
  jq -c '{agent, turn, request_id, usage}'
```

当端点报告缓存读取时，`input_tokens` 会包含这部分计数；字段缺失代表服务商未返回该值。要排查跨 Turn 的 Prompt 缓存复用，继续同一 Agent 并对比 `runtime.step_prepared` 的上下文段与回报的缓存命中数。[SDK 限额与用量](../reference/sdk.md#限额与用量)

## 抓取完整 Provider 请求

完整 Provider trace 默认开启。如果服务启动时曾通过 `KUKU_PROVIDER_TRACE=0` 关闭，等服务空闲后重启并复现问题：

```bash
KUKU_PROVIDER_TRACE=1 kuku server restart
kuku run --no-skills "Reply with one sentence"
```

trace 文件保存在 `$KUKU_HOME/logs/provider-trace/`。

> **注意**：含密钥的请求头会自动脱敏，但请求正文仍包含提示词、文件片段与工具输出，对外分享前务必清理敏感内容。[环境变量](../reference/environment-variables.md)
