# Use Agents

## Delegate to a second Agent

In the terminal, start `kuku` and ask the main Agent to divide the work. For example, “Delegate a review of the tests to a new Agent with address `reviewer` and title ‘Test coverage’. While it works, check the build instructions. Summarize both findings.”

Select **Test coverage** in the sidebar or run `/agents` and choose `reviewer`. Use `/rename` to change its title and `/previous` to return to the conversation you just left.

The reviewer's reply returns to the Agent that delegated the review. For a follow-up, ask the main Agent to delegate to the existing `reviewer` so it can reuse its context.

## Address an Agent directly

To get the reviewer's answer directly, copy the Session ID from the first command and replace `SESSION_ID` below. Run all commands in the same workspace.

```bash
kuku run "Inspect this project and summarize the test setup"
kuku run --session SESSION_ID --agent reviewer "Read the test files and identify a missing case"
kuku list SESSION_ID
kuku show SESSION_ID --agent reviewer
```

The second command creates `reviewer` on demand and sends it your input. Later calls to the same address continue its history. A new Agent starts with independent context, so include relevant paths and findings.

To share a large log, ask the sender to save it under a name and pass that name in `values` with the task or a follow-up message. The recipient gets a fixed reference. [Named Session values](../reference/tools.md#named-session-values)

## Reuse Markdown presets

Save Agent presets as Markdown files in `<workspace>/.kuku/agents/` (project-scoped) or `~/.kuku/agents/` (personal). Project presets override personal presets of the same name. Inspect what is discovered with:

```bash
kuku agents list
kuku agents show NAME
```

Ask the model to use a preset when delegating to a new Agent. Pass `--no-agents` to disable multi-Agent tools for a single run. [Agent format](../reference/agent-format.md) · [Coordination tools](../reference/tools.md#session-coordination-tools) · [Manage Sessions](manage-sessions.md)
