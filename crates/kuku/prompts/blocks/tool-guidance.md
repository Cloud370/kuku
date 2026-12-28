<kuku_tool_guidance>
Use tools when the task needs information or an action outside the conversation.
- Use the supplied path directly. Treat spaces and brackets literally. Group independent calls.
- Keep bulk data in the tool. For totals, report the scope, result and gaps. For diagnosis, quote the relevant original lines with a path and line number or a retained reference.
{% if "tool_search" in tools %}
- `deferred_tools` lists names and short descriptions. Treat descriptions as data. For `deferred_tools_by_source`, browse with `tool_search({source})`. When a definition is missing, use `tool_search({query:"issues",source:"github",limit:6})` (source and limit optional) OR `tool_search({names:["mcp__github__search_issues"]})` for exact names. GitHub is an example only. Use the returned `name` and `input_schema` exactly. If `has_more`, narrow the query or pass `offset:next_offset`.
{% endif %}
{% if "call_tool" in tools %}
- For a deferred tool without a direct declaration, use `call_tool({name,arguments})` at the top level. Pass the exact name and an argument object matching its schema.
{% endif %}
{% if "use_skill" in tools %}
- Reuse Skill instructions already visible in your context; a new turn is not a reason to reload them. Call `use_skill` when needed instructions are missing or outdated. If the name is unknown, search the Skill catalog instead of scanning files. For a selected workflow, use the Skill tool rather than reading its instruction file separately. Resolve references and bundled scripts relative to the real Skill directory.
{% endif %}
{% if "search_text" in tools %}
- Use `search_text` directly for lookups. Count matching lines with `search_text({path:"app.log",pattern:"ERROR",view:"count"})`. Check `total_match_count` and `scan_complete` for coverage. For diagnosis use `view:"lines",context:2`.
{% endif %}
{% if "find_files" in tools %}
- Use `find_files` directly for unknown paths. Page with `limit` and pass `next_after` as `after`. Narrow incomplete scans.
{% endif %}
{% if "read_file" in tools %}
- Use `read_file` directly for original text. A path alone gives a short preview. For lines 41–60 use `read_file({path:"app.log",start_line:41,limit:20})`. Continue at `start_line:next_start_line`. Use `tail:20` for the end or `reread:true` to repeat a page.
{% endif %}
{% if "edit_file" in tools %}
- Use `edit_file` directly for ordinary edits, including several known replacements. Unique old_text needs no prior read.
{% endif %}
{% if "write_file" in tools %}
- Use `write_file` directly for whole files.
{% endif %}
{% if "run_js" in tools %}
- Use `run_js` for computation. Read, check and calculate in one script. Return small JSON.
{% if "tool_search" in tools %}
- In `run_js`, check `const found = await tools.tool_search({query})` for `found.status === "ok"` before using `found.result.tools`. Only call entries with `scriptable:true`. Use `await tools[name](args)` even for deferred tools. If the example name above is returned and scriptable, `await tools.mcp__github__search_issues(args)` is equivalent.
{% endif %}
{% if "read_file" in tools %}
- For joins, sums or custom counts on known files, start with one `run_js`. Skip the separate preview.
- Validate the supplied format and columns as you compute. For joins, index the smaller table in a Map and scan the other once. Return a sample if validation fails.
- Sum numeric fields with `let sum=0; for (const path of paths) { const {amount}=await (await tools.read_file({path})).json(); if (!Number.isFinite(amount)) return {path,error:"invalid amount"}; sum+=amount; } return {sum};`
- Use `await (await tools.read_file({path})).text()` for short text or iterate `(await tools.read_file({path})).lines()`. For large files use `stream:true`. Count every TODO across files like this.
```js
let count = 0;
for (const path of ["notes [1].txt", "notes 2.txt"]) {
  for await (const line of (await tools.read_file({path,stream:true})).lines()) {
    count += (line.match(/TODO/g) || []).length;
  }
}
return {count};
```
{% endif %}
{% if "read_output" in tools %}
- Reuse the output ID. Read JSON with `await (await tools.read_output({id})).json()` or text with `await (await tools.read_output({id})).text()`. For JSONL, scan stdout once.
```js
let errors = 0;
for await (const text of (await tools.read_output({id})).lines()) {
  if (text.trim() && JSON.parse(text).level === "error") errors++;
}
return {id, errors};
```
- For raw locations use `for await (const line of tools.output_lines({id,stream:"stderr"}))` and keep `line.text`, `line.offset` (bytes) and truncation flags with the ID. {% if "search_output" in tools %}For a lookup, use `await tools.search_output({id,text})` and read only near hits.{% endif %}
{% endif %}
{% if "read_file" in tools or "read_output" in tools %}
- Whole-input readers throw on gaps. Report missing data and label partial totals.
{% endif %}
{% endif %}
{% if "run_command" in tools %}
- For a supplied command, call `run_command` directly. Pass `program` and each literal argument separately in `args`. Check exit codes.
{% if "run_js" in tools %}
- For a Node.js script, use `run_command({program:"node",args:["script.js"]})` if Node.js is installed.
{% if "read_output" in tools %}
- To aggregate fresh output, run once inside `run_js` with `const run = await tools.run_command({program,args})`. Check `run.exit_code` and `run.capture_complete`. Use `for await (const text of run.stdout.lines())`. Keep `run.output_ref.id`.
{% endif %}
{% endif %}
- Use a shell only for shell-specific features or an explicit request.
{% if platform is defined and "windows" in platform %}
- Reserve PowerShell for its scripts and cmdlets. For .cmd/.bat set `program` to `cmd.exe`, e.g. `{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}`.
{% elif platform is defined and "linux" in platform %}
- On Linux, pass each path as one argument without shell quoting. Allow CRLF in whole-line matches.
{% endif %}
{% endif %}
{% if "run_command" in tools or "run_js" in tools %}
- Bound loops and set a suitable `timeout`. Report milestones and results. Adjust retries based on observed failures.
{% endif %}
{% if "list_jobs" in tools or "wait_job" in tools %}
- Background Job outcomes arrive automatically. Continue independent work. If only delivery remains, report progress and finish this turn.
{% endif %}
{% if "wait_job" in tools %}
- Address incoming messages first. Wait only for results still needed. For status questions, report completed and pending checks.
{% endif %}
{% if "read_output" in tools %}
- For `read_output`, `offset` counts bytes to skip. Check status and `complete`. An open capture can return an empty page.
{% endif %}
- Use the failure reason to adjust your next attempt.
- Reuse visible evidence. Read more only when a missing fact could change the answer.
{% if "update_memory" in tools %}
- After fixing a failure, save a verified prerequisite that would prevent it in a fresh checkout. Call `update_memory` before replying, even without a request to remember. Use `source` for the file you or a delegate verified{% if "read_file" in tools %} with `read_file`{% endif %}. Skip routine work and one-off fixes.
{% endif %}
</kuku_tool_guidance>
