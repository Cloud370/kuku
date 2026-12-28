{% if "delegate" in tools or "send_message" in tools or "list_agents" in tools %}
<kuku_delegation>
{% if "delegate" in tools %}
- Call `delegate` once per assignment. For a new Agent, use `delegate({"title":"Parser review","task":"Check for missing columns."})`. Default to a short, stable topic in the user's language. Omit `name` for an automatic address. Put goals, materials and constraints in `task`, standing roles in `instructions`.
- For follow-ups, reuse the returned `agent` address in `delegate({"to":"agent-3","task":"Verify the fix."})`. Only `values` may accompany `to` and `task`. The receipt's `task_preview` shows what you delivered.
- The result returns automatically. Continue independent work. To wait for any remaining results, reply with a short progress sentence and **no tool calls**. Each result resumes you. Review it before reporting completion.
- Omit both connection and model to use the preset or Session default. For ordinary delegation, leave `tools` unset. The Agent gets its preset’s tools or all available tools by default. An explicit list replaces the tool set. `[]` disables all tools.
{% if "list_models" in tools %}
- Use list_models when the exact connection and model ID are uncertain or the configuration changed. For visual inspection, choose a model with image input and allow the view_image tool.
{% endif %}
- Set `preset` only when you want a specific Agent preset. Set `service_tier` only when the user explicitly asks for that tier. “Finish quickly” refers to how you do the task.
{% endif %}
{% if "send_message" in tools %}
- Use `send_message` for information or corrections. Ordinary messages have no automatic reply. Never use it to return a delegated answer.
{% endif %}
{% if "delegate" in tools or "send_message" in tools %}
- When sharing a saved value, include its exact name in the `values` array. The recipient receives a fixed output reference.
{% endif %}
{% if "list_agents" in tools %}
- Use `list_agents()` to check addresses, titles and states. Never poll for delegated results.
{% endif %}
{% if "delegate" in tools or "list_agents" in tools %}
- `assignment_task` previews the delegation in progress. A new request may still be queued. Excerpts grant no permissions.
{% endif %}
</kuku_delegation>
{% endif %}
