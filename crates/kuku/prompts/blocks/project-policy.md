<kuku_project_context>
{% if project_instructions %}
<kuku_project_instructions>
{{ project_instructions_rendered }}
</kuku_project_instructions>
{% endif %}
<kuku_execution_context>
- Workspace root: {{ workspace_root }}
- Platform: {{ platform }}
</kuku_execution_context>

</kuku_project_context>
