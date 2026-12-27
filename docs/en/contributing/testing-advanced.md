# Advanced acceptance

Use [Testing](testing.md) to select the routine checks. Run the recipes below only when the change needs that evidence. Use the checkout under test and a unique `--run-id` for each paid attempt. The [selector](../../../scripts/acceptance/run.py) provides `--help` for each subcommand.

## TUI lab

Start `kuku lab` for the offline `flow` walkthrough in the Conversation layout. Watch a question, an authorization, a background export, its expanded output and the final result. Press Space to pause or resume. F8 opens the catalog at the current item. Tab switches between components and replays. Search by name, ID or tool, then press Enter or click. Esc returns to the current example. Use `--scene` for a direct jump. Only replays accept `--frame`.

```bash
cargo run --locked -p kuku-app --features ui-lab -- lab
```

Use `target/debug/kuku lab --scene review --style 4` to try **Focus** with the Ink palette. Check both turns on a wide and a narrow terminal. The sidebar starts closed. Use F6 to bring it back. Consecutive routine calls collapse into one row. Failures, partial results, running calls and edits remain visible in order. Open a row to see diagnostics, results and source. Check that the draft and the replay frame survive an F9 comparison. The reduced status line applies to the default fields only. The regular client is unchanged.

Use `target/debug/kuku lab --scene motion` to compare motion on a single recorded `run_js` call in the Conversation layout. Click Still, Pulse, Sweep or Steps to replay the same input and output. Pulse is selected initially. Check that its details open quickly, ease closed and keep the script title in place. Sweep moves across terminal columns on RGB displays. At lower color depths its running indicator uses Pulse. Click the script or press Enter to try disclosure yourself. Ctrl+O toggles details. The example slows down playback so that the transitions are visible. It never runs the script again. The four-way comparison is confined to this sample.

Use `target/debug/kuku lab` after building. The `flow` scene starts playing automatically. Other replays start at their last frame. Use `--frame 1` to start paused at the beginning. Use `--scene review` for a failed call followed by recovery, `scripts` for nested `run_js` operations, `stream` for partial Markdown, `agents` for delegated Jobs, `decisions` for questions and authorization, and `files` for edits and conflicts. Press `/` to search.

In `--scene review`, press Space to replay two turns. Press `?` to check the frame number on wide screens. In the Conversation layout a small dot pulses continuously above the draft across tool calls and streamed text. Only the label changes with the work. When space allows, a blank row separates the status from the input background. Pausing freezes playback and the pulse. Check that opening a tool shows its result before the source and keeps playback moving. Toggle Ctrl+O during playback. Details should follow incoming calls without pausing. Compare the failed `run_js` search and output read with the subsequent CSV analysis. Replay with the same setting to check both turns.

| Compare | Controls |
| --- | --- |
| Playback | `←` `→` change scene, `R` replays, Space plays or pauses, `[` `]` move one frame, `Q` exits |
| Layout | F9 opens **Compare styles** in the same row. Use ←→ or click to preview the same frame, Enter to apply or Esc to cancel. Playback pauses. The `--style` values are `1` Conversation, `2` Commands and scripts, `3` Fold routine steps, `4` Focus and `0` Current client. |
| Details | Click a tool or use ↑↓ or Tab to select it and Enter to toggle it. Use PgUp/PgDn or the wheel to read the surrounding conversation. Ctrl+O expands or collapses all. Press `?` to show the shortcuts below the conversation. |
| Color | `C` cycles Sea Salt, Graphite and Ink. `P` compares Sea Salt with Ink when Ink is selected, otherwise with Graphite. F9 preserves the chosen palette. Pick `1` or `2` or press Esc to return. `T` switches light and dark, `D` cycles terminal depth and F10 switches labels. |

For a real conversation, start `target/debug/kuku lab --live` from the intended workspace with the usual [connection options](../reference/cli.md). The normal client, model, permissions and history apply. Sending a prompt can incur charges and execute tools. The live toolbar spans the full terminal so the selector stays in place when the sidebar opens. F9 opens the same style selector. Choose Current client for full history and retained outputs. Alt+O toggles details in the experimental layouts. Alt+C and Alt+T preview colors. The selector consumes the confirmation key and never submits the draft or restarts a request. These choices last only for this run.

