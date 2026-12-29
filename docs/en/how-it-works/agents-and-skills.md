# Agents and Skills

- Use a **Skill** when the *same* Agent should follow a reusable workflow.
- Use another **Agent** when a task needs its own context, model, or execution state.

## Working with another Agent

The CLI defaults to the `main` Agent. Create another Agent at any flat address such as `reviewer`, optionally from a preset for its instructions, model pair, and tools. Send it the context it needs. Reusing the same address continues that Agent's history. Multiple Agents can run concurrently in the same workspace.

An Agent can have a conversation title such as “Windows launcher”. It helps you find the same conversation across assignments and reopens. Titles are display labels and grant no permissions. Renaming an Agent leaves its address, instructions and current work unchanged. Use the address for messages and commands.

Use `delegate` for work that needs a result and `send_message` to share information. If `main` created `reviewer` and `developer` delegates a review to it, the answer goes to `developer`. The request determines who receives the result. [Use Agents](../guides/use-agents.md) · [Coordination tools](../reference/tools.md#session-coordination-tools)

`list_agents()` shows the status of Agents in the Session. From the CLI, `kuku list SESSION_ID` lists those Agents and `kuku agents list` shows available presets.

## Loading a Skill

`list_skills` and `search_skills` browse the catalog, and `use_skill` loads a Skill into the current Agent's context. A positional CLI prompt beginning with `/skill:NAME` loads the selected Skill for the first request. The Agent's existing permission mode applies to every operation. [Use Skills](../guides/use-skills.md) · [Tool permissions](permissions.md)
