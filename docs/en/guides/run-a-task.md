# Run a task

This guide covers running `kuku run` headlessly in scripts or pipelines, handling pauses that wait for human input or approval, and controlling runs interactively in the TUI.

## Set up from a shell

[Install kuku](../start/install.md) and open a shell in your project directory. If a model already works in the TUI, keep using the same data directory and skip to [Submit a task](#submit-a-task).

To initialize a standalone config for scripts, export `MY_GATEWAY_KEY`, then replace the API base URL and exact model ID below (the single-quoted heredoc `<<'TOML'` preserves the literal `$MY_GATEWAY_KEY` reference):

```bash
export KUKU_HOME="$HOME/.kuku-script"
export MY_GATEWAY_KEY="your-api-key"

kuku config set --patch "$(cat <<'TOML'
default_model = { connection = "work", model = "your-model-id" }

[provider.work]
format = "openai-responses"
base_url = "https://gateway.example/v1"
api_key = "$MY_GATEWAY_KEY"
TOML
)"
kuku config validate
```

When the managed local service starts for the first time, it inherits the exported key variable from your current shell. On a fresh data directory, validation reports `status: "valid"` and `service.state: "stopped"` until the first task starts the service. [CLI config commands](../reference/cli.md#kuku-config)

## Submit a task

Write your prompt to `task.txt`, run it from the current directory, and extract the result:

```bash
cat > task.txt <<'EOF'
Inspect the project files.
Tell me how to run the tests.
EOF
kuku run --json --prompt-file task.txt > result.json
jq -r '.response' result.json
session_id="$(jq -er '.session_id' result.json)"
```

Other common ways to submit a task:

- **Pipe with streaming JSON Lines:** `cat task.txt | kuku run --stream-json --prompt-file -`
- **Short positional prompt:** `kuku run "Inspect this project"`
- **Override workspace or model:** Pass `--workspace PATH` for another directory, or `--connection work --model your-model-id` for an exact connection and model. [CLI run options and exit codes](../reference/cli.md#kuku-run)

When `main` saves a lasting instruction or verified project finding during a run, scripts can read the committed `memory_updated` operation from the event ledger. [Memory](../how-it-works/memory.md) · [Event log](../reference/events.md)

## Handle the result

Branch on the exit code of `kuku run` in scripts:

- **Completed (exit `0`):** Read the final `response` from the JSON output.
- **Waiting for input or approval (`waiting`, exit `3`):** Read the exact request ID from `questions[].id` or `permission.id`, and run `kuku reply` in the same workspace and data directory:

  ```bash
  request_id="$(jq -er '.questions[0].id' result.json)"
  kuku reply "$session_id" "$request_id" --answer "Use the project test configuration"
  ```

  For an approval request, read `.permission.id` and pass `--allow` or `--deny`. If the request comes from an Agent other than `main`, read its address from `.questions[0].agent` or `.permission.conversation` and pass `--agent`.
- **Failed (`failed`, exit `1`):** Read the `error` field and stderr, then troubleshoot with [Debug CLI runs](debug-cli.md).

Pressing `Ctrl+C` during a run requests cancellation and waits for any subprocesses started by the task to clean up.

## Continue existing work

Use the same workspace and data directory to continue the same Session:

```bash
kuku run --session "$session_id" --json "Summarize what you just found"
kuku show "$session_id"
```

Use `kuku list` to find existing Sessions and `kuku events "$session_id"` to inspect durable events. In the TUI, open `/resume` to return to the same Session. [Manage Sessions](manage-sessions.md)

## Run in the TUI

Run `kuku` in your project directory to open the interactive terminal UI: press `Enter` to submit or insert a follow-up while running, `Alt+Enter` to queue for the next Turn, and `Esc` to interrupt while keeping your draft. See [Quickstart](../start/quickstart.md) for onboarding and [Terminal interface](../reference/cli.md#terminal-interface) for all shortcuts and slash commands.
