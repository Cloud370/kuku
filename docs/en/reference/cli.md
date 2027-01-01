# CLI

[Connection and workspace options](#connection-and-workspace-options) · [Terminal interface](#terminal-interface) · [Slash commands](#slash-commands) · [`kuku run`](#kuku-run) · [`kuku config`](#kuku-config) · [`kuku server`](#kuku-server)

## Entry modes

- `kuku`: Open the full-screen terminal interface (TUI).
- `kuku acp`: Launch kuku from an editor over stdio.
- `kuku run ...`: Run a non-interactive task for scripts or headless terminals.

Both the TUI and `kuku run` execute through a kuku service. Local clients share one managed service per data directory. [Run the server](../guides/run-the-server.md)

Run `kuku` to configure a first connection and model interactively. For headless setup, use [`kuku config set --patch`](#kuku-config). [Configuration guide](../start/configuration.md)

## Connection and workspace options

| Option | Meaning |
|---|---|
| `-w`, `--workspace <path>` | Workspace for file and command tools. Defaults to the resolved current directory locally; required as an absolute path on the server host for remote Sessions. |
| `--data-dir <path>` | Data directory for the local service (defaults to `$KUKU_HOME` or `~/.kuku`). With `--remote`, selects the client's local storage directory. |
| `--config <path>` | Local config file path. Remote configs are managed on the server host. |
| `--remote <url>` | Connect explicitly to a remote server URL. |
| `--token <token>` | Bearer token for `--remote` (or set `KUKU_TOKEN`). |

With `kuku run`, place all options before the prompt — all remaining arguments are treated as the prompt.

## Top-level commands

| Command | Purpose |
|---|---|
| `kuku run ...` | Submit text or a prompt file and observe execution |
| `kuku reply <session-id> <request-id>` | Answer a durable question or permission request |
| `kuku show <session-id>` | Show a Session's final output |
| `kuku events <session-id>` | Inspect durable Session events |
| `kuku list` | List Sessions |
| `kuku pending ...` | Reconcile submissions with missing receipts |
| `kuku delete <session-id>` | Delete a Session |
| `kuku config ...` | Show, validate, or edit config |
| `kuku context ...` | Inspect or adjust a Session / Agent input limit |
| `kuku auth ...` | Sign in to and manage model subscriptions on the service host |
| `kuku prompts ...` | Inspect or export Prompt assets |
| `kuku agents ...` | List or inspect Agent presets |
| `kuku skills ...` | List or inspect Skills |
| `kuku acp [--read-only] [--allow-mcp]` | [Serve ACP v1 and v2 clients](acp.md) over local stdio |
| `kuku server ...` | Run an explicit HTTP server |
| `kuku server status` | Inspect service identity and current activity |
| `kuku server restart` | Restart the managed local service when idle |

## `kuku auth`

| Command | Purpose |
|---|---|
| `kuku auth login chatgpt [name]` | Add an account or reauthorize a saved account |
| `kuku auth list` | Show account names, masked emails, and sign-in status |
| `kuku auth models chatgpt <name>` | List the account's available models |
| `kuku auth proxy chatgpt <name> (--proxy URL \| --proxy-from-env \| --no-proxy)` | Change the saved account's network mode |
| `kuku auth logout chatgpt <name>` | Clear that account's tokens and attempt remote revocation |

- **Interactive callback**: `login` requires an interactive terminal and listens on a temporary `127.0.0.1` port while waiting for authorization. If the browser runs on another host or the port is unavailable, paste the full callback URL into the terminal and press `Enter`. [Headless sign-in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host)
- **Network and proxy auth**: Without network flags, saved accounts keep their existing setting and new accounts follow the environment. For proxy authentication, pass `--proxy-user` together with either `--proxy-password-env` or `--proxy-password-file`; the password is read from the referenced source.

## Terminal interface

Developer builds with `ui-lab` support `kuku lab --record FILE` (opens the real TUI and records observed Session data to a new private file) and `kuku lab --replay FILE` (offline playback). For ordinary live Sessions, run `kuku` directly and use `/resume`. See [TUI recording and replay](../contributing/testing-advanced.md#tui-recording-and-replay).

### Sending, editing, and stopping

| Action | How |
|---|---|
| Send immediately | Press `Enter`. If the Agent is running, it may admit the message during the current Turn. |
| Queue for the next Turn | Press `Alt+Enter` to place it in **Pending inputs**. |
| Edit a queued message | Click the message, or press `Alt+↑` from the composer to select it and press `E`; press `Delete` to remove it. |
| Interrupt the current Turn | Press `Esc` while the Agent is running. Displayed output stays visible; after successful cleanup, queued inputs continue in order and the unsent draft is not submitted. Use the explicit Stop control to pause the queue. |

- **Queue display and coalescing**: Each queued Job occupies one line until selected. Ready messages for the same Agent and delivery timing can share one model request while remaining individually selectable in the queue.
- **Pasting images**: Use your terminal's usual paste shortcut. When the terminal forwards `Ctrl+V` / `Ctrl+Shift+V` or an empty bracketed paste event, kuku reads the local clipboard; if the terminal forwards only nonempty text, press `Ctrl+Alt+V` to trigger a clipboard read directly. Pasting a single readable PNG/JPEG file path also attaches it (on WSL, Windows drive paths resolve to the mounted drive).
- **Attachment markers**: Images appear in the draft as a highlighted `[Image #1]` that the cursor steps across in one move; press `Backspace` or `Delete` next to it to remove the whole attachment. Text paste keeps using your terminal's usual shortcut. A hint above the composer shows the image count and whether PNG preserves transparency.
- **Quality confirmation and limits**: Press `Enter` to confirm quality above the draft. **Compressed** is highlighted by default and sends automatically after 3 seconds of inactivity (JPEG quality 85; PNG when transparent pixels are present). Switch to **Original** with `Tab`, arrow keys, or a click to keep source dimensions and pixels; any interaction cancels the countdown. Press `Enter` to send or `Esc` to keep editing. Up to 4 images per message, 1 MiB max per submitted image.
- **When images are unsupported**: Images remain in the draft until sent; if the selected model does not accept images, kuku keeps the draft so you can switch models or remove the attachments.

### Editing messages and switching branches

- **Browse branches**: Open **Messages → Conversation branches** to view finished Turns and saved branches (chronological order, latest Turn selected by default; scroll up to load older records).
- **Switch nodes**: Highlight a finished Turn and press `Enter` to jump to the end of that Turn (keeping its reply and tool results). Active execution pauses if needed; the draft and queued inputs stay intact. Select a **Saved** entry to return to an earlier branch.
- **Restore workspace files**: Workspace files are unchanged by default. When rewinding to an earlier Turn on the current branch, press `Space` in the list to preview restorable files and line diffs; press `Enter` to switch the conversation and apply those file changes. [How rewind works](../how-it-works/sessions.md#message-rewind)
- **Rewind and edit earlier messages**: Select one of your messages in **Messages** and choose **Rewind before message** to rewind directly before it, or **Edit message** to load its text and attachments into the draft (the original card stays visible). When idle with an empty composer, double-tap `Esc` to select directly in the transcript: `↑`/`↓` picks a card, wheel or `Page Up`/`Page Down` scrolls, `Enter` loads the draft, and `Esc` restores the prior draft and reading position. Sending the edit opens a new branch immediately before the selected message and notes where the saved branch lives.
- **Accidental-send guard**: If `Enter` just loaded an earlier message, picked an **Input history** result, or restored a draft after switching Agents or Sessions (including `/previous`), release `Enter` before sending. On terminals that report only key presses, the composer shows **Tab then Enter to send** (press `Tab` or edit the draft before pressing `Enter`); cancelling before release also protects the prior draft.

### Keybindings and controls

| Control | Behavior |
|---|---|
| `Ctrl+C` | Exit message selection; clear the draft inside a text field; from an empty composer, exit the TUI while active server work continues. |
| `Shift+Enter` or `Ctrl+J` | Insert a newline in the draft. |
| `Esc` | Close an overlay or leave focused controls without submitting; with the composer focused, interrupt the running Turn. Closing a reply editor preserves the draft. When idle with an empty composer, double-tap `Esc` to locate a past user message. |
| `Ctrl+P` | Browse shortcuts by task and kuku help; scroll with `↑`/`↓`, `PgUp`/`PgDn`, or the wheel; `Esc` returns to the draft. |
| `/` (empty draft) or `Ctrl+P` then `/` | Search slash commands and Skills above the composer. Selecting a Skill inserts an editable `/skill:NAME` prefix. |
| `@` or `Tab` | Complete workspace-relative file paths into the draft. |
| `Alt+←` / `Alt+→` | Cycle through Agents in creation order. |
| `Enter` when paused | Resume a recoverable Session from an empty composer or the selected queue; with new text, send through the usual flow. |
| `Alt+↑` in composer | Focus pending inputs: `E` edits your message, `Delete` withdraws it. Withdrawing an Agent message or delegated task requires confirmation; other sources are read-only. |
| `Tab` in composer | When no menu or completion is active, review pending approvals or move to available controls; `Enter` triggers the focused control. |
| `Shift+Tab` | Move backward through controls. When approvals and questions are both pending, press it in the composer to [answer a question](../guides/manage-sessions.md). |
| `Ctrl+L` | Open the model picker (same as `/model`). |
| `Ctrl+T` | Cycle supported thinking levels at the next safe request boundary. The TUI remembers the main Agent's choice per connection and model (carried across restarts and `/new`); existing Sessions and subagents keep their own settings. |
| **Repair credentials** | Shown after a matching auth failure to update the failing managed local connection and explicitly restart its service (remote connections show server-side instructions). [Recovering from an auth failure](../start/configuration.md#recover-an-authentication-failure) |
| **Messages** (narrow: **Msg**) | Inspect user, assistant, and tool entries for the current Agent and choose an action (`Full output` opens retained output or full inline content; multi-output JS scripts let you pick individual actions). `Esc` returns to the previous panel and selection. |
| `Ctrl+O` | Expand or collapse tool previews, Agent cards, and individual timestamps. |
| `S` (in output viewer) | Name the selected retained output (`NAME --replace` overwrites an existing name). |
| Mouse drag | Select text and copy it to the clipboard on release. |
| Wheel, `Page Up` / `Page Down` | Scroll the transcript. |
| `Ctrl+End` | Jump back to the latest output and resume auto-follow (works while editing a draft or with pending inputs). |
| `↑` / `↓` in composer | Move within the wrapped draft; `↑` on the first row recalls sent inputs, and `↓` past the newest restores the draft and cursor. Scroll the transcript with `Page Up` or the wheel; `Ctrl+↑` / `Ctrl+↓` browse sent history; with the queue focused, plain arrow keys select queued messages. |
| `exit` or `quit` | Submitting bare lowercase `exit` or `quit` with no attachments opens **Exit kuku?** (`Enter` exits, `Esc` keeps editing). |

- **Panels and completion**: In panels, `↑`/`↓` moves, `Enter` acts, `Esc` goes back or closes, and `Tab`/`Shift+Tab` moves between choices or controls. Actions, paths, and service tiers complete with `Tab`; tool approvals switch pending requests with `Tab`/`Shift+Tab`; read-only output scrolls with arrow and page keys.
- **Mouse actions**: Click the recipient to switch Agents, or click again to close without switching; the title uses available space beside the execution status. Click **Messages** to inspect the conversation; for questions or approvals, click a choice and then the confirmation button, or use arrow keys + `Enter`. [Review a request](../how-it-works/permissions.md#approve-an-action)

### Input history

- **Search and recall**: Open **Input history** from the action menu or run `/input-history`, type to filter, and press `Enter` to load a result into the draft. Pressing `↑` on the first row of the composer recalls the latest input; with a draft open, use `Ctrl+↑`/`Ctrl+↓` to browse, and going past the newest entry or pressing `Esc` restores the draft, cursor, and attachments.
- **Storage and quota**: The TUI stores acknowledged inputs in the client data directory under `input-history/`, shared across Sessions for the same workspace and service connection. Each scope keeps up to 128 entries and 16 MiB total, evicting older entries. Text and images are reusable across Sessions; saved output references belong to their original Session. This local list is separate from the Session journal and enters a Session only when you send the draft.

### Slash commands

Type a few letters in order (case-insensitive) to filter commands, service tiers, models, Agents, Sessions, Skills, paths, Jobs, tool results, saved values, and input history. Exact matches and prefixes rank first (for example, `/uf` → `/ultrafast`, `/ih` → `/input-history`, `dsf` → `DeepSeek Flash`). Press `Tab` to complete the selected command while keeping arguments, or `Enter` to run it. `/reload` is reserved for config reload.

| Command | Aliases | Behavior |
|---|---|---|
| `/new` | `/new-session` | Open a blank draft (previous Sessions remain accessible). |
| `/resume` | `/sessions` | Browse and switch to an existing Session in the current workspace. |
| `/messages` | | Inspect or edit messages and browse conversation branches. |
| `/input-history` | | Search and recall previously sent inputs. |
| `/compact` | `/compress`, `/summarize` | Compact older context for the selected Agent when idle (supports `/compact retry` and `/compact undo`). |
| `/agents` | `/agent`, `/subagents` | Search by title, address, model, or task; switch recipients, create an Agent (with an optional title), or rename the current Agent. |
| `/previous` | | Return to the Agent last viewed in this Session. |
| `/rename` | | Edit the current Agent's conversation title (address stays the same). |
| `/sidebar` | | Show or hide the [sidebar](#sidebar). |
| `/jobs` | `/job`, `/ps` | [Browse background Jobs](#background-jobs), or review cancellation with `/jobs cancel <id>`. |
| `/language` | `/语言` | **语言 / Language**. Preview System, 简体中文, or English with `↑`/`↓`; `Enter` saves locally, `Esc` restores the prior choice. |
| `/model` | `/models` | Type to filter, `↑`/`↓` and `Enter` to switch the current Agent's model (shortcut `Ctrl+L`; main Agent choice persists across restarts and `/new`). Local actions: `Alt+A` add, `Alt+E` edit, `Alt+D` set default, `Alt+X` [review removal](../start/configuration.md#interactive-setup). |
| `/service-tier [tier]` | `/speed`, `/tier` | Choose the current Agent's service tier above the composer (main Agent remembers per connection and model; **Follow model default** clears it). Supports filtering and `Tab` completion; unknown tiers can be added with an optional short probe. |
| `/fast` | | No-argument shortcut: switch to the `fast` service tier. |
| `/ultrafast` | `/ultra`, `/ultrfast` | No-argument shortcut: switch to the `ultrafast` service tier. |
| `/thinking` | `/think`, `/effort` | Select thinking level (same as `Ctrl+T`). On the main Agent, **Use default** also clears its saved TUI preference. On a writable local route, `D` + `Enter` saves the shared model default and clears that route's TUI preference. Existing Agents' explicit settings remain unchanged. |
| `/statusline` | `/status-line` | Preview, toggle, reorder, and save status-line fields to `tui.toml`. |
| `/permissions [full\|ask\|read-only]` | `/perm`, `/permission` | Open the permission picker or apply a mode directly. |
| `/memory` | | [Review Memory](../guides/manage-memory.md), edit notes, or choose a Memory mode. |
| `/notifications` | `/notify`, `/sound` | Toggle and save terminal notification sounds. |
| `/save` | `/save-value` | Name and save pasted text or the current draft before sending. |
| `/values` | `/value`, `/saved-values` | Browse saved values to inspect or attach to the draft. |
| `/server` | `/service` | Inspect the connected service (`Ctrl+R` reconnects). |
| `/restart` | `/restart-service` | Confirm restarting the managed local service (deferred when busy). |
| `/help` | `/hotkeys` | Show keyboard shortcuts and kuku help. |
| `/quit` | `/exit`, `/q` | Exit the TUI. Enter the complete command or select the exit row explicitly (partial matches like `/qui` complete with `Tab`). Accepted work continues on the server. |

> Direct shortcuts not listed in the menu: `/rewind` (alias `/backtrack`, rewind messages) and `/tree` (alias `/jump`, jump to conversation branches).

### Sidebar

- **Layout and toggle**: On wide terminals, the sidebar defaults to roughly a quarter of the window width; drag dividers to resize. On narrow terminals, click `≡` or run `/sidebar` to open it over the conversation.
- **Switching Agents**: Click an Agent to switch recipients, or use `/agents` + `↑`/`↓` + `Enter`. Titles can repeat, so check the address. Each Agent keeps its own draft and reading position.
- **Metrics and Jobs**: Displays the selected Agent's context usage and cache hit rate, plus [effective TPS and average TTFT](#status-and-usage) when space permits. [Background Jobs](#background-jobs) belong to the whole Session.
- **Changed files list**: Covers confirmed writes, edits, and removals across this Session's loaded history (including `run_js` operations); click a change to inspect the recorded result. The list can change as older messages load.

### Background Jobs

Run `/jobs` or pick a Job from the sidebar. The preview shows the task name, status, and latest output first; press `Enter` to expand the preview for more of a long command. Your recipient and draft remain intact.

| Control | Action |
|---|---|
| `A`, `/`, `↑`/`↓` | Switch between visible Session Jobs and the current Agent, filter the current page, or select a Job. |
| `←`/`→` | Move between list pages. |
| Wheel, `PgUp`, `PgDn`, `End` | Page through bounded output; `End` follows the latest output. |
| `Enter`, `Esc` | Expand or restore the preview; `Esc` still returns directly to the conversation from the expanded view. |
| `G` | Switch explicitly to another Job's owner Agent before managing it. |
| `X` | Review cancellation (Keep running is highlighted initially; choose cancel and press `Enter` to confirm). Check the resulting status and any cleanup warnings; written files stay on disk. |
| `V` | After checking incomplete cleanup, confirm whether to resume the paused queue. |
| `R`, `D` | Refresh the list or inspect available failure details. |

### Reading the transcript

- **Tool activity**: Consecutive workspace calls share a group showing read/search counts, diagnostics, and recorded file-change previews; repeated diagnostics collapse with a count. Select the heading to review each call, or a file row to expand inline (`-` marks old lines, `+` marks new lines); **Messages** retains individual calls and full output. An expanded script shows **Input** (JS line count; select for highlighted source), **Actions** (completion counts and invoked operations), and **Output** (object output shows field count and up to 3 field names with value summaries). Select **Input** or **Output** to expand inline.
- **Tool results**: Click **Input** / **Output** under a script to expand or collapse details. Command results show the command, optional title, status, exit code, and parsed test counts; select **View output** when expanded to open saved output (including commands inside `run_js`). Select **Read saved output** to open the byte range recorded for that read; expand a file row for saved content or diff; expand a `run_js` result for completed host actions, failure reasons, and saved-output links. The compaction heading shows duration and estimated input tokens before and after summarization.
- **Delegation and queue**: **Pending inputs**, live messages, and reopened history label the source (for example, `Agent main · Message` for an ordinary message). Delegated tasks and results share a request ID, with the outcome attached to the result. Host inputs, external events, and Job feedback each have distinct labels. Click **Open agent →** on a delegation card to follow the recipient.
- **Streaming and Markdown**: Markdown renders incrementally (unclosed fences, task lists, nested quotes/lists, inline `<sup>`/`<sub>`/`<br>`, clickable HTTP/HTTPS links, and rendered `md`/`markdown` code fences). If opening in the browser fails, kuku shows the link — click **Copy link** or press `Enter` to copy; Ctrl-click opens the options without launching the browser. Interrupting a stream keeps a bounded preview in that Turn.
- **Thinking**: While the model reasons, an excerpt shows the start of the published text above the reply. Click **View thinking** (or choose **Thinking** in **Messages**) to open a scrollable 5-line inline reader; pre-tool reasoning is in **Messages**.
- **Navigation and stats**: While reading history, click just below the Session title to jump to the start of the first visible Turn, and keep clicking to step back one Turn at a time. The Turn area above the composer works the same way toward newer Turn endings. Jumps follow on-screen order (including late replies); returning to the composer cancels an in-flight jump. Click **Jump to latest** to resume auto-follow. Each reply ends with elapsed time, tokens, cache hit rate, and tool count.

### Status and usage

- **Status line and pending settings**: The default bottom status line displays the active model, thinking level, and service tier (for example, `gpt-6.2-sol xhigh ultrafast`), connection notices, and usage metrics. Pending settings appear under **Next model request**. For the default field order, interactive `/statusline` setup, and `KUKU_TUI_STATUSLINE` override syntax, see [Terminal preferences](config.md#terminal-preferences).
- **Cache-miss notice**: If the next message uses a different model route or effective service tier than the Agent's last request, the composer shows the change and warns that the cached prefix may miss. Press `Enter` again to send with the original send timing, or `Esc` to dismiss and keep the draft.
- **Composer state**: Shows the recipient by title or address when switching Agents, delivery status (`Draft`, `Awaiting receipt`, `Input queued`, `Input accepted`), current Turn elapsed time, and execution state:
  - `Waiting for model`, `Thinking`, `Streaming reply`, `Writing tool arguments`, `Running tools`
  - `Waiting for reviewer` (waiting for a delegated result from `reviewer`), `Waiting for answer`, `Waiting for approval`, `Failed` (execution error)
  - `Offline` (connection lost), `Updates unavailable` (live stream failed), with `Last seen` showing the last observed state

| Metric | Meaning |
|---|---|
| `Context` | Most recent reported input token count for the current context; shows a percentage when that request's input limit is known. Stays visible while the next request runs; the wide default layout shows both current count and limit. |
| `in`, `out` | Cumulative input (including cache) and output tokens across the Agent's requests. `≥` indicates only some requests reported usage. |
| `Cache hit …%` | Cumulative cache-read tokens divided by cumulative input tokens across requests reporting both. `0%` is a measured zero; `—` means no positive measured input yet. |
| `TPS` | Effective output speed: total reported output tokens divided by total request time across the same completed requests (includes wait for first token, network time, and reasoning tokens counted as output by the provider). |
| `TTFT` | Average wait from dispatch to the first nonempty reply, reasoning text, tool name, or arguments received by kuku. Busy signals alone do not count; requests without observable output contribute no sample. |
| Request cost | Total Session request cost in USD. `~` marks an estimate-inclusive total; `≥` marks a lower bound. |

Both timings count only the selected Agent's successful model attempts, excluding local queueing, retry delays, tool execution, and compaction. Because providers may buffer output, these are client-observed figures. TTFT shows **Pending** before the first result and **Not recorded** when history lacks first-output timing; once a sample exists, the average counts only measured requests and survives reopening the Session.

## `kuku run`

```text
kuku run [OPTIONS] <PROMPT...>
kuku run [OPTIONS] --prompt-file <PATH|->
```

| Option | Meaning |
|---|---|
| `--prompt-file <PATH\|->` | Read the full UTF-8 prompt from a file, or from stdin with `-`. Provide exactly one prompt source. |
| `-s`, `--session <id>` | Continue an existing Session. |
| `-c`, `--continue` | Continue the most recent Session. |
| `--agent <address>` | Target Agent (defaults to `main`). |
| `--preset <name>` | Create the Agent from a preset in a new Session. |
| `--connection <name>` and `--model <id>` | Select a configured pair by exact ID; pass both together. |
| `--reasoning-effort <value>` | Override native reasoning effort for the selected model. |
| `--service-tier <value>` | Override the provider's native service tier. |
| `--max-output-tokens <n>` | Cap output tokens per model request. |
| `--command-id <id>` | Stable submission ID for exact idempotent retries. |
| `--json` | Write one final JSON result to stdout. |
| `--stream-json` | Write live events and a final result to stdout as JSON Lines. |
| `--raw` / `--verbose` | Select plain text or detailed human-readable output. |
| `--show-thinking` | Include reported thinking while observing. |
| `--prompts-dir <path>` | Override bundled Prompt assets. |
| `--no-agents` / `--no-skills` | Disable delegation tools, or disable Skill tools and loading. |

- **Defaults and input**: The CLI enables [Agent Memory writes](../how-it-works/memory.md) for `main` by default. File and stdin prompts pass as plain text (preserving newlines); use positional arguments for explicit [Skill invocation](../guides/use-skills.md#use-skills-during-a-run).
- **`--stream-json` correlation**: Match `tool_call` and `tool_result` by `conversation` and `tool_call_id` within a Turn. Result `output` carries the [journal's `model_content`](tools.md#reading-a-tool-result) when available; tool-specific details are in `structured`.
- **Final JSON shape**: Contains `type: "session"`, `status`, `event`, plus `session_id` and `agent` when available. Completed runs include `response`; failed runs include `error`; available route and usage appear in `connection`, `model`, and `usage`. Read request IDs from `questions[]` and `permission` (completed results may still include optional questions). Diagnostics go to stderr; argument errors may exit before producing a Session result.
- **Turn isolation and delegation**: The receipt identifies this submission; once admitted, streamed output and the final result stay bound to that Turn even if another client starts a later Turn. While [delegated work](../how-it-works/sessions.md#delegated-work) is pending, progress replies do not end the run. If a delegated task needs input, the CLI exits with code `3`; pass `questions[i].agent` or `permission.conversation` as `--agent` to `kuku reply`, and the original Agent resumes when the result arrives. Withdrawing or replacing a queued input ends the run with `status: "cancelled"` and `input_status: "withdrawn"`.
- **Idempotent retry**: Retrying a committed `--command-id` returns the original `receipt`, `replayed: true`, and current `input_status` when known. Check current state with `kuku show <SESSION_ID> --json`.

| Exit code | Result status | Meaning |
|---|---|---|
| `0` | `completed` | Run completed. |
| `0` | `acknowledged` | Submission already has a durable receipt. |
| `3` | `waiting` | Agent is waiting for an answer or approval. |
| `1` | `failed` | Run failed. |
| `130` | `cancelled` | Run was cancelled. |
| `2` | | Invalid command-line arguments. |

[Run a task](../guides/run-a-task.md)

## `kuku reply`

```text
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --allow
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --deny
kuku reply <SESSION_ID> <REQUEST_ID> [--agent <address>] [--command-id <id>] --answer "<text>"
```

- Answers a durable permission request or question and observes continuation; pass `--agent <address>` for Agents other than `main`.
- A new `--allow` / `--deny` reply emits a `permission_decision` JSON line containing `request_id`, `conversation`, `tool`, `decision`, and `source: "host"`.
- The result identifies the Turn that admitted the answer or resumed the permission request; replying to a detached script permission reports its Job. `Ctrl+C` targets that continuation.
- Retrying with the same `--command-id <id>` returns the original receipt and attaches the current Agent snapshot in `state`.

## `kuku show`

```text
kuku show <SESSION_ID> [--agent <name>] [--json]
```

Prints the last saved output of the selected Agent (default `main`); `--json` prints the Agent snapshot.

## `kuku events`

```text
kuku events <SESSION_ID> [--agent <name>] [--kind <kind>] [--search <query>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json] [-v | --verbose]
kuku events --file <EVENTS_JSONL> [--agent <name>] [--kind <kind>] [--search <query>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json] [-v | --verbose]
```

Prints durable Session events. `--agent` includes approval requests and decisions for that Agent's Turns (even when the original request falls on another page). `--search <query>` performs a case-insensitive search across event content; `-v` / `--verbose` shows additional event metadata; `--limit <n>` defaults to `40` (valid range `1..=256`, mutually exclusive with `--all`). `--json` writes one record per line to `stdout` and pagination parameters to `stderr`. `--file` inspects a local journal offline (transparently reading sealed history and open tails). [Session events](events.md)

## `kuku list`

```text
kuku list [-a | --all] [-v | --verbose] [--json]
kuku list <SESSION_ID> [--json]
```

Lists Sessions in the current workspace, or all workspaces with `--all`. `-v` / `--verbose` adds modified timestamps to the Session table (mutually exclusive with `<SESSION_ID>` and `--json`). Pass a Session ID to list its Agents; `--json` returns [Agent summaries](server-api.md#snapshot-history-and-observation) with titles, model IDs, and task excerpts.

## `kuku pending`

```text
kuku pending [list]
kuku pending resend <COMMAND_ID> [--session <id>]
kuku pending discard <COMMAND_ID> [--session <id>]
```

Reconciles submissions whose HTTP receipt was lost due to a timeout or disconnect. Omitting the subcommand runs `list` to check receipts; if still unconfirmed, `resend` retries the original intent and `discard` removes the local pending record.

## `kuku delete`

```text
kuku delete <SESSION_ID>
```

Deletes a Session after closing it if needed. Active executions, cleanup, and Jobs block deletion.

## `kuku config`

```text
kuku config [show] [--json]
kuku config models [--discover --connection NAME]
kuku config validate
kuku config test --connection NAME --model ID [--check text|image|tools] [--reasoning-effort LEVEL]
kuku config set <KEY> <VALUE>
kuku config set --patch <TOML>
```

Omitting the subcommand defaults to `show`. Local config files resolve in this order:

1. Path passed with `--config PATH`.
2. Config path used by the running managed service for this data directory.
3. `config.toml` in the data directory.

- **Output format**: `show` writes redacted TOML to stdout and the path to stderr (`--json` puts the TOML in the result's `config` field). Other commands output JSON by default with `path`, `status`, `diagnostics` (including relevant field names), and `service.state` (`valid` on validation success, `updated` on write success).
- **`validate`**: Checks the local file and model settings offline without sending provider requests. `service.state` is one of `loaded`, `pending_reload`, `different_path`, `stopped`, or `unknown`. Works while the service is stopped; repeat to confirm the loaded version. [Configuration guide](../start/configuration.md)
- **`models`**: Lists configured connection/model pairs (each with `selection` or `error`). With `--discover --connection NAME`, queries that connection's model-list endpoint and returns exact IDs in `models[].id`.
- **`test`**: Runs the same synthetic probes as interactive setup against one exact registered connection and model (may incur provider charges):
  - `--check text` (default) or `--check image` sends 1 model request; `--check tools` sends up to 2 (requests a synthetic tool call, then sends the tool result if returned).
  - `status: "tested"` means only that the probe returned evidence, not that the capability passed; inspect `evidence.text_returned`, `evidence.image_match`, or `evidence.tool_round_trip`.
  - Text tests use the configured reasoning setting unless overridden with `--reasoning-effort LEVEL`; probes use their own output budget instead of the Agent limit.
  - Test a draft without writing config or starting the service via `kuku --config ./draft.toml config test --connection NAME --model ID`.
- **Managed CLI version check**: When the managed service exposes config commands to Agents, it includes the executable's absolute path and required CLI build version; older or mismatched CLI builds reject the invocation before dispatch (checks the reported version only, not binary integrity). If unavailable or not advertised, use a verified CLI on the service host rather than guessing from `PATH`.
- **`set` and `--patch`**: `set KEY VALUE` updates one scalar; quote paths containing quoted model IDs, for example `kuku config set 'model.work."your-model-id".max_output_tokens' 8192`. Use `--patch` for complete edits or to create a missing file, passing TOML as a single argument.
- **`delete` and merge rules**: An optional top-level `delete` array removes TOML dotted paths before merging the patch (for example, removing an old model registration while switching defaults). Deleting a connection with `provider.NAME` requires removing or replacing dependent model registrations in the same patch. Patches merge nested tables and replace `default_model` as a whole. The full result is validated before publishing; invalid patches or write conflicts exit nonzero with diagnostics. [Minimal config](config.md#minimal-config) · [Set up from a shell](../guides/run-a-task.md#set-up-from-a-shell)

```toml
delete = ['model.work."your-model-id"']
default_model = { connection = "work", model = "another-model-id" }
```

## `kuku context`

```bash
kuku context show -s|--session SESSION [--agent reviewer] [--json]
kuku context set -s|--session SESSION --limit 384k [--command-id ID]
kuku context set -s|--session SESSION --agent reviewer --limit 512k [--command-id ID]
kuku context set -s|--session SESSION --agent reviewer --limit auto [--command-id ID]
```

- `show`: Reports the requested limit, known route capacity, and effective input limit for the next new request; omitting `--agent` inspects the main or first Agent.
- `set`: Omitting `--agent` updates the Session default for all Agents without an override (including existing subagents); `auto` resets the selected setting. `--limit` accepts a positive integer or a `k`/`K` suffix (decimal `1000`); `--command-id <id>` enables safe idempotent retries. Changes apply at the next new request, still capped by the current route capacity. [Configuration and compaction](config.md#handoff)
- Raise the limit when a task needs more material on screen together, noting larger requests take longer and use more quota; ordinary tasks can rely on automatic compaction.

## `kuku prompts`

```text
kuku prompts [show [NAME]]
kuku prompts export <dir>
```

Inspects or exports built-in Prompt assets; omitting the subcommand or `NAME` prints all assets. Valid `NAME` values: `system`, `project-policy` (alias `project-context`), `tool-guidance`, `runtime-context`.

## `kuku agents` and `kuku skills`

```text
kuku agents [list]
kuku agents show <name>
kuku skills [list]
kuku skills show <name>
```

Omitting the subcommand defaults to `list`. Local resources can be listed and inspected before configuring a model. Both commands follow the selected workspace, data directory, and [discovery settings](config.md#discovery); use `show` to see which file won a name conflict.

- `agents list` shows the tool count for each [preset](agent-format.md); `agents show` lists exact tool names and instructions.
- `skills list` includes [packaged Skills](package-format.md) when package discovery is enabled; `skills show` prints the selected Skill's source and instructions.
- Both `show` commands include metadata when present.

## `kuku server`

```text
kuku server [--listen <addr:port>] [--password <secret>] [--max-concurrent-runs <n>]
kuku server status
kuku server restart [--config PATH]
```

- `kuku server`: Requires `--password` or `KUKU_SERVER_PASSWORD`. `--listen` defaults to `127.0.0.1:17777`; `--max-concurrent-runs` defaults to `16`.
- `kuku server status`: Returns service status as JSON (`{"state":"stopped"}` when the local service is not running).
- `kuku server restart`: Exits `1` with `state: "deferred"` when busy; exits `0` with `state: "restarted"` on success.

[Run the server](../guides/run-the-server.md) · [Server API](server-api.md)
