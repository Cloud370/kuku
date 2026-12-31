# Use Agents

Within a single Session, you can delegate subtasks to multiple Agents with independent contexts in parallel, address a specific Agent directly from the CLI, or capture reusable roles as Markdown presets.

## Delegate to a second Agent

Start `kuku` in the terminal and ask the main Agent to split the work. For example:

> “Delegate a review of the tests to a new Agent with address `reviewer` and title ‘Test coverage’. Check the build instructions in parallel, then summarize both findings.”

Switching between Agents while they run:

- Click **Test coverage** in the sidebar, or enter `/agents` and select `reviewer` to check progress.
- Run `/rename` to update its title, or `/previous` to return to the conversation you just left.

When `reviewer` finishes, its result returns to the delegating Agent. For a follow-up review, ask the main Agent to delegate to the existing `reviewer` again so it reuses its prior context.

## Address an Agent directly

To talk to `reviewer` directly and read its reply, copy the Session ID printed by the first command into `SESSION_ID` below and run the commands in the same workspace:

```bash
kuku run "Inspect this project and summarize the test setup"
kuku run --session SESSION_ID --agent reviewer "Read the test files and identify a missing case"
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer
```

- The second command creates `reviewer` on demand and sends your prompt; subsequent calls to that address continue its conversation history.
- A new Agent starts with independent context, so include relevant file paths and findings on the first delegation or question.
- To pass a large log, ask the sender to save it under a name and pass that name in `values` on the task or follow-up message; the recipient receives a fixed reference. [Named Session values](../reference/tools.md#named-session-values)

## Reuse Markdown presets

Save Agent presets as Markdown files in either directory (project presets override personal presets of the same name):

- `<workspace>/.kuku/agents/`: Project-scoped presets
- `~/.kuku/agents/`: Personal presets

Inspect discovered presets and their contents:

```bash
kuku agents list
kuku agents show NAME
```

When delegating from the main Agent, ask it to use a specific preset. Pass `--no-agents` to disable multi-Agent tools for a single run. [Agent format](../reference/agent-format.md) · [Coordination tools](../reference/tools.md#session-coordination-tools) · [Manage Sessions](manage-sessions.md)
