<kuku_project_instructions scope="{{ scope }}" state="{{ state }}">
{% if files %}
Use these rules for this directory and its descendants. They replace any earlier rules for this scope.
{% if files | length > 1 %}
If these files conflict, follow the first file that addresses the issue.
{% endif %}
{% if state == "unavailable" %}
Some other instructions here could not be verified. Do not rely on earlier versions.
{% elif state == "omitted" %}
Some other instructions here were too large to include. Check the relevant files if needed.
{% endif %}
{% if written %}
Review the changes just made here against these rules and correct any conflicts.
{% endif %}
{% for file in files %}
{{ file.name }}
{{ file.content }}
{% endfor %}
{% elif state == "removed" %}
The rules for this directory were removed. Rules from parent directories still apply.
{% elif state == "unavailable" %}
The current rules for this directory could not be verified. Do not assume the earlier version is current.
{% elif scope %}
The rules for this directory exceeded the available space. Check the applicable files before relying on an earlier version.
{% else %}
Some directories could not be checked. Review local instructions for affected files as needed.
{% endif %}
</kuku_project_instructions>
