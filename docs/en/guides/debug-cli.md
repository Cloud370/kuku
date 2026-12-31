# Debug CLI runs

When a scripted run behaves unexpectedly, troubleshoot from the outside in across four steps: verify the active config, inspect the Agent snapshot and event chain, check token usage and cache hits, and capture raw provider requests if needed.

## Check the config used by the run

```bash
kuku config validate
kuku server status
kuku config show --json
```

Compare `path`, `service.state`, and the running service's status. Even a `valid` file may be awaiting reload or differ from the path loaded by the service. Use the same `--data-dir` (and `--config`, if explicit) as the run you are inspecting. [CLI config commands](../reference/cli.md#kuku-config)

## Inspect the Agent snapshot and events

In the same workspace, replace `SESSION_ID` and the Agent address (`reviewer`):

```bash
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer --json
kuku events SESSION_ID --kind runtime.step_prepared --limit 20 --json
```

- **Check outcomes and snapshots:** `kuku run --json` and the final line of `--stream-json` report the run result. Querying the durable snapshot by Session ID shows the latest reply, cumulative usage, pending questions or approvals, and requested Agent overrides under `config`.
- **Trace the full call chain:** Start with `runtime.step_prepared` to verify the resolved connection, exact model ID, and request settings, then correlate `model.response`, `tool.call`, and `tool.result` by Agent, Turn, and request or call ID.
- **Pagination:** `kuku events` prints the next-page cursor to stderr. [Events](../reference/events.md)

## Check provider-reported usage

```bash
kuku events SESSION_ID --kind runtime.model_usage --json |
  jq -c '{agent, turn, request_id, usage}'
```

When an endpoint reports cache reads, `input_tokens` includes them; a missing field means the provider returned no value. To inspect prompt cache reuse across Turns, continue the same Agent and compare `runtime.step_prepared` context segments against reported cache hits. [SDK limits and accounting](../reference/sdk.md#limits-and-accounting)

## Capture raw provider requests

Full provider traces are enabled by default. If the service was started with `KUKU_PROVIDER_TRACE=0`, wait until it is idle, restart with tracing enabled, and reproduce the issue:

```bash
KUKU_PROVIDER_TRACE=1 kuku server restart
kuku run --no-skills "Reply with one sentence"
```

Trace files are stored in `$KUKU_HOME/logs/provider-trace/`.

> **Note:** Secret headers are redacted automatically, but request bodies still contain prompts, file snippets, and tool outputs — scrub sensitive content before sharing. [Environment variables](../reference/environment-variables.md)
