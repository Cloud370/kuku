"""Installed-terminal checks for settings, defaults and retained rewind history."""

import difflib
import json
import os
import re
import sys
import threading
import time
from urllib.parse import urlencode

from interactive_fixture import history, is_composer_heading, InstalledClient, TOOL_OUTPUT, TOOL_PROGRAM, Terminal, eventually, http_fixture, json_response, run_cases
from interactive_history import cross_session_input_history, edit_message_in_transcript, paginated_rewind, rewind_failed_input, rewind_files
from interactive_model_recovery import assert_live_elapsed, assert_testing_navigation, assert_wide_setup, recovery_cases
from interactive_rendering import has_selected_queued_input, queued_input_click_position


def lifecycle_checks(binary, bridge, directory):
    def configured(name, operation):
        with InstalledClient(binary, bridge, directory / name) as client:
            operation(client)

    cases = [("first-run", lambda: first_run_credential_repair(binary, bridge, directory / "settings"))]
    cases.extend((name, lambda name=name, operation=operation: configured(name, operation))
                 for name, operation in (
                     ("background-job", background_job_recovery),
                     ("background-job-timeout", background_job_timeout),
                     ("host-jobs", host_jobs),
                     ("job-reader", job_reader),
                     ("defaults", persistent_model_default),
                     ("model-search", model_picker_search),
                     ("provider-removal", provider_removal),
                     ("keyboard-queue", keyboard_queue_withdrawal),
                     ("rewind", readonly_rewind),
                     ("edit-message", edit_message_in_transcript),
                     ("input-history", cross_session_input_history),
                     ("rewind-history", paginated_rewind),
                     ("rewind-failed-input", rewind_failed_input),
                     ("rewind-files", rewind_files),
                 ))
    cases.append(("model-setup", lambda: shared_model_editor(binary, bridge, directory / "model-setup")))
    cases.append(("setup-probe-progress", lambda: setup_probe_progress(binary, bridge, directory / "probe-progress")))
    cases.append(("setup-recovery", lambda: recovery_cases(binary, bridge, directory / "setup-recovery")))
    cases.append(("auth-repair", lambda: runtime_credential_repair(binary, bridge, directory / "auth-repair")))
    return cases


def verify_restored_tool(terminal, job, history):
    def titles(screen):
        return [line for line in screen.splitlines() if line.lstrip().startswith("▸ " + TOOL_PROGRAM)]

    terminal.press("\x0f")
    terminal.expect("Ctrl+O hide")
    if job is not None:
        terminal.press("\x0f")
        terminal.expect("Ctrl+O show")
        terminal.press("\x1b[5~")
        screen = terminal.expect(TOOL_PROGRAM, also=("started in background", "Background job",
                                                 f"{job['id']} · Completed"))["screen"]
        assert len(titles(screen)) == 1 and screen.count("Background job") == 1, screen
        terminal.press("\x1b[6~")
        terminal.press("\x0f")
        terminal.expect(TOOL_OUTPUT)
        return
    screen = terminal.expect(TOOL_PROGRAM)["screen"]
    assert len(titles(screen)) == 1 and "· ok · exit 0" in screen, f"{screen}\nCommitted tool: {history}"
    assert "--gated-tool" in screen and TOOL_OUTPUT in screen
    terminal.press("\x0f")
    collapsed = terminal.expect("Ctrl+O show")["screen"]
    assert "View output" not in collapsed and "--gated-tool" not in collapsed, collapsed
    terminal.press("\x0f")
    terminal.expect(TOOL_PROGRAM, also=(TOOL_OUTPUT,))


def background_job_recovery(client, *, explicit=False):
    workspace = client.workspace("work-background")
    prompt, final = "Keep a background command across client exit", "Background command completed once"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        client.gated_tool(workspace, client.provider.next(prompt), "background-proof", background=explicit)
        session = client.session(workspace)
        query = urlencode({"workspace": workspace, "agent": "main"})
        jobs = eventually("durable background Job registration", lambda: client.request(
            "GET", f"/sessions/{session}/jobs?{query}").as_json()["jobs"])
        job_id = jobs[0]["id"]
        waiting = f"Waiting for {job_id}"
        terminal.expect("started in background", also=() if explicit else (waiting,))
        terminal.exit_cleanly()
    if not explicit:
        with client.terminal(workspace) as terminal:
            terminal.resume(prompt)
            terminal.expect(waiting)
            terminal.exit_cleanly()
    client.release_tool(workspace)
    completed = client.completed_tool(workspace, "background-proof")
    assert completed.completed_job is not None
    completed.text(final)
    session = client.session(workspace)
    eventually("background reply to commit", lambda: client.snapshot(workspace, session)["last_output"] == final)
    client.verify_tool(workspace)
    with client.terminal(workspace) as terminal:
        terminal.resume(prompt)
        terminal.expect(final)
        verify_restored_tool(terminal, completed.completed_job, None)
        terminal.exit_cleanly()
    client.provider.assert_idle()


def host_jobs(client):
    workspace = client.workspace("work-host-jobs")
    prompt, draft = "Check the report", "draft held by main"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        parent, child, request = client.provider.delegate(client.provider.next(prompt), "audit", "Verify numbers")
        parent.text("Waiting for verification.")
        client.gated_tool(workspace, child, "cross-proof", background=True)
        pending = client.provider.next("cross-proof")
        job = json.loads(pending.tool_result("cross-proof")["content"])["job_id"]
        terminal.type(draft)
        screen = terminal.expect(f"{job}  @audit", also=("One running", draft))["screen"]
        session = client.session(workspace)

        def cursor():
            def committed(agent):
                query = urlencode({"workspace": workspace, "agent": agent})
                snapshot = client.request("GET", f"/sessions/{session}/snapshot?{query}").as_json()
                return snapshot["cursor"], history(client, workspace, session, agent)
            return tuple(map(committed, ("main", "audit")))

        before = cursor()
        terminal.click_text(screen, f"{job}  @audit")
        terminal.expect("Background jobs", also=("All Agents", TOOL_PROGRAM, "Go to audit", draft))
        terminal.press("x")
        terminal.expect("Go to audit", absent=("Cancel job", f"Cancel {job}"))
        terminal.press("a")
        terminal.expect("No jobs for this Agent", also=("@main", draft), absent=(f"{job}  @audit",))
        terminal.press("a")
        terminal.expect("Go to audit", also=(draft,))
        terminal.press("\r")
        terminal.expect("Restore", also=(TOOL_PROGRAM, "@audit", "Running"))
        terminal.press("\x1b")
        terminal.expect(draft, also=("Agent main",), absent=("Background jobs",))

        terminal.press("\x10/language\r")
        terminal.expect("› English")
        terminal.press("\x1b[A")
        terminal.expect("正在预览", also=("全部 Agent", draft))
        terminal.press("\x1b")
        terminal.expect("All Agents", also=(draft,))
        terminal.press("\x10/language\r")
        terminal.expect("› English")
        terminal.press("\x1b[A\r")
        terminal.expect("已保存界面语言", also=(draft,))
        terminal.request("resize", rows=18, cols=72)
        terminal.press("\x10/jobs\r")
        terminal.expect("后台任务", also=("运行中", "@audit", TOOL_PROGRAM, draft))
        assert cursor() == before, "Host operations changed the committed Session"
        client.provider.assert_idle()
        pending.tool("wait_job", "wait-cross-proof", job_id=job)
        client.release_tool(workspace)
        terminal.expect("已完成", also=(TOOL_OUTPUT, "@audit"))
        terminal.press("\x1b")
        terminal.expect(draft, absent=("后台任务",))
        result = client.provider.next("wait-cross-proof").expect_tool_output("wait-cross-proof", TOOL_OUTPUT)
        result.expect_prefix(pending)
        result.text("Verified.")
        delivered = client.provider.delegation_result("audit", request, "Verified.")
        delivered.expect_prefix(parent)
        delivered.text("One verified report.")
        terminal.expect("One verified report.", also=(draft,))
        terminal.exit_cleanly("\x03\x03")
    with client.terminal(workspace) as terminal:
        terminal.expect("新会话", also=("成员  Jobs  变更", "等待第一条消息"))
        terminal.exit_cleanly()
    client.provider.assert_idle()
    print("Cross-Agent jobs, mouse, focus, zoom, narrow layout and language preview/reopen left both cursors intact.")


