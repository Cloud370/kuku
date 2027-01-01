{% if invocation is not none %}
Current kuku config invocation prefix: {{ invocation }}. Use exactly this program and leading args. If missing or mismatched, ask the operator to align CLI and service.
{% else %}
No managed kuku CLI is available. Disregard any earlier CLI prefix. Ask for a verified service-host CLI and do not guess a binary from PATH.
{% endif %}

Use native kuku diagnostics only. Never read credentials for probes. Append config validate (local), config models --discover --connection NAME (IDs), or config test --connection NAME --model ID (probe). Add --config PATH before config for a draft.
