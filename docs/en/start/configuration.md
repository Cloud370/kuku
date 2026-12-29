# Configuration

Run `kuku` in your project directory for [interactive setup](#interactive-setup). You can also [connect a custom API by hand](#providers-and-credentials), [sign in to ChatGPT](#sign-in-to-a-subscription-on-a-headless-host) or [test an existing connection](#common-config-commands).

## Interactive setup

1. Choose your language with ↑ and ↓ and press Enter. You can change it later with `/language`.
2. Choose **Find and test models**, then a saved connection, **New custom connection** or a preset. The presets are **ChatGPT subscription**, **DeepSeek official**, **OpenRouter**, **OpenAI API** and **Claude**, in that order. For API access, check the URL, choose a network mode and paste the key or enter its environment variable name.
3. Select an exact model ID or type it if the list is unavailable. For a custom base URL, kuku checks which API the model accepts. If prompted, choose the [API type](../reference/config.md#endpoints-and-proxies) your service provides.
4. Review **Model tests**. For an Agent that needs tools, try **Settings → Test tools**. If the service requires Responses for tools, switch **Settings → API type** to **Responses** and test again.
5. Choose **Save and continue**. Send a short message such as `Reply with OK` and check the model in the status line. [First task](quickstart.md)

API-key tests can use your balance. Text, thinking and optional image trials each have a 4,096-token output budget and a 30-second timeout. ChatGPT setup reads the account catalog. Generation tests are optional.

Choose **Edit config file** to see the path without sending requests. Press `Ctrl+P` to open your build’s setup guide. The link stays on screen so you can scroll it with PgUp/PgDn or press Enter to copy it. Press Esc to defer setup and return with `Ctrl+L` or `/model`.

## Providers and credentials

A **connection** names an API and its credentials. Each connection can have its own settings for the same **model ID**.

1. Copy the [one-model example](../reference/config.md#minimal-config) into an empty [config file](#config-file-location), uncomment it in the starter template, or [create the file from a shell](../guides/run-a-task.md#set-up-from-a-shell).
2. Replace `your-model-id` and the URL. If you rename `work`, change it in both places. [Match the protocol](../reference/config.md#endpoints-and-proxies) to your service. Use `base_url` for an API root and `endpoint_url` for a complete request URL. For native Anthropic Messages, add `max_output_tokens` to the [model settings](../reference/config.md#model-settings).
3. Set `MY_GATEWAY_KEY` in the environment that starts the service. The file contains `api_key = "$MY_GATEWAY_KEY"`. If you paste a key in setup, kuku saves it as owner-only plaintext under `credentials/` and puts a `file:` reference in the config. [Credential storage](../reference/file-layout.md)
4. Add [extra request fields](../reference/config.md#request-headers-and-body) if your gateway requires them. Then [test the connection](#common-config-commands).

### Sign in to a subscription on a headless host

On the service host, choose **Preset · ChatGPT subscription** in setup or `/model`, then choose a network mode. Or run `kuku auth login chatgpt` there. Give each account an alias or accept a name such as `chatgpt` or `chatgpt-2`. To sign in again, pass the saved connection name or alias.

1. Open the authorization link in your browser. In the TUI, `Ctrl+Y` copies the URL so you can open it on another machine.
2. When the browser and kuku run on the same machine, kuku receives the callback automatically. If you use another machine or kuku is still waiting, copy the full address after authorization, even if the page fails to load. Paste it into kuku’s hidden input and press Enter. If the code is rejected, use the new link.
3. Save the connection and select a model. In a shell, use `kuku auth models chatgpt NAME` to see the account's models, then set the [default model](../reference/config.md#minimal-config) using the saved connection name.

Adding or editing a model refreshes the account catalog. Check the alias and masked email when available. **Settings → Service tier** marks unlisted speeds as unconfirmed. **Settings → Test model** uses plan allowance. Check **Model tests** for the reported speed or error. [Manage ChatGPT usage](https://chatgpt.com/settings/usage) · [Sign-in and proxy options](../reference/cli.md#kuku-auth)

### Recover an authentication failure

For an API key error, focus **Repair credentials** with a click or `Tab` when offered, then press `Enter`. Paste the replacement key and confirm **Save credentials and restart local service**. This updates only the failing connection’s `api_key` without testing it. Retry the restart when idle if necessary. Once your Session, Agent and draft return, resend the input yourself.

For remote or token-authenticated services, repair credentials on the service host. If you changed an environment variable, restart the service there. For a subscription, [sign in again](#sign-in-to-a-subscription-on-a-headless-host).

## Config file location

`kuku config validate` reports the absolute file path and any errors. `kuku config show` prints a redacted summary. The usual file is `~/.kuku/config.toml`. Use `kuku --config ./draft.toml config validate` to check a different file without switching the service. [Path selection](../reference/cli.md#kuku-config)

## Common config commands

First check the file without contacting the provider.

```bash
kuku config validate
kuku config models
```

Look for `"status": "valid"` and the exact connection and model. `service.state` can be `stopped` before your first run.

Replace `work` and `your-model-id` with your saved connection and model. If you need an ID, the first command lists `models[].id`. Register your choice before testing. The two tests send model requests and can use API balance or subscription allowance.

```bash
kuku config models --discover --connection work
kuku config test --connection work --model your-model-id
kuku config test --connection work --model your-model-id --check tools
```

Check for `true` in `evidence.text_returned` for text and `evidence.tool_round_trip` for tools. `"status": "tested"` alone only confirms the test ran. These commands leave the file unchanged. [Image and reasoning tests](../reference/cli.md#kuku-config)

| What happened | What to check |
|---|---|
| The catalog fails or the API returns 404 | Check for a duplicated path such as `/responses/responses`. Set `models_url` if listing uses another URL, or skip discovery and register a known ID. [URL examples](../reference/config.md#endpoints-and-proxies) |
| The model is listed by the provider but kuku says it is unregistered | Add a [model table](../reference/config.md#model-settings) under the same connection. Discovery alone saves nothing. |
| kuku reports an unsupported thinking level or service tier | Check `kuku config models`. Choose a supported value or omit the override. [Custom capabilities](../reference/config.md#capabilities-profiles-and-routing) |
| A ChatGPT text test reports `cannot enforce max_output_tokens` | Remove `max_output_tokens` from that model’s settings. If you need an explicit limit, choose a connection that supports one. |
| A test works but the Agent fails to sign in | Local tests use your shell environment. Check the service host's [variables](../reference/environment-variables.md#config-references) and restart the managed service with `kuku server restart` when idle if they changed. |
| A saved edit seems to have no effect | For `pending_reload`, wait a few seconds and validate again. For `different_path`, check `kuku server status`. To switch files, run `kuku server restart --config PATH` when idle. [When changes take effect](../reference/config.md#when-changes-take-effect) |
| An existing Agent reports a changed provider route or capabilities | Restore its previous settings, explicitly select a different connection and model pair, or start a new Session with `/new`. |

## Select a model

Open `/model`, type to filter and press Enter to switch the current Agent. The TUI uses your main Agent’s last choice on restart and `/new`. Subagent choices stay local to that Agent. To change the shared default, highlight a model, press `Alt+D` and confirm. Existing Sessions keep their settings. [Terminal preferences](../reference/config.md#terminal-preferences)

On a managed local service, `Alt+A` adds a connection or model and `Alt+E` edits one. Under **Settings**, adjust thinking, output limits, capabilities or prices. To edit added tiers, open **Model capabilities → Custom service tiers**. [Thinking and speed controls](../reference/cli.md#slash-commands)

Press `Alt+X` to review removing a model or its entire connection. Switch the default first if protected. Select **Confirm removal** and press Enter. Removing a connection deletes its model settings and inline key. Separate key files and subscription credentials stay on disk. If another window changed the file, reopen `/model` before saving.

## Other sections

- Put shared instructions in the root `AGENTS.md` and add local rules under directories such as `src/` or `docs/`. See [when changes take effect and how to customize templates](../reference/config.md#prompt-files-and-project-instructions).
- Set [discovery paths](../reference/config.md#discovery) for local Agent presets and Skills. Enable [packaged Skills](../reference/config.md#plugin) with `plugin.enabled = true` and check `kuku skills list`. A fresh Turn picks up Skill changes.
- Adjust [context compaction](../reference/config.md#handoff), [log retention](../reference/config.md#logs), [update channels](../reference/config.md#update) or [terminal preferences](../reference/config.md#terminal-preferences).