def job_reader(client):
    workspace = client.workspace("work-job-reader")
    script = workspace / "stream-output.py"
    script.write_text(
        "import time, pathlib\n"
        "for i in range(320): print(f'record-{i:03d} ' + 'z' * 44)\n"
        "deadline = time.monotonic() + 60\n"
        "while not pathlib.Path('more').exists() and time.monotonic() < deadline: time.sleep(.05)\n"
        "print('final-checkpoint')\n"
        "while not pathlib.Path('late').exists() and time.monotonic() < deadline: time.sleep(.05)\n"
        "print('appended-before-cancel')\n"
        "pathlib.Path('printed').touch()\n"
        "time.sleep(max(0, deadline - time.monotonic()))\n", encoding="utf-8")
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        start = terminal.expect("Agents  Jobs  Changes", also=("+  ×",))["screen"]
        terminal.click_text(start, "+  ×")
        screen = terminal.expect("All Agents", also=(" ━━━ ",))["screen"]

        handle = " ━━━ "

        def divider(screen):
            y, row = next((y, row) for y, row in enumerate(screen.splitlines(), 1) if handle in row and "├" in row)
            return row.index("├") + 1, y

        def drag(x, y, dx, dy):
            terminal.press(f"\x1b[<0;{x};{y}M\x1b[<32;{x+dx};{y+dy}M\x1b[<0;{x+dx};{y+dy}m")

        x, y = divider(screen)
        drag(x, y - 1, -6, 0)
        eventually("sidebar width changed", lambda: divider(terminal.request("screen")["screen"])[0] == x - 6)
        drag(x, y, 0, 4)
        eventually("sidebar split moved", lambda: divider(terminal.request("screen")["screen"])[1] > y)
        split = terminal.expect("−  ×", also=(handle,))["screen"]
        terminal.click_text(split, "−  ×")
        single = terminal.expect("+  ×", also=("Agent",), absent=(handle,))["screen"]
        terminal.click_text(single, "+  ×")
        split = terminal.expect(handle, also=("All Agents",))["screen"]
        terminal.click_text(split, "×")
        terminal.expect("New session", absent=(handle, "All Agents"))
        terminal.press("/sidebar\r")
        terminal.expect(handle, also=("All Agents",))
        prompt = "Run a streaming report."
        terminal.submit(prompt)
        client.provider.next(prompt).tool("run_command", "stream", program=sys.executable,
                                          args=["-u", script.name], title="Stream a report", background=True)
        pending = client.provider.next("stream")
        receipt = json.loads(pending.tool_result("stream")["content"])
        assert "command" not in receipt
        job = receipt["job_id"]
        terminal.type("preserved draft")
        terminal.press("\x10/jobs\r")
        screen = terminal.expect("record-319", also=("X Cancel job", "stream-output.py", "@main"))["screen"]
        row = next(y for y, line in enumerate(screen.splitlines(), 1) if "record-319" in line)
        terminal.press(f"\x1b[<64;12;{row}M")
        terminal.expect("record-316", also=("End",), absent=("record-319",))
        terminal.press("\r")
        terminal.expect("stream-output.py", also=("End",))
        def first_page():
            screen = terminal.request("screen")["screen"]
            if "record-000" in screen:
                return "record-319" not in screen
            terminal.press("\x1b[5~")
            return False

        eventually("read across retained output pages", first_page)
        (workspace / "more").touch()
        terminal.press("\x1b[F")
        terminal.expect("final-checkpoint", also=("record-319",))
        terminal.press("x")
        terminal.expect(f"Cancel {job} for main?", also=("› Keep running", "Files already written"))
        terminal.press("\r")
        terminal.expect("Running", also=("final-checkpoint",), absent=("Keep running",))
        client.provider.assert_idle()
        pending.tool("wait_job", "settle", job_id=job)
        terminal.press("\x1b[5~")
        terminal.expect("End", absent=("final-checkpoint",))
        (workspace / "late").touch()
        eventually("additional output while paused", (workspace / "printed").exists)
        terminal.press("x")
        terminal.expect("› Keep running", also=("Files already written",))
        terminal.press("\x1b[C\r")
        terminal.expect("Cancelled", also=("End", "User requested stop"),
                        absent=("Keep running", "X Cancel job", "appended-before-cancel"))

        def final_page():
            if "appended-before-cancel" in terminal.request("screen")["screen"]:
                return True
            terminal.press("\x1b[6~")
            return False

        eventually("PageDown to output appended before cancellation", final_page)
        terminal.press("\x1b[F")
        terminal.expect("final-checkpoint", also=("appended-before-cancel", "Cancelled"))
        terminal.press("\x1b")
        terminal.expect("preserved draft", absent=("Background jobs",))
        finished = client.provider.next("settle")
        receipt = finished.tool_result("settle")["content"]
        assert "cancel" in receipt.lower() and receipt.count("Stop source: user.") == 1
        finished.text("Report stopped.")
        terminal.expect("Report stopped.", also=("preserved draft",))
        terminal.exit_cleanly("\x03\x03")
    client.provider.assert_idle()
    print("Split and width drag, bounded output paging, follow, cancellation and draft return passed.")


def background_job_timeout(client):
    workspace = client.workspace("work-background-timeout")
    prompt = "Run a background command with a deadline"
    final = "The background command timed out once."
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        client.gated_tool(workspace, client.provider.next(prompt), "bounded-command", background=True, timeout=4)
        pending = client.provider.next("bounded-command")
        handle = json.loads(pending.tool_result("bounded-command")["content"])
        assert handle["completion_delivery"] == "automatic" and handle["timeout_ms"] == 4000
        job_id = handle["job_id"]
        pending.tool("wait_job", "wait-bounded-command", job_id=job_id)
        terminal.expect(f"Waiting for {job_id}")
        finished = client.provider.next("wait-bounded-command")
        receipt = finished.tool_result("wait-bounded-command")["content"]
        assert "timed out" in receipt.lower() and receipt.count("Stop source: timeout.") == 1
        assert all(f'<kuku_job_result id="{job_id}">' not in text for text in finished.user_texts()), (
            "Job outcome was delivered twice"
        )
        finished.text(final)
        terminal.expect(final, state="Finished")
        terminal.press("/jobs\r")
        terminal.expect("Background jobs", also=("Timed out", job_id))
        terminal.press("\x1b")
        terminal.expect(final, absent=("Background jobs",))
        terminal.exit_cleanly()
    session = client.session(workspace)
    query = urlencode({"workspace": workspace, "agent": "main"})
    job = client.request("GET", f"/sessions/{session}/jobs/{job_id}?{query}").as_json()
    assert job["status"] == "timed_out" and job["finished_at"] is not None
    assert job["result"]["stop_source"] == "timeout" and not job["result"]["cleanup_incomplete"]
    facts = job["result"]["structured"]
    assert facts["termination"] == "timed_out" and facts["capture_complete"], facts
    assert not (workspace / "tool-result.txt").exists()
    client.provider.assert_idle()


def focus_action(terminal, action):
    def focused():
        return next((line.strip() for line in terminal.request("screen")["screen"].splitlines()
                     if "▶ " in line), None)

    for _ in range(10):
        before = focused()
        if before and f"▶ {action}" in before:
            return
        terminal.press("\t")
        try:
            eventually("Tab to focus the next visible action", lambda: (
                after if (after := focused()) is not None and after != before else None
            ))
        except AssertionError as error:
            screen = terminal.request("screen")["screen"]
            raise AssertionError(f"{error}\nLast terminal screen:\n{screen}") from error
    raise AssertionError(f"No visible contextual action {action!r}")


