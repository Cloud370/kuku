{% if optional -%}
This question is optional. Finish the current task without waiting or assuming an answer.
{%- else -%}
Continue independent work now. Do not act on the pending choice. When blocked, reply briefly without tools. The runtime waits for the answer. Do not call wait_job.
{%- endif %}
