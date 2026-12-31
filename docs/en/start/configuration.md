# Configuration

Run `kuku` in your project directory for [interactive setup](#interactive-setup). You can also jump directly to [manual custom API setup](#providers-and-credentials), [signing in to a ChatGPT subscription on a headless host](#sign-in-to-a-subscription-on-a-headless-host), or [checking and testing existing connections from the CLI](#common-config-commands).

## Interactive setup

1. Choose your UI language with `↑` / `↓` and press `Enter` (you can change it anytime later with `/language`).
2. Choose **Find and test models**, then pick an existing connection, **New custom connection**, or a built-in preset. Presets appear in this order: **ChatGPT subscription**, **DeepSeek official**, **OpenRouter**, **OpenAI API**, and **Claude**. For API keys, verify the URL, pick a network mode, and paste the key or enter an environment variable name.
3. Pick an exact model ID, or enter it manually if discovery fails. For custom API base URLs, kuku probes which protocol the model supports; if prompted, pick the [API type](../reference/config.md#endpoints-and-proxies) your provider expects.
4. Review **Model tests**. If the Agent needs tool calling, run **Settings → Test tools**. If your provider requires Responses for tool calls, switch **Settings → API type** to **Responses** and retest.
5. Choose **Save and continue**, then send a short test message (such as `Reply with OK`) to verify the model shown in the status line. [Quickstart](quickstart.md)

> **Note:**
> - **Billing and limits:** API-key tests may consume balance. Text, thinking-level, and optional image trials each have a 4,096-token output budget and a 30-second timeout. ChatGPT setup only reads the account catalog by default; generation tests are optional.
> - **Skipping requests and shortcuts:** To view the config path without sending network requests, choose **Edit config file**. Press `Ctrl+P` during setup to open the guide for your build (the URL stays on screen; scroll with `PgUp` / `PgDn` and press `Enter` to copy). Press `Esc` to defer setup and return later with `Ctrl+L` or `/model`.

## Providers and credentials

In kuku, a **connection** defines an API endpoint and credentials; the same **model ID** can have independent settings under different connections.

1. Copy the [one-model example](../reference/config.md#minimal-config) into an empty [config file](#config-file-location) (uncomment it if using the starter template), or [generate it from a shell](../guides/run-a-task.md#set-up-from-a-shell).
2. Replace `your-model-id` and the URL; if you rename the `work` connection, update it in both places. Match the [protocol](../reference/config.md#endpoints-and-proxies) to your provider: use `base_url` for an API root and `endpoint_url` for a full request URL. For native Anthropic Messages, add `max_output_tokens` under [model settings](../reference/config.md#model-settings).
3. Set `MY_GATEWAY_KEY` in the environment that starts the service, leaving `api_key = "$MY_GATEWAY_KEY"` in the file. If you paste a key during interactive setup, kuku stores it as an owner-only plaintext file under `credentials/` and writes a `file:` reference into the config. [Credential storage](../reference/file-layout.md)
4. Add any [extra request fields](../reference/config.md#request-headers-and-body) required by your gateway, then verify with [common config commands](#common-config-commands).

## Sign in to a subscription on a headless host

On the host running the service, open initial setup or `/model`, choose **Preset · ChatGPT subscription**, and pick a network mode; or run `kuku auth login chatgpt` in a terminal on that host. Supply an account alias or accept defaults such as `chatgpt` or `chatgpt-2`. To sign in again, pass the saved connection name or alias to the command.

1. Open the authorization URL in your browser. In the TUI, press `Ctrl+Y` to copy the URL and open it on another machine.
2. When the browser and kuku run on the same machine, the callback completes automatically. Across machines, or if kuku is still waiting, copy the full URL from the browser's address bar even if the callback page fails to load, paste it into kuku's hidden input, and press `Enter`. If the authorization code is rejected, use the newly generated link.
3. Save the connection and pick a model. In a shell, run `kuku auth models chatgpt NAME` to list the account's models, then set the [default model](../reference/config.md#minimal-config) using the saved connection name.

> **Note:** Adding or editing a model refreshes the account catalog automatically; check the alias and masked email (when available) to verify the account. **Settings → Service tier** flags unlisted speed tiers as unconfirmed. **Settings → Test model** consumes subscription allowance; check **Model tests** for the reported tier or error. [Manage ChatGPT usage](https://chatgpt.com/settings/usage) · [Sign-in and proxy options](../reference/cli.md#kuku-auth)

## Recover an authentication failure

- **Local API key errors:** When the TUI offers **Repair credentials**, click it or press `Tab` to focus and press `Enter`, paste the replacement key, and confirm **Save credentials and restart local service**. This updates only the failing connection's `api_key` without running an online test; if the service is busy, wait until idle and retry the restart. Once your Session, Agent, and draft return, resend your input manually.
- **Remote or token-authenticated services:** Fix credentials directly on the service host; if you changed an environment variable, restart the service there.
- **Subscriptions:** [Sign in again](#sign-in-to-a-subscription-on-a-headless-host) using the steps above.

## Config file location

The default config file is usually `~/.kuku/config.toml`. [Path selection order](../reference/cli.md#kuku-config)

- `kuku config validate`: Prints the absolute path of the active config file and any validation errors.
- `kuku config show`: Prints a redacted config summary.
- `kuku --config ./draft.toml config validate`: Validates a separate file without affecting the running service.

## Common config commands

Validate the config and registered models offline first (no provider requests are sent):

```bash
kuku config validate
kuku config models
```

Confirm `"status": "valid"` and verify the exact connection name and model ID. Before your first task, `service.state` reporting `stopped` is normal.

Discover remote models and test connectivity as needed (replace `work` and `your-model-id` with your values):

```bash
kuku config models --discover --connection work
kuku config test --connection work --model your-model-id
kuku config test --connection work --model your-model-id --check tools
```

- If you are unsure of a model ID, run the first command to pick one from `models[].id`, add it to the config, and then test.
- The last two commands send real model requests that may consume API balance or subscription allowance, without modifying the config file.
- Verify success via `evidence.text_returned` (text) and `evidence.tool_round_trip` (tools) being `true`; `"status": "tested"` alone only means the test ran. [Image and reasoning tests](../reference/cli.md#kuku-config)

### Troubleshooting checklist

| Symptom | What to check |
|---|---|
| Model discovery fails or returns 404 | Check for duplicated paths (for example `/responses/responses`). Set `models_url` if listing uses another endpoint, or skip discovery and register a known model ID. [URL examples](../reference/config.md#endpoints-and-proxies) |
| Provider lists the model, but kuku says it is unregistered | Add a matching [model table](../reference/config.md#model-settings) under the same connection. Discovery alone does not write to the config. |
| Unsupported thinking level or service tier reported | Run `kuku config models` to inspect supported values, then pick a valid level or remove the override. [Custom capabilities](../reference/config.md#capabilities-profiles-and-routing) |
| ChatGPT text test reports `cannot enforce max_output_tokens` | Remove `max_output_tokens` for that model. If you require an output limit, switch to a connection that supports it. |
| CLI test passes, but Agent authentication fails | Local tests read your current shell environment. Check the service process's [environment variables](../reference/environment-variables.md#config-references), and run `kuku server restart` when the local service is idle after updating them. |
| Saved config edit has not taken effect | `pending_reload` means reload is pending — wait a few seconds and revalidate. `different_path` means a path mismatch — check `kuku server status`. To switch files, run `kuku server restart --config PATH` when idle. [When changes take effect](../reference/config.md#when-changes-take-effect) |
| Existing Agent reports changed route or model capabilities | Restore the previous settings, explicitly switch to another connection and model pair, or start a new Session with `/new`. |

## Select a model

Enter `/model` in the TUI to open the model panel, type to filter, and press `Enter` to switch the current Agent's model (the main Agent's choice carries over to restarts and `/new`; Subagent choices stay local to that Agent).

Highlight a model and press `Alt+D`, then confirm, to update the shared default model for all new Sessions (existing Sessions keep their settings). On a managed local service, you can also press `Alt+A` / `Alt+E` to add or edit connections and models (including **Settings** and **Model capabilities → Custom service tiers**), or press `Alt+X` to preview removal (removing a connection deletes its model settings and inline key; separate key files and subscription credentials remain on disk). See [slash commands](../reference/cli.md#slash-commands) and [terminal preferences](../reference/config.md#terminal-preferences) for full keybindings and thinking/speed controls.

> **Note:** If another terminal window edited the config file, reopen `/model` to verify the current state before saving.

## Other sections

- **Project instructions:** Put shared rules in the root `AGENTS.md`, and local rules under subdirectories such as `src/` or `docs/`. See [when changes take effect and template customization](../reference/config.md#prompt-files-and-project-instructions).
- **Agent and Skill discovery:** Configure [discovery paths](../reference/config.md#discovery) for local presets and Skills. Set `plugin.enabled = true` to enable [packaged Skills](../reference/config.md#plugin), and check them with `kuku skills list`. Skill changes take effect on the next Turn.
- **Runtime and preferences:** Adjust [context compaction](../reference/config.md#handoff), [log retention](../reference/config.md#logs), [update channels](../reference/config.md#update), and [terminal preferences](../reference/config.md#terminal-preferences) as needed.
