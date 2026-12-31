# 架构文档

本栏目面向维护者，定义 crate 边界、Host 结构、Prompt 装配与内部运行时契约。

## 页面

- [核心方向（必读）](core-direction.md) — 目标架构基线、保留的优点、非目标与工程原则
- [核心演进与契约边界](evolution.md) — Runtime 与 Harness 演进边界、实现证据入口与外部参考边界
- [架构总览](overview.md) — 顶层 crate 划分、SDK 目录结构、Host 入口、扩展点归属与运行时不变量
- [Agent 核心循环架构](agent-loop.md) — Harness 如何决策，Session 如何调度工具、处理等待并结算 Turn
- [模块契约](module-contracts.md) — 各 SDK 模块的职责归属、依赖边界与禁止项
- [Prompt 装配](prompt-assembly.md) — 上下文段创建、项目规则加载、Step 准备与条件模板渲染
- [工作区执行与会话变量](workspace-execution.md) — 跨端脚本、Host 事实、命令输出处理与命名数据
- [交互客户端](interactive-clients.md) — Server、共享 Rust 客户端、Rust TUI 与 WebUI 的客户端契约与测试
- [Web 客户端](web-client.md) — 浏览器工作台的目标设计与强类型投影契约

## 阅读入口

- **核心设计与改动**：先读[核心方向](core-direction.md)，再按任务查阅相关源码与[核心演进与契约边界](evolution.md)。
- **现有实现结构**：直接看[架构总览](overview.md)或[模块契约](module-contracts.md)。
- **文档边界**：仅[核心方向](core-direction.md)、[核心演进与契约边界](evolution.md)（未定案交互演进部分）与 [Web 客户端](web-client.md) 包含前瞻目标，其余页面描述当前实现契约。
