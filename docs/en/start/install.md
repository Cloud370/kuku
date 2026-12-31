# Install kuku

Choose an installation method based on the version you want to run: build from source to track the current repository, or install a published release for quick evaluation.

## Build from source

With Rust and Cargo installed, run the following from the repository root to install the binary that matches these docs:

```bash
cargo install --locked --path apps/kuku
kuku --help
```

This workspace package includes the TUI, script commands, and HTTP server. To build directly from the development branch, run:

```bash
cargo install --locked --git https://github.com/Cloud370/kuku kuku-app
```

## Install a published release

Copy the command for your platform to install [`v0.1.0-alpha.14`](https://github.com/Cloud370/kuku/releases/tag/v0.1.0-alpha.14). After installing, follow the docs for that release: [Quickstart for v0.1.0-alpha.14](https://github.com/Cloud370/kuku/blob/v0.1.0-alpha.14/docs/en/start/quickstart.md).

**Linux (x86-64 / ARM64) and macOS (Apple Silicon)**

```sh
curl -fsSL https://raw.githubusercontent.com/Cloud370/kuku/v0.1.0-alpha.14/scripts/install.sh | sh -s -- \
  --source https://github.com/Cloud370/kuku/releases/download/v0.1.0-alpha.14/latest.json \
  --version 0.1.0-alpha.14
```

**Windows (x86-64, PowerShell)**

```powershell
$kukuTag = 'v0.1.0-alpha.14'
$kukuInstaller = Invoke-RestMethod "https://raw.githubusercontent.com/Cloud370/kuku/$kukuTag/scripts/install.ps1"
& ([scriptblock]::Create($kukuInstaller)) -Source "https://github.com/Cloud370/kuku/releases/download/$kukuTag/latest.json" -Version ($kukuTag.Substring(1))
```

Open a new terminal after installation and run `kuku`.

### Install another release

Find the matching docs and `latest.json` URL on [GitHub Releases](https://github.com/Cloud370/kuku/releases), then run the installer script for your platform from the repository root:

- **Linux (x86-64 / ARM64) and macOS (Apple Silicon):**
  ```bash
  sh scripts/install.sh --source MANIFEST_URL
  ```
- **Windows (x86-64):**
  ```powershell
  .\scripts\install.ps1 -Source MANIFEST_URL
  ```

Without `--source` / `-Source`, the installer targets the default stable manifest URL. Use `cargo install` above to track the development tree. [Unix installer](../../../scripts/install.sh) · [Windows installer](../../../scripts/install.ps1) · [Update manifest](../reference/update-manifest.md)

By default, the installer:

- Displays download size and live progress in interactive terminals.
- Automatically retries transient network failures.
- Verifies SHA-256 checksums before installing and reuses matching local cached archives on reinstall. [Download and installation measurements](../how-it-works/performance.md#download-and-installation) · [Low-memory ARM64 device](../how-it-works/performance.md#low-memory-arm64-device)

> **Note:** On Linux and macOS, the installer adds the install directory to your shell profile. If your current terminal does not have it on `PATH` yet, run the activation command printed by the script before starting `kuku`.

## Next step

With the binary built from this source tree, continue to [Quickstart](quickstart.md) to complete initial setup. Make sure your home directory is writable, or set `KUKU_HOME` to a writable directory.
