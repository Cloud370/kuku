# 发布指南

本页记录 kuku 仓库当前的发布规范。

## 前置条件

发布账号必须具备推送发行 tag 的权限。

## 版本号规则

发布遵循 SemVer，Git tag 统一带 `v` 前缀：

```text
v0.MINOR.PATCH
```

- 功能发布：递增 `MINOR`，并将 `PATCH` 重置为 `0`
- Bug 修复发布：递增 `PATCH`
- 项目处于 `0.x` 阶段时，`MINOR` 发布仍可能包含破坏性变更

## 预发布版本

功能集尚未稳定时，使用 `-alpha.N` 作为面向开发者的预发布后缀。CI 会将所有带 SemVer 预发布后缀的 tag 识别为预发布。

示例演进：

```text
0.2.0-alpha.3 -> 0.2.0
```

## 发布步骤

1. 确定发行版本号与待发布的精确提交，并准备好[发布公告](#发布公告)。
2. 演练时，在候选 ref 上手动触发 Release 工作流并将 `tag` 留空，把目标版本填入 `preview-version` 以检验二进制版本号与更新清单；完成后下载发行包和 `release-metadata` 产物逐项核对。
3. 在候选提交上创建带注释的 `v<version>` tag 并推送。统一二进制直接从 tag 读取发行版本。
4. 工作流通过后检查 GitHub Release，确认下载包、校验和、更新清单及预发布状态均符合预期。

Release 工作流会在 Linux、macOS 和 Windows 上并行执行全工作区契约测试与打包，直接对构建产物运行安装客户端验收，并在原生 Linux ARM64 runner 上校验 Linux ARM64 包。同一提交的上述检查全部通过后才公开发布；演练产物仅保留在工作流 artifacts 中。

## 发布公告

在 `CHANGELOG.md` 的 `## [VERSION]` 或 `## [VERSION] - YYYY-MM-DD` 标题下准备面向用户的中文公告。Release 工作流（`.github/workflows/release.yml`）会抽取该小节正文，并在末尾自动追加生成的贡献者致谢、可展开 PR 清单，以及同更新通道上一已发布祖先版本以来的完整源码差异链接（工作流本身不会自动插入安装命令）。

若需将可复制的一键安装命令放在 GitHub Release 正文最后一节（紧邻下载列表上方），须在 Release 草稿或发布后手工补到自动生成内容的末尾，或相应调整工作流模板。

可让贡献者或 Agent 结合上一已发布版本到候选提交间的全部已合并 PR、源码与验收证据来梳理公告，按需分列新增功能、体验改进、Bug 修复与升级须知。写清用户能获得的能力，仅纳入本次候选已有验收证据支撑的实测数据；生成的 PR 明细会自动收入可展开区块。

> 为 `<版本>` 写一份面向用户的中文发布公告。完整对比上一版到 `<候选 SHA>` 的已合并 PR、源码和验收证据，写清用户能做什么，按实际内容区分新增功能、体验改进、Bug 修复和升级须知，把摘要写入 `CHANGELOG.md` 对应版本。只引用本次候选已有验收证据支撑的实测数据，PR 明细由发布流程收入可展开清单。

仅预览公告时，触发 Release 工作流并将 `tag` 留空、填入 `preview-version`、开启 `notes-only`，完成后下载 `release-notes` 产物查看。

## 构建路径

- `make build`：构建常规本地 Linux release target。
- `make release-linux`：构建可移植的 x86-64 musl 发行产物。

Linux 发行版提供 x86-64 与 ARM64 静态 musl 压缩包。CI 构建双架构并在原生 Linux ARM64 runner 上验证 ARM64 包。日常开发使用宿主机 target，需设备构建时可在本地交叉编译 `aarch64-unknown-linux-musl`。

Release profile 使用 `opt-level = 2`（兼顾运行性能），开启剥离符号、Thin LTO、`codegen-units = 4` 和 `panic = "abort"`。对比二进制体积须保持 target、features 与源码版本一致；开发/测试可执行文件保留调试信息，不作为发行产物。

发行包内含终端客户端、服务端 API、附带发行提交文档的内置 `kuku-docs` Skill 以及两份项目许可证文件。在对应平台运行 `interactive --archive` 验证源码树外的安装版二进制（见[安装客户端验收](testing.md#安装客户端验收)）。

## 更新通道

安装脚本默认读取稳定版更新清单。安装预发布版本时，将该版本的 `latest.json` 地址传入 Shell 脚本的 `--source` 或 PowerShell 脚本的 `-Source`。在 kuku 配置中保存 `update.channel` 不会改变安装脚本的下载源。

## 何时进入 1.0

当公开 API 稳定、已有外部用户正式依赖，且破坏性变更应变得极少时，再进入 `1.0`。