def first_run_credential_repair(binary, bridge, directory):
    instance = InstalledClient(binary, bridge, directory)
    login = directory / "login"
    project = login / "project"
    project.mkdir(parents=True)
    environment = {**instance.env, "HOME": str(login)}
    environment.pop("OPENROUTER_API_KEY", None)
    if os.name == "nt":
        environment["KUKU_HOME"] = str(login / ".kuku")
    else:
        environment.pop("KUKU_HOME")
    # A separate empty data directory exercises the localized first-run dialog
    # without reaching a provider or writing a model or credential.
    fresh = directory / "language"
    fresh.mkdir()
    zh = {**environment, "KUKU_HOME": str(fresh)}
    with Terminal(bridge, binary, project, zh) as terminal:
        terminal.expect("语言 / Language", also=("简体中文", "English"))
        terminal.press("\x1b[B\r")
        screen = terminal.expect("模型初始化", also=("查找并测试模型", "API 测试可能计费", "编辑配置文件"))["screen"]
        assert any(row.startswith(" ") and "╭" in row and "模型初始化" in row for row in screen.splitlines())
        terminal.press("\r")
        terminal.expect("选择供应商", also=("新建自定义连接",))
        terminal.press("\r\r")
        terminal.expect("请输入供应商的 API 地址", also=("Esc 返回上一步",))
        terminal.press("https://example.invalid")
        terminal.expect("https://example.invalid")
        terminal.press("\x1b")
        terminal.expect("› 新建自定义连接")
        terminal.press("\r")
        terminal.expect("https://example.invalid")
        terminal.press("\x03")
        terminal.expect("/model", also=("等待配置",), absent=("查找并测试模型",))
        terminal.exit_cleanly()
    assert not (fresh / "config.toml").exists()
    with Terminal(bridge, binary, project, zh) as terminal:
        terminal.request("resize", rows=20, cols=60)
        terminal.expect("模型初始化", also=("Ctrl+P  配置指南",), absent=("语言 / Language",))
        terminal.press("\x03")
        terminal.expect("/model", also=("等待配置",), absent=("查找并测试模型",))
        terminal.exit_cleanly()
    # A damaged or unresolvable file must not be treated as a first run.
    config = fresh / "config.toml"
    for original in (
        'api_key = "private-sample"\n[model.',
        'default_model = { connection = "absent", model = "private-sample" }',
    ):
        config.write_text(original, encoding="utf-8")
        with Terminal(bridge, binary, project, zh) as terminal:
            terminal.expect("当前配置无效", also=("kuku config validate",),
                            absent=("private-sample", "模型初始化", "语言 / Language"))
            terminal.exit_cleanly()
        assert config.read_text(encoding="utf-8") == original
    for workspace, legacy_key in ((login, None), (project, "fixture-unused-legacy-key")):
        env = environment if legacy_key is None else {**environment, "OPENROUTER_API_KEY": legacy_key}
        with Terminal(bridge, binary, workspace, env) as terminal:
            terminal.request("resize", rows=20, cols=60)
            if legacy_key is None:
                terminal.expect("语言 / Language", also=("English", "简体中文"))
                terminal.press("\x1b[A\r")
            terminal.expect("Set up a model", rows=20)
            terminal.expect_first_model_settings()
            terminal.press("\r")
            terminal.expect("Choose a provider")
            terminal.press("\x1b[B")
            terminal.expect("› Preset · ChatGPT subscription")
            terminal.press("\x1b[B")
            terminal.expect("› Preset · DeepSeek official")
            terminal.press("\x1b[B")
            terminal.expect("› Preset · OpenRouter")
            terminal.press("\r\r\r")
            terminal.expect("Paste your API key")
            terminal.press("\x03")
            terminal.expect("New session", also=("/model", "Set up a model"),
                            absent=("kuku service offline", "Reconnect", "Enter send"))
            terminal.press("\x0c")
            terminal.expect_first_model_settings()
            terminal.press("\x1b")
            terminal.expect("New session", also=("/model", "Set up a model"))
            terminal.exit_cleanly()
    assert not (login / ".kuku" / "config.toml").exists()

    key = "fixture-repaired-credential"
    authenticated = []
    original_dispatch = instance.provider.dispatch

    def dispatch(method, path, headers, body):
        assert headers.get("x-api-key") == key, "Repaired credential did not reach the provider"
        if method == "GET":
            return json_response({}, 404)
        request = json.loads(body)
        if not request.get("stream"):
            assert request.get("thinking") == {"type": "disabled"}
            assert request["max_tokens"] == 4096, request["max_tokens"]
            if any(part["type"] == "image" for part in request["messages"][0]["content"]):
                return json_response({"content": [], "stop_reason": "max_tokens"})
            return json_response({"content": [{"type": "text", "text": "377"}]})
        authenticated.append(True)
        return original_dispatch(method, path, headers, body)

    instance.provider.dispatch = dispatch
    with instance as client:
        config = client.home / "config.toml"
        config.write_text(config.read_text(encoding="utf-8").replace(
            'api_key = "test-key"', 'api_key = "$KUKU_ACCEPTANCE_MISSING_KEY"'
        ), encoding="utf-8")
        workspace = client.directory
        prompt = "Verify the repaired first-run settings"
        with client.terminal(workspace) as terminal:
            terminal.expect_first_model_settings()
            terminal.expect("Find and test models")
            client.provider.assert_idle()
            terminal.press("\r")
            terminal.expect("Choose a provider", also=("Existing · test-anthropic",))
            terminal.press("\r\r\r")
            terminal.expect("API key variable name", also=("KUKU_ACCEPTANCE_MISSING_KEY", "Key missing"))
            terminal.press("\x1b")
            missing = terminal.expect("API key source", also=("› Environment · not detected", "Paste API key"))["screen"]
            client.provider.assert_idle()
            terminal.press("\x1b[B\r")
            terminal.expect("Paste your API key")
            terminal.press(f"\x1b[200~{key}\x1b[201~")
            masked = terminal.expect(f"{key[:7]}{'•' * (len(key) - 12)}{key[-5:]}")["screen"]
            assert key not in masked
            terminal.press("\r")
            terminal.expect("HTTP 404")
            terminal.press("\x1b[B\r")
            terminal.expect("Model ID")
            terminal.press("\r")
            terminal.expect("› Model tests", also=("2/2 finished", "Ready", "Image unverified", "Save and continue"), absent=("Fix failed models",))
            terminal.press("\r")
            terminal.expect(
                "Not verified · output limit",
                also=("› Image input", "✓ Received", "Cost · Unknown"),
            )
            terminal.press("\r")
            terminal.expect("› Save and continue")
            terminal.press("\r")
            terminal.expect("New session", state="Ready", absent=("Save and continue", "Model setup"))
            client.provider.assert_idle()
            catalog = client.request("GET", "/models").as_json()
            selected = {"connection": "test-anthropic", "model": "claude-sonnet-4-6"}
            assert catalog["default_model"] == selected
            assert [(item["connection"], item["model"]) for item in catalog["models"]] == [
                (selected["connection"], selected["model"]),
            ]
            terminal.submit(prompt)
            call = client.provider.next(prompt)
            assert call.request["model"] == "claude-sonnet-4-6", call.request["model"]
            call.text("First reply used the repaired settings.")
            reply = terminal.expect("First reply used the repaired settings.", state="Finished")["screen"]
            terminal.exit_cleanly()
        assert authenticated == [True]
        assert client.session(workspace)
        with client.terminal(workspace) as terminal:
            terminal.resume(prompt)
            terminal.expect("First reply used the repaired settings.")
            terminal.exit_cleanly()
        with client.terminal(client.workspace("another-workspace")) as terminal:
            terminal.expect("claude-sonnet-4-6", state="Ready")
            terminal.submit("Use the configured model in another workspace")
            shared = client.provider.next("Use the configured model in another workspace")
            assert shared.request["model"] == call.request["model"]
            shared.text("Same model and credential.")
            terminal.expect("Same model and credential.", state="Finished")
            terminal.exit_cleanly()
        assert authenticated == [True, True]
        assert key not in config.read_text(encoding="utf-8")
        credential_files = list((client.home / "credentials").iterdir())
        assert len(credential_files) == 1
        assert credential_files[0].read_text(encoding="utf-8") == key
        (client.directory / "first-run.json").write_text(json.dumps({
            "missing_credential_screen": missing,
            "masked_credential_screen": masked,
            "first_reply_screen": reply,
            "authenticated_requests": len(authenticated),
            "model": call.request["model"],
        }, ensure_ascii=False, indent=2), encoding="utf-8")
        print("First-run credential repair kept the key masked and used it for the first reply.")