One click or Enter reveals the result or failure reason, followed by the script or command. Use the same code layout in tool details and Markdown. In Conversation, keep the state next to the tool name on the conversation background. Leave one empty row between the heading, result and source. Frame only the multiline code, sized for its contents and the available space. A short shell command uses a prompt on the text baseline. Commands and scripts shows tool IDs, the actual command, script previews and line numbers. Fold routine steps groups unremarkable calls and keeps ongoing work, failures and file changes visible. Keep single commands compact and omit the single-line count. Keep the tool heading, state and diagnostic visible once. Opening and closing details keeps the selected line in place when space allows. Expand two calls, close the first and check that the other stays open.

The replay uses the full offline workspace. Use F6 to hide or show the sidebar, F7 to split it, and Alt+←/→ to switch Agents. F5 opens Jobs even on a narrow terminal. Select a job to inspect its output, Enter to enlarge it and Esc to return. The example includes running, failed and completed jobs. No process is running behind the sample. The footer offers a clickable detail toggle. Click the composer or press E to edit an Agent’s draft. Enter inserts a line and Esc returns to the controls. Drafts stay in memory. Changing Agent, opening a job or comparing layouts must preserve them.

### Interactive components

The catalog opens `question`, `approval` and `job-view` at paused frames of `flow`. Open `sidebar` inside `agents` or `job-stop` inside `jobs`. Rewind with `[` and advance with `]`. Playback uses recorded decisions. Interacting with a panel pauses it. Answer with ↑↓ and Enter, or use Y or N for authorization. A matching decision resumes the recording. A different answer or denial stops the recorded sequence. Press R to restart. Text entry and search own typed characters. Controls shown at the bottom are clickable.

Use `--scene model` for model search or `--scene setup` for the language and provider screens. Component controls include Alt+R to reset, F10 for the UI language, Alt+C and Alt+T for colors and lightness, and Alt+P for depth. F8 opens the catalog.

Offline examples have no transport, credentials, clipboard or effect executor. Answers stay in memory. Add client facts and input to a scene, then mark the checkpoint and register its ID and localized name in the catalog. Keep independent configuration screens on the same workspace and use the ordinary client controls. Live conversations do not load these fixtures.

### Iterate on one component

