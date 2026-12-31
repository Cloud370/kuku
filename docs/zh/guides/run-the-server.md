# 运行服务

kuku 默认自动管理一个本机回环后台服务供多终端共享，也支持显式启动独立服务用于远程连接与 HTTP API 集成。

## 受管本地服务

执行 `kuku` 或 `kuku run` 时，客户端会自动查找或拉起与当前 `KUKU_HOME` 对应的本机回环服务。不同项目目录的客户端共享同一服务并各自传入工作区路径；关闭终端后，已提交的任务仍会在后台继续运行。

- `kuku server status`：查看运行中的构建版本与生效配置路径。
- `kuku server restart`：加载新二进制或更新后的环境变量（若服务正忙，等待活跃任务结束后再试）。
- `kuku server restart --config PATH`：将受管服务切换到另一份配置文件。

版本升级时的接管行为见[升级 kuku](upgrade-kuku.md)。

## 显式启动服务

在服务端主机初始化 `KUKU_HOME`、配好 Provider 凭据、将 `KUKU_SERVER_PASSWORD` 设为访问令牌，然后保持服务运行：

```bash
kuku server --listen 127.0.0.1:17777
```

在客户端将 `KUKU_TOKEN` 设为相同令牌，并将 `--workspace` 设为服务端主机上的绝对路径：

```bash
kuku --remote http://127.0.0.1:17777 --workspace /code/my-project run "Summarize this directory"
```

> **注意**：
> - 显式指定 `--remote` 时，若连接失败绝不会静默回退到本地服务。
> - 跨主机访问请将服务置于带认证的 HTTPS 反向代理或安全隧道之后。
> - Provider 凭据与工具权限一律由服务端配置决定。[连接与工作区选项](../reference/cli.md#连接与工作区选项)

## 健康检查与 HTTP API

```bash
curl http://127.0.0.1:17777/health
```

- `/health`：无需鉴权，返回服务存活状态与构建版本。
- **Session 命令与事件流**：须携带 `Authorization: Bearer TOKEN`。回执丢失时，复用原 Session ID 与命令 ID 重试即可保证幂等（命令行可直接用 [`kuku pending`](../reference/cli.md#kuku-pending) 查验、重发或丢弃未确认提交）；事件流断开后，传入上次已提交游标即可续读。[HTTP 服务接口](../reference/server-api.md)
