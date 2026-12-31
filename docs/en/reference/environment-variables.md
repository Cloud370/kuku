# Environment variables

## Runtime variables

| Variable | Meaning |
|---|---|
| `KUKU_HOME` | Override the default data directory (`~/.kuku`), including [terminal preferences](config.md#terminal-preferences). Cannot be empty (`KUKU_HOME=""` errors instead of falling back to `~/.kuku`). |
| `KUKU_TUI_STATUSLINE` | Comma-separated status-line fields for this TUI launch (`none` hides it). [Terminal preferences](config.md#terminal-preferences) |
| `NO_COLOR`, `TERM` | Disable color with `NO_COLOR` or `TERM=dumb`. In automatic mode, `TERM` containing `256color` selects the indexed palette. |
| `COLORTERM`, `WT_SESSION` | In automatic mode, `truecolor`, `24bit`, a Windows Terminal session, or a `-direct` terminal selects RGB; other terminals fall back to basic ANSI. [Terminal preferences](config.md#terminal-preferences) |
| `KUKU_TOKEN` | Bearer token for connecting to an explicit `--remote` server. |
| `KUKU_SERVER_PASSWORD` | Bearer token required by a server started via `kuku server`. |
| `KUKU_PROVIDER_TRACE` | Only the exact value `"0"` disables provider traces; unset or any other value enables full tracing (default equivalent to `"1"`). |

## Config references

- **Syntax**: Choose your own variable names. A complete `$NAME` value in `config.toml` explicitly references that variable — for example, `base_url = "$MY_GATEWAY_URL"` in `[provider.work]` and `model = "$MY_MODEL_ID"` in `default_model`. To apply model settings to that ID, use the quoted model key `[model.work."$MY_MODEL_ID"]`.
- **Expansion timing**: URL and model references expand when loading the config. API keys and custom headers keep `$NAME` until request preparation or dispatch. Dollar signs in custom request bodies stay literal. API keys can also use `file:<absolute-path>`. [Config reference](config.md)
- **Process environment**: Set the referenced variables in the process that loads the config. Provider requests from CLI or TUI use the **server** environment; local `kuku config` commands read the current invocation's environment. If the service started before the variables were set, restart it when idle. [Configuration guide](../start/configuration.md)

## Provider trace logs

- **Enabled by default**: All builds default to full provider traces. Each record identifies the Session, Turn, and request so you can correlate the outbound request with the HTTP response, streamed events, or failure reason.
- **Capture and redaction**:
  - Full traces capture request bodies, request and response headers, raw SSE frames, and up to the first 4 KiB of non-success HTTP response bodies.
  - Recognized credential fields and known request credential values are redacted, including where the provider echoes them.
  - Non-credential content — ordinary custom fields, prompts, images, tool results, and replies — remains visible.
  - Only model inference requests are traced; subscription sign-in and token refresh exchanges are not recorded.
- **Separation from Session journal**: Traces are separate from the Session journal. For requests containing inline images, HTTP and stream errors in the Session use local messages instead of copying provider text that might echo image data. Generic error summaries use kuku's error classification and point to the Provider Trace when full tracing is active.
- **Mode selection**: Set `KUKU_PROVIDER_TRACE=0` to turn traces off. Embedded SDK hosts can set `SessionOptions::provider_trace` to `ProviderTraceMode::Diagnostic` to record protocol metadata without headers or body content.
- **Storage and rotation**: Traces write to rotating JSONL segments under `$KUKU_HOME/logs/provider-trace/`, obeying [log retention](config.md#logs). Write-time caps are `min(64 MiB, total log budget)` overall and `min(8 MiB, trace budget)` per segment; oldest segments are evicted first.
