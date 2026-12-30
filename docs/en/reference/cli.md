# CLI

## Entry modes

- `kuku` opens the full-screen terminal interface (TUI).
- `kuku acp` lets an editor launch kuku over stdio.
- `kuku run ...` runs a non-interactive task for scripts or headless terminals.

The TUI and `kuku run` talk to a kuku service. Local clients share one managed service per data directory. [Run the server](../guides/run-the-server.md)

Run `kuku` to set up a first connection and model interactively. For headless setup, use [`kuku config set --patch`](#kuku-config). [Configuration guide](../start/configuration.md)

## Connection and workspace options

| Option | Meaning |
|---|---|
| `-w`, `--workspace <path>` | Workspace for file and command tools. Defaults to the resolved current directory locally; required as an absolute server-side path for remote Sessions. |
| `--data-dir <path>` | Data directory for the local service (defaults to `$KUKU_HOME` or `~/.kuku`). With `--remote`, selects the client's local storage directory. |
| `--config <path>` | Local config file path. Remote configs are managed on the server host. |
| `--remote <url>` | Connect explicitly to a remote server URL. |
| `--token <token>` | Bearer token for `--remote` (or set `KUKU_TOKEN`). |

For `kuku run`, place all options before the prompt — remaining words are treated as the prompt.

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
| `kuku context ...` | Inspect or change a Session or Agent input limit |
| `kuku auth ...` | Sign in to and manage model subscriptions on the service host |
| `kuku prompts ...` | Inspect or export Prompt assets |
| `kuku agents ...` | List or inspect Agent presets |
| `kuku skills ...` | List or inspect Skills |
| `kuku acp [--read-only] [--allow-mcp]` | [Serve an ACP v1 client](acp.md) over local stdio |
| `kuku server ...` | Run an explicit HTTP server |
| `kuku server status` | Inspect service identity and activity |
| `kuku server restart` | Restart the managed local service when idle |

## `kuku auth`

| Command | Purpose |
|---|---|
| `kuku auth login chatgpt [name]` | Add an account or reauthorize a saved account |
| `kuku auth list` | Show account names, masked emails, and sign-in status |
| `kuku auth models chatgpt <name>` | List the account's available models |
| `kuku auth proxy chatgpt <name> (--proxy URL \| --proxy-from-env \| --no-proxy)` | Change the saved account's network mode |
| `kuku auth logout chatgpt <name>` | Clear that account's tokens and attempt remote revocation |

`login` needs an interactive terminal. While waiting for authorization, it accepts a callback on a temporary `127.0.0.1` port. If the browser runs elsewhere or the port is unavailable, paste the full callback URL into the terminal and press Enter. [Headless sign-in](../start/configuration.md#sign-in-to-a-subscription-on-a-headless-host)

Without a network flag, `login` uses the saved account setting or follows the environment for a new account. For proxy authentication, pass `--proxy-user` and either `--proxy-password-env` or `--proxy-password-file`. The password is read from the referenced source.

## Terminal interface

Developer builds with `ui-lab` support `kuku lab --record FILE` to open the real TUI and capture observed Session data in a new private file. Use `kuku lab --replay FILE` for offline playback. For an ordinary live Session, open `kuku` and use `/resume`. See [TUI recording and replay](../contributing/testing-advanced.md#tui-recording-and-replay).

### Sending, editing, and stopping

| Action | How |
|---|---|
| Send immediately | Press `Enter`. If the Agent is running, it may pick up the message during the current Turn. |
| Queue for the next Turn | Press `Alt+Enter` to place the message in **Pending inputs**. |
| Edit your queued message | Click the message or press `Alt+↑` from the composer, then press `E`. Use `Delete` to remove the selected message. |
| Interrupt the current Turn | Press `Esc` while the Agent is running. Output already shown stays visible; after successful cleanup, already queued inputs proceed in order. The unsent draft is not submitted. Use the explicit Stop control to pause the queue. |

Each queued Job shows one line until selected. Ready messages for the same Agent and delivery time can share one model request. Each message stays separate in the queue so you can still select it.

Use your terminal’s usual paste shortcut in the composer. When the terminal forwards `Ctrl+V` or `Ctrl+Shift+V` as a key, kuku reads the local clipboard. An empty bracketed paste event also triggers a local image lookup. For terminals that handle the shortcut and forward only nonempty text, `Ctrl+Alt+V` can trigger the clipboard lookup directly. A pasted image appears as a highlighted `[Image #1]` in the draft. The cursor moves across the marker in one step. Press Backspace or Delete next to it to remove the whole attachment. Text paste continues to use the terminal's usual shortcut. A paste containing a single readable PNG or JPEG file path attaches that image too. On WSL, kuku resolves Windows drive paths through the mounted drive. An attachment hint above the composer shows the image count and whether PNG preserves transparency.

Press `Enter` to review the image quality above the draft. **Compressed** is selected initially and sends after three seconds without input. Compressed images use JPEG with quality 85, or PNG when there are transparent pixels. Choose **Original** with `Tab`, the arrow keys, or a click to preserve the source dimensions and pixels. Interacting with the picker cancels the countdown. Press `Enter` to send your selection or `Esc` to keep editing. Each submitted image must fit 1 MiB, with up to four images per message.

An image stays in the draft until you send it. When the selected model cannot accept images, kuku keeps the draft so you can switch models or remove the attachments.

### Editing messages and switching branches

Open **Messages → Conversation branches** to choose a finished Turn or saved branch. Active Turns and saved branches appear in chronological order with the latest Turn selected; scroll up to load older Turns.

Highlight a finished Turn and press `Enter` to switch to the end of that Turn, including its reply and tool results. The switch pauses the current execution if needed and keeps the draft and queued inputs. Select a **Saved** entry to return to an earlier branch.

Workspace files stay unchanged by default. When rewinding to an earlier Turn on the current branch, press `Space` in the list to preview restorable files and line diffs. Press `Enter` to switch the conversation and apply those file changes. [How rewind works](../how-it-works/sessions.md#message-rewind)

Open **Messages** and select one of your messages. Choose **Rewind before message** to move directly to the conversation before it. Choose **Edit message** to load its text and attachments into the draft. The selected card stays in view. To select directly in the transcript, double tap `Esc` from an idle, empty composer. Use Up and Down to select a card, the wheel or Page Up / Page Down to scroll, and `Enter` to load the draft. `Esc` restores the prior draft and reading position. Sending the edit starts a branch immediately before the selected message and shows where to find the saved branch.

Release `Enter` before sending if it just loaded a past message, selected a result from **Input history**, or restored a draft when you switched Agents or Sessions (including `/previous`). On a terminal that only reports key presses, the draft shows **Tab then Enter to send**. Press `Tab` or edit the draft, then press `Enter`. The same hint protects the prior draft if you cancel before releasing `Enter`.

### Keybindings and controls

| Control | Behavior |
|---|---|
| `Ctrl+C` | Back out of message selection. In a text field, clear the current draft. From an empty composer, exit the TUI while active server work continues. |
| `Shift+Enter` or `Ctrl+J` | Insert a newline in the draft. |
| `Esc` | Close an overlay or leave focused controls without submitting; with the composer focused, interrupt the running Turn. Closing a reply editor preserves the reply draft. When idle with an empty composer, press `Esc` twice to locate a past user message. |
| `Ctrl+P` | Browse shortcuts by task and find help about kuku. Scroll with ↑↓, PgUp/PgDn or the wheel. Esc returns to the draft. |
| `/` (on empty draft) or `Ctrl+P` then `/` | Search slash commands and Skills above the composer. Picking a Skill inserts an editable `/skill:NAME` prefix. |
| `@` or `Tab` | Complete workspace-relative file paths into the draft. |
| `Alt+←` / `Alt+→` | Cycle through Agents in creation order. |
| `Enter` when paused | Continue a recoverable Session from an empty composer or the selected queue. With new text, submit it through the usual send flow. |
| `Alt+↑` in composer | Focus pending inputs. Use `E` to edit your message or `Delete` to withdraw it. Withdrawing an Agent message or delegated task requires confirmation. Other sources are read-only. |
| `Tab` from the composer | When no menu or completion is active, review pending approvals or move to the available controls. Use `Enter` to activate a focused control. |
| `Shift+Tab` | Move back through controls. When approvals and questions are both pending, press it from the composer to [answer a question](../guides/manage-sessions.md). |
| `Ctrl+T` | Cycle supported thinking levels at the next safe request boundary. The TUI remembers the main Agent’s choice per connection and model for restarts and `/new`. Existing Sessions and subagents retain their own settings. |
| **Repair credentials** | Shown after a matching auth failure to update the failing managed local connection and explicitly restart its service (remote connections show server-side instructions). [Recovering from an auth failure](../start/configuration.md#recover-an-authentication-failure) |
| **Messages** (narrow: **Msg**) | Inspect user, assistant, and tool entries in the current Agent's transcript. Pick an entry, then choose an action (`Full output` opens retained output or full inline content; multi-output JS scripts let you pick individual actions). `Esc` takes you back to the previous panel and selection. |
| `Ctrl+O` | Expand or collapse tool previews, Agent cards and individual timestamps. |
| `S` (in output viewer) | Name the selected retained output (`NAME --replace` overwrites an existing name). |
| Mouse drag | Highlight text and copy to clipboard on release. |
| Wheel, `Page Up` / `Page Down` | Scroll the transcript. |
| `Ctrl+End` | Jump back to the latest output and resume auto-follow, including while editing a draft with pending inputs. |
| `↑` / `↓` in composer | Move within the wrapped draft. Up at the first row recalls a sent input. Down past the latest recalled input restores the current draft and cursor. Scroll the transcript with Page Up or the wheel. `Ctrl+↑` / `Ctrl+↓` browse sent prompt history. With the queue focused, plain arrow keys select a queued message. |
| `exit` or `quit` | Submitting a bare lowercase `exit` or `quit` with no attachments opens **Exit kuku?** (`Enter` to exit, `Esc` to keep editing). |

In panels, `↑` / `↓` move through choices, `Enter` applies the focused action, and `Esc` goes back or closes the panel. `Tab` / `Shift+Tab` move between choices or controls. Actions, paths, and service-tier completion use `Tab` to complete text. In tool approvals, `Tab` / `Shift+Tab` switch between pending requests. Read-only output uses the arrow and page keys to scroll.

Click the recipient to pick an Agent. Click it again to close the list without switching. The title uses the available space beside the execution status. Click **Messages** to inspect the conversation. For a question or approval, click a choice and then the confirmation button, or use the arrow keys and `Enter`. [Review a request](../how-it-works/permissions.md#review-a-request)

### Input history

Open **Input history** from the action menu or run `/input-history`. Type to search sent inputs, then press `Enter` to load a result as a draft. Up at the first row of the composer recalls the latest input. Use `Ctrl+↑` and `Ctrl+↓` to browse with a draft open. Going past the newest input or pressing `Esc` restores that draft, including its cursor and attachments.

The TUI stores acknowledged inputs in the local client data directory in `input-history/`, shared across Sessions in the same workspace and service connection. It keeps up to 128 entries within 16 MiB per scope and evicts older entries. Text and image data can be reused across Sessions. Saved output references belong to their original Session. This local list is separate from the Session journal and only changes a Session when you send the draft.

### Slash commands

Type a few letters in order, in either case. The same search works for commands, service tiers, models, Agents, Sessions, Skills, paths, Jobs, tool results, saved values and input history. Exact matches and prefixes rank first. For example, `/uf` finds `/ultrafast`, `/ih` finds `/input-history`, and `dsf` finds `DeepSeek Flash`. Press `Tab` to complete the selected command and keep its arguments, or `Enter` to run it. `/reload` is reserved for config reload.

| Command | Aliases | Behavior |
|---|---|---|
| `/new` | `/new-session` | Open a fresh draft (previous Sessions remain accessible). |
| `/resume` | `/sessions` | Browse and switch to an existing Session in this workspace. |
| `/messages` | | Inspect or edit a message and browse conversation branches. |
| `/input-history` | | Search and recall previously sent inputs. |
| `/compact` | `/compress`, `/summarize` | Compact older context for the selected Agent once idle (also `/compact retry` and `/compact undo`). |
| `/agents` | `/agent`, `/subagents` | Search by title, address, model or task. Switch recipients, create an Agent with an optional title or rename the current one. |
| `/previous` | | Return to the Agent you last viewed in this Session. |
| `/rename` | | Edit the current Agent's conversation title. The address stays the same. |
| `/sidebar` | | Show or hide the [sidebar](#sidebar). |
| `/jobs` | `/job`, `/ps` | [Browse background Jobs](#background-jobs) or review cancellation with `/jobs cancel <id>`. |
| `/language` | | **语言 / Language**. Preview System, 简体中文 or English with ↑/↓. Enter saves locally and Esc restores the previous choice. |
| `/model` | `/models` | Type to filter. Use ↑/↓ and Enter to switch the current Agent. The main Agent’s selection carries over to restarts and `/new`. Local actions include `Alt+A` add, `Alt+E` edit, `Alt+D` set default and `Alt+X` [review removal](../start/configuration.md#interactive-setup). |
| `/service-tier [tier]` | `/speed`, `/tier`, `/fast`, `/ultra`, `/ultrafast`, `/ultrfast` | Choose the selected Agent's service tier above the conversation input. The shortcuts choose `fast` or `ultrafast`. The main Agent remembers the tier per connection and model. Select **Follow model default** to clear it. Type to filter the available tiers and press Tab to complete the selection. An unknown tier can be added with an optional short probe. |
| `/thinking` | `/think`, `/effort` | Select a level as with `Ctrl+T`. On the main Agent, **Use default** also clears its saved TUI preference. On a writable local route, `D` + `Enter` saves the shared model default and clears that route’s TUI preference. Explicit settings in existing Agents stay in effect. |
| `/statusline` | `/status-line` | Preview, toggle, reorder, and save status-line fields to `tui.toml`. |
| `/permissions [full\|ask\|read-only]` | `/perm`, `/permission` | Open the permission picker or apply a mode. |
| `/memory` | | [Review Memory](../guides/manage-memory.md), change notes or choose a Memory mode. |
| `/notifications` | `/notify`, `/sound` | Toggle and save terminal sounds. |
| `/save` | `/save-value` | Name pasted text or the current draft before sending. |
| `/values` | `/value`, `/saved-values` | Browse saved values to read or attach to the draft. |
| `/server` | `/service` | Inspect the connected service (`Ctrl+R` reconnects). |
| `/restart` | `/restart-service` | Confirm restarting the managed local service (deferred while busy). |
| `/help` | `/hotkeys` | Show keyboard shortcuts and how to ask about kuku. |
| `/quit` | `/exit`, `/q` | Exit the TUI. Type a complete command or explicitly select the exit row. A partial match such as `/qui` can be completed with Tab. Accepted work continues on the server. |

### Sidebar

On wide terminals the sidebar starts at about a quarter of the window width. Drag the dividers to resize the panes. On narrow terminals, click `≡` or use `/sidebar` to open it over the conversation.

Click an Agent to switch recipients, or use `/agents` with ↑/↓ and `Enter`. Titles can repeat, so check the address. Each Agent keeps its own draft and reading position.

The sidebar shows the selected Agent’s context use and cache hit percentage. With enough space it also shows [effective TPS and average TTFT](#status-and-usage). [Background Jobs](#background-jobs) belong to the Session.

The file list covers confirmed writes, edits and removals in the loaded history of this Session's Agents, including operations inside `run_js`. Click a change to inspect the recorded result. The list can change as you load older messages.

### Background Jobs

Open `/jobs` or select a Job in the sidebar. The preview puts the task name, status and latest output first. Press `Enter` to expand the preview and see more of a long command. Your recipient and draft stay in place.

| Control | Action |
|---|---|
| `A`, `/`, ↑/↓ | Switch between visible Jobs in this Session and the current Agent, filter the current page, or select a Job. |
| ←/→ | Move between list pages. |
| Wheel, `PgUp`, `PgDn`, `End` | Read bounded output pages. End follows the latest output. |
| `Enter`, `Esc` | Expand or restore the preview. Esc returns to chat even from the expanded view. |
| `G` | Switch explicitly to another Job's owner before managing it. |
| `X` | Review cancellation. Keep running is selected initially. Select cancel and press Enter. Check the resulting status and any warning about cleanup. Written files remain on disk. |
| `V` | After checking incomplete cleanup, review whether to resume the paused queue. |
| `R`, `D` | Refresh or inspect available failure details. |

### Reading the transcript

- **Tool activity**: Consecutive workspace calls share a group. Its summary shows read and search counts, diagnostics, and each recorded file change with a short preview when available. Repeated diagnostics show once with a count. Select the heading to review each call or select a file to expand its preview in place. A minus marks a line in the old file and a plus marks a line in the new file. The header’s **Messages** view retains individual calls and full output. An open script shows **Input**, **Actions**, and **Output**. Input shows the JavaScript line count. Select it to read the highlighted source. Actions shows completion counts and the operations the script invoked. An object output shows its field count and up to three field names with their value summaries. Select **Input** or **Output** to expand the corresponding content in place.
- **Tool results**: Click **Input** or **Output** under a script to expand or collapse its details. Command results show the command, optional title, status, exit code, and parsed test counts. Use **View output** under an expanded command to open its saved output, including commands run inside `run_js`. Select **Read saved output** to open the byte range recorded for that read. An expanded file row shows the saved content or diff. Expanded `run_js` results show completed host actions, a failure reason when available, and links to saved output. The compaction heading shows the recorded duration and estimated input tokens before and after summarization.
- **Delegation & inbox** — **Pending inputs**, live messages and reopened history identify the source. For example, `Agent main · Message` marks an ordinary message. A task and its result show the same request ID, and the result includes the outcome. Host inputs, external events and Job feedback have their own labels. Use **Open agent →** on the delegation card to follow the recipient.
- **Streaming & Markdown**: Markdown renders incrementally (including unclosed fences, task lists, nested quotes/lists, inline `<sup>`/`<sub>`/`<br>`, clickable HTTP/HTTPS links, and rendered `md`/`markdown` code fences). If the browser fails to open, kuku displays the link. Click **Copy link** or press Enter to copy it. Ctrl-click a link to see the same options without launching a browser. Interrupting a stream preserves a bounded preview in that Turn.
- **Thinking**: While the model reasons, a short excerpt shows the beginning of the published text above the reply. Click **View thinking** (or choose **Thinking** in **Messages**) to open a scrollable 5-line inline reader; pre-tool reasoning is available via **Messages**.
- **Navigation & Turn stats**. While reading history, click just below the Session title to reach the start of the first visible Turn. Keep clicking there to step back one Turn at a time. The Turn area above the input works the same way toward newer Turn endings. Jumps follow the order on screen, including late replies. Returning to the composer cancels a jump that is still loading. Click **Jump to latest** to resume following. Each reply ends with elapsed time, tokens, cache hit rate and tool count.

### Status and usage

The default bottom status bar shows the active model, resolved thinking level, and configured service tier, for example `gpt-6.2-sol xhigh ultrafast`, connection notices, Agent, workspace, context usage, cache hit rate, effective TPS, total input and output tokens, and request cost. Pending settings show under **Next model request**.

If the next message would use a different model route or effective service tier from this Agent’s last request, the composer shows the change and warns that the cached prefix may miss. Press Enter again to send using the original send timing. Esc closes the notice and keeps the draft.

The composer shows the recipient by title or address when switching between Agents. It also shows delivery status (`Draft`, `Awaiting receipt`, `Input queued`, `Input accepted`), elapsed Turn time and the Agent's execution state.

- `Waiting for model`, `Thinking`, `Streaming reply`, `Writing tool arguments`, `Running tools`
- `Waiting for reviewer` (a delegated result from `reviewer`), `Waiting for answer`, `Waiting for approval`, `Failed` (execution error)
- `Offline` (connection lost), `Updates unavailable` (live stream failed), with `Last seen` showing the last observed state

Customize fields interactively with `/statusline` (writes `tui.toml`) or per-launch with `KUKU_TUI_STATUSLINE`. [Terminal preferences](config.md#terminal-preferences)

| Metric | Meaning |
|---|---|
| `Context` | The most recent reported input token count in the current context. The percentage uses that request’s input limit when known. The reading stays visible while the next request runs. The wide default layout shows both counts. |
| `in`, `out` | Cumulative input (including cache) and output tokens across the Agent's requests. `≥` means only some requests reported usage. |
| `Cache hit …%` | Cumulative cache-read tokens divided by cumulative input tokens across requests reporting both. `0%` is measured zero; `—` means no positive measured input yet. |
| `TPS` | Effective output speed. Divide total reported output tokens by total request time for the same completed requests. This includes the wait for the first token, network time and any reasoning tokens the provider counts. |
| `TTFT` | Average wait from dispatch to the first nonempty reply, reasoning text or tool name or arguments received by kuku. A busy signal alone does not count. Requests without observable output contribute no sample. |
| Request cost | Session request cost in USD. `~` marks a total that includes estimates. `≥` marks a lower bound. |

Both timings use the selected Agent’s successful model attempts. They exclude local queueing, retry delays, tool execution and compaction. The provider may buffer output, so these are client observations. TTFT shows **Pending** before the first result and **Not recorded** when the history has no first-output timing. Once a sample is available, the average uses only measured requests and survives reopening the Session.

## `kuku run`

```text
kuku run [OPTIONS] <PROMPT...>
kuku run [OPTIONS] --prompt-file <PATH|->
```

| Option | Meaning |
|---|---|
| `--prompt-file <PATH\|->` | Read the entire UTF-8 prompt from a file or from stdin with `-`. Supply one prompt source. |
| `-s`, `--session <id>` | Continue an existing Session |
| `-c`, `--continue` | Continue the most recent Session |
| `--agent <address>` | Target a specific Agent (defaults to `main`) |
| `--preset <name>` | Create the Agent from a preset in a new Session |
| `--connection <name>` and `--model <id>` | Select a configured pair by exact ID. Pass both options together. |
| `--reasoning-effort <value>` | Override native reasoning for the selected model |
| `--service-tier <value>` | Override the provider's native service option |
| `--max-output-tokens <n>` | Cap output tokens per model request |
| `--command-id <id>` | Give a submission a stable identity for an exact retry |
| `--json` | Write one final JSON result to stdout |
| `--stream-json` | Write live events and a final result to stdout as JSON Lines |
| `--raw` / `--verbose` | Select plain text or detailed human-readable output |
| `--show-thinking` | Include reported thinking while observing |
| `--prompts-dir <path>` | Override bundled Prompt assets |
| `--no-agents` / `--no-skills` | Disable delegation tools or Skill tools and loading |

The CLI enables [Agent Memory writes](../how-it-works/memory.md) for `main` by default. File and stdin prompts are passed as text, including newlines. Use a positional prompt for explicit [Skill invocation](../guides/use-skills.md#use-skills-during-a-run).

With `--stream-json`, match `tool_call` and `tool_result` lines by `conversation` and `tool_call_id` within a Turn. The result's `output` carries the [journal's `model_content`](tools.md#reading-a-tool-result) when available. Tool-specific details appear in `structured`.

The final JSON object has `type: "session"`, a `status` and `event` describing the outcome, and the `session_id` and `agent` when available. A completed run includes its final `response`, a failed run includes its `error`, and available route and usage information appears in `connection`, `model`, and `usage`. Read `questions[]` and `permission` for request IDs. A completed result can still include optional questions. Diagnostics go to stderr. Argument errors can exit before there is a Session result.

The receipt identifies the submitted input. Once the Agent admits it, streamed output and the final result belong to that Turn, even if another client starts a later Turn. While [delegated work](../how-it-works/sessions.md#delegated-work) is pending, a progress reply leaves the run open. If a delegated task needs your input, the CLI exits with code `3`. Use `questions[i].agent` or `permission.conversation` as the `--agent` for `kuku reply`. The original Agent resumes when the result arrives. The result reports that Turn's usage when available. Withdrawing or replacing the input while it is queued ends the run with `status: "cancelled"` and `input_status: "withdrawn"`.

Retrying a committed `--command-id` returns its original `receipt`, `replayed: true`, and the current `input_status` when known. Use `kuku show <SESSION_ID> --json` to read the Agent's current state.

| Exit code | Result status | Meaning |
|---|---|---|
| `0` | `completed` | The run completed. |
| `0` | `acknowledged` | The submission already has a durable receipt. |
| `3` | `waiting` | An Agent needs an answer or permission. |
| `1` | `failed` | The run failed. |
| `130` | `cancelled` | The run was cancelled. |
| `2` | | Command-line arguments were invalid. |

[Run a task](../guides/run-a-task.md)

## `kuku reply`

```text
kuku reply <SESSION_ID> <REQUEST_ID> --allow
kuku reply <SESSION_ID> <REQUEST_ID> --deny
kuku reply <SESSION_ID> <REQUEST_ID> --answer "<text>"
```

Answers a durable permission request or question and observes the continuation. Pass `--agent <address>` for a request from an Agent other than `main`. A new `--allow` or `--deny` reply emits a `permission_decision` JSON line with `request_id`, `conversation`, `tool`, `decision`, and `source: "host"`.

The result identifies the Turn that admitted the answer or resumed the permission request. A reply to a detached script permission reports its Job. Ctrl-C targets that continuation. Retrying the same reply with the same `--command-id <id>` returns the original acknowledgement and the current Agent snapshot in `state`.

## `kuku show`

```text
kuku show <SESSION_ID> [--agent <name>] [--json]
```

Prints the last saved output of the selected Agent (default `main`). With `--json`, prints the Agent snapshot.

## `kuku events`

```text
kuku events <SESSION_ID> [--agent <name>] [--kind <kind>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json]
kuku events --file <EVENTS_JSONL> [--agent <name>] [--kind <kind>] [--after <id> | --before <id>] [--limit <n>] [--all] [--json]
```

Prints durable Session events. `--agent` includes approval requests and decisions for that Agent’s Turns, even when the original request is on another page. `--json` writes one record per line to `stdout` and prints pagination flags to `stderr`. `--file` inspects a local journal offline (transparently reading sealed history and open tails). [Session events](events.md)

## `kuku list`

```text
kuku list [-a | --all] [--json]
kuku list <SESSION_ID> [--json]
```

Lists Sessions for the selected workspace or all workspaces with `--all`. Pass a Session ID to list its Agents. Add `--json` for [Agent summaries](server-api.md#snapshot-history-and-observation) with titles, model IDs and task excerpts.

## `kuku pending`

```text
kuku pending list
kuku pending resend <COMMAND_ID> [--session <id>]
kuku pending discard <COMMAND_ID> [--session <id>]
```

Inspects submissions whose HTTP receipt was lost due to a timeout or disconnect. `list` checks for receipts. If a command is still unconfirmed, `resend` retries its original intent and `discard` removes the local pending record.

## `kuku delete`

```text
kuku delete <SESSION_ID>
```

Deletes a Session after closing it if needed. Active executions, cleanup, and Jobs prevent deletion.

## `kuku config`

```text
kuku config show [--json]
kuku config models [--discover --connection NAME]
kuku config validate
kuku config test --connection NAME --model ID [--check text|image|tools] [--reasoning-effort LEVEL]
kuku config set <KEY> <VALUE>
kuku config set --patch <TOML>
```

These commands select the local file in this order.

1. The path passed with `--config PATH`.
2. The running managed service's config path for this data directory.
3. The data directory's `config.toml`.

`show` writes redacted TOML to stdout and the path to stderr. Pass `--json` to get the TOML in the `config` field of a JSON result. The other commands report JSON by default. This includes `path`, `status`, `diagnostics` with any relevant field name, and `service.state`. Check for `valid` after validation and `updated` after a write.

`validate` checks the local file and its model settings without making a provider request. Read `service.state` to see whether the current file version is `loaded`, `pending_reload`, `different_path`, `stopped`, or `unknown`. Config commands can run while the service is stopped. Repeat validation to confirm the loaded version. [Configuration](../start/configuration.md)

`models` lists configured connection and model pairs. Each row contains `selection` or an `error` for that pair. With `--discover --connection NAME`, it queries that connection's model-list endpoint and returns the discovered exact IDs in `models[].id`.

`test` runs the same synthetic checks as interactive setup, using one exact registered connection and model. `--check text` (the default) or `--check image` sends one model request. `--check tools` sends up to two: one to request a synthetic tool call and, if the model returns it, another with its result. These requests can incur provider charges. A `tested` status means the probe returned evidence, not that the advertised capability passed; check `evidence.text_returned`, `evidence.image_match`, or `evidence.tool_round_trip` respectively.

Text tests use the configured reasoning setting unless you give `--reasoning-effort LEVEL`. Probes use their own output budget, not the Agent's output limit. Try a draft with `kuku --config ./draft.toml config test --connection NAME --model ID`; the command neither writes the configuration nor starts the service.

When the managed service advertises a config command to its Agents, it gives the executable's absolute path and a required CLI build version. An older CLI or one with a different reported build will reject the guarded invocation before dispatch. This checks the reported version, not binary integrity. If the CLI is unavailable or no managed CLI is advertised, use a verified CLI on the service host rather than guessing a binary from `PATH`.

`set KEY VALUE` updates one scalar. Quote a TOML dotted path that contains a quoted model ID, for example `kuku config set 'model.work."your-model-id".max_output_tokens' 8192`. Use `--patch` for a complete change or to create a missing file. Pass TOML text as one argument.

The optional top-level `delete` array lists TOML dotted paths to remove before merging the patch. For example, this patch removes a model registration while replacing the default with another configured pair.

```toml
delete = ['model.work."your-model-id"']
default_model = { connection = "work", model = "another-model-id" }
```

Use `provider.NAME` to delete a connection and remove its dependent model registrations or replace them in the same patch. A patch merges nested tables and replaces `default_model` as a complete pair. The command validates the whole resulting file before publishing it. An invalid patch or a conflicting write returns a nonzero exit status and a diagnostic. [Minimal config](config.md#minimal-config) · [Headless setup](../guides/run-a-task.md#set-up-from-a-shell)

## `kuku context`

```bash
kuku context show --session SESSION --agent reviewer --json
kuku context set --session SESSION --limit 384k
kuku context set --session SESSION --agent reviewer --limit 512k
kuku context set --session SESSION --agent reviewer --limit auto
```

`show` reports the requested limit, known route capacity, and effective input limit for the next new request. Omitting the Agent selects the main or first Agent for inspection. `set` changes the Session default when the Agent is omitted. All Agents without an override follow that default, including previously created subagents. Use `auto` to reset the selected setting. A change applies at the next new request, with the current route still limiting available space. [Configuration and compaction](config.md#handoff)

Consider raising an Agent's limit when a task needs more material together. Larger requests can take longer and use more quota. Most work can continue with automatic compaction of older history.

## `kuku prompts`

```text
kuku prompts
kuku prompts show [NAME]
kuku prompts export <dir>
```

Inspects or exports the built-in Prompt assets.

## `kuku agents` and `kuku skills`

```text
kuku agents list
kuku agents show <name>
kuku skills list
kuku skills show <name>
```

You can list and inspect local files before setting up a model. Both commands use the selected workspace, data directory and [discovery settings](config.md#discovery). Use `show` to see which file won a name conflict.

`agents list` includes the tool count for each [preset](agent-format.md). `agents show` lists the exact tool names and instructions. `skills list` includes [packaged Skills](package-format.md) when enabled. `skills show` prints the selected Skill's source and instructions. Both `show` commands include metadata when present.

## `kuku server`

```text
kuku server [--listen <addr:port>] [--password <secret>] [--max-concurrent-runs <n>]
kuku server status
kuku server restart [--config PATH]
```

- `kuku server` requires `--password` or `KUKU_SERVER_PASSWORD`.
- `kuku server status` returns service info as JSON (`{"state":"stopped"}` when local service is down).
- `kuku server restart` exits `1` with `state: "deferred"` when busy, or `0` with `state: "restarted"` on success.

[Run the server](../guides/run-the-server.md) · [Server API](server-api.md)