def shared_model_editor(binary, bridge, directory):
    key = "fixture-shared-model-key"
    instance = InstalledClient(binary, bridge, directory)
    original_dispatch = instance.provider.dispatch
    addresses = []

    def dispatch(method, path, headers, body):
        assert headers.get("x-api-key") == key
        addresses.append((method, path))
        if method == "GET" and path == "/gateway/models":
            return json_response({"data": [{"id": "beta"}, {"id": "alpha"}, {"id": "beta"}]})
        if not json.loads(body).get("stream"):
            return json_response({"content": [{"type": "text", "text": "377"}]})
        return original_dispatch(method, "/v1/messages" if path == "/gateway/messages" else path, headers, body)

    instance.provider.dispatch = dispatch
    with instance as client:
        config = client.home / "config.toml"
        endpoint = re.search(r'base_url = "(http://127\.0\.0\.1:[0-9]+)"', config.read_text(encoding="utf-8"))[1]
        config.write_text("", encoding="utf-8")
        workspace = client.workspace("work-model-setup")
        with client.terminal(workspace) as terminal:
            terminal.request("resize", rows=32, cols=110)
            terminal.expect_first_model_settings()
            terminal.expect("Set up a model", also=("Esc Set up later",))
            terminal.press("\r")
            providers = terminal.expect("› New custom connection", also=("Esc previous step",))["screen"]
            assert providers.index("New custom connection") < providers.index("Preset")
            terminal.press("\r")
            terminal.expect("API URL", also=("Esc previous step",))
            terminal.press("\x1b")
            terminal.expect("› New custom connection")
            terminal.press("\r")
            terminal.expect("API URL")
            terminal.type(f"{endpoint}/gateway/messages")
            terminal.expect(f"Request · {endpoint}/gateway/messages")
            terminal.press("\r")
            terminal.expect("Use a proxy?")
            terminal.press("\r")
            terminal.expect("Paste your API key")
            terminal.press(f"\x1b[200~{key}\x1b[201~")
            terminal.expect(f"{key[:7]}{'•' * (len(key) - 12)}{key[-5:]}", absent=(key,))
            assert addresses == []
            terminal.press("\r")
            catalog = terminal.expect("Choose models", also=("beta", "alpha"))["screen"]
            assert catalog.index("beta") < catalog.index("alpha") and catalog.count("beta") == 1
            terminal.press("alpha \x01beta \r")
            defaults = terminal.expect("Choose the default model", also=("› beta", "alpha"))["screen"]
            assert defaults.index("beta") < defaults.index("alpha")
            terminal.press("\x1b")
            terminal.expect("Choose models", also=("2 selected", "Esc previous step"))
            terminal.press("\r")
            terminal.expect("Choose the default model")
            terminal.press("\r")
            terminal.request("resize", rows=20, cols=60)
            save_review = terminal.expect(
                "Save setup", also=("Default", "beta", "API URL", "Settings", "› Model tests"),
                absent=("Model capabilities", "Save and exit"),
            )["screen"]
            terminal.press("\x1b[B\r")
            settings_review = terminal.expect(
                "Model capabilities", also=("medium", "Costs", "Save and exit"),
                absent=("API URL",),
            )["screen"]
            terminal.press("\x1b")
            terminal.expect("› Model tests")
            terminal.press("\x1b[A")
            terminal.expect("› Save and continue")
            terminal.request("resize", rows=32, cols=110)
            terminal.expect("› Save and continue", also=("kuku   /   Model setup", "╰", "╯"), rows=32)
            terminal.press("\r")
            terminal.expect("New session", state="Ready", absent=("Connected", "Restart local service", "Save and continue", "Model setup"))
            terminal.submit("Use the first saved default")
            first = client.provider.next("Use the first saved default")
            assert first.request["model"] == "beta"
            assert first.request["thinking"] == {"type": "adaptive"}
            assert first.request["output_config"]["effort"] == "medium"
            first.text("Saved default sent a text turn.")
            terminal.expect("Saved default sent a text turn.", state="Finished")

            draft = "keep the unsent draft"
            terminal.type(draft)
            terminal.press("\x0c")
            terminal.expect("Alt+A Add")
            terminal.press("\x1ba")
            terminal.expect("Set up a model")
            terminal.press("\r")
            terminal.expect(f"Existing · {endpoint.removeprefix('http://')}", absent=("Existing · custom",))
            terminal.press("\r")
            terminal.expect("Choose models")
            terminal.press("\x1b")
            terminal.expect("Enter model ID")
            terminal.press("\x1b[B\r")
            terminal.expect("Model ID")
            terminal.type("gamma")
            terminal.press("\r")
            terminal.expect("› Model tests", also=("Save models", "API URL", "gamma"))
            terminal.press("\x1b[A\r")
            terminal.expect("gamma", state="Model route")
            terminal.press("gamma")
            terminal.expect("/ gamma", also=("› gamma",))
            terminal.expect("Alt+E Edit")
            terminal.press("\x1be")
            terminal.expect("Set up a model")
            terminal.press("\r")
            terminal.expect("API URL")
            terminal.press("\r\r")
            terminal.expect("Leave blank to keep your saved key.")
            terminal.press("\r")
            terminal.expect("Keep current model")
            terminal.press("\x1b[B\r")
            terminal.expect("Model ID", also=("gamma",))
            terminal.press("\x01")
            terminal.type("delta")
            terminal.press("\r")
            terminal.expect("› Model tests", also=("Save models", "API URL", "delta"))
            terminal.press("\x1b[A\r")
            terminal.expect("gamma", state="Model route", also=("delta",))
            terminal.press("\x1b")
            terminal.expect(draft, absent=("Connected", "Restart local service", "Model route"))
            assert len(list((client.home / "credentials").iterdir())) == 1
            catalog = client.request("GET", "/models").as_json()
            connection = endpoint.removeprefix("http://")
            assert catalog["default_model"] == {"connection": connection, "model": "beta"}
            assert {(item["connection"], item["model"]) for item in catalog["models"]} == {
                (connection, model) for model in ("alpha", "beta", "gamma", "delta")
            }
            for item in catalog["models"]:
                assert item["capabilities"]["reasoning_source"] is None
                assert item["capabilities"]["input_modalities"] is None
                assert item["capabilities"]["output_modalities"] is None

            terminal.press("\x0c")
            terminal.expect("gamma", state="Model route", also=("delta",))
            terminal.press("gamma\x1bx")
            terminal.expect("Remove this model only", also=("Remove entire provider",))
            terminal.press("\r")
            terminal.expect("Confirm removal", also=("› Cancel", "gamma", "external credentials"))
            terminal.press("\x1b[A\r")
            terminal.expect("delta", state="Model route", also=("alpha", "beta"), absent=("› gamma", "Confirm removal"))
            assert "gamma" not in config.read_text(encoding="utf-8")
            assert {item["model"] for item in client.request("GET", "/models").as_json()["models"]} == {"alpha", "beta", "delta"}
            assert len(list((client.home / "credentials").iterdir())) == 1
            terminal.press("delta")
            match = terminal.expect("/ delta", also=("› delta",))["screen"]
            terminal.click_text(match, "› delta")
            terminal.expect(draft, also=("delta",), absent=("Model route", "Model settings"))
            terminal.press("\r")
            terminal.expect("Model route changed", also=("beta → delta", "Enter Send", draft))
            client.provider.assert_idle()
            terminal.press("\r")
            active = client.provider.next(draft)
            assert active.request["model"] == "delta"
            draft = "draft across busy and allowed restart"
            terminal.type(draft)
            previous = client.connection()
            terminal.press("\x10/restart\r")
            terminal.expect("Restart local service", also=("› Cancel",))
            terminal.press("\x1b[A\r")
            terminal.expect("Restart deferred", also=(draft,))
            client.assert_current_service(previous)
            active.text("Edited route completed.")
            terminal.expect("Edited route completed.", state="Finished")

            terminal.press("\x10/restart\r")
            terminal.expect("Restart local service", also=("› Cancel",))
            terminal.press("\r")
            terminal.expect(draft, absent=("Restart local service",))
            client.assert_current_service(previous)
            terminal.press("\x10/restart\r")
            terminal.expect("Restart local service", also=("› Cancel",))
            terminal.press("\x1b[A\r")
            def replaced_service():
                try:
                    return client.connection()["instance_id"] != previous["instance_id"]
                except FileNotFoundError:
                    return False

            eventually("a replacement kuku service", replaced_service)
            terminal.expect(draft, state="Finished", absent=("Connected", "Restart local service"))
            terminal.exit_cleanly("\x03\x03")
        assert ("GET", "/gateway/models") in addresses and ("POST", "/gateway/messages") in addresses
        (client.directory / "review-layout.json").write_text(
            json.dumps({"save": save_review, "settings": settings_review}, indent=2, ensure_ascii=False),
            encoding="utf-8",
        )


