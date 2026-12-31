# 性能实测

kuku 在极小资源占用下承载长会话：在仅有 **371 MiB 内存**的 ARM64 Linux 小设备上，打开超过 **1,000 轮**的会话、翻看旧历史，并在同一 Session 中继续对话。

## 空闲进程

| 进程 | 采样前的就绪状态 | 空闲 RSS | 按比例计入共享页的内存（PSS） |
| --- | --- | ---: | ---: |
| `kuku server` 0.1.0 (`84bdfa23`) | HTTP 监听就绪 | **16.5 MiB** | 14.4 MiB |
| Codex CLI 0.171.0 `app-server` | WebSocket 监听就绪 | 78.0 MiB | 66.9 MiB |
| Pi 1.5.2 | RPC `get_state` 已响应 | 110.3 MiB | 107.8 MiB |
| Claude Code 2.1.283 | 流式 JSON `initialize` 已响应 | 179.5 MiB | 177.4 MiB |

- **测试条件**：同台 WSL2 Linux x86-64 主机上各起 3 次新进程取中位数，隔离数据目录、无请求、就绪 1 秒后采样。kuku 为内嵌 Web UI 的 glibc release（`opt-level = 2`）；Codex 为原生 musl CLI；Pi 用 `--mode rpc --no-session --offline`；Claude Code 用流式 JSON print 模式，关持久化与非必要网络。数据仅覆盖上述空闲模式。

## 重开大型 Session

日志封存把早期历史压缩为带内嵌检查点的独立帧，重开时直接读检查点与尾部，避免全盘扫描。

| 指标 | 普通日志 | 已封存日志 |
| --- | ---: | ---: |
| 日志文件大小 | 509 MiB | 65 MiB |
| 重开中位数 | 2.62 s | **157 ms** |
| 重开时进程峰值 RSS | 13.7 MiB | 14.1 MiB |
| 完成消息回退时的累计峰值 RSS | 23.2 MiB | 24.7 MiB |
| 重开时的日志读取次数 | 4,073 | **12** |
| 重开时读取的日志字节数 | 509 MiB | **274 KiB** |
| 连续短轮 | 192 ms | 188 ms |
| SDK 读取最近 40 个事件（`events_before`） | 0.49 ms | 1.68 ms |

- **口径与安全**：仅统计 SDK 进程（实际活跃 Agent、上下文与工具子进程会额外占内存）。耗时取 Linux 下 3 组配对新进程中位数（热页缓存、同体积优化 release、固定模型适配器），读次数来自独立系统调用跟踪。合成历史含重复日志，压缩率高；首次封存约 3 s，翻页仅解压经过的帧。原子发布前后强杀 Linux 进程，**198,454** 条已提交事件全部保留。[实测证据与条件](https://github.com/Cloud370/kuku/issues/151#issuecomment-7075736730) · [按需运行 Session 压测](../contributing/testing-advanced.md#大型会话压测)

### TUI 恢复会话

- **已封存日志**：另一次基于同一份逻辑历史的 WSL2 热页缓存实测中，选中已封存 **509 MiB** Session 后 **50 ms** 展示第一页，服务端峰值 **20 MiB RSS**（旧版同样本 **3.61 s**、**1.09 GiB RSS**）。
- **未封存日志**：服务端借 SDK 历史视图处理可见性与 Turn 编号并分页读事件；未封存日志首次需流式扫描构建视图，至首页耗时 **2.15 s**，服务端峰值 **18.5 MiB RSS**。

## 低内存 ARM64 设备

- **设备与样本**：四核 Snapdragon 410，Linux 报告 **371 MiB** 内存、**256 MiB** 交换空间。终端打开会话、经 HTTP 发下一轮并在进行中翻看旧页，本地模拟模型正常回复，OOM 终止计数为 **0**。[测试版本](https://github.com/Cloud370/kuku/commit/327212582ee4025f8d9360934e494801fcbe7fef)
- **压力规格**：单 Session 含 **1,071 轮对话、2,142 条可见消息、27,279 次工具调用、189 次上下文压缩**；用户消息与助手最终回复约 **20.6 万 token**（`o200k_base`）；总计约 **19.8 万**条事件（工具结果与上下文记录占字节约 62%），封存前 **509 MiB**，封存后 **65 MiB**。[分词工具](https://github.com/openai/tiktoken)

| 实测项目 | 结果 |
| --- | ---: |
| 服务端峰值常驻内存 | **21.6 MiB** |
| 终端客户端峰值常驻内存 | **12.7 MiB** |
| 请求进行中翻看较早对话（每页 40 条） | 每页 **72–153 ms** |
| 日志未命中缓存时列出 Session | **磁盘读 316 KiB**，写入为 0 |
| 保留缓存再次列出 Session | **磁盘读写均为 0** |

- **采集说明**：首次列出前仅驱逐该日志的 Linux 页缓存；磁盘 I/O 取服务端进程 `read_bytes` / `write_bytes`；翻页数据取单次运行 4 页常规记录。[Linux I/O 计数说明](https://docs.kernel.org/6.17/filesystems/proc.html#proc-pid-io-display-the-io-accounting-fields)

## 下载和安装

每平台发布单个压缩包：Linux / macOS 用 `.tar.gz`，Windows 用 `.zip`（含 Windows PowerShell 5.1）。安装脚本在清单有体积时显示大小、交互终端显进度、重试临时失败、安装前校验 SHA-256，命中匹配缓存重装传输 **0 字节**。[安装 kuku](../start/install.md)

| Linux 本地格式对照 | 下载大小 | 解包中位数 |
| --- | ---: | ---: |
| gzip（发布格式） | 11.35 MiB | 151 ms |
| xz（对照格式） | 8.05 MiB | 410 ms |

两包内含同一 Linux glibc release 二进制，热页缓存下测解包。选用 gzip 兼顾速度，精简 Linux 环境用常用 gzip 工具即可安装。
