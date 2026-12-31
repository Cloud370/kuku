# 安装 kuku

根据你使用的版本选择安装方式：跟进当前仓库代码请直接从源码构建，日常试用可直接安装已发布版本。

## 从源码构建

准备好 Rust 与 Cargo 后，在仓库根目录运行以下命令，即可安装与当前文档一致的二进制：

```bash
cargo install --locked --path apps/kuku
kuku --help
```

该 workspace 包完整包含 TUI、脚本命令与 HTTP 服务。若想直接从开发分支构建，运行：

```bash
cargo install --locked --git https://github.com/Cloud370/kuku kuku-app
```

## 安装已发布版本

复制对应平台的命令，即可安装 [`v0.1.0-alpha.14`](https://github.com/Cloud370/kuku/releases/tag/v0.1.0-alpha.14)。安装后请以该版本的文档为准：[该版本的快速开始](https://github.com/Cloud370/kuku/blob/v0.1.0-alpha.14/docs/zh/start/quickstart.md)。

**Linux（x86-64 / ARM64）与 macOS（Apple Silicon）**

```sh
curl -fsSL https://raw.githubusercontent.com/Cloud370/kuku/v0.1.0-alpha.14/scripts/install.sh | sh -s -- \
  --source https://github.com/Cloud370/kuku/releases/download/v0.1.0-alpha.14/latest.json \
  --version 0.1.0-alpha.14
```

**Windows（x86-64，PowerShell）**

```powershell
$kukuTag = 'v0.1.0-alpha.14'
$kukuInstaller = Invoke-RestMethod "https://raw.githubusercontent.com/Cloud370/kuku/$kukuTag/scripts/install.ps1"
& ([scriptblock]::Create($kukuInstaller)) -Source "https://github.com/Cloud370/kuku/releases/download/$kukuTag/latest.json" -Version ($kukuTag.Substring(1))
```

安装完成后打开新终端，运行 `kuku` 即可。

### 安装其他发布版本

先在 [GitHub Releases](https://github.com/Cloud370/kuku/releases) 找到目标版本对应的文档和 `latest.json` 地址，再从本地仓库根目录运行对应平台的安装脚本：

- **Linux（x86-64 / ARM64）与 macOS（Apple Silicon）**：
  ```bash
  sh scripts/install.sh --source MANIFEST_URL
  ```
- **Windows（x86-64）**：
  ```powershell
  .\scripts\install.ps1 -Source MANIFEST_URL
  ```

不传 `--source` / `-Source` 时，脚本默认指向稳定版清单地址；如需跟踪开发树，请使用上方的 `cargo install`。[Unix 安装脚本](../../../scripts/install.sh) · [Windows 安装脚本](../../../scripts/install.ps1) · [更新清单](../reference/update-manifest.md)

安装脚本默认具备以下行为：

- 在交互终端中显示下载大小与实时进度。
- 遇到临时网络故障自动重试。
- 安装前校验 SHA-256，重装时直接复用校验一致的本地缓存压缩包。[下载与安装实测](../how-it-works/performance.md#下载和安装) · [低内存 ARM64 实测](../how-it-works/performance.md#低内存-arm64-设备)

> **注意**：在 Linux 与 macOS 上，脚本会自动把安装目录写入 Shell 配置文件。如果当前终端尚未将它加入 `PATH`，先执行脚本输出的生效命令，再启动 `kuku`。

## 下一步

使用当前源码构建好的二进制，继续阅读[快速开始](quickstart.md)完成首次配置。启动前请确保用户主目录可写，或通过 `KUKU_HOME` 指定一个可写目录。
