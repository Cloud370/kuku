# 升级 kuku

升级包含更新二进制、让受管本地服务在空闲时完成切换，以及核对配置与内置帮助文档版本。

## 更新二进制

- **从源码安装（Cargo）**：
  ```bash
  cargo install --locked --git https://github.com/Cloud370/kuku --force kuku-app
  ```
- **已发布版本**：将对应平台的安装脚本指向新版本的 `latest.json`。[安装已发布版本](../start/install.md#安装已发布版本)

## 受管服务切换

照常启动新二进制即可，切换行为按 `KUKU_HOME` 隔离：

- **相同构建版本**：直接复用运行中的受管服务。
- **更高版本（或同版本的不同构建）**：待当前服务空闲后自动替换。
- **旧版客户端遇到新版服务**：报告正在运行的较新版本，不会降级。

如需同时运行两个版本，为它们分别指定不同的 `KUKU_HOME`。

升级时如果后台仍有活跃任务，新启动的 TUI 会等待任务完成后自动接入；已打开的旧 TUI 若因版本切换断开，会提示当前运行状态，并在重连时沿用其自身二进制。随时可用 `kuku server status` 查看运行版本与活跃任务。

> **注意**：安装脚本会保留已有 Session 文件，但新构建可能无法读取旧格式的 Session。[运行服务](run-the-server.md) · [Session 模型](../how-it-works/sessions.md)

## 核对配置

```bash
kuku --help
kuku config validate
```

用 `kuku config show` 确认默认连接与精确模型 ID，再通过 `kuku config validate` 核对生效路径与加载状态。[最小配置](../reference/config.md#最小配置)

## 核对帮助版本

运行 `kuku server status` 查看当前运行的服务版本。新发起的 Turn 会读取该服务随附的 `kuku-docs` 页面；恢复已加载过该 Skill 的 Turn 时，会保留其中记录的资料版本（切回旧构建时同样如此）。[Skill 版本](../reference/skill-format.md#运行时快照)
