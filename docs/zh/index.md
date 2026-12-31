# kuku 文档

kuku 是一款轻量、低内存的文件原生 Agent 运行时与 Rust SDK。在仅 371 MiB 内存的 ARM64 设备上，它也能在终端里打开并延续上千轮会话，同时流畅翻阅早期历史。[性能实测](how-it-works/performance.md#低内存-arm64-设备)

> **注意**：kuku 仅支持当前版本的接口与文件格式。版本升级可能破坏既有集成，或导致旧版配置与 Session 无法读取。

## 文档导航

- **[入门](start/index.md)**：安装 kuku、跑通第一个任务并配置模型连接。
- **[使用指南](guides/index.md)**：任务执行、Session、Memory、Agent、Skill、服务与排查的分步操作。
- **[工作原理](how-it-works/index.md)**：文件原生模型、Agent 执行循环、Session 生命周期、权限机制与性能实测。
- **[参考手册](reference/index.md)**：CLI 命令、ACP、配置项、环境变量、工具、文件格式、SDK 与 HTTP 服务 API。
- **[架构设计](architecture/index.md)**：crate 边界、Host 结构、Prompt 装配与内部运行时契约。
- **[参与开发](contributing/index.md)**：开发流程、测试规范、代码风格与发布流程。

## 跑通第一个任务

- **[终端交互](start/quickstart.md)**：在 TUI 里配好模型并发送第一条消息。
- **[脚本执行](guides/run-a-task.md)**：在 shell 里完成配置、提交无头任务并解析结果。
- **[嵌入 Rust SDK](reference/sdk.md#发送首个请求)**：在代码中打开 Session 并发起首次请求。

## 重点页面

- [核心方向 — 先读这一页](architecture/core-direction.md)（核心开发的精简目标基线，不代表当前已交付行为）
- [性能实测](how-it-works/performance.md)
- [文件原生执行与 Rust SDK](how-it-works/file-native-model.md)
- [Agent 如何执行任务](how-it-works/agent-loop.md)
- [文件布局](reference/file-layout.md)
- [HTTP 服务接口](reference/server-api.md)
- [开发流程](contributing/development.md)
