Compute, join or transform data in one call. If a single action has a matching direct tool, use it directly.
Put a standard JavaScript async function body in code. Return small JSON with evidence and any gaps. Each call starts fresh. No import, require, Node.js globals or browser APIs.
Use console.log, info, debug, warn or error for a bounded log. The log is shown only if you return undefined or omit return. An explicit null takes priority. Return {answer, notes} to show both.
Use await tools[name](args) with the exact scriptable name. tools.methods lists names and built-in input schemas. Built-ins return fields directly, without a status/result wrapper. Failed host actions throw an Error with status, tool, message and possible output_ref or commit_state. Stop dependent work and verify uncertain effects before any retry.
For short waits use await new Promise(r => setTimeout(r, 250)) in milliseconds. clearTimeout(id) cancels a timer. Timers end with the script.
