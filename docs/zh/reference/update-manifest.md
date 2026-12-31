# 更新清单

发布清单以 `latest.json` 发布，供官方安装脚本读取（通过 `--source` / `-Source` 指定清单 URL）。`config.toml` 的 [`[update]`](config.md#update) 当前仅保存发布源与通道配置，尚无内置 CLI 自更新命令，也不直接驱动安装脚本。

## 格式

`latest.json` 遵循 Tauri updater 清单结构：

```json
{
  "version": "0.1.0",
  "notes": "...",
  "pub_date": "2026-05-31T00:00:00.000Z",
  "platforms": {
    "linux-x86_64": { "url": "...", "sha256": "...", "size": 12345678 },
    "linux-aarch64": { "url": "...", "sha256": "...", "size": 12345678 },
    "darwin-aarch64": { "url": "...", "sha256": "...", "size": 12345678 },
    "windows-x86_64": { "url": "...", "sha256": "...", "size": 12345678 }
  },
  "desktop": {}
}
```

## 字段

顶层字段：

| 字段 | 含义 |
|---|---|
| `version` | 发布版本号 |
| `notes` | 发布说明 |
| `pub_date` | 发布时间戳 |
| `platforms` | 各平台下载信息映射 |
| `desktop` | 预留给桌面更新器的元数据 |

平台条目：

| 字段 | 含义 |
|---|---|
| `url` | 下载地址 |
| `sha256` | SHA-256 校验和 |
| `size` | 可选，压缩包字节大小（供安装脚本展示） |

相关配置键见 [`[update]`](config.md#update)。