def setup_probe_progress(binary, bridge, directory):
    key = "fixture-probe-only-key"
    instance = InstalledClient(binary, bridge, directory)
    api_checks = threading.Barrier(3, timeout=5)
    slow_catalog_started = threading.Event()
    held_requests = {pair: threading.Event() for pair in (
        ("beta", None), ("gamma", None), ("beta", "low"),
        ("gamma", "medium"), ("alpha", "high"),
    )}
    release_requests = threading.Event()
    release_beta_text = threading.Event()
    release_beta_effort = threading.Event()
    rate_request_started = threading.Event()
    allow_rate_limit = threading.Event()
    runtime_requests = []
    release = threading.Event()
    trials = []

    def dispatch(method, path, headers, body):
        if method == "POST" and path in ("/v1/responses", "/v1/messages"):
            assert json.loads(body)["model"] == "alpha"
            api_checks.wait()
            return json_response({}, 404)
        if method == "GET" and "x-api-key" in headers:
            return json_response({}, 401)
        assert headers.get("authorization") == f"Bearer {key}"
        if method == "GET" and path == "/models":
            slow_catalog_started.set()
            release.wait(20)
            return json_response({}, 404)
        if method == "GET" and path == "/v1/models":
            assert slow_catalog_started.wait(8)
            return json_response({"data": [
                {"id": "alpha", "input_modalities": ["text"]},
                {"id": "beta", "input_modalities": ["text"], "reasoning_efforts": ["low"]},
                {"id": "gamma", "input_modalities": ["text"], "reasoning_efforts": ["medium"]},
            ]})
        if method == "GET" and path == "/api/v1/models":
            return json_response({}, 404)
        assert (method, path) == ("POST", "/v1/chat/completions")
        raw = body
        body = json.loads(body)
        model, effort = body["model"], body.get("reasoning_effort")
        if body.get("stream"):
            runtime_requests.append((model, effort))
            return instance.provider.generate(raw, {"Content-Type": headers["Content-Type"]}, {
                "match": {}, "response": {"content": "Saved effort sent."},
            }, path)
        assert body["max_tokens"] == 4096
        if not trials:
            api_checks.wait()
        trials.append((model, effort, time.monotonic()))
        if (model, effort) in held_requests:
            held_requests[model, effort].set()
            completion_gate = {("beta", None): release_beta_text, ("beta", "low"): release_beta_effort}.get((model, effort), release_requests)
            completion_gate.wait(20)
        if effort == "__kuku_unknown_effort__":
            return json_response({"error": {"param": "reasoning_effort", "allowed_values": ["none", "high", "max"]}}, 400)
        if model == "alpha" and effort == "none" and sum(row[:2] == ("alpha", "none") for row in trials) == 1:
            rate_request_started.set()
            allow_rate_limit.wait(20)
            return json_response({"error": {"type": "rate_limit_error", "message": "fixture rate limit"}}, 429)
        if effort == "high":
            return json_response({"error": {"param": "reasoning_effort", "message": "high is unsupported"}}, 422)
        message = {"content": "377"}
        if effort == "none":
            message["reasoning_content"] = "fixture reasoning"
        return json_response({
            "choices": [{"message": message, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 20, "completion_tokens": 2, "cost": 0.000008},
        })

    instance.provider.dispatch = dispatch

    def overview_layout(screen):
        lines = screen.splitlines()
        heading = next(index for index, line in enumerate(lines)
                       if all(label in line for label in ("Model", "Text", "Thinking", "Image")))
        columns = tuple(lines[heading].index(label) for label in ("Text", "Thinking", "Image"))
        model_rows = {model: next(index for index, line in enumerate(lines)
                                  if line.strip(" │").startswith(model + " "))
                      for model in ("alpha", "beta", "gamma")}
        menu = next(index for index, line in enumerate(lines) if any(
            label in line for label in ("› View requests", "› Save and continue")))
        return heading, columns, model_rows, menu

    def model_cells(screen, model):
        _, columns, model_rows, _ = overview_layout(screen)
        line = screen.splitlines()[model_rows[model]]
        return tuple(line[left:right].strip(" │") for left, right in zip(columns, (*columns[1:], len(line))))

    def overall(screen, percent, filled):
        bar = next(line for line in screen.splitlines() if "Overall" in line)
        assert f"] {percent}%" in bar and bar.count("━") == filled, screen

    try:
        with instance as client:
            config = client.home / "config.toml"
            endpoint = re.search(r'base_url = "(http://127\.0\.0\.1:[0-9]+)"', config.read_text(encoding="utf-8"))[1]
            config.write_text("", encoding="utf-8")
            with client.terminal(client.workspace("work-probe-progress")) as terminal:
                terminal.expect_first_model_settings()
                terminal.expect("Find and test models", also=("Edit config file",))
                terminal.press("\x1b[B\r")
                terminal.expect("Manual configuration", also=("config.toml",))
                assert not slow_catalog_started.is_set() and not trials
                terminal.press("\x1b")
                terminal.expect("› Edit config file", also=("No requests will be sent",))
                terminal.press("\x1b[A\r")
                terminal.expect("› New custom connection")
                terminal.press("\r")
                terminal.expect("API URL", also=("API type · Auto",))
                terminal.type(endpoint)
                terminal.press("\r\x1b[B\r")
                terminal.expect("Paste your API key")
                terminal.press(f"\x1b[200~{key}\x1b[201~\r")
                discovery = terminal.expect("Choose models", also=("alpha", "beta", "gamma"))["screen"]
                assert slow_catalog_started.is_set()
                assert not trials
                terminal.press("alpha \x01beta \x01gamma \r")
                terminal.request("resize", rows=20, cols=60)
                terminal.expect("Choose the default model", rows=20)
                terminal.press("\r")
                save_activity = terminal.expect(
                    "Testing models", rows=20,
                    also=("Overall", "25%", "3 selected", "6 running", "1 queued", "┼",
                          "› View requests", "Settings", "Save early", "Esc previous step"),
                    absent=("Save and continue", "models done"),
                )["screen"]
                assert all(event.wait(5) for event in held_requests.values()), trials
                assert rate_request_started.wait(5), trials
                text, thinking, image = model_cells(save_activity, "alpha")
                assert text == "Ready" and re.fullmatch(r"none\+1 \d+s", thinking) and image == "Not tested", save_activity
                for model, effort in (("beta", "low"), ("gamma", "medium")):
                    text, thinking, image = model_cells(save_activity, model)
                    assert text.startswith("Testing ") and re.search(rf"{effort} \d+s$", thinking) and image == "Not tested", save_activity
                assert save_activity.splitlines()[-2].strip(" │").startswith("Esc previous step")
                overall(save_activity, 25, 6)
                ticking = assert_live_elapsed(terminal, save_activity)
                wide = assert_wide_setup(terminal)
                assert_testing_navigation(terminal, config)
                allow_rate_limit.set()
                save_retry = terminal.expect("Retry ", also=("5 running", "2 waiting"), rows=20)["screen"]
                release_beta_effort.set()
                partial = terminal.expect("Testing models", also=("low", "4 running", "2 waiting"), rows=20)["screen"]
                text, thinking, image = model_cells(partial, "beta")
                assert text.startswith("Testing ") and thinking == "low" and image == "Not tested", partial
                assert model_cells(save_retry, "alpha")[1].startswith("Retry "), save_retry
                overall(partial, 41, 10)
                assert overview_layout(save_activity) == overview_layout(save_retry) == overview_layout(partial)
                terminal.press("\r")
                progress = terminal.expect(
                    "Retry in", also=("Thinking none", "Text reply", "Testing", "API listed 3 values", "Esc previous step"), rows=20,
                )["screen"]
                assert progress.splitlines()[-2].strip(" │").startswith("Esc previous step")
                assert not any(row[:2] == ("alpha", "max") for row in trials)
                release_beta_text.set()
                terminal.press("\x1b")
                after_text = terminal.expect("58%", also=("› View requests",), rows=20)["screen"]
                overall(after_text, 58, 14)
                terminal.press("\r")
                terminal.expect("Model tests")
                release_requests.set()
                finished = terminal.expect(
                    "9/9 finished", also=("Usable · Thinking seen", "Rejected", "Thinking low", "Cost"), rows=20,
                )["screen"]
                assert finished.count("alpha") == 1 and finished.count("beta") == 1, finished
                result_rows = [next(line for line in finished.splitlines() if label in line)
                               for label in ("Thinking none", "Thinking high", "Thinking low")]
                assert len({line.index(result) for line, result in zip(result_rows, ("Usable", "Rejected", "Usable"))}) == 1, finished
                terminal.press("\x1b[B\x1b[B")
                terminal.expect("Thinking medium", also=("gamma",))
                terminal.press("\x1b")
                save_results = terminal.expect(
                    "Save setup", also=("› Save and continue", "100%", "none, max", "low", "medium"),
                    absent=("Retry in", "Save early"), rows=20,
                )["screen"]
                overall(save_results, 100, 24)
                assert overview_layout(save_activity) == overview_layout(save_results)
                for model, levels in (("alpha", "none, max"), ("beta", "low"), ("gamma", "medium")):
                    assert model_cells(save_results, model) == ("Ready", levels, "Not tested"), save_results
                assert save_results.splitlines()[-2].strip(" │").startswith("Esc previous step")
                terminal.press("\x1b[B\x1b[B\r")
                terminal.expect("› Thinking")
                terminal.press("\r")
                terminal.expect("2 usable", also=("› none · send to provider", "max"), absent=("high",))
                terminal.press("\x1b")
                terminal.expect("Model capabilities")
                terminal.press("\x1b")
                terminal.expect("› Save and continue")
                terminal.press("\r")
                terminal.expect("New session", state="Ready")
                saved_models = client.request("GET", "/models").as_json()["models"]
                assert {item["model"]: item["settings"]["reasoning_effort"] for item in saved_models} == {
                    "alpha": "none", "beta": "low", "gamma": "medium",
                }
                terminal.submit("Verify the saved thinking setting")
                terminal.expect("Saved effort sent.", state="Finished")
                assert runtime_requests == [("alpha", "none")]
                assert sum(row[:2] == ("alpha", None) for row in trials) == 1
                retry_times = [stamp for model, effort, stamp in trials if (model, effort) == ("alpha", "none")]
                assert len(retry_times) == 2 and retry_times[1] - retry_times[0] >= 2
                terminal.exit_cleanly()
            report = {"discovery": discovery, "save_activity": save_activity, "ticking": ticking, "wide": wide, "save_retry": save_retry, "save_partial": partial, "save_results": save_results, "countdown": progress, "results": finished, "confirmed_in_flight": 6, "requests": [(m, e) for m, e, _ in trials], "runtime": runtime_requests}
            (client.directory / "probe-progress.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    finally:
        release.set()
        allow_rate_limit.set()
        release_beta_text.set()
        release_beta_effort.set()
        release_requests.set()


def provider_removal(client):
    workspace = client.workspace("work-provider-removal")
    config = client.home / "config.toml"
    original = config.read_text(encoding="utf-8")
    alternate = original[original.index("[model."):original.index("[discovery]")]
    alternate = alternate.replace("test-anthropic", '"backup.host"').replace("claude-sonnet-4-6", "backup-model")
    before = original + "\n" + alternate
    config.write_text(before, encoding="utf-8")
    with client.terminal(workspace) as terminal:
        terminal.request("resize", rows=32, cols=110)
        terminal.expect("New session", state="Ready")
        terminal.press("/model\rclaude")
        terminal.expect("› claude-sonnet-4-6")
        terminal.press("\x1bx\x1b[B\r")
        terminal.expect("Use Alt+D", also=("test-anthropic", "› Cancel"), absent=("Confirm removal",))
        terminal.press("\r")
        terminal.expect("Remove entire provider")
        terminal.press("\x1b")
        terminal.expect("/ claude", state="Model route")
        terminal.press("\x1b")
        terminal.expect("New session", absent=("Model route", "Remove entire provider"))
        terminal.press("/model\rbackup-model")
        terminal.expect("› backup-model", state="Model route")
        terminal.press("\r")
        terminal.expect("backup-model", state="Ready", absent=("Model route",))
        prompt = "Keep this Session after removing a provider"
        answer = "Saved through the backup connection."
        terminal.submit(prompt)
        call = client.provider.next(prompt)
        assert call.request["model"] == "backup-model"
        call.text(answer)
        terminal.expect(answer, state="Finished")
        session = client.session(workspace)

        draft = "unsent text"
        terminal.type(draft)
        terminal.press("\x0cbackup-model")
        terminal.expect("› backup-model", state="Model route")
        terminal.press("\x1bx\x1b[B\r")
        terminal.expect("Confirm removal", also=("backup.host", "backup-model", "› Cancel", "external credentials"),
                        absent=("test-key",))
        terminal.press("\r")
        terminal.expect("Remove entire provider", absent=("Confirm removal",))
        assert config.read_text(encoding="utf-8") == before
        terminal.press("\r")
        terminal.expect("Confirm removal", also=("› Cancel",))
        terminal.press("\x1b[A\r")
        terminal.expect("Model route", also=("› claude-sonnet-4-6",), absent=("› backup-model", "Confirm removal",))
        saved = config.read_text(encoding="utf-8")
        assert "backup.host" not in saved and "backup-model" not in saved and original.strip() in saved
        assert {item["connection"] for item in client.request("GET", "/models").as_json()["models"]} == {"test-anthropic"}
        terminal.press("\r")
        terminal.expect(answer, also=(draft,), absent=("Model route",))
        eventually("the Agent to switch to a remaining provider", lambda:
                   client.snapshot(workspace, session)["config"].get("connection") == "test-anthropic")
        terminal.exit_cleanly("\x03\x03")
    client.cli(workspace, "server", "restart")
    with client.terminal(workspace) as terminal:
        terminal.resume(prompt)
        terminal.expect(answer)
        assert client.session(workspace) == session
        terminal.exit_cleanly()
    client.provider.assert_idle()
    print("Provider removal protected the default, honored cancellation and kept the Session after restart.")


def model_picker_search(client):
    workspace = client.workspace("work-model-search")
    config_path = client.home / "config.toml"
    original = {"connection": "test-anthropic", "model": "claude-sonnet-4-6"}
    names = ("fixture-deepseek", "fixture-ember", "fixture-quartz")
    config = config_path.read_text(encoding="utf-8")
    for name in names:
        config += f'''
[model.test-anthropic."{name}"]
think = "off"
context_window = 200000
max_output_tokens = 4096
'''
    config_path.write_text(config, encoding="utf-8")
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        # One write to the PTY: no wait for the async model catalog.
        terminal.press("/model\rdeepseek")
        terminal.expect("/ deepseek", state="Model route", also=("› fixture-deepseek",),
                        absent=("fixture-ember", "fixture-quartz", "Model settings"))
        terminal.press("\x1b")
        terminal.expect("Ready", absent=("Model route",))

        terminal.press("/model\r")
        terminal.expect("Search models…", state="Model route", also=names)
        terminal.press("ember")
        terminal.expect("/ ember", state="Model route", also=("› fixture-ember",),
                        absent=("fixture-deepseek", "fixture-quartz", "Model settings"))
        terminal.press("\x1b")
        terminal.expect("Ready", absent=("Model route",))

        terminal.press("/model\r\x1b[200~quartz\x1b[201~")
        terminal.expect("/ quartz", state="Model route", also=("› fixture-quartz",),
                        absent=("fixture-deepseek", "fixture-ember", "Model settings"))
        terminal.press("\x1b")
        terminal.expect("Ready", absent=("Model route",))
        assert config_path.read_text(encoding="utf-8") == config
        assert client.request("GET", "/models").as_json()["default_model"] == original

        terminal.press("/model\r")
        terminal.expect("Search models…", also=(f"› {original['model']}", *names))
        terminal.press("\x1b[B")
        terminal.expect("› fixture-deepseek", state="Model route")
        terminal.press("\x1b[A")
        terminal.expect(f"› {original['model']}", state="Model route")
        terminal.press("\x1b[B\r")
        terminal.expect("fixture-deepseek", state="Ready", absent=("Model route",))
        assert config_path.read_text(encoding="utf-8") == config
        assert client.request("GET", "/models").as_json()["default_model"] == original
        client.provider.assert_idle()
        terminal.exit_cleanly()
    print("Model search accepted immediate typing, delayed typing and paste; arrow selection and Esc worked without changing defaults.")


def persistent_model_default(client):
    workspace = client.workspace("work-model-default")
    model = "claude-sonnet-4-6"
    original = {"connection": "test-anthropic", "model": model}
    alternate = {"connection": "fixture-alternate", "model": model}
    config_path = client.home / "config.toml"
    alternate_requests = []

    def alternate_provider(method, path, headers, body):
        alternate_requests.append((method, path, headers.get("x-api-key")))
        return client.provider.dispatch(method, path, headers, body)

    def model_picker(terminal, route):
        terminal.press("/model\r")
        screen = terminal.expect(model, state="Model route",
                                 also=(original["connection"], alternate["connection"]))["screen"]
        terminal.press(route['connection'])
        terminal.expect(f"/ {route['connection']}", also=(f"› {model}",))
        return screen

    def reply(terminal, prompt, answer, *, limit, confirm_switch=False):
        terminal.submit(prompt)
        if confirm_switch:
            terminal.expect("Model route changed", also=("Enter Send",))
            client.provider.assert_idle(duration=0.2)
            terminal.press("\r")
        call = client.provider.next(prompt)
        assert (call.request["model"], call.request["max_tokens"]) == (model, limit), call.request
        call.text(answer)
        return terminal.expect(answer, state="Finished")["screen"]

    with http_fixture(alternate_provider) as endpoint:
        config = config_path.read_text(encoding="utf-8") + f'''
[model.fixture-alternate."{model}"]
think = "off"
context_window = 200000
max_output_tokens = 2048

[provider.fixture-alternate]
format = "anthropic"
base_url = "{endpoint}"
api_key = "fixture-alternate-key"
profile = "compatible"
reasoning_efforts = ["none"]
'''
        config_path.write_text(config, encoding="utf-8")
        with client.terminal(workspace) as terminal:
            terminal.expect("New session", state="Ready")
            initial_models = model_picker(terminal, alternate)
            terminal.press("\r")
            terminal.expect("New session", state="Ready", absent=("Model route",))
            reply(terminal, "Use the alternate connection", "The first Agent used the alternate route.", limit=2048)
            session = client.session(workspace)
            assert client.request("GET", "/models").as_json()["default_model"] == original
            assert config_path.read_text(encoding="utf-8") == config

            terminal.exit_cleanly()

        with client.terminal(client.workspace("work-remembered-route")) as terminal:
            terminal.expect("New session", state="Ready", also=(model,))
            reply(terminal, "Reuse my last main route", "Remembered route verified.", limit=2048)
            terminal.exit_cleanly()

        with client.terminal(workspace) as terminal:
            terminal.resume("Use the alternate connection")
            terminal.expect("The first Agent used the alternate route.")
            model_picker(terminal, original)
            terminal.press("\r")
            terminal.expect("The first Agent used the alternate route.", absent=("Model route",))

            def current_model_is_original():
                view = client.snapshot(workspace, session)["config"]
                return {field: view.get(field) for field in original} == original

            eventually("the current Agent to select the original connection", current_model_is_original)
            model_picker(terminal, alternate)
            terminal.expect("Alt+D Default", also=(model,))
            terminal.press("\x1bd")
            confirmation = terminal.expect("Save as default", also=(model, "› Cancel"))["screen"]
            assert config_path.read_text(encoding="utf-8") == config
            terminal.press("\x1b[A\r")
            eventually("the service to load the new default connection",
                       lambda: client.request("GET", "/models").as_json()["default_model"] == alternate)
            assert current_model_is_original()
            saved = reply(terminal, "Keep the current Agent connection",
                          "The current Agent kept its route.", limit=4096, confirm_switch=True)
            terminal.exit_cleanly()

        client.cli(workspace, "server", "restart")
        new_workspace = client.workspace("work-new-default")
        with client.terminal(new_workspace) as terminal:
            terminal.expect("New session", state="Ready", also=(model,))
            reply(terminal, "Verify the new Session default", "The saved default opened a new Session.", limit=2048)
            terminal.exit_cleanly()
        client.cli(workspace, "server", "restart")
        with client.terminal(new_workspace) as terminal:
            terminal.resume("Verify the new Session default")
            terminal.expect("The saved default opened a new Session.")
            reply(terminal, "Verify the reopened Session model", "The reopened Session kept its model.", limit=2048)
            terminal.exit_cleanly()
    assert alternate_requests == [("POST", "/v1/messages", "fixture-alternate-key")] * 4
    client.provider.assert_idle()
    (client.directory / "model-default.json").write_text(json.dumps({
        "initial_models_screen": initial_models,
        "default_confirmation_screen": confirmation,
        "saved_default_screen": saved,
        "current_session_model": original,
        "new_session_model": alternate,
        "reopened_session_model": alternate,
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Model selection kept same-ID connections distinct and applied the saved default to new Sessions.")


def readonly_rewind(client):
    workspace = client.workspace("work-readonly-rewind")
    kept_prompt = "Keep the active context anchor"
    kept_reply = "ACTIVE-CONTEXT-ANCHOR"
    discarded_prompt = "Remove this later message from context"
    discarded_reply = "EXCLUDED-READONLY-REPLY"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        for prompt, reply in ((kept_prompt, kept_reply), (discarded_prompt, discarded_reply)):
            terminal.submit(prompt)
            client.provider.next(prompt).text(reply)
            terminal.expect(reply, state="Finished")
        session = client.session(workspace)
        query = urlencode({"workspace": workspace, "agent": "main"})
        history = client.request("GET", f"/sessions/{session}/history?{query}").as_json()
        discarded = next(entry for entry in history["entries"] if entry.get("text") == discarded_prompt)
        rewind = client.request("POST", f"/sessions/{session}/commands", payload={
            "type": "rewind_message", "workspace": str(workspace), "agent": "main",
            "command_id": "readonly-fixture-rewind", "target_event_id": discarded["id"],
            "text": discarded_prompt,
        }).as_json()
        assert rewind["ok"], rewind
        terminal.expect("Rewound content · read-only", absent=(discarded_reply,))
        terminal.type("Continue from the active anchor")
        screen = terminal.expect("Rewound content · read-only")["screen"]
        terminal.click_text(screen, "Messages" if "Messages" in screen else "Msg")
        messages = terminal.expect("Rewound · read-only")["screen"]
        assert discarded_reply not in messages
        terminal.click_text(messages, "Expand group")
        readonly = terminal.expect(discarded_reply, also=("excluded from model context", "Esc input"))["screen"]
        terminal.press("\x1b")
        return_screen = readonly
        enter_sent = False

        def composer_returned():
            nonlocal return_screen
            return_screen = terminal.request("screen")["screen"]
            return return_screen if (
                "Continue from the active anchor" in return_screen
                and "Reading history · Editing" in return_screen
                and "Esc input" not in return_screen
            ) else None

        try:
            eventually("Esc to restore composer focus before Enter", composer_returned)
            terminal.press("\r")
            enter_sent = True
            continued = client.provider.next("Continue from the active anchor")
        except AssertionError as error:
            screen = terminal.request("screen")["screen"]
            query = urlencode({"workspace": workspace, "agent": "main", "progress": "true"})
            snapshot = client.request("GET", f"/sessions/{session}/snapshot?{query}").as_json()
            diagnostic = {
                "expanded_screen": readonly, "screen_after_escape": return_screen,
                "screen_after_enter": screen, "agent_status": snapshot["agent"]["status"],
                "pending_inputs": snapshot["pending"], "enter_sent": enter_sent,
            }
            (client.directory / "readonly-rewind-failure.json").write_text(json.dumps(
                diagnostic, ensure_ascii=False, indent=2,
            ), encoding="utf-8")
            raise AssertionError(f"{error}\nLast terminal screen:\n{screen}\n"
                                 f"Agent: {diagnostic['agent_status']} · pending: {len(snapshot['pending'])}") from error
        context = json.dumps(continued.request["messages"])
        assert kept_reply in context
        assert discarded_prompt not in context and discarded_reply not in context
        continued.text("Continued from the active context only.")
        terminal.press("\x1b[1;5F")
        terminal.expect("Continued from the active context only.", state="Finished")
        terminal.exit_cleanly()
    client.cli(workspace, "server", "restart")
    with client.terminal(workspace) as terminal:
        terminal.resume(kept_prompt)
        screen = terminal.expect("Rewound content · read-only")["screen"]
        terminal.click_text(screen, "Messages" if "Messages" in screen else "Msg")
        messages = terminal.expect("Expand group")["screen"]
        terminal.click_text(messages, "Expand group")
        terminal.expect(discarded_reply, also=("excluded from model context",))
        terminal.exit_cleanly()
    query = urlencode({"workspace": workspace, "agent": "main"})
    history = client.request("GET", f"/sessions/{session}/history?{query}").as_json()
    assert history["rewind_groups"]
    client.provider.assert_idle()
    (client.directory / "readonly-rewind.json").write_text(json.dumps({
        "session": session,
        "rewind_groups": history["rewind_groups"],
        "readonly_screen": readonly,
        "screen_after_escape": return_screen,
        "composer_return_observed": "Esc input" not in return_screen and "Editing" in return_screen,
        "active_anchor_in_next_request": kept_reply in context,
        "discarded_content_in_next_request": discarded_reply in context,
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Rewound history stayed readable after restart and was absent from the next provider context.")


def keyboard_queue_withdrawal(client):
    workspace = client.workspace("work-keyboard-queue")
    prompt = "Hold a reply while queued inputs are reviewed"
    kept = "Keep this exact queued instruction"
    withdrawn = "Withdraw this exact queued instruction"
    draft = "independent draft survives queue processing"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        response = client.provider.next(prompt)
        with response.streaming_text("Keyboard queue check in progress", "\n\nKeyboard queue check finished"):
            terminal.expect("Keyboard queue check in progress", state="↓  Reply")
            for text in (kept, withdrawn):
                terminal.type(text)
                terminal.press("\x1b\r")
                terminal.expect(text, state="Queued · next Turn")
            session = client.session(workspace)
            query = urlencode({"workspace": workspace, "agent": "main"})

            def pending_inputs():
                return client.request("GET", f"/sessions/{session}/snapshot?{query}").as_json()["pending"]

            pending = eventually("both exact queued inputs", lambda: (
                value if len(value := pending_inputs()) == 2 else None
            ))
            ids = {entry["input"]["text"]: entry["receipt"]["command_id"] for entry in pending}
            assert set(ids) == {kept, withdrawn}, pending

            def both_queue_rows_visible():
                screen = terminal.request("screen")["screen"]
                return all(queued_input_click_position(screen, text) is not None
                           for text in (kept, withdrawn))

            eventually("both exact inputs to appear in the pending-input panel", both_queue_rows_visible)
            terminal.press("\x1b[1;3A")

            def selected_input():
                value = terminal.request("screen")["screen"]
                return value if has_selected_queued_input(value, withdrawn) else None

            try:
                selected = eventually("Alt+Up to select the newest exact queued input", selected_input)
            except AssertionError as error:
                raise AssertionError(
                    f"{error}\nLast terminal screen:\n{terminal.request('screen')['screen']}"
                ) from error
            terminal.press("\x1b[3~")
            restored = terminal.expect(withdrawn, state="Draft", also=(kept, "Removed from queue"))["screen"]
            def remaining_input():
                value = pending_inputs()
                return value if [entry["receipt"]["command_id"] for entry in value] == [ids[kept]] else None

            remaining = eventually("keyboard withdrawal to leave the other input queued", remaining_input)
            rows = restored.splitlines()
            heading = next(index for index, row in enumerate(rows) if is_composer_heading(row))
            composer = "\n".join(rows[heading:])
            assert withdrawn in composer, restored
            terminal.press("\x03")
            terminal.type(draft)
        continued = client.provider.next(kept)
        messages = json.dumps(continued.request["messages"])
        assert messages.count(kept) == 1 and withdrawn not in messages
        continued.text("The remaining queued instruction ran once.")
        terminal.expect("The remaining queued instruction ran once.", state="Finished", also=(draft,))
        terminal.press("\x03")
        terminal.exit_cleanly()
    client.provider.assert_idle()
    (client.directory / "keyboard-queue-withdrawal.json").write_text(json.dumps({
        "session": session, "queued_ids": ids, "remaining": remaining,
        "selected_screen": selected, "restored_draft_screen": restored,
        "kept_input_occurrences_in_request": messages.count(kept),
        "withdrawn_input_in_request": withdrawn in messages,
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Keyboard Alt+Up/Delete withdrew the exact input, restored its draft and kept the other input queued.")


def runtime_credential_repair(binary, bridge, directory):
    instance = InstalledClient(binary, bridge, directory)
    repaired_key = "fixture-repaired-key"
    attempts = []
    original_dispatch = instance.provider.dispatch

    def dispatch(method, path, headers, body):
        if method == "POST" and path == "/v1/messages":
            key = headers.get("x-api-key")
            if key == "test-key":
                attempts.append("original")
                return json_response({"type": "error", "error": {
                    "type": "authentication_error", "message": "fixture credential rejected",
                }}, 401)
            assert key == repaired_key, "Unexpected credential reached the fixture provider"
            attempts.append("repaired")
        return original_dispatch(method, path, headers, body)

    instance.provider.dispatch = dispatch
    with instance as client:
        workspace = client.workspace("work-auth-repair")
        prompt = "AUTH-REPAIR-ORIGINAL-INPUT-481"
        draft = "An independent draft survives credential repair"
        config_path = client.home / "config.toml"
        client.env["KUKU_ACCEPTANCE_REJECTED_KEY"] = "test-key"
        config_path.write_text(config_path.read_text(encoding="utf-8").replace(
            'api_key = "test-key"', 'api_key = "$KUKU_ACCEPTANCE_REJECTED_KEY"',
        ), encoding="utf-8")
        with client.terminal(workspace) as terminal:
            terminal.expect("New session", state="Ready")
            terminal.submit(prompt)
            failure = terminal.expect("Authentication error", state="Model request failed", also=("No automatic retry",))["screen"]
            session = client.session(workspace)
            original = client.connection()
            original_config = config_path.read_text(encoding="utf-8")
            terminal.type(draft)
            focus_action(terminal, "Repair credentials")
            terminal.press("\r")
            terminal.expect("Repair provider credentials", also=("Paste",))
            terminal.press(f"\x1b[200~{repaired_key}\x1b[201~")
            masked = terminal.expect("•" * len(repaired_key))["screen"]
            assert repaired_key not in masked
            terminal.press("\r")
            review = terminal.expect("Save credentials and restart local service")["screen"]
            assert attempts == ["original"], attempts
            terminal.press("\r")
            applied = terminal.expect("No retry has been sent.")["screen"]
            restarted = client.connection()
            assert restarted["instance_id"] != original["instance_id"]
            assert restarted["config_path"] == original["config_path"]
            assert attempts == ["original"], "Repair or restart sent a model request"
            assert client.session(workspace) == session
            terminal.press("\r")
            terminal.expect(draft)
            terminal.press("\r")
            retried = client.provider.next(prompt)
            context = json.dumps(retried.request["messages"])
            assert context.count(prompt) == 1 and context.count(draft) == 1
            retried.text("The repaired credential retried the retained input once.")
            terminal.expect("The repaired credential retried the retained input once.", state="Finished")
            assert attempts == ["original", "repaired"], attempts
            query = urlencode({"workspace": workspace, "agent": "main", "limit": 64})
            entries = client.request("GET", f"/sessions/{session}/history?{query}").as_json()["entries"]
            retained = [entry for entry in entries if entry["type"] == "user" and entry["text"] == prompt]
            assert len(retained) == 1
            terminal.press("\x03")
            terminal.exit_cleanly()
        saved_text = config_path.read_text(encoding="utf-8")
        assert repaired_key not in saved_text
        assert re.search(r'''(?m)^api_key = (["'])file:[^\r\n]+\1$''', saved_text)
        normalize = lambda text: re.subn(r"(?m)^api_key = .*?$", "api_key = <credential>", text)
        saved_config, saved_keys = normalize(saved_text)
        unchanged_config, original_keys = normalize(original_config)
        assert saved_keys == original_keys == 1
        assert saved_config == unchanged_config, "Repair changed unrelated provider or model settings\n" + "\n".join(
            difflib.unified_diff(unchanged_config.splitlines(), saved_config.splitlines())
        )
        assert client.env["KUKU_ACCEPTANCE_REJECTED_KEY"] == "test-key"
        credential_files = list((client.home / "credentials").iterdir())
        assert len(credential_files) == 1 and credential_files[0].read_text(encoding="utf-8") == repaired_key
        client.provider.assert_idle()
        (client.directory / "auth-repair.json").write_text(json.dumps({
            "session": session, "failed_screen": failure, "masked_screen": masked,
            "review_screen": review, "applied_screen": applied,
            "provider_attempts": attempts, "service_instance_changed": True,
            "config_path_unchanged": True, "unrelated_config_preserved": True,
            "retained_user_messages": len(retained), "retry_input_occurrences": context.count(prompt),
            "private_credential_files": len(credential_files),
        }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Authentication repair saved a private credential, safely restarted and retried the same input only after Enter submitted the draft.")
