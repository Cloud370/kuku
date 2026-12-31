# Run the server

By default, kuku manages a loopback background service shared across local terminals. You can also start an explicit standalone server for remote access and HTTP API integrations.

## Managed local service

When you run `kuku` or `kuku run`, the client automatically finds or starts the loopback service for your resolved `KUKU_HOME`. Clients in different project directories share that service, each passing its own workspace path; closing a terminal leaves accepted work running in the background.

- `kuku server status`: Shows the running build version and active config path.
- `kuku server restart`: Loads a new binary or updated environment variables (wait for active tasks to settle if busy).
- `kuku server restart --config PATH`: Switches the managed service to another config file.

See [Upgrade kuku](upgrade-kuku.md) for version handoff behavior.

## Start an explicit server

On the server host, initialize `KUKU_HOME`, configure provider credentials, set `KUKU_SERVER_PASSWORD` as the access token, and keep the server running:

```bash
kuku server --listen 127.0.0.1:17777
```

On the client, set `KUKU_TOKEN` to the same token and pass an absolute path on the server host to `--workspace`:

```bash
kuku --remote http://127.0.0.1:17777 --workspace /code/my-project run "Summarize this directory"
```

> **Note:**
> - Passing `--remote` never silently falls back to a local service if the connection fails.
> - For cross-host access, put the server behind an authenticated HTTPS reverse proxy or secure tunnel.
> - Provider credentials and tool permissions always come from the server's configuration. [Connection and workspace options](../reference/cli.md#connection-and-workspace-options)

## Health check and HTTP API

```bash
curl http://127.0.0.1:17777/health
```

- `/health`: Unauthenticated endpoint reporting service liveness and build version.
- **Session commands and event streams:** Require `Authorization: Bearer TOKEN`. After a lost receipt, retry with the same Session ID and command ID for idempotency (from the CLI, use [`kuku pending`](../reference/cli.md#kuku-pending) to inspect, resend, or discard unconfirmed submissions). After a disconnected stream, resume from your last committed cursor. [Server API](../reference/server-api.md)
