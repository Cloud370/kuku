# 环境变量

## 运行时变量

| 变量 | 说明 |
|---|---|
| `KUKU_HOME` | 覆盖默认数据目录（`~/.kuku`），含[终端偏好](config.md#终端偏好)。不可设为空字符串（`KUKU_HOME=""` 会直接报错，不会回退 `~/.kuku`）。 |
| `KUKU_TUI_STATUSLINE` | 本次 TUI 启动的状态栏字段列表（逗号分隔；`none` 隐藏）。[终端偏好](config.md#终端偏好) |
| `NO_COLOR`、`TERM` | 设置 `NO_COLOR` 或 `TERM=dumb` 禁用颜色；自动模式下，`TERM` 含 `256color` 时选用索引调色板。 |
| `COLORTERM`、`WT_SESSION` | 自动模式下，`truecolor`、`24bit`、Windows Terminal 会话或 `-direct` 终端选用 RGB，其余回退至基础 ANSI。[终端偏好](config.md#终端偏好) |
| `KUKU_TOKEN` | 连接显式 `--remote` 服务使用的 Bearer Token。 |
| `KUKU_SERVER_PASSWORD` | `kuku server` 启动的服务所需的 Bearer Token。 |
| `KUKU_PROVIDER_TRACE` | 仅精确值 `"0"` 关闭 Provider Trace；未设置或任何其他值均开启完整追踪（默认等价 `"1"`）。 |

## 配置中的引用

- **引用语法**：变量名可自定义。`config.toml` 中完整的 `$NAME` 值显式引用对应环境变量，例如在 `[provider.work]` 中写 `base_url = "$MY_GATEWAY_URL"`，在 `default_model` 中写 `model = "$MY_MODEL_ID"`；为该 ID 配置参数时，使用带引号的模型键 `[model.work."$MY_MODEL_ID"]`。
- **展开时机**：URL 与模型引用在加载配置时展开；API 密钥与自定义请求头保留 `$NAME`，在请求准备或发出时解析；自定义请求体中的美元符号按字面保留。API 密钥亦支持 `file:<absolute-path>`。[配置参考](config.md)
- **生效进程**：变量须设在加载配置的进程环境中。CLI 或 TUI 发起的 Provider 请求使用**服务端**环境；本地 `kuku config` 命令读取当前命令进程的环境。若服务启动时变量尚未生效，待服务空闲后重启。[配置指南](../start/configuration.md)

## Provider Trace 日志

- **默认开启**：所有构建默认记录完整 Provider Trace。每条记录标注 Session、Turn 与请求标识，可将出站请求与 HTTP 响应、流式事件或失败原因关联起来。
- **捕获内容与脱敏**：
  - 完整档捕获请求体、请求与响应头、原始 SSE 帧，以及非成功 HTTP 响应体的前 4 KiB。
  - 可识别的凭据字段与已知请求凭据值会自动脱敏（含 Provider 回显内容）。
  - 普通自定义字段、Prompt、图片、工具结果与回复等非凭据内容保持可见。
  - 仅追踪模型推理请求，不记录订阅登录或令牌刷新交互。
- **与 Session 日志隔离**：Trace 独立于 Session 日志。请求含内联图片时，Session 内的 HTTP 与流式错误仅使用本地消息，不复制可能回显图片数据的 Provider 文本；通用错误摘要采用 kuku 错误分类，开启完整追踪时指向 Provider Trace。
- **模式切换**：设 `KUKU_PROVIDER_TRACE=0` 关闭追踪。嵌入式 SDK Host 可将 `SessionOptions::provider_trace` 设为 `ProviderTraceMode::Diagnostic`，仅记录协议元数据，不含请求头与正文。
- **存储与轮转**：写入 `$KUKU_HOME/logs/provider-trace/` 下的轮转 JSONL 分段，遵循[日志保留规则](config.md#logs)。写入上限为 `min(64 MiB, total log budget)`，单段上限为 `min(8 MiB, trace budget)`，超限时优先淘汰最旧分段。
