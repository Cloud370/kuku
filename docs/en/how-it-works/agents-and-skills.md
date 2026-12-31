# Agents and Skills

Choose a Skill versus a separate Agent based on whether the task needs independent context and execution state:

- **Use a Skill:** The same Agent follows a reusable workflow.
- **Use another Agent:** A subtask needs independent context, a different model, or separate execution state.

## Working with another Agent

Multiple Agents can work concurrently in the same workspace with separate contexts, returning results by request. [Use Agents](../guides/use-agents.md) · [Coordination tools](../reference/tools.md#session-coordination-tools)

- **Addresses and presets:** The CLI defaults to `main`. Create Agents at any flat address (such as `reviewer`), optionally from a preset supplying instructions, connection/model pair, and tools, then send the context it needs. Reusing the same address continues its history.
- **Conversation titles:** Set a display title (such as “Windows launcher”) to identify conversations across tasks and reopens. Titles are display labels only and grant no permissions; renaming leaves the address, instructions, and active work unchanged. Messages and commands always target the address.
- **Delegation and messaging:** Use `delegate` when you need a result back and `send_message` to share updates. Results return to whoever sent the request — for example, if `main` creates `reviewer` and `developer` delegates a review to it, the answer goes back to `developer`.
- **Inspecting status:** Call `list_agents()` at runtime to check Agent status, `kuku list SESSION_ID` from the CLI to list Agents in a Session, and `kuku agents list` to view available presets.

## Loading a Skill

- **Discovery and loading:** The model browses the catalog with `list_skills` and `search_skills`, and loads instructions into the current context with `use_skill`; passing a positional CLI prompt starting with `/skill:NAME` loads it for the first Turn.
- **Permission boundary:** Every operation triggered by a Skill remains subject to the current Agent's permission mode. [Use Skills](../guides/use-skills.md) · [Tool permissions](permissions.md)
