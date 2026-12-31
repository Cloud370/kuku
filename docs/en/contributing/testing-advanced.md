# Advanced Testing

Choose routine checks from [Testing](testing.md); run recipes on this page only when changes require the matching evidence. Run all commands from the checkout under test, using a unique `--run-id` for each paid attempt; inspect subcommand flags via `--help` on the [acceptance script](../../../scripts/acceptance/run.py).

| Acceptance scenario | Section |
| --- | --- |
| TUI stream recording/replay / paired tmux review | [TUI recording and replay](#tui-recording-and-replay) · [Watch a TUI run together (optional)](#watch-a-tui-run-together-optional) |
| Installed terminal, browser handoff, live upgrade, desktop IME, and paid handoff | [Installed acceptance operations](#installed-acceptance-operations) |
| Workspace log fixture, command-output rules, and long-task Jobs | [Workspace execution acceptance](#workspace-execution-acceptance) · [Command output and long-task acceptance](#command-output-and-long-task-acceptance) |
| Original benchmarks, FrontierHarness, and strict peer comparisons | [Original benchmark tasks](#original-benchmark-tasks) |
| Resource footprint, large-Session stress, live protocol, and budget ledger | [Resource measurement](#resource-measurement) · [Live protocol acceptance](#live-protocol-acceptance) · [Credentials and run artifacts](#credentials-and-run-artifacts) |

## TUI recording and replay

Open `kuku` in a workspace and use `/resume` to observe a live Session or inspect history. The regular TUI follows new output live without issuing model requests on open; however, persisted history keeps only completed outcomes without transient streaming text or in-flight progress.

To compare the same dynamic stream before and after a UI change, build the optional `ui-lab` dev feature and record a short interaction (use a new file per recording):

```bash
cargo build --locked -p kuku-app --features ui-lab --bin kuku
target/debug/kuku lab --record target/session.jsonl
target/debug/kuku lab --replay target/session.jsonl
```

- **Recording**: Launches the real TUI using normal [connection and workspace options](../reference/cli.md#connection-and-workspace-options). Attach via `/resume` or send a test Prompt and exit cleanly to save (live submissions may incur cost or execute tools).
- **Privacy boundary**: Recordings contain client snapshots, recent history, and timestamped deltas (including streaming output and tool results). Memory snapshots strip note bodies and edit history, but conversations, tool results, and other switched Sessions/Agents may still hold private data—keep files private and never commit or share them unreviewed.

Offline replay uses the same TUI rendered at the current terminal size: **Space** pauses/resumes, **R** replays, **Esc** exits, and playback holds on the final frame. Replay shows only Session events and cannot reproduce unsent drafts, keystrokes, or local menus; verify those directly in the regular client. For cross-version comparisons, pin the same recording and terminal size, then narrow the window to check wrapping.

Default builds exclude recording and replay, spawning the writer thread only when explicitly recording; if disk writes fall behind, recording stops automatically without affecting the live Session. Verify local service, streaming, and offline replay with:

```bash
cargo test --locked -p kuku-tui --features ui-lab --lib recording
python3 scripts/acceptance/run.py interactive --cases ui-lab
```

## Watch a TUI run together (optional)

Start a dedicated tmux server from the checkout under test to enable color, allow kuku clipboard copy via terminal escapes, and isolate personal tmux keybindings:

```sh
cargo build --locked -p kuku-app --bin kuku
review_dir="$(mktemp -d "$PWD/target/kuku-review.XXXXXX")"
ln "$PWD/target/debug/kuku" "$review_dir/kuku"
tmux -L kuku-review -f /dev/null new-session -d -s kuku-review -c "$PWD"
tmux -L kuku-review set-option -g default-terminal tmux-256color
tmux -L kuku-review set-environment -gu NO_COLOR
tmux -L kuku-review set-option -t kuku-review mouse on
tmux -L kuku-review set-option -s escape-time 10
tmux -L kuku-review set-option -s set-clipboard on
```

Setting colors at the dedicated server level ensures new windows inherit them automatically. If an outer truecolor terminal reports `xterm-256color`, also run before starting the client inside tmux:

```sh
tmux -L kuku-review set-option -as terminal-features ',xterm-256color:RGB'
tmux -L kuku-review set-environment -g COLORTERM truecolor
```

Launch the preview, inspect color escape sequences first, then attach:

```sh
tmux -L kuku-review respawn-pane -k -t kuku-review \
  "$review_dir/kuku" --workspace "$PWD"
tmux -L kuku-review capture-pane -pe -t kuku-review
tmux -L kuku-review attach -t kuku-review
```

The hard link pins the executable so later Cargo rebuilds overwriting `target/debug/kuku` do not break launching the managed service from the running client. Keep that path until client and service exit; create a new pinned path for the next rebuild.

- **Pairing and triage**: After `Ready` (or completing auto-opened model setup), one side reproduces while the other reads the same pane and checks events with `kuku events SESSION_ID --limit 40`. For before/after comparisons, isolate windows, fixture copies, data directories, and explicit service config at a fixed terminal size; check `TERM`, `NO_COLOR`, and `tmux -L kuku-review list-keys -T root` if colors or Alt keys misbehave ([Terminal controls](../reference/cli.md#terminal-interface) · [Remote connection](../guides/run-the-server.md#start-an-explicit-server)).
- **Copy and clipboard**: Standard terminal selection uses tmux copy mode (`Ctrl+B [`). To enter copy mode on mouse drag, run `tmux -L kuku-review bind-key -T root MouseDrag1Pane copy-mode -M`; WSL with Windows interop enabled can write to the Windows clipboard via `tmux -L kuku-review set-option -s copy-command 'iconv -f UTF-8 -t UTF-16LE | clip.exe'`. Leave default bindings unchanged when verifying kuku's own selection behavior.

## Installed acceptance operations

Without `--binary` or `--archive`, the [installed client acceptance entry point](testing.md#installed-client-acceptance) builds both the debug client and the PTY helper. Only browser cases require the repository's Node.js 24 (`apps/web/.nvmrc`) and embedded web assets. Acceptance creates isolated install, service data, and workspace directories outside the checkout (customizable via `--scratch-base`), recording binary hashes, terminal type, and selected cases.

| Target | Extra flags on `python3 scripts/acceptance/run.py interactive` |
| --- | --- |
| Focused native terminal smoke | `--binary PATH_TO_BINARY --native-smoke` |
| Browser handoff on optional dev build | `--binary PATH --browser` (requires binary built with `embedded-web-assets`) |
| Upgrade while tool is running | `--archive NEW_ARCHIVE --upgrade-from OLD_ARCHIVE` |
| Linux desktop with IBus | `--archive ARCHIVE --desktop` |
| Windows Terminal | `--archive ARCHIVE --desktop --windows-terminal WINDOWS_TERMINAL_EXE` |

Replace `--desktop` with `--desktop-only` to run only GUI cases. To re-run Windows Terminal acceptance on a hosted desktop, manually dispatch CI with `platform=windows-desktop` (runs desktop cases against the debug client).

Environment prerequisites ([interactive cases](../../../scripts/acceptance/interactive.py) · [desktop fixture](../../../scripts/acceptance/desktop)):

- **Browser checks**: Install Playwright Chromium per [CI](../../../.github/workflows/ci-platform.yml).
- **Upgrade checks**: Both old and new archives must support persistent Sessions; verifies deferred restart, tool completes exactly once, and the replacement service reopens the same Session.
- **GUI and IME checks**: Linux needs Docker, running in isolated Xvfb / Xfce Terminal with IBus. Windows needs a dedicated active desktop, isolated clipboard, Pillow, expected keyboard layout/shortcuts, and Microsoft Pinyin (covering Chinese composition). Record missing IME coverage separately from passes.

For cross-version screen comparisons, pin fixture input and terminal grid size: generate a multi-Turn settled case, then replay it with the other binary (no model requests):

```bash
python3 scripts/acceptance/interactive.py --binary PATH_TO_BINARY --bridge PATH_TO_PTY_HELPER \
  --directory REVIEW_RUN --cases release-review
python3 scripts/acceptance/interactive.py --binary PATH_TO_OTHER_BINARY --bridge PATH_TO_PTY_HELPER \
  --replay-review REVIEW_RUN/release-review --renderings comparison.json
```

When measuring streaming latency and layout, give each build a separate temp directory and the same fixture. The native profile records first visible text and burst input echo; the Rust profile measures Markdown layout directly ([streaming fixture](../../../scripts/acceptance/interactive_stream.py)):

```bash
python3 scripts/acceptance/interactive.py --stream-profile --binary KUKU_BINARY --bridge NATIVE_PTY_HELPER --directory SCRATCH_DIR
cargo test --release -p kuku-tui stream_layout_profile -- --ignored --nocapture
```

### Paid installed acceptance

Pin Git commit with `--expected-revision` (required for `--intent`) and release version with `--expected-version`. Both paid modes verify the installed binary matches the pinned value before reserving budget.

Use an authorized [ledger and credential file](#credentials-and-run-artifacts). The live handoff scenario checks real file edits and test results, swapping clients mid-tool, and handoffs across terminal, browser, and scripted clients; results write to `live-result.json` ([live scenario](../../../scripts/acceptance/interactive_live.py)). **Note**: `--archive` must be a **package built with `embedded-web-assets`** (standard GitHub Release archives omit frontend assets and error immediately), and Playwright Chromium must already be installed:

```bash
python3 scripts/acceptance/run.py --run-id LIVE_RUN_ID interactive \
  --archive ARCHIVE --live --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

Use `--intent deepseek` or `--intent openrouter` to verify native replies, code edits, and independent delegation against a real model. Pick a case, pin the route, and verify the installed revision before reserving budget; swap `--binary` for `--archive` when verifying a release archive:

```bash
python3 scripts/acceptance/run.py --run-id INTENT_RUN_ID interactive \
  --intent openrouter --intent-case delegation --binary PATH_TO_BINARY \
  --intent-model MODEL --intent-effort EFFORT --intent-upstream UPSTREAM \
  --expected-revision EXPECTED_GIT_COMMIT --scratch-base PATH_OUTSIDE_CHECKOUT \
  --secrets CREDENTIAL_FILE --ledger AUTHORIZED_LEDGER
```

- **Artifacts and caps**: `intent/result.json` records case checks, screen captures, usage, and confirmed route; the runner caps requests and output (including retries).
- **Paid `release-review` and replay**: Pass authorized `--intent-max-requests` and `--intent-max-output-tokens` explicitly. To keep the Session for replay, call the [native intent script](../../../scripts/acceptance/interactive_intent.py) directly with `--case release-review --keep-session --scratch-base PATH_OUTSIDE_CHECKOUT` and those caps (`--scratch-base` is required and must sit outside the source tree; see `python3 scripts/acceptance/interactive_intent.py --help` for remaining required path and route flags). The emitted `scratch_path` is the replay input.

Record manual hands-on results separately: install the candidate outside the source tree, verify real file edits and test outcomes, reopen the same Session in the browser and another terminal, and log IME, paste, copy, and resize behavior per tested platform.

## Workspace execution acceptance

Run the same native log fixture through SDK or installed TUI, checking the exact report, command facts, and a named value that reproduces the report after reopen. Defaults use a controllable Provider and isolated product `PATH` ([workspace fixture](../../../scripts/acceptance/workspace.py)):

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py workspace --sdk target/debug/examples/session_task
python3 scripts/acceptance/run.py workspace --binary PATH_TO_BINARY
```

- **Local archives and handoff**: Use `--archive` for a local release archive; add `--handoff-only` with `--sdk` to verify delivery of a named report to an independent reviewer (use `.exe` paths on Windows).
- **Live model runs**: Pick `--provider deepseek` or `--provider openrouter`, passing `--secrets`, `--ledger`, target `--model`, and reasoning effort (add `--upstream` for exact OpenRouter endpoints). Unconfirmed actual routes and reasoning effort stay unknown in `workspace/result.json`; confirmed route mismatches fail immediately.

### Command output and long-task acceptance

Follow the [command output contract](../architecture/workspace-execution.md#command-output-handling), reusing existing tool, Session, and installed-client fixtures:

| Boundary | Verification points |
| --- | --- |
| Native command invocation | Spaces, quotes, and Unicode stay literal; compare authorized call, actual effect, and TUI title |
| Output shape and failure | Compare model-visible view against full retained output; large results expose working inspection paths, and failures preserve key diagnostics and capture completeness |
| Search and output rules | Cover cross-frame matching, authorization, cancellation, truncation, and generic fallback; resolve diagnostic references against raw capture and verify admitted views after reopen |
| Jobs and long tasks | Cover fast exit, background promotion, cancellation, and single terminal outcome; include one steadily advancing slow Job and one silent Job with an explicit blocker |

Live task evaluation follows these controls and reporting rules (controllable fixtures test what the model can receive; budgeted live tasks test what the model chooses):

- **Fixed variables and ablation**: Keep model, reasoning effort, tools, budget, environment, and grader constant; vary Prompt and output view independently first, then compare combined changes.
- **Task mix and generalization**: Compare short verbatim tasks, `run_js`-friendly tasks, and longer Job/verification tasks, reserving two tasks untouched by Prompt tuning to check generalization.
- **Required metrics**: Record original grader outcome, retries, duplicate checks, Provider usage and cache reads, latency, peak RSS, and retained output bytes.

## Original benchmark tasks

The [case manifest](../../../scripts/acceptance/cases.json) holds case IDs, source revisions, and upstream images. Always use original task instructions, environment, and grader on Linux with Git and Docker. Run preflight before spending model budget to verify the untouched environment and original oracle; grader-dependency or image errors classify as infrastructure failures.

```bash
python3 scripts/acceptance/run.py list
python3 scripts/acceptance/run.py --run-id cancel-environment benchmark --case cancel-async-tasks --mode preflight
```

Before running Legacy Terminal-Bench live, build `session_task` and pass `--sdk-binary`, `--config`, `--connection`, `--model`, and [budget flags](#credentials-and-run-artifacts). The original grader determines task outcome, recorded separately from SDK exit status, artifacts, and cleanup; when diagnosing timeouts, inspect Agent deadline, monitor outcome, persistent Session evidence, and grader result separately.

Validate persistent evidence locally offline with `inspect`:

```bash
python3 scripts/acceptance/run.py inspect --sdk-result SDK_REPORT --session-data SESSION_DATA
```

Pass `--container-data` for the mount prefix of container-produced reports. The inspector checks ordered records, call/result pairing, admitted views, retained output references, and close evidence. Add `--require-streaming` to `inspect`, `live`, or live benchmark commands when non-empty, backpressure-free SDK stream observation is required.

### FrontierHarness public sample

Run preflight on the pinned `frontier` suite to confirm the untouched commit cannot pass the original grader (preparing Docker images and grading dependencies may need network access):

```bash
cargo build --locked -p kuku --example session_task
python3 scripts/acceptance/run.py --run-id smoke-regex benchmark --suite frontier --case regex-log --mode preflight
```

Live runs take one of `--sdk-binary`, `--pi-prefix`, or `--codex-prefix`. The script generates config and caps spend via the host meter and `--case-cap-usd`. Pin the upstream, recording model, reasoning effort, output/request/time caps, and authorized shared ledger, using a fresh run ID per case. See the [sample report](../../../scripts/acceptance/results/frontier-sample.md) for historical samples and reproduction details.

### Strict local Kuku–Pi comparison

Requires Linux Docker with cgroup v2 and `memory.peak`. Keep fresh containers, original task and grader, the same pinned model/reasoning effort, and identical request, time, CPU, memory, and spend caps on both sides (strict defaults: 1 CPU, 2 GiB memory, no swap). Run timing comparisons on the same idle host, alternating launch order across repeats; record TUI observations separately.

Prepare an isolated Pi npm prefix (installing the target `@earendil-works/pi-coding-agent` with `--save-exact --ignore-scripts --no-audit --no-fund` and keeping `package-lock.json`; requires compatible Linux Node.js 22.19+) and a release `session_task`, then run paired cases and export:

```sh
cargo build --release --locked -p kuku --example session_task

python3 scripts/acceptance/run.py --run-id KUKU_RUN_ID benchmark \
  --suite frontier --case CASE_ID --mode live --provider deepseek --require-resource-evidence \
  --max-output-tokens 131072 --case-cap-usd AUTHORIZED_CASE_CAP_USD \
  --ledger PATH_TO_AUTHORIZED_LEDGER --secrets PATH_TO_CREDENTIAL_FILE \
  --sdk-binary target/release/examples/session_task

python3 scripts/acceptance/run.py --run-id PI_RUN_ID benchmark \
  --suite frontier --case CASE_ID --mode live --provider deepseek --require-resource-evidence \
  --max-output-tokens 131072 --case-cap-usd AUTHORIZED_CASE_CAP_USD \
  --ledger PATH_TO_AUTHORIZED_LEDGER --secrets PATH_TO_CREDENTIAL_FILE \
  --pi-prefix PATH_TO_ISOLATED_PI_PREFIX

python3 scripts/acceptance/benchmark_compare.py \
  --kuku benchmarks/acceptance/KUKU_RUN_ID --pi benchmarks/acceptance/PI_RUN_ID \
  > benchmarks/acceptance/comparison.json
```

The exporter verifies matching inputs before reporting grader result, duration, requests and spend, Harness RSS, container peak memory, CPU, and OOM events. Missing measurements stay unknown; record resource limits, build profile, SDK hash, and all attempts alongside the export.

### Strict local Kuku–Codex comparison

Prepare an isolated, pinned `@openai/codex` npm prefix (keeping `package-lock.json`), placing the selected `deepseek-flash` model catalog entry at `deepseek-flash-models.json` inside that prefix (see [DeepSeek's Codex integration guide](https://api-docs.deepseek.com/quick_start/agent_integrations/codex/#option-2-edit-the-configuration-file-manually)).

Reuse the comparison flags above with `--wire openai-responses` on both sides; pass `--sdk-binary` for Kuku and `--codex-prefix PATH_TO_ISOLATED_CODEX_PREFIX` for Codex. Export with `benchmark_compare.py --kuku RUN_DIRECTORY --codex RUN_DIRECTORY`, recording hashes of the binary, npm lockfile, and model catalog.

| Comparison axis | Single changed input | Export flag |
| --- | --- | --- |
| Prompt | `--prompts-dir` | `--baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| Reasoning effort | `--reasoning-effort` on direct DeepSeek | `--compare-effort --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |
| SDK build | `--sdk-binary` | `--compare-sdk --baseline RUN_DIRECTORY --candidate RUN_DIRECTORY` |

Keep all other settings identical. When testing command deadlines or request byte limits, pin identical `--max-command-seconds` and `--max-request-bytes` on both sides. Report that a run actually triggered context recovery only after verifying a committed capacity switch and retained output reference ([compare exporter](../../../scripts/acceptance/benchmark_compare.py)).

## Resource measurement

```bash
python3 scripts/acceptance/run.py metrics --profile release
python3 scripts/acceptance/run.py metrics --profile release --cpu-count 1 --address-space-mib 512
```

The [resource probe](../../../crates/kuku/examples/resource_probe.rs) runs public SDK workloads under a controllable Provider covering idle Agents, queue appends, reopen, output retention, and shared script-worker pressure (see `metrics --help` for specific loads). On Linux, optional CPU affinity covers the caller and child processes, while address-space limits apply per process; process sampling supports Linux and Windows.

Compare build profile, phase, process limits, and workload via `caller.json`. Separate SDK metrics from tool subprocesses and filesystem bytes; prepare-phase duration comes from durable prepare facts, and unsampled values stay unknown. Check `measurements_complete` alongside the task outcome.

### Long-session profile

```bash
python3 scripts/acceptance/run.py metrics --profile release --long-session-mib 500
```

This synthetic workload issues zero paid requests: it generates a large journal and reopens it in a separate process to verify history reads, anchors, and rewinds (use a smaller size when debugging fixtures). Compare `fixture.json` and `caller.json` under matching workload, cache state, build profile, and process limits. Generated data is kept on disk; check free disk space before running.

## Live protocol acceptance

Pick an authorized connection, model, and protocol that answers the test question, using the smallest workload confirming that route behavior—for example, one streaming tool call with result return to verify live continuation, adding an independent Agent on the relevant connection only when testing cross-Provider delegation. [Connection config](../reference/config.md)

Validate streaming argument assembly, error handling, replay, and protocol-native tool continuation with the controllable `protocol` suite first. Live runs record confirmed upstream, requested parameters, and Provider-reported parameters and usage (unreported stays unknown). When comparing routes, pin model, reasoning effort, workload, and budget, and measure cold requests and ongoing Sessions separately.

Pass `--config`, `--sdk-result`, and `--session-data` to `live`, appending the SDK/CLI caller after `--`, along with `--secrets` and `--ledger`. The selection script verifies durable evidence recorded by the caller; see [Credentials and run artifacts](#credentials-and-run-artifacts) for spending rules.

## Credentials and run artifacts

Use a standalone private file outside the Git repository. The maintainer local default is `/code/.secrets/kuku-acceptance.env` (directory mode `700`, file mode `600`); other machines may pass any private path outside the repo via `--secrets`. `KUKU_TEST_DEEPSEEK_API_KEY` and `KUKU_TEST_OPENROUTER_API_KEY` belong to their respective services; never print contents or enable shell tracing while loading. [Credential config](../reference/config.md)

Before starting a paid attempt, record authorized spend, request and output caps, timeout, and retry policy (retries count against caps). Use the matching service's authorized ledger (separate ledgers per authorization), initializing each ledger once and keeping full history:

```bash
python3 scripts/acceptance/run.py budget init --ledger LEDGER \
  --authorization AUTHORIZATION_REF --limit-usd AUTHORIZED_USD --opening-spent-usd 0
python3 scripts/acceptance/run.py budget show --ledger LEDGER
```

`live` and live Terminal-Bench require `--reserve-usd` and `--reservation-reason`, reserving conservatively across all authorized attempts. Frontier live runs use the host meter and `--case-cap-usd`. Paid `interactive` and `workspace` runs require explicit credentials and ledger. Caller SDKs and relay meters each enforce hard limits—a spend cap alone cannot bound generation length.

Failed, incomplete, or unreported-usage attempts retain their full reservation until evidence supports settlement; missing usage stays unknown. Release unused reservation only after verifying evidence, stating the settlement basis:

```bash
python3 scripts/acceptance/run.py budget settle --ledger LEDGER --entry RUN_ID \
  --cost-usd AMOUNT --basis provider_reported --evidence PATH_TO_EVIDENCE
```

Choose `--basis token_estimate` or `conservative_upper_bound` as appropriate. Check remaining authorization before issuing the next request, and use a new run ID for every rerun. Provider request bodies, credentials, and Session logs always stay private.
