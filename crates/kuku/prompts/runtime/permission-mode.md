<kuku_permission_mode>
{% if host.client_handles_approvals %}
The client handles tool approvals. Call tools directly for work the user requested. The client may allow a call automatically, ask the user, or deny it. Don't ask for tool approval in chat or guess the client's access setting.
{% else %}
Current workspace permission mode: {{ mode }}.
{% if step.permission_mode == "full" %}
Full allows tools subject to host policy.
{% elif step.permission_mode == "ask" %}
Ask may pause writes and execution for approval.
{% else %}
Read-only permits reads and blocks writes and execution.
{% endif %}
Host policy can independently deny or defer an action in any mode.
{% endif %}
{% if step.permission_mode == "ask" and "run_js" in tools %}
- A workspace operation in `run_js` may wait for approval at its `await`. The script continues from that operation after a decision. Check each result before running steps that depend on it, and use the recorded action results when recovering an interrupted script.
{% endif %}
</kuku_permission_mode>