1. Record the revision, scene ID, frame, layout, palette, depth, language and terminal dimensions. Name the visible problem and what should stay stable. Use the same frame for the comparison.
2. Put new facts in the [scene catalog](../../../crates/kuku-tui/src/transcript/lab/scenes.rs). Reuse the transcript reducer, Markdown parser, highlighting and tool inspection. Include a stable ID, realistic arguments, structured results and a visible assertion. Cover progress, partial or failed work and recovery where applicable. Keep credentials, private reasoning and real user records out of fixtures.
3. Change [layout](../../../crates/kuku-tui/src/transcript/lab/layout.rs), [semantic colors](../../../crates/kuku-tui/src/theme/lab.toml) or the relevant production component. Keep interaction and presentation experiments independent. Compare wide and narrow screens, both languages and basic and unstyled terminals. To reuse an experimental palette, copy the chosen section body under `[theme.colors]` and set the matching [theme base](../reference/config.md#terminal-preferences).
4. Run the smallest useful check below. Replay verifies presentation and local interactions. Verify actual delivery, permission enforcement and tool execution in the installed client.

```bash
cargo test --locked -p kuku-tui --features ui-lab --lib transcript::lab
python3 scripts/acceptance/run.py interactive --cases ui-lab
```

The first check compares examples with the registered Session tools, input fields and script operations. The second builds the opt-in binary, exercises offline controls, then uses a local provider to run `run_js` and pause a streamed reply. It checks draft retention, absence of extra submissions and the final answer. Normal builds and routine acceptance exclude the lab.

## Installed client recipes

When you supply neither `--binary` nor `--archive`, the [installed-client selector](testing.md#installed-client-acceptance) builds the debug client and PTY helper together. Only browser scenarios need the repository's Node version and embedded Web assets. The selector uses a separate installation, service data directory, and workspace outside the checkout. Use `--scratch-base` to choose that location. The run record includes the binary hash, terminal type, and selected cases.

| Goal | Run `python3 scripts/acceptance/run.py interactive` with these arguments |
| --- | --- |
| Focused native smoke | `--binary PATH_TO_BINARY --native-smoke` |
| Browser handoff for the optional development build | `--binary PATH --browser` with a binary built using `embedded-web-assets` |
| Upgrade during an active tool | `--archive NEW_ARCHIVE --upgrade-from OLD_ARCHIVE` |
| Linux desktop and IBus | `--archive ARCHIVE --desktop` |
| Windows Terminal | `--archive ARCHIVE --desktop --windows-terminal WINDOWS_TERMINAL_EXE` |

Use `--desktop-only` in place of `--desktop` to run just the graphical scenario. For a Windows Terminal retry on a hosted desktop, dispatch CI with `platform=windows-desktop`. It runs the desktop scenario with a debug client.

For browser checks, prepare Playwright Chromium as in [CI](../../../.github/workflows/ci-platform.yml). Both upgrade packages must support durable Sessions. Check that the restart defers, the tool finishes once, and the replacement reopens the Session. For graphical checks, Linux requires Docker and uses an isolated Xvfb/Xfce Terminal with IBus. Windows requires a dedicated active desktop, its own clipboard, Pillow, and the expected keyboard layout and shortcuts. Enable Microsoft Pinyin for composition coverage. Record missing IME coverage separately from the checks that passed. [Installed cases](../../../scripts/acceptance/interactive.py) · [Desktop fixtures](../../../scripts/acceptance/desktop)

For a screen comparison, hold fixture inputs and grid sizes fixed. Generate a multi-Turn settlement case and replay it using another binary. Replay makes no provider requests.

```bash
python3 scripts/acceptance/interactive.py --binary PATH_TO_BINARY --bridge PATH_TO_PTY_HELPER \
  --directory REVIEW_RUN --cases release-review
python3 scripts/acceptance/interactive.py --binary PATH_TO_OTHER_BINARY --bridge PATH_TO_PTY_HELPER \
  --replay-review REVIEW_RUN/release-review --renderings comparison.json
```

For streaming latency and layout, use separate scratch directories and the same fixture for each build. The native profile records first visible text and burst echo, and the Rust profile measures Markdown layout directly. [Streaming fixture](../../../scripts/acceptance/interactive_stream.py)

```bash
python3 scripts/acceptance/interactive.py --stream-profile --binary KUKU_BINARY --bridge NATIVE_PTY_HELPER --directory SCRATCH_DIR
cargo test --release -p kuku-tui stream_layout_profile -- --ignored --nocapture
```

### Paid installed runs

Use an authorized [ledger and credential file](#credentials-and-run-artifacts). The live release handoff checks a real edit and test result, client replacement during a tool, and handoff among terminal, browser, and script clients. Read `live-result.json`. [Live scenario](../../../scripts/acceptance/interactive_live.py)

```bash
python3 scripts/acceptance/run.py --run-id LIVE_RUN_ID interactive \
  --archive ARCHIVE --live --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

Use `--intent deepseek` or `--intent openrouter` to verify native reply, edit, and independent delegation with a real model. Select a case, pin the desired route, and verify the installed revision before reserving budget. Use `--archive` in place of `--binary` to test a release package.

```bash
python3 scripts/acceptance/run.py --run-id INTENT_RUN_ID interactive \
  --intent openrouter --intent-case delegation --binary PATH_TO_BINARY \
  --intent-model MODEL --intent-effort EFFORT --intent-upstream UPSTREAM \
  --revision EXPECTED_GIT_COMMIT --scratch-base PATH_OUTSIDE_CHECKOUT \
  --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

Read `intent/result.json` for case checks, captures, usage, and confirmed route. The runner bounds requests and output including retries. For a paid `release-review` run, set authorized `--intent-max-requests` and `--intent-max-output-tokens` explicitly. To keep the Session for replay, use the [native intent runner](../../../scripts/acceptance/interactive_intent.py) with `--case release-review --keep-session` and the corresponding `--max-requests` and `--max-output-tokens`. The reported `scratch_path` is the replay input.

Record hands-on results separately. Install outside the checkout, verify a real file change and test result, and reopen the same Session in the browser and another terminal. Record IME, paste, copy, and resizing on each platform actually exercised.

## Workspace execution acceptance

Run the same native log fixture through the SDK or installed TUI. Verify the exact report, command facts, and a named value that reproduces the report after reopen. The default uses a controlled provider and an isolated product `PATH`. [Workspace fixture](../../../scripts/acceptance/workspace.py)

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py workspace --sdk target/debug/examples/session_task
python3 scripts/acceptance/run.py workspace --binary PATH_TO_BINARY
```

Use `--archive` for a local release or `--handoff-only` with `--sdk` to test delivery of a named report to an independent reviewer. Use `.exe` paths on Windows. For a live run, select `--provider deepseek` or `--provider openrouter`, pass the matching `--secrets` and `--ledger`, and choose the requested model and effort. For OpenRouter set `--upstream` when the run requires an exact endpoint. In `workspace/result.json`, keep actual upstream and reasoning unknown when the provider has not confirmed them. A confirmed route mismatch fails the check.

### Command output and long-task acceptance

Use the [command output contract](../architecture/workspace-execution.md#proposed-command-output-path). Reuse the existing tool, Session, and installed fixtures for these checks.

| Boundary | Verify |
| --- | --- |
| Native invocation | Spaces, quotes, and Unicode in literal arguments. Compare the authorized invocation, actual effect, and TUI title. |
| Output shape and failure | Compare the exact model-visible view with retained output. Confirm large results expose a useful retrieval path, and failed results keep decisive diagnostics and capture completeness. |
| Search and output rules | Test cross-frame matches, authorization, cancellation, truncation, and generic fallback. Resolve diagnostic references against the source capture and verify the admitted view after reopen. |
| Jobs and long work | Check fast completion, promotion, cancellation, and one terminal result. Include a slow Job that makes progress and a quiet Job with a concrete blocker. |

Use controlled fixtures for what the model can receive and budgeted live tasks for what the model chooses. Keep model, effort, tools, budget, environment, and verifier fixed. Compare short direct work, a task suited to `run_js`, and a longer Job or verification task. Reserve two different tasks from Prompt tuning. Vary Prompt and output view independently before comparing the combined change. Record original verifier results, retries, repeated checks, provider usage and cache reads, latency, peak RSS, and retained output bytes.

## Watch a TUI run together (optional)

Use a dedicated tmux server in the checkout under test. This setup enables color, allows kuku to copy through the terminal clipboard, and avoids bindings from your personal tmux configuration.

```sh
cargo build --locked -p kuku-app --bin kuku
review_dir="$(mktemp -d "$PWD/target/kuku-review.XXXXXX")"
ln "$PWD/target/debug/kuku" "$review_dir/kuku"
tmux -L kuku-review -f /dev/null new-session -d -s kuku-review -c "$PWD"
tmux -L kuku-review set-option -g default-terminal tmux-256color
tmux -L kuku-review set-option -t kuku-review mouse on
tmux -L kuku-review set-option -s escape-time 10
tmux -L kuku-review set-option -s set-clipboard on
tmux -L kuku-review respawn-pane -k -t kuku-review \
  env -u NO_COLOR "$review_dir/kuku" --workspace "$PWD"
tmux -L kuku-review capture-pane -p -t kuku-review
tmux -L kuku-review attach -t kuku-review
```

The hard link pins the executable while later Cargo builds replace `target/debug/kuku`; the running client needs its executable to launch the managed service. Keep the pinned path until its client and service have exited. Create a new pinned path when rebuilding for the next review.

Wait for `Ready`, or complete the model setup that opens automatically when required. Let one person drive the reproduction while the other reads the same pane and checks relevant events with `kuku events SESSION_ID --limit 40`. For before/after comparisons keep separate windows, fixture copies, data directories, and explicit service configs. Hold terminal sizes fixed. Check `TERM`, `NO_COLOR`, and `tmux -L kuku-review list-keys -T root` when colors or Alt keys behave unexpectedly. [Terminal controls](../reference/cli.md#terminal-interface) · [Remote connection](../guides/run-the-server.md#start-an-explicit-server)

For plain terminal text selection, use tmux copy mode (`Ctrl+B [`). If you prefer to enter copy mode on a mouse drag in every screen, run `tmux -L kuku-review bind-key -T root MouseDrag1Pane copy-mode -M`. On WSL with Windows interoperability enabled, you can copy tmux selections directly to the Windows clipboard with `tmux -L kuku-review set-option -s copy-command 'iconv -f UTF-8 -t UTF-16LE | clip.exe'`. Leave the default drag binding unchanged when testing kuku's own selection behavior.

## Original benchmark tasks

The [case manifest](../../../scripts/acceptance/cases.json) owns case IDs, source revisions, and upstream images. Use the original task instructions, environment, and verifier. Run on Linux with Git and Docker. Check the untouched environment and original oracle before spending model budget. A verifier dependency or image failure is an infrastructure failure.

```bash
python3 scripts/acceptance/run.py list
python3 scripts/acceptance/run.py --run-id cancel-environment benchmark --case cancel-async-tasks --mode preflight
```

For a live Terminal-Bench run, build `session_task` and provide `--sdk-binary`, `--config`, `--connection`, and the [budget arguments](#credentials-and-run-artifacts). The original verifier determines task success. Keep verifier results separate from SDK exit status, artifacts, and cleanup. When assessing a timeout, check the Agent deadline, supervisor result, durable Session evidence, and verifier separately.

Use the local `inspect` command to verify existing durable evidence.

```bash
python3 scripts/acceptance/run.py inspect --sdk-result SDK_REPORT --session-data SESSION_DATA
```

For reports from containers, add `--container-data` for the reported mount prefix. The inspector checks ordered records, paired calls/results, admitted views, retained output references, and close evidence. Use `--require-streaming` on `inspect`, `live`, or a live benchmark when the selected check requires nonempty, unlagged SDK streaming observations.

### FrontierHarness public sample

Run a preflight against the pinned `frontier` suite. It checks that the untouched submission fails the original grader. Docker images and grader dependencies may need network access.

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py --run-id smoke-regex benchmark --suite frontier --case regex-log --mode preflight
```

For a live run, select exactly one runner of `--sdk-binary`, `--pi-prefix`, and `--codex-prefix`. The selector builds the config and uses the host meter with `--case-cap-usd`. Pin the upstream and record model, effort, output/request/time limits, and the authorized shared ledger. Use a fresh run ID for each case. Historical sample and reproduction details live in the [sample report](../../../scripts/acceptance/results/frontier-sample.md).

### Strict local Kuku–Pi comparison

Use Linux Docker with cgroup v2 and `memory.peak`. Use fresh containers, the original task and verifier, the same pinned model/effort, and identical request, time, CPU, memory, and spend ceilings. The strict default is one CPU, 2 GiB of memory, and no swap. For elapsed-time comparisons use the same idle host and alternate launch order across repeats. Record TUI observations separately.

This example uses the pinned Pi 1.5.2 reference, a compatible Linux Node.js (22.19+), and an existing authorized ledger. Retain the npm lockfile. Use new run IDs and set the approved individual cap before running.

```sh
pi_ref="$PWD/benchmarks/tools/pi-1.5.2"
npm install --prefix "$pi_ref" --registry=https://registry.npmjs.org --save-exact \
  --ignore-scripts --no-audit --no-fund @earendil-works/pi-coding-agent@1.5.2
cargo build --release --locked -p kuku --example session_task

case_id=large-scale-text-editing
ledger=PATH_TO_AUTHORIZED_LEDGER
keys=PATH_TO_CREDENTIAL_FILE
case_cap=AUTHORIZED_CASE_CAP_USD

paired_run() {
  run_id="$1"
  shift
  python3 scripts/acceptance/run.py --run-id "$run_id" benchmark \
    --suite frontier --case "$case_id" --mode live --provider deepseek --require-resource-evidence \
    --max-output-tokens 131072 --case-cap-usd "$case_cap" --ledger "$ledger" --secrets "$keys" "$@"
}
paired_run vim-kuku --sdk-binary target/release/examples/session_task
paired_run vim-pi --pi-prefix "$pi_ref"

python3 scripts/acceptance/benchmark_compare.py \
  --kuku benchmarks/acceptance/vim-kuku --pi benchmarks/acceptance/vim-pi \
  > benchmarks/acceptance/vim-comparison.json
```

The exporter validates matched inputs before reporting verifier outcomes, time, requests and spend, harness RSS, container peak memory, CPU, and OOM events. Keep missing measurements unknown. Record resource limits, build profiles, SDK hashes, and all attempts with the exported result.

### Strict local Kuku–Codex comparison

Pin an isolated Codex npm install. Place the selected `deepseek-flash` model catalog entry in `deepseek-flash-models.json` inside that prefix. [DeepSeek's Codex integration](https://api-docs.deepseek.com/quick_start/agent_integrations/codex/#option-2-edit-the-configuration-file-manually)

```sh
codex_ref="$PWD/benchmarks/tools/codex-0.164.0"
npm install --prefix "$codex_ref" --registry=https://registry.npmjs.org --save-exact \
  --ignore-scripts --no-audit --no-fund @openai/codex@0.164.0
```

Reuse the paired flags with `--wire openai-responses` on both trials. Choose `--sdk-binary` for Kuku and `--codex-prefix "$codex_ref"` for Codex. Export with `benchmark_compare.py --kuku RUN_DIRECTORY --codex RUN_DIRECTORY`. Record the binary, npm lockfile, and model catalog hashes.

| Compare | Vary one input | Exporter options |
| --- | --- | --- |
| Prompt | `--prompts-dir` | `--baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| Reasoning effort | `--reasoning-effort` on direct DeepSeek | `--compare-effort --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| SDK build | `--sdk-binary` | `--compare-sdk --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |

Match the remaining settings. Pin `--max-command-seconds` and `--max-request-bytes` across a comparison when exercising those limits. Inspect committed capacity rollovers and retained-output references when claiming that a run exercised context recovery. [Paired exporter](../../../scripts/acceptance/benchmark_compare.py)

## Resource measurements

```bash
python3 scripts/acceptance/run.py metrics --profile release
python3 scripts/acceptance/run.py metrics --profile release --cpu-count 1 --address-space-mib 512
```

The [resource caller](../../../crates/kuku/examples/resource_probe.rs) runs public SDK workloads with a controlled provider. It covers idle Agents, queue appends, reopen, output retention, and shared script-worker pressure. Choose the workload from `metrics --help`. On Linux, the optional CPU affinity covers the caller and descendants, and the address-space limit applies to each process. Process sampling is available on Linux and Windows.

Use `caller.json` to compare the recorded build, phase, process limits, and workload. Separate SDK measurements from tool descendants and filesystem bytes. Report preparation timings from durable preparation facts. Keep unsampled values unknown. Check `measurements_complete` as well as the task outcome.

### Long Session profile

```bash
python3 scripts/acceptance/run.py metrics --profile release --long-session-mib 500
```

This synthetic workload makes no paid requests. It builds a large journal and reopens it in another process to verify history, anchors, and rewind behavior. Use a smaller size for fixture development. Compare `fixture.json` and `caller.json` under matching workload, cache conditions, build profile, and process limits. The run retains generated data, so check available disk space.

## Live protocol acceptance

Choose the authorized connection, model, and protocol that can answer the test question. Use the smallest workload that can confirm the behavior on that route. For example, a live continuation check can use one streamed tool call and its result. Add independent Agents on the relevant connections when the task is to verify cross-provider delegation. [Connection configuration](../reference/config.md)

Use the controlled `protocol` suite to verify streamed argument assembly, error handling, replay, and provider-native tool-call continuation. In a live run, record the confirmed upstream, requested settings, and settings and usage reported by the provider. Keep unreported values unknown. When comparing routes, keep the model, reasoning effort, workload, and budget fixed. Measure cold requests and continued Sessions separately.

For `live`, supply `--config`, `--sdk-result`, `--session-data`, and an SDK/CLI caller after `--`. Pass the credential file with `--secrets` and the authorized ledger with `--ledger`. The selector verifies recorded durable evidence from the caller. Use the [paid-run requirements](#credentials-and-run-artifacts).

## Credentials and run artifacts

Use an explicit private file outside Git. The local convention is `/code/.secrets/kuku-acceptance.env` with directory mode `700` and file mode `600`. `KUKU_TEST_DEEPSEEK_API_KEY` and `KUKU_TEST_OPENROUTER_API_KEY` belong to their respective services. Load credentials without printing them or enabling shell tracing. [Credential configuration](../reference/config.md)

Record authorized spend, request and output limits, timeout, and retry policy before launching a paid attempt. Apply the limits to retries as well. Use the authorized ledger for the service. Separate authorizations use separate ledgers. Initialize a ledger once per authorization and preserve the history.

```bash
python3 scripts/acceptance/run.py budget init --ledger LEDGER \
  --authorization AUTHORIZATION_REF --limit-usd AUTHORIZED_USD --opening-spent-usd 0
python3 scripts/acceptance/run.py budget show --ledger LEDGER
```

`live` and Terminal-Bench live runs require `--reserve-usd` and `--reservation-reason`. The reservation must cover all admitted attempts at conservative prices. Frontier live runs use the host meter and `--case-cap-usd`. Paid `interactive` and `workspace` runs require their explicit credentials and ledger. The calling SDK and relay enforce their own limits. A spend cap alone does not bound output generation.

Failed, unfinished, and unreported attempts keep their full reservation until evidence supports settlement. Missing usage stays unknown. Inspect the evidence before releasing unused reservation and record the settlement basis.

```bash
python3 scripts/acceptance/run.py budget settle --ledger LEDGER --entry RUN_ID \
  --cost-usd AMOUNT --basis provider_reported --evidence PATH_TO_EVIDENCE
```

Use `--basis token_estimate` or `conservative_upper_bound` when appropriate. Check remaining authorization before another request. Give each repeat a new run ID and keep provider payloads, credentials, and Session journals private.
