# Quickstart

Get kuku running in a project directory in five minutes: configure a model, send your first message, check built-in help, and resume the same Session across terminals.

## Send your first message

[Install kuku](install.md), open a terminal in your project directory, and run:

```bash
kuku
```

When starting with an empty data directory, kuku launches interactive setup:

1. Choose a built-in provider preset or create a custom connection, then supply an API key or environment variable name as needed.
2. Select an exact model ID.
3. Choose **Save and continue** to make it the default model for new Sessions. Press `Ctrl+P` during setup at any time to open the configuration guide for your build. [Configuration](configuration.md)

In the composer, type `Inspect the files in this directory and tell me how to run its tests` and press `Enter`. Your first message creates a Session, and the bottom status line shows the active workspace, Agent, and model.

Common controls while the Agent is running:

- **`Enter`:** Send a follow-up, inserted safely before the next model request.
- **`Alt+Enter`:** Queue a message for the next Turn.
- **Closing the terminal:** The local background service continues executing accepted work. [Terminal interface](../reference/cli.md#terminal-interface)

## Ask for help

Once a model is configured, ask the Agent directly, for example: `How do I resume my last Session?` The Agent consults the docs bundled with your running service.

- Press `Ctrl+P` or enter `/help` to view shortcuts and help entries.
- Or select `kuku-docs` from the `/` menu and type your question after the `/skill:kuku-docs` prefix. [Use Skills](../guides/use-skills.md#ask-about-kuku)

## Return to the same Session

Open another terminal in the same project directory, run `kuku`, and enter `/resume` to reopen the previous Session. [Manage Sessions](../guides/manage-sessions.md)

## Run from a script

To run non-interactively in pipelines or scripts, use `kuku run`. The [Run a task guide](../guides/run-a-task.md) covers configuring from a shell, passing prompts via file or standard input, and parsing the output.
