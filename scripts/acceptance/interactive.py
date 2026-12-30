#!/usr/bin/env python3
"""Exercise installed command, terminal, and browser clients against a real service."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import sys
import threading
import time
from urllib.parse import urlencode, urlsplit

from ci_plan import UI_LAB
from interactive_composer import agent_setup, composer_actions, startup_info
from interactive_permissions import workspace_permissions
from interactive_questions import expect_decision, inline_questions
from interactive_stream import profile_markdown_stream
from interactive_script import delegated_json, remote_authorization_and_script_json
from interactive_review import dense_transcript, release_review, replay_release_review, write_renderings
from interactive_lifecycle import first_run_credential_repair, focus_action, lifecycle_checks, shared_model_editor, verify_restored_tool
from interactive_rendering import (
    check_agent_reading_position,
    named_output_cards,
    operate_on_assistant,
    reading_activity_history,
    rendering_cases,
    ui_lab,
)
from interactive_fixture import (
    InstalledClient, MarkdownDocument, TOOL_OUTPUT, TOOL_PROGRAM, eventually, http_fixture, install,
    delegate_reviewer, local_request, run_cases, TIMEOUT,
)


def installed_upgrade(client, previous, current):
    from run import config_record

    prefix = client.binary.parent.parent
    workspace = client.workspace("work-upgrade")
    prompt = "finish the tool across a package upgrade"
    output = "upgrade tool finished once"
    target_hash = config_record(client.binary)["sha256"]
    config_path = client.home / "config.toml"
    install(previous, prefix, client.env)
    assert config_record(client.binary)["sha256"] != target_hash, "Upgrade needs two distinct executables"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        client.gated_tool(workspace, client.provider.next(prompt), "upgrade-gated-tool")
        session = client.session(workspace)
        original = client.connection()
        original_status = client.status()
        terminal.exit_cleanly()

    previous_config = config_path.read_bytes()
    install(current, prefix, client.env)
    assert config_record(client.binary)["sha256"] == target_hash
    assert config_path.read_bytes() == previous_config, "Installer altered the active configuration"
    version, _ = client.cli(workspace, "--version")
    with client.terminal(workspace) as terminal:
        terminal.expect("Waiting for the previous version to finish")
        client.assert_current_service(original)
        client.release_tool(workspace)
        completed = client.completed_tool(workspace, "upgrade-gated-tool")
        client.verify_tool(workspace)
        completed.text(output)
        terminal.expect("New session", state="Ready")
        assert client.connection()["instance_id"] != original["instance_id"]
        current_status = client.status()
        assert version.strip() == "kuku " + current_status["version"]
        new_prompt = "Run with the replacement package"
        terminal.submit(new_prompt)
        call = client.provider.next(new_prompt)
        assert call.request["model"] == "claude-sonnet-4-6"
        call.text("Replacement package finished.")
        terminal.expect("Replacement package finished.", state="Finished")
        terminal.exit_cleanly()
    client.verify_tool(workspace)
    client.provider.assert_idle()
    print(f"Upgraded {original_status['version']} to {version.strip()} after Session {session} settled its busy tool.")


def two_workspaces_and_disconnect(client):
    workspace = client.workspace("work-left")
    other = client.workspace("work-right")
    prompt = "left terminal gated work"
    final = "left tool completed once"
    tool_id = "native-gated-command"
    with client.terminal(workspace) as left:
        left.expect("New session", state="Ready")
        with client.full_footer(), client.terminal(other) as right:
            right.expect("New session", state="Ready")
            original = client.connection()
            status = client.status(original)
            assert status["instance_id"] == original["instance_id"] and status["pid"] == original["pid"]
            assert not client.sessions(workspace) and not client.sessions(other), (
                "Opening a blank terminal must not create a Session"
            )
            client.provider.assert_idle()

            right.request("resize", rows=32, cols=180)
            right.expect("New session", state="Ready", rows=32)
            right.press("/server\r")
            right.expect("Service status", also=(f"Build {status['version']}", "Local ", "Workspace "))
            right.press("\x1b")
            right.expect("New session", state="Ready", absent=("Service status",))
            right.press("/sidebar\r")  # Use the full 180 columns for the detailed status line.
            right.submit("right workspace check")
            client.provider.next("right workspace check").tool(
                "write_file", "write-right-marker", path="right-marker.txt",
                content="right workspace\n", brief="Write right workspace marker",
            )
            reply = "right workspace verified\n\n| 检查项 | 结果 |\n| --- | --- |\n| 基础测试 | 通过 |\n| 引号字段 | 失败 |"
            with client.provider.next("write-right-marker").streaming_text(reply, "\n\nSummary saved.", usage={
                "input_tokens": 44_500, "cache_read_input_tokens": 133_500,
                "cache_creation_input_tokens": 0, "output_tokens": 205,
            }):
                partial = right.expect("基础测试", state="↓  Reply")["screen"]
                assert "Summary saved." not in partial and "| ---" not in partial, partial
                assert any("基础测试" in row and "通过" in row for row in partial.splitlines()), partial
            right.expect("Summary saved.")
            def settled_summary():
                query = urlencode({"workspace": other, "agent": "main"})
                entries = client.request("GET", f"/sessions/{client.session(other)}/history?{query}").as_json()["entries"]
                summaries = [entry for entry in entries if entry["type"] == "turn_summary"]
                if summaries:
                    assert len(summaries) == 1 and summaries[0]["turn_number"] == 1
                    return summaries[0]["turn_summary"]

            measured = eventually("the complete Turn measurement", settled_summary)
            assert measured["tool_calls"] == 1 and measured["elapsed_ms"] > 0, measured
            assert (measured["input_tokens"], measured["output_tokens"]) == (178_008, 210), measured
            assert abs(measured["cache_hit_percent"] - 133_500 / 178_008 * 100) < 1e-6, measured
            right.expect("1 tool", state="Finished")
            footer = right.expect("Context 92% used")["screen"]
            assert "178K in" in footer and "210 out" in footer and "Cache hit 75%" in footer, footer
            assert "Agent main" in footer and "work-right" in footer, footer
            assert re.search(r"\b[0-9]+(?:\.[0-9]+)?[KMB]? TPS\b", footer), footer
            status = footer.splitlines()[-1]
            assert "Agent main" in status and "TPS" in status and "work-right" in status, status
            assert any("基础测试" in row and "通过" in row and "引号字段" not in row for row in footer.splitlines())
            right.type("draft stability")
            assert right.expect("draft stability")["screen"].splitlines()[-1] == status
            right.press("\x03")
            right.request("resize", rows=24, cols=80)
            eventually("a single compact footer on resize", lambda: (
                len(screen := right.request("screen")["screen"].splitlines()) == 24
                and "main" in screen[-1] and any("引号字段" in row for row in screen)
            ))
            right.request("resize", rows=42, cols=140)
            right.expect("Context 92% used")
            print(status.strip())
            assert (other / "right-marker.txt").read_text(encoding="utf-8") == "right workspace\n"
            assert not (workspace / "right-marker.txt").exists(), "Work crossed the terminal workspace boundary"
            right.submit("Summarize the result")
            client.provider.next("Summarize the result").text("Summary confirmed.")
            turns = right.expect("Summary confirmed.", state="Turn 2")["screen"]
            assert "Turn 1" in turns and "Turn 2" in turns, turns
            right.exit_cleanly()
        client.assert_current_service(original)
        assert client.session(other)

        left.type(prompt)
        left.expect("Draft", absent=("Connected", "Restart local service"))
        left.press("\r")
        call = client.provider.next(prompt)
        left.expect("Waiting", absent=("Connected", "Restart local service"))
        client.gated_tool(workspace, call, tool_id)
        left.expect("Running command", absent=("Connected", "Restart local service"))
        session = client.session(workspace)
        assert session != client.session(other)
        stdout, _ = client.cli(workspace, "server", "status")
        status = json.loads(stdout)
        assert status["instance_id"] == original["instance_id"] and status["busy"]
        stdout, _ = client.cli(workspace, "server", "restart", success=False)
        result = json.loads(stdout)
        assert result["state"] == "deferred" and result["service"]["busy"] == status["busy"]
        client.assert_current_service(original)
        client.provider.assert_idle()
        left.exit_cleanly("\x03")

    client.assert_current_service(original)
    client.release_tool(workspace)
    completed = client.completed_tool(workspace, tool_id)
    completed.text(final)
    eventually("tool and response to commit without a client",
               lambda: client.snapshot(workspace, session)["last_output"] == final)
    client.verify_tool(workspace)
    query = urlencode({"workspace": workspace, "agent": "main"})
    history = client.request("GET", f"/sessions/{session}/history?{query}").as_json()["entries"]
    tool_history = [entry for entry in history if entry.get("tool_call_id") == tool_id]
    calls = [entry for entry in tool_history if entry["type"] == "tool_call"]
    results = [entry for entry in tool_history if entry["type"] == "tool_result"]
    assert len(calls) == len(results) == 1 and results[0]["status"] == "ok", tool_history
    assert calls[0]["args"]["program"] == TOOL_PROGRAM and calls[0]["args"]["args"] == ["--gated-tool"], tool_history
    if completed.completed_job is None:
        assert TOOL_OUTPUT in results[0]["model_content"], tool_history
    with client.terminal(workspace) as reopened:
        reopened.resume(prompt)
        screen = reopened.expect(final)["screen"]
        assert screen.count(final) == 1, (
            f"Restored terminal must show one durable response (count={screen.count(final)})\n{screen}"
        )
        reopened.press("/sidebar\r")  # Inspect all usage fields at full width.
        # The sidebar already shows TPS before the full-width footer is painted.
        compact = reopened.expect("TPS", absent=("Avg. TTFT",))["screen"].splitlines()[-1]
        assert "main" in compact and "Context" in compact and "Cache hit 0%" in compact, compact
        for direction in ("in", "out"):
            assert re.search(rf"\d(?:[.\d]*[KMB])? {direction}\b", compact), compact
        verify_restored_tool(reopened, completed.completed_job, tool_history)
        reopened.exit_cleanly()
    client.assert_current_service(original)
    client.provider.assert_idle(duration=0.2)
    print("Two native workspaces shared a service. The terminal distinguished a draft, model wait, and running tool.")
    print("Busy restart was deferred. The resumed terminal showed saved tool details and toggled their preview.")
    return workspace, session, prompt


def fast_markdown_stream(client):
    workspace = client.workspace("work-fast-stream")
    prompt = "Render the streaming report"
    first = "## Progress\n\n" + "".join(f"Row {i:04d}: 一项完成。\n" for i in range(160))
    last = "\n\nFinal marker"
    draft = "draft kept during burst"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        with client.provider.next(prompt).streaming_text(first, last, chunk_size=2):
            terminal.expect("0159:", state="↓  Reply")
            terminal.type(draft)
        terminal.expect("Final marker", state="Finished")
        assert draft in terminal.request("screen")["screen"]
        snapshot = client.snapshot(workspace, client.session(workspace))
        assert snapshot["last_output"].strip() == (first + last).strip()
        terminal.press("\x03")
        terminal.exit_cleanly()
    print(f"Fast stream retained {len(first + last)} characters and the editable draft.")


def configure_statusline(client):
    workspace = client.workspace("work-statusline")
    settings = client.home / "tui.toml"
    initial = '# Terminal preferences\nlanguage = "en"\n[statusline]\nfields = ["agent", "workspace"]\n'
    settings.write_text(initial, encoding="utf-8")

    def footer(terminal, predicate):
        last = ""

        def read():
            nonlocal last
            rows = terminal.request("screen")["screen"].splitlines()
            last = rows[-1].partition("│")[0].strip() if rows else ""
            return last if predicate(last) else None

        try:
            return eventually("expected status line", read)
        except AssertionError as error:
            raise AssertionError(f"{error}. Last footer {last!r}") from error

    def open_settings(terminal):
        terminal.press("/statusline\r")
        terminal.expect("Status line settings")

    try:
        with client.terminal(workspace) as terminal:
            terminal.expect("New session", state="Ready")
            original = footer(terminal, lambda line: line.startswith("Agent main") and "work-statusline" in line)
            sdk_settings = (client.home / "config.toml").read_bytes()
            open_settings(terminal)
            terminal.press(" ")
            footer(terminal, lambda line: "Agent main" not in line and "work-statusline" in line)
            terminal.press("\x1b")
            footer(terminal, lambda line: line == original)
            assert settings.read_text(encoding="utf-8") == initial
            open_settings(terminal)
            terminal.press("\x1b[C")
            reordered = footer(terminal, lambda line: "work-statusline" in line and line.endswith("Agent main"))
            terminal.press("\r")
            terminal.expect("Status line saved")
            assert settings.read_text(encoding="utf-8") != initial
            terminal.exit_cleanly()

        with client.terminal(workspace) as restored:
            footer(restored, lambda line: line == reordered)
            open_settings(restored)
            restored.press("r")
            footer(restored, lambda line: "Connected" not in line and "Agent main" in line)
            restored.press("\r")
            restored.expect("Status line saved")
            assert "fields" not in settings.read_text(encoding="utf-8")

            prompt = "Measure status line usage."
            reply = "Measured status line usage."
            # Exercise both footer widths with the sidebar open.
            restored.request("resize", rows=32, cols=120)
            restored.submit(prompt)
            client.provider.next(prompt).text(reply, usage={
                "input_tokens": 44_500, "cache_read_input_tokens": 133_500,
                "cache_creation_input_tokens": 0, "output_tokens": 205,
            })
            restored.expect(reply, state="Finished")
            footer(restored, lambda line: "Ctx 92%" in line and "Cache 75%" in line)
            restored.request("resize", rows=32, cols=140)
            footer(restored, lambda line: "Context 92% used" in line and "Cache hit 75%" in line)
            first = client.snapshot(workspace, client.session(workspace))["usage"]
            assert first["ttft_requests"] == 1, first
            assert first["ttft_total_us"] == first["latest_request"]["ttft_us"], first
            assert first["ttft_total_us"] <= first["measured_elapsed_us"], first
            sidebar = restored.expect("Avg. TTFT")["screen"]
            assert re.search(r"Cache hit rate +75%", sidebar), sidebar
            assert "Effective TPS" in sidebar, sidebar
            restored.press("/sidebar\r")  # Give the status line the full terminal width.
            footer(restored, lambda line: "Context 178K/193K (92%)" in line and "Cache hit 75%" in line)
            followup = "Measure a second request."
            prefix = "Streaming the next measurement."
            tail = "Generation measured."
            restored.submit(followup)
            call = client.provider.next(followup)
            time.sleep(0.45)
            with call.streaming_text(prefix, tail, usage={
                "input_tokens": 106_000, "output_tokens": 120,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
            }):
                live = restored.expect(prefix)["screen"].splitlines()[-1]
                assert "Context 178K/193K (92%)" in live, live
                # Keep the stream open after first output to distinguish TTFT from total time.
                time.sleep(0.15)
            restored.expect(tail, state="Finished")
            footer(restored, lambda line: "Context 106K/193K (55%)" in line)
            usage = client.snapshot(workspace, client.session(workspace))["usage"]
            last = usage["latest_request"]
            assert 350_000 < last["ttft_us"] < last["elapsed_us"] - 100_000, usage
            assert usage["ttft_requests"] == 2, usage
            assert usage["ttft_total_us"] == first["ttft_total_us"] + last["ttft_us"], usage
            assert usage["measured_output_tokens"] == 325, usage
            elapsed = first["measured_elapsed_us"] + last["elapsed_us"]
            assert usage["measured_elapsed_us"] == elapsed, usage
            footer(restored, lambda line: f"{325_000_000 / elapsed:.1f} TPS" in line)
            restored.request("resize", rows=24, cols=42)
            footer(restored, lambda line: "Ctx 55%" in line and "Cache 47%" in line)
            restored.exit_cleanly()
        assert (client.home / "config.toml").read_bytes() == sdk_settings
        client.provider.assert_idle()
    finally:
        settings.unlink(missing_ok=True)
    print("Verified effective TPS, first-output timing, and paired cache usage across two requests.")


def preserve_draft_after_interrupt(client):
    workspace = client.workspace("work-interrupt")
    initial = "hold this response before Esc"
    draft = "keep this draft through Esc"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(initial)
        cancelled = client.provider.next(initial)
        session = client.session(workspace)
        original = client.snapshot(workspace, session)
        assert original["status"] == "running"

        prefix = "This part reached the screen."
        tail = "Late cancelled text"
        with cancelled.streaming_text(prefix, tail):
            terminal.expect(prefix, state="Replying")
            terminal.type(draft)
            terminal.press("\x1b")
            stopped_screen = terminal.expect(draft, state="Turn stopped")["screen"]
            assert prefix in stopped_screen and tail not in stopped_screen, stopped_screen
            stopped = client.snapshot(workspace, session)
            assert stopped["status"] == "stopped" and stopped["last_output"] is None
            assert stopped["pending_inputs"] == 0, "Esc must leave the draft unsent"
            assert original["turn"] == stopped["turn"]
            client.provider.assert_idle(duration=0.2)

        with client.terminal(workspace) as reader:
            reader.resume(initial)
            reopened = reader.expect(prefix, state="Interrupted", also=("User requested stop",))["screen"]
            assert tail not in reopened, reopened
            reader.exit_cleanly()
        terminal.press("\r")
        sent = client.provider.next(draft)
        model_context = json.dumps(sent.request["messages"], ensure_ascii=False)
        assert model_context.count("Turn cancelled. Stop source: user.") == 1
        assert model_context.count(draft) == 1 and prefix not in model_context and tail not in model_context
        sent.text("Recovered from Esc")
        screen = terminal.expect("Recovered from Esc")["screen"]
        assert "Late cancelled text" not in screen
        def committed():
            snapshot = client.snapshot(workspace, session)
            if snapshot["last_output"] == "Recovered from Esc" and snapshot["status"] == "idle":
                return snapshot

        eventually("post-interrupt result to commit", committed)
        terminal.exit_cleanly()
    print("Esc kept only the visible reply and the unsent draft. Reopening restored the partial reply without adding it to model context.")
    for explicit_stop in (False, True):
        interrupt_with_queue(client, explicit_stop=explicit_stop)



def isolated_job_cleanup(client):
    # Linux process groups can leave a pipe holder outside the original Job.
    setsid = shutil.which("setsid") if sys.platform.startswith("linux") else None
    if setsid is None:
        print("Skipped the Linux inherited-pipe fixture.")
        return
    workspace = client.workspace("work-job-cleanup")
    prompt = "Start two independent background jobs"
    follow_up = "Continue once the interrupted job is reviewed"
    release = workspace / "release-pipe"
    # A bounded escape from the fixture process group simulates a pipe held
    # elsewhere even after the direct command process has been reaped.
    script = (
        '"$1" sh -c \'printf "saved before cancel\\n"; touch pipe-ready; '
        'for i in $(seq 1 400); do [ -f release-pipe ] && exit 0; sleep 0.05; done\' & '
        'while [ ! -f pipe-ready ]; do sleep 0.02; done; wait'
    )
    try:
        with client.terminal(workspace) as terminal:
            terminal.expect("New session", state="Ready")
            terminal.submit(prompt)
            client.provider.next(prompt).tool(
                "run_command", "job-a", program="sh", args=["-c", script, "fixture", setsid],
                background=True,
            )
            starter = client.provider.next("job-a")
            a = json.loads(starter.tool_result("job-a")["content"])["job_id"]
            eventually("the pipe holder to start", lambda: (workspace / "pipe-ready").is_file())
            client.gated_tool(workspace, starter, "job-b", background=True)
            stopper = client.provider.next("job-b")
            b = json.loads(stopper.tool_result("job-b")["content"])["job_id"]
            stopper.tool("cancel_job", "stop-a", job_id=a)
            waiter = client.provider.next("stop-a")
            receipt = waiter.tool_result("stop-a")["content"]
            assert "capture incomplete" in receipt
            assert "Stop source: agent." in receipt and "Cleanup unconfirmed" in receipt
            waiter.tool("wait_job", "wait-b", job_id=b)
            client.provider.assert_idle(duration=0.2)
            client.release_tool(workspace)
            settled = client.provider.next("wait-b")
            settled.expect_tool_output("wait-b", TOOL_OUTPUT)
            settled.text("Independent job completed.")
            terminal.expect("Independent job completed.", also=("Review " + a,))
            session = client.session(workspace)
            terminal.submit(follow_up)
            terminal.expect("1 saved", also=(follow_up, "Review " + a))
            client.provider.assert_idle(duration=0.2)
            terminal.exit_cleanly()

        with client.terminal(workspace) as terminal:
            terminal.resume(prompt)
            terminal.expect("1 saved", also=(follow_up, "Review " + a))
            query = urlencode({"workspace": workspace, "agent": "main"})
            job_path = f"/sessions/{session}/jobs/{a}?{query}"
            a_result = client.request("GET", job_path).as_json()
            assert a_result["status"] == "interrupted"
            assert a_result["result"]["cleanup_incomplete"]
            assert a_result["result"]["stop_source"] == "agent"
            assert not a_result["result"]["output_persistence_failed"]
            assert client.request("DELETE", job_path).as_json() == a_result
            focus_action(terminal, "Review job cleanup")
            terminal.press("\r")
            terminal.expect("V Review cleanup", also=("Partial output saved", "saved before cancel"))
            terminal.press("v")
            terminal.expect("Continue after review", also=("Keep paused",))
            client.provider.assert_idle(duration=0.2)
            terminal.press("\x1b[B\r")
            resumed = client.provider.next(follow_up)
            assert json.dumps(resumed.request["messages"]).count(follow_up) == 1
            resumed.text("Queue resumed after review.")
            terminal.expect("Queue resumed after review.", absent=("Review " + a,))
            terminal.exit_cleanly()
    finally:
        release.touch()
    print("A's unconfirmed cleanup stayed with A. B returned its result and the reviewed queue ran once.")

def queued_receipt(client, workspace, session, text):
    query = urlencode({"workspace": workspace, "agent": "main"})

    def pending():
        entries = client.request("GET", f"/sessions/{session}/snapshot?{query}").as_json()["pending"]
        return entries[0]["receipt"] if len(entries) == 1 and entries[0]["input"]["text"] == text else None

    return eventually("the exact input to become durably queued", pending)


def read_receipt(client, workspace, session, receipt_or_id):
    command_id = receipt_or_id["command_id"] if isinstance(receipt_or_id, dict) else receipt_or_id
    query = urlencode({"workspace": workspace})
    return client.request("GET", f"/sessions/{session}/receipts/{command_id}?{query}")


def assert_delivery(client, workspace, session, receipt, status):
    actual = read_receipt(client, workspace, session, receipt).as_json()
    assert actual["receipt"] == receipt and actual["status"] == status, actual


def verify_delivered_once(client, workspace, session, receipt, prompt, answer, *, absent=()):
    def settled():
        agent = client.snapshot(workspace, session)
        return agent if agent["status"] == "idle" and agent["last_output"] == answer else None

    assert eventually("the single reply to commit", settled)["pending_inputs"] == 0
    assert_delivery(client, workspace, session, receipt, "accepted")
    query = urlencode({"workspace": workspace, "agent": "main"})
    entries = client.request("GET", f"/sessions/{session}/history?{query}").as_json()["entries"]
    assert sum(entry["type"] == "user" and entry["text"] == prompt for entry in entries) == 1, entries
    assert sum(entry["type"] == "assistant" and entry["text"] == answer for entry in entries) == 1, entries
    committed = json.dumps(entries, ensure_ascii=False)
    assert not any(text in committed for text in absent), entries
    client.provider.assert_idle(duration=0.2)


def interrupt_with_queue(client, *, explicit_stop):
    name = "explicit-stop" if explicit_stop else "esc-queue"
    workspace = client.workspace(f"work-{name}")
    initial = f"Hold the initial {name} reply"
    queued = f"Deliver the queued {name} input once"
    draft = f"Unsubmitted draft for {name}"
    prefix = f"Partial initial {name} reply"
    late = f"Late cancelled {name} reply"
    answer = f"The queued {name} input ran once."
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(initial)
        cancelled = client.provider.next(initial)
        session = client.session(workspace)
        with cancelled.streaming_text(prefix, late):
            terminal.expect(prefix, state="Replying")
            terminal.type(queued)
            terminal.press("\x1b\r")
            terminal.expect(queued, state="Queued · next Turn")
            receipt = queued_receipt(client, workspace, session, queued)
            assert_delivery(client, workspace, session, receipt, "queued")
            terminal.type(draft)
            # Escape from a focused action is not the operation that cancels
            # the current execution.
            focus_action(terminal, "Stop")
            terminal.press("\x1b")
            terminal.expect(draft, state="Replying", absent=("▶ Stop",))
            assert client.snapshot(workspace, session)["status"] == "running"
            assert_delivery(client, workspace, session, receipt, "queued")
            client.provider.assert_idle(duration=0.2)
            if explicit_stop:
                focus_action(terminal, "Stop")
                terminal.press("\r")
                terminal.expect(draft, state="Turn stopped",
                                also=("Paused", "1 saved", "Queued · next Turn", queued), absent=(late, "1 queued"))
                assert_delivery(client, workspace, session, receipt, "queued")
                assert client.snapshot(workspace, session)["pending_inputs"] == 1
                client.provider.assert_idle(duration=0.2)
            else:
                terminal.press("\x1b")
                # Do not press another key: the original queue must start
                # while the cancelled fixture response is still held open.
                continued = client.provider.next(queued)
                terminal.expect(draft, absent=("Queued · next Turn", late))
        # Release the cancelled response before allowing the next reply to
        # finish. A late streaming chunk must not be applied to either Turn.
        if explicit_stop:
            client.provider.assert_idle(duration=0.2)
            terminal.press("\x1b[1;3A")
            terminal.expect("Enter send queue")
            terminal.press("\r")
            continued = client.provider.next(queued)
        messages = json.dumps(continued.request["messages"], ensure_ascii=False)
        assert messages.count(queued) == 1 and draft not in messages and prefix not in messages and late not in messages
        continued.text(answer)
        terminal.expect(answer, state="Finished", also=(draft,), absent=(late, "Queued · next Turn"))
        verify_delivered_once(client, workspace, session, receipt, queued, answer, absent=(draft, late))
        terminal.press("\x03")
        terminal.exit_cleanly()
    print(f"{name}: retained the original receipt {receipt['event_id']}, delivered it once, preserved the draft and ignored the cancelled tail.")


def editable_multiline_paste(client):
    workspace = client.workspace("work-paste")
    wrapped = "z" * 40 + " target 中文"
    paste = "原生终端草稿 e\u0301 👩‍💻\r\nsecond line\rthird line\nfourth line " + wrapped + "X"
    prompt = "原生终端草稿 e\u0301 👩‍💻\nsecond line\nthird line\nfourth line " + wrapped.replace("中文", "!中文")
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        discarded = "draft to clear with Ctrl+C"
        terminal.type(discarded)
        terminal.press("\x03")
        eventually(
            "Ctrl+C clears the first-prompt draft",
            lambda: (
                result
                if (result := terminal.request("screen"))["exit_code"] is None
                and "Enter sends your first prompt" in result["screen"]
                and discarded not in result["screen"]
                else None
            ),
        )

        terminal.press("/qui\t")
        completed = terminal.expect("/quit", absent=("Actions and Skills",))
        assert completed["exit_code"] is None and completed["screen"].count("/quit") == 1
        terminal.press("\x03")
        terminal.expect("Enter sends your first prompt", absent=("/quit",))
        terminal.press("/")
        terminal.expect("Actions and Skills")

        assert terminal.request("screen")["bracketed_paste"], "The client must request bracketed paste"
        framed = f"\x1b[200~{paste}\x1b[201~"
        if os.name == "nt":
            terminal.press("\x1b" + framed)
        else:
            terminal.press("\x1b")
            eventually("the action picker to close", lambda: "Actions and Skills" not in terminal.request("screen")["screen"])
            terminal.press(framed)
        draft = terminal.expect("target 中文X")["screen"]
        assert "Actions and Skills" not in draft, "Escape must have closed the action picker"
        assert client.sessions(workspace) == [], "Pasting a line break must leave the draft unsent"
        client.provider.assert_idle(duration=0.25)

        terminal.press("\x7f")
        terminal.request("resize", rows=24, cols=42)
        phone = terminal.expect("target 中文", rows=24)["screen"]
        terminal.click_text(phone, "target 中文", cell_offset=8)
        terminal.press("!\r")
        call = client.provider.next("fourth line")
        message = call.request["messages"][-1]
        texts = [block["text"] for block in message["content"] if block["type"] == "text"]
        assert message["role"] == "user" and prompt in texts, f"The edited paste did not match: {texts!r}"
        call.text("multiline paste verified")
        phone = terminal.expect("multiline paste verified", state="Turn 1", rows=24)["screen"]
        print(phone)
        assert client.session(workspace)
        client.provider.assert_idle(duration=0.25)
        terminal.exit_cleanly("\x03")
    print("Ctrl+C cleared the draft and exited the empty composer, Tab completed /quit, and multiline paste stayed editable until Enter.")


def wait_restart_and_recover_crash(client, workspace, session, title):
    question_prompt = "persist a pending question"
    question = "Which durable answer should I use?"
    with client.terminal(workspace) as terminal:
        terminal.resume(title)
        terminal.submit(question_prompt)
        client.provider.ask(client.provider.next(question_prompt), "waiting-fixture", question, ["First", "Second"])
        terminal.expect(question)
        terminal.exit_cleanly()
    waiting = eventually("the pending question to settle before restart", lambda: (
        snapshot if (snapshot := client.snapshot(workspace, session))["status"] == "waiting" else None
    ))
    request, = waiting["questions"]
    assert request["text"] == question and request["required"] is True
    original = client.connection()
    client.cli(workspace, "server", "restart")
    restarted = client.connection()
    assert restarted["instance_id"] != original["instance_id"]
    assert client.snapshot(workspace, session)["questions"] == [request]
    client.provider.assert_idle(duration=0.2)

    with client.command(workspace, "reply", session, request["id"], "--answer", "answer after restart") as process:
        client.provider.next("answer after restart").text("durable answer restored")
        client.finish(process)

    started = "hold request for service crash"
    with client.terminal(workspace) as terminal:
        terminal.resume(title)
        terminal.submit(started)
        crashed_call = client.provider.next(started)
        terminal.expect("Waiting", absent=("Connected", "Restart local service"))
        client.kill(restarted)
        terminal.expect("Reconnecting to kuku service", also=("Ctrl+R",))
    crashed_call.text("Uncommitted response after crash")
    with client.terminal(workspace) as terminal:
        terminal.resume(title)
        terminal.expect("Interrupted")
        assert client.connection()["instance_id"] != restarted["instance_id"]
        snapshot = client.snapshot(workspace, session)
        assert snapshot["status"] == "interrupted"
        assert snapshot["last_output"] != "Uncommitted response after crash"
        client.provider.assert_idle(duration=0.2)
        terminal.exit_cleanly()
    print("Restart preserved a pending request. The open terminal showed Reconnecting after the service stopped.")
    print("After recovery, the terminal showed the interrupted work.")


def recover_from_provider_failure(client):
    workspace = client.workspace("work-provider-error")
    prompt = "provider failure in scripted run"
    with client.command(workspace, "run", "--json", prompt) as process:
        client.provider.next(prompt).fail()
        stdout, stderr = client.finish(process, success=False)
        assert process.returncode == 1
    assert "fixture provider failure" in stdout + stderr
    failed = json.loads(stdout)
    assert failed["error"] and failed["status"] == "failed" and failed["agent_status"] == "interrupted"
    session = failed["session_id"]
    recovery = "recover explicitly from provider failure"
    with client.terminal(workspace) as terminal:
        terminal.resume(prompt)
        terminal.expect(
            "Enter continue",
            state="Model request failed",
            also=("Reply interrupted", "No automatic retry", "HTTP 400"),
        )
        client.provider.assert_idle(duration=0.2)
        terminal.submit(recovery)
        call = client.provider.next(recovery)
        assert json.dumps(call.request["messages"]).count(recovery) == 1
        call.text("provider recovered")
        terminal.expect("provider recovered", state="Finished")
        assert client.snapshot(workspace, session)["pending_inputs"] == 0
        terminal.exit_cleanly()
    client.provider.assert_idle()
    print("Normal Enter sent fresh input once after a provider failure.")


def lost_first_receipt(client):
    workspace = client.workspace("work-receipt")
    client.cli(workspace, "server", "restart")
    connection = client.connection()
    command_id, prompt = "first-receipt-id", "send once despite missing first receipt"
    committed = []
    partitioned = True

    def route(method, path, headers, body):
        if partitioned and committed:
            return None
        authorized = {name: headers[name] for name in ("Authorization", "Content-Type") if name in headers}
        response = local_request(connection["address"], method, path,
                                 body=body or None, headers=authorized)
        if method == "POST" and urlsplit(path).path.endswith("/commands") and partitioned:
            committed.append(response.as_json())
            return None
        return response

    with http_fixture(route) as proxy:
        args = ("run", "--remote", proxy, "--workspace", str(workspace), "--command-id", command_id, "--json", prompt)
        with client.command(workspace, *args, token=connection["token"]) as process:
            call = client.provider.next(prompt)
            eventually("durable receipt that is lost to the client", lambda: committed)
            client.gated_tool(workspace, call, "lost-ack-fixture-tool")
            client.release_tool(workspace)
            client.completed_tool(workspace, "lost-ack-fixture-tool").text("first receipt executed once")
            client.finish(process, success=False)
        session = client.session(workspace)
        eventually("committed result before client relaunch",
                   lambda: client.snapshot(workspace, session)["last_output"] == "first receipt executed once")
        partitioned = False
        stdout, _ = client.cli(workspace, *args, token=connection["token"])
        replayed = json.loads(stdout)
        assert replayed["status"] == replayed["event"] == "acknowledged"
        assert replayed["replayed"] is True and replayed["input_status"] == "accepted"
        assert replayed["receipt"] == committed[0]["receipt"]
        assert "response" not in replayed
        assert client.session(workspace) == session
        snapshot = client.snapshot(workspace, session)
        assert snapshot["last_output"] == "first receipt executed once"
        assert snapshot["usage"]["model_requests"] == 2, (
            "Replayed receipt must keep the original request and its tool continuation"
        )
        client.verify_tool(workspace)
        client.provider.assert_idle(duration=0.2)
        question_prompt = "Choose how to display the result"
        with client.command(workspace, "run", "--json", "--session", session, question_prompt) as process:
            client.provider.ask(client.provider.next(question_prompt), "display", "Which display?", ["Table", "List"])
            stdout, _ = client.finish(process, success=False)
            question, = json.loads(stdout)["questions"]
        committed.clear()
        partitioned = True
        answer = "Compact view"
        args = ("--remote", proxy, "--workspace", str(workspace), "reply", session, question["id"],
                "--answer", answer, "--command-id", "display-answer")
        with client.command(workspace, *args, token=connection["token"]) as process:
            continued = client.provider.next(answer)
            expect_decision(continued, question, answer)
            continued.text("Displayed once.")
            client.finish(process, success=False)
        eventually("decision committed before relaunch",
                   lambda: client.snapshot(workspace, session)["last_output"] == "Displayed once.")
        partitioned = False
        stdout, _ = client.cli(workspace, *args, token=connection["token"])
        replayed = json.loads(stdout)
        assert replayed["replayed"] and replayed["receipt"] == committed[0]["receipt"]
        assert replayed["state"]["turn"] == question["turn"] and not replayed["state"]["questions"]
        client.provider.assert_idle(duration=0.2)
    print("Relaunched clients recovered a lost initial receipt and a lost reply receipt without repeating either.")


def send_status_and_recovery(client):
    workspace = client.workspace("work-send-status", permissions="full")
    connection = client.connection()
    immediate = "Immediately accepted input"
    delayed = "Healthy send with a delayed acknowledgment"
    queued = "Actually queued input during reply"
    not_sent = "Recover the input with no server receipt"
    lost = "Recover the input whose receipt was lost"
    normal_absent = ("Unconfirmed send", "Pending inputs", "You · Sending")
    commands = {}
    acknowledgements = {}
    faults = {delayed: "hold", not_sent: "drop", lost: "lose_receipt"}
    arrived, release = threading.Event(), threading.Event()

    def route(method, path, headers, body):
        authorized = {name: headers[name] for name in ("Authorization", "Content-Type") if name in headers}
        command = None
        if method == "POST" and urlsplit(path).path.endswith("/commands"):
            candidate = json.loads(body)
            if candidate["type"] == "send":
                command = candidate
                prompt = command["text"]
                commands.setdefault(prompt, []).append(command)
                fault = faults.get(prompt)
                if fault == "hold":
                    arrived.set()
                    assert release.wait(TIMEOUT), "The acceptance test did not release its held send"
                elif fault == "drop":
                    return None
        response = local_request(connection["address"], method, path,
                                 body=body or None, headers=authorized)
        if command is not None:
            acknowledgements.setdefault(prompt, []).append(response.as_json())
            if fault == "lose_receipt":
                return None
        return response

    def verify_request(call, prompt):
        messages = json.dumps(call.request["messages"], ensure_ascii=False)
        assert messages.count(prompt) == 1, messages

    def recover(terminal, prompt, action):
        terminal.expect("Unconfirmed send")
        focus_action(terminal, "Unconfirmed send")
        terminal.press("\r")
        terminal.expect("Unconfirmed commands", also=(prompt,))
        terminal.press("\r")
        terminal.expect("Recover command", also=(action,))
        terminal.press("\r")

    with http_fixture(route, observe_from=connection["address"]) as proxy:
        with client.terminal(workspace, "--remote", proxy, "--workspace", str(workspace),
                             "--token", connection["token"]) as terminal:
            terminal.expect("New session", state="Ready")
            terminal.submit(immediate)
            call = client.provider.next(immediate)
            verify_request(call, immediate)
            call.text("Immediate delivery completed.")
            terminal.expect("Immediate delivery completed.", state="Finished", absent=normal_absent)
            session = client.session(workspace)
            receipt = acknowledgements[immediate][0]["receipt"]
            verify_delivered_once(client, workspace, session, receipt, immediate, "Immediate delivery completed.")

            # Hold an HTTP send before the service has accepted it. Observe
            # several actual terminal frames for at least 300 ms, rather than
            # trying to reproduce a race by assuming a network duration.
            try:
                terminal.submit(delayed)
                assert arrived.wait(TIMEOUT), "The delayed send never reached the fixture"
                terminal.expect("Sending")
                deadline = time.monotonic() + 0.3
                while True:
                    screen = terminal.request("screen")["screen"]
                    assert "Sending" in screen and not any(label in screen for label in normal_absent), screen
                    assert delayed not in screen, screen
                    if time.monotonic() >= deadline:
                        break
                    time.sleep(0.04)
                assert client.snapshot(workspace, session)["pending_inputs"] == 0
                client.provider.assert_idle()
            finally:
                faults.pop(delayed, None)
                release.set()

            busy = client.provider.next(delayed)
            verify_request(busy, delayed)
            terminal.expect(delayed, state="Waiting for model", absent=normal_absent)
            # Actual queueing remains distinct from a healthy in-flight send.
            terminal.type(queued)
            terminal.press("\x1b\r")
            terminal.expect(queued, state="Queued · next Turn",
                            also=("Pending inputs", "E edit", "Del remove"),
                            absent=("Unconfirmed send",))
            queue_receipt = queued_receipt(client, workspace, session, queued)
            assert_delivery(client, workspace, session, queue_receipt, "queued")
            busy.text("Delayed delivery completed.")
            call = client.provider.next(queued)
            verify_request(call, queued)
            call.text("Actual queue completed.")
            terminal.expect("Actual queue completed.", state="Finished", absent=normal_absent)
            verify_delivered_once(client, workspace, session, queue_receipt, queued, "Actual queue completed.")
            delayed_receipt = acknowledgements[delayed][0]["receipt"]
            assert_delivery(client, workspace, session, delayed_receipt, "accepted")
            query = urlencode({"workspace": workspace, "agent": "main"})
            history = client.request("GET", f"/sessions/{session}/history?{query}").as_json()["entries"]
            assert sum(entry["type"] == "user" and entry["text"] == delayed for entry in history) == 1, history

            # A transport failure before commitment keeps the saved intent
            # recoverable. Verify the absence of a receipt before retrying it.
            terminal.submit(not_sent)
            terminal.expect("Unconfirmed send", also=(not_sent,))
            missing_id = commands[not_sent][0]["command_id"]
            assert read_receipt(client, workspace, session, missing_id).status == 404
            client.provider.assert_idle(duration=0.2)
            recover(terminal, not_sent, "Check server receipt")
            terminal.expect("Receipt missing")
            faults.pop(not_sent)
            recover(terminal, not_sent, "Retry exact command")
            call = client.provider.next(not_sent)
            verify_request(call, not_sent)
            call.text("Missing receipt recovered.")
            terminal.expect("Missing receipt recovered.", state="Finished", absent=normal_absent)
            receipt = acknowledgements[not_sent][0]["receipt"]
            assert receipt["command_id"] == missing_id
            assert all(command == commands[not_sent][0] for command in commands[not_sent])
            verify_delivered_once(client, workspace, session, receipt, not_sent, "Missing receipt recovered.")

            # Lose a response after the service has committed the command.
            # Recovery must reconcile that receipt instead of executing again.
            terminal.submit(lost)
            call = client.provider.next(lost)
            verify_request(call, lost)
            terminal.expect("Unconfirmed send")
            receipt = acknowledgements[lost][0]["receipt"]
            call.text("Lost receipt recovered.")
            terminal.expect("Lost receipt recovered.", state="Finished", also=("Unconfirmed send",))
            assert_delivery(client, workspace, session, receipt, "accepted")
            faults.pop(lost)
            recover(terminal, lost, "Check server receipt")
            terminal.expect("Lost receipt recovered.", state="Finished", absent=normal_absent)
            assert all(command == commands[lost][0] for command in commands[lost])
            assert all(ack["receipt"] == receipt for ack in acknowledgements[lost])
            verify_delivered_once(client, workspace, session, receipt, lost, "Lost receipt recovered.")
            terminal.exit_cleanly()
    print("Healthy sends showed Sending without a queue row or recovery hint; real queues and missing/lost receipt recovery kept their exact command identities.")


def open_reviewer(terminal):
    screen = terminal.expect("Open agent →", state="main ▾")["screen"]
    terminal.click_text(screen, "Open agent →")
    terminal.expect("reviewer ▾")
    return screen


def delegated_agent_cards(client):
    workspace = client.workspace("work-agent-cards")
    prompt = "Ask the reviewer to check the sample totals"
    instructions = "Review the selected material independently."
    task = "Check only the forwarded sample"
    initial = "Reviewer is checking the sample"
    conclusion = "Reviewer confirmed the totals"
    reply = f"{initial}\n\n{conclusion}"
    progress = "The reviewer is checking the totals."
    final = "The review is complete. The totals match."
    card = "Agent reviewer"
    delivery = "Delegated"
    screens = []

    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.request("resize", rows=32, cols=140)
        terminal.submit(prompt)
        parent, child, request = delegate_reviewer(client.provider, prompt, instructions, task)
        session = client.session(workspace)

        def reviewer_snapshot():
            return client.snapshot(workspace, session, "reviewer")

        terminal.type("parent draft to keep")
        menu = open_reviewer(terminal)
        terminal.expect("Agent main · Task", state=task, also=(request, "Subagent reviewer", "Assigned by @main"))
        assert task in menu, menu
        screens.append(("Switching to the active reviewer with a parent draft", menu))
        terminal.type("reviewer draft to keep")
        terminal.press("\x1b[1;3D")
        original_draft = terminal.expect("parent draft to keep", state="main ▾")["screen"]
        assert "reviewer draft to keep" not in original_draft
        terminal.press("\x1b[1;3D")
        terminal.expect("reviewer draft to keep", state="reviewer ▾")
        terminal.press("\x1b[1;3D")
        terminal.expect("parent draft to keep", state="main ▾")
        terminal.press("\x03")
        client.provider.assert_idle()

        with child.streaming_text(initial, f"\n\n{conclusion}"):
            parent.text(progress)
            terminal.expect(card, state=progress)
            client.provider.assert_idle()
            open_reviewer(terminal)
            attached = terminal.expect(initial, state="Reply")["screen"]
            assert attached.count(initial) == 1 and "reviewer draft to keep" in attached, attached
            screens.append(("Attaching to a reviewer mid-reply", attached))
            terminal.press("\x1b[1;3D")
            terminal.expect(card, state="main ▾", also=(progress,))
            terminal.press("\x0f")
            expanded = terminal.expect("Requested task", also=(task, instructions))["screen"]
            assert conclusion not in expanded, expanded
            screens.append(("Expanded delegation while the reviewer is working", expanded))
            terminal.click_text(expanded, delivery)
            collapsed = terminal.expect(card, absent=("Requested task",))["screen"]
            screens.append(("Collapsed delegation", collapsed))
            terminal.click_text(collapsed, delivery)
            terminal.expect("Requested task")
            terminal.press("\x0f")
            terminal.expect(card, absent=("Requested task",))

        eventually("reviewer to settle independently", lambda: (
            (reviewer := reviewer_snapshot())["status"] == "idle" and reviewer["last_output"] == reply
        ))
        result = client.provider.delegation_result("reviewer", request, reply)
        heading = "Agent reviewer · Result · completed"
        received = terminal.expect(heading, also=(request, conclusion))["screen"]
        assert received.count(heading) == 1, received
        screens.append(("Automatic result in the parent transcript", received))
        result.expect(progress).text(final)
        terminal.expect(final, state="Finished", also=(heading, conclusion))
        terminal.exit_cleanly()

    with client.terminal(workspace) as reopened:
        reopened.request("resize", rows=44, cols=140)
        reopened.resume(prompt)
        reopened.expect(heading, state=final, also=(request, conclusion, "Finished"))
        reopened.press("/")
        reopened.expect("Actions and Skills")
        reopened.press("\x1b")
        eventually(
            "actions picker to close",
            lambda: (
                screen
                if "Actions and Skills"
                not in (screen := reopened.request("screen")["screen"])
                else None
            ),
        )
        reopened.press("\x0f")
        restored = reopened.expect("Requested task", state=heading, also=(conclusion, final))["screen"]
        assert restored.count(heading) == 1, restored
        screens.append(("Expanded completed Agent card", restored))
        check_agent_reading_position(client, reopened)
        reopened.exit_cleanly()
    client.provider.assert_idle()
    for caption, screen in screens:
        print(f"{caption}\n{screen.rstrip()}")


def markdown_document(client):
    document = MarkdownDocument()
    workspace = client.workspace("markdown-document")
    outer = f"╭─ {document.label} "
    preview = "Markdown preview"
    reply_state = "↓  Reply"
    frames = {}

    def check_preview(screen, complete):
        assert document.heading.lstrip("# ") in screen and document.heading not in screen, screen
        assert document.list_item in screen and document.table not in screen, screen
        assert any("│" in row and all(cell in row for cell in document.columns) for row in screen.splitlines()), screen
        assert all(f"╭─ {language} " in screen for language in document.languages(complete)), screen
        assert not any(marker in screen for marker in (outer, document.fence, "```python")), screen

    def toggle_source(terminal):
        screen = terminal.expect("Enter send", state="Finished")["screen"]
        operate_on_assistant(terminal, screen, document.intro, "Source")

    with client.terminal(workspace) as terminal:
        terminal.request("resize", rows=128, cols=140)
        terminal.expect("New session", state="Ready")
        terminal.submit(document.prompt)
        with document.stream(client.provider) as (opened, inner):
            assert opened.arrived.wait(10), "The provider opener must arrive before its body"
            frames["opener"] = terminal.expect(preview, state=reply_state)["screen"]
            assert document.intro in frames["opener"] and document.code_anchor not in frames["opener"], frames["opener"]
            opened.release.set()
            assert inner.arrived.wait(10), "The provider must pause with the inner fence still open"
            frames["partial"] = terminal.expect(document.code_anchor, state=reply_state)["screen"]
            assert document.trailer not in frames["partial"], frames["partial"]
            check_preview(frames["partial"], complete=False)

        frames["complete"] = terminal.expect(document.trailer, state="Finished")["screen"]
        check_preview(frames["complete"], complete=True)
        terminal.type(document.draft)
        terminal.press("\x10")
        help_screen = terminal.expect(
            "Help and shortcuts", state="Finished", also=(document.draft,)
        )["screen"]
        assert document.draft in help_screen, help_screen
        terminal.press("\x1b")

        def help_closed():
            screen = terminal.request("screen")["screen"]
            if (
                document.draft in screen
                and preview in screen
                and "Finished" in screen
                and "Help and shortcuts" not in screen
            ):
                return screen

        eventually("shortcut help to close without changing the draft", help_closed)
        terminal.press("\x03")
        empty = terminal.expect("Enter send", state="Finished")["screen"]
        assert document.draft not in empty, empty
        toggle_source(terminal)
        frames["source"] = terminal.expect(document.fence, state="Finished")["screen"]
        source = frames["source"]
        assert all(
            marker in source
            for marker in (document.heading, document.table, "```python")
        ), source
        toggle_source(terminal)
        restored = terminal.expect("╭─ python ", state="Finished", also=(preview,))["screen"]
        check_preview(restored, complete=True)
        verification = document.verify(client, workspace)
        terminal.exit_cleanly()

    client.provider.assert_idle()
    for phase, screen in frames.items():
        print(f"Markdown document {phase}\n" + "\n".join(line.rstrip() for line in screen.splitlines() if line.strip()))
    print("Markdown document: " + json.dumps(verification))
    return verification


def skill_real_path(client):
    workspace = client.workspace("Skill project with spaces")
    prompt = "Use the bundled Skill to look up the tools and Skill format titles."
    with client.command(workspace, "run", "--json", prompt) as process:
        call = client.provider.next(prompt)
        names = {tool["name"] for tool in call.request["tools"]}
        assert {"use_skill", "read_file"} <= names
        assert "skill_resources" not in names
        call.tool("use_skill", "enter-docs", skill_name="kuku-docs")
        loaded = client.provider.next("enter-docs")
        content = loaded.tool_result("enter-docs")["content"]
        root = Path(re.search(r"<!-- loaded: (.+?) -->", content).group(1))
        assert root.is_absolute() and (root / "SKILL.md").is_file()
        cache = client.home / "skill-resources" / "kuku-docs"
        assert cache.is_dir() and root.parent.samefile(cache), (root, cache)
        files = [("tools-page", "tools.md"), ("skill-page", "skill-format.md")]
        loaded.reply([
            {"type": "toolCall", "id": call_id, "name": "read_file",
             "arguments": {"path": str(root / "references/docs/en/reference" / file), "limit": 7}}
            for call_id, file in files
        ])
        pages = client.provider.next("skill-page")
        pages.expect_tool_output("tools-page", "# Tools")
        pages.expect_tool_output("skill-page", "# Skill format")
        pages.text("Tools; Skill format")
        stdout, _ = client.finish(process)
    assert json.loads(stdout)["response"] == "Tools; Skill format"
    assert not (workspace / "references").exists()
    client.provider.assert_idle()
    print("The CLI loaded one Skill and read two real reference paths in one tool batch.")


def project_memory(client):
    workspace = client.workspace("work-memory", permissions="ask")
    provider = client.provider
    down = "\x1b[B"
    first = "Always include the median in build reports"
    proposal = "Always include the build count"
    rejected = "Always include the oldest build"
    replacement = "Always include p95 in build reports"

    def on_disk(note):
        paths = [client.home / "memory.md", *(client.home / "p").rglob("memory.md")]
        return any(path.is_file() and note in path.read_text(encoding="utf-8") for path in paths)

    def update(terminal, call_id, note, *, suffix="", approval=None, blocked=False):
        terminal.submit(note + suffix)
        call = provider.next(note + suffix)
        assert any(tool["name"] == "update_memory" for tool in call.request["tools"])
        call.tool("update_memory", call_id, text=note, quote=note)
        if approval:
            terminal.expect("Tool approvals (1) · Tab Review")
            terminal.press("\t")
            terminal.expect("y  Allow once", also=("n  Deny", "update_memory", note))
            assert not on_disk(note)
            terminal.press(approval)
        result = provider.next(call_id)
        if approval == "y":
            terminal.type("keep my draft")
        result.tool_result(call_id, error=blocked)
        if blocked:
            assert not on_disk(note)
        result.text(f"Processed {call_id}.")
        terminal.expect(f"Processed {call_id}.")

    def confirm(terminal, keys, title, *details):
        terminal.press("/memory\r" + keys)
        terminal.expect(title, also=("Enter Confirm", *details))
        terminal.press("\r")

    def confirm_edit(terminal, title, *previous):
        terminal.submit(replacement)
        guard = "Release Enter or press Tab"
        terminal.expect(title, also=(guard, replacement, *previous), absent=("Enter Confirm",))
        terminal.press("\r")
        # Wait for the Tab redraw so the extra Enter has definitely been handled.
        terminal.press("\t")
        terminal.expect(title, also=("Enter Confirm", replacement, *previous), absent=(guard,))
        assert not on_disk(replacement) and all(on_disk(note) for note in previous)
        terminal.press("\r")

    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        update(terminal, "deny-note", "Always include the branch", approval="n", blocked=True)
        terminal.submit("/perm read-only")
        terminal.expect("Permissions · Read-only")
        update(terminal, "read-only-note", "Always include elapsed time", blocked=True)
        terminal.submit("/perm ask")
        terminal.expect("Permissions · Ask")
        update(terminal, "save-note", first, suffix=". Add the maximum today.", approval="y")
        terminal.expect("Saved · Project · " + first, also=("Memory · /memory",))
        saved = client.snapshot(workspace, client.session(workspace))["memory"]["updates"][-1]
        origin = saved["change"]["origin"]
        assert origin["agent"] == "main" and "maximum today" in origin["excerpt"]
        terminal.press("\x10/memory\r")
        terminal.expect("Evidence · main", also=("maximum today", "U Undo"))
        terminal.press("m")
        terminal.expect("Suggest only")
        terminal.press(down + "\r")
        terminal.expect("Memory · /memory", also=("keep my draft", "Suggest only"), absent=("Enter Apply",))
        terminal.press("\x03")
        terminal.expect("Processed save-note.", absent=("keep my draft",))
        terminal.submit("/perm full")
        terminal.expect("Permissions · Full access")
        update(terminal, "reject-note", rejected)
        terminal.expect("Suggested · Project · " + rejected)
        assert not on_disk(rejected)
        confirm(terminal, "d", "Reject suggestion", rejected)
        terminal.expect("Rejected · Project · " + rejected)
        update(terminal, "accept-note", proposal)
        terminal.expect("Suggested · Project · " + proposal)
        assert not on_disk(proposal)
        with client.terminal(workspace) as observer:
            observer.resume("Always include the branch")
            observer.expect("Suggested · Project · " + proposal)
            observer.press("/memory\r")
            observer.expect("A Accept · D Reject", also=(proposal,))
            confirm(terminal, "a", "Save suggestion", proposal)
            observer.expect("R Show latest changes")
            observer.press("r")
            observer.expect("U Undo", also=(proposal,), absent=("R Show latest changes", "A Accept"))
            observer.press("\x1b")
            observer.expect("Saved · Project · " + proposal, also=("Memory · /memory",), absent=("U Undo",))
            observer.exit_cleanly()
        terminal.expect("Saved · Project · " + proposal)
        assert on_disk(proposal)
        confirm(terminal, "u", "Undo saved change", proposal)
        terminal.expect("Undone · Project · " + proposal)
        terminal.exit_cleanly()

    follow_up = "Compare these builds"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(follow_up)
        call = provider.next(follow_up)
        payload = json.dumps(call.request)
        assert first in payload and all(text not in payload for text in (
            proposal, rejected, "maximum today", "Always include the branch"))
        call.text("Compared the builds.")
        terminal.expect("1 supplied to main", also=("Compared the builds.",))
        terminal.press("/memory\r")
        terminal.expect("Supplied to main (1)", also=(first, "Evidence · main", "maximum today", "Suggest only"))
        terminal.press("\t")
        terminal.expect("On disk", also=(first, "E Correct", "F Forget", "R Reload"))
        terminal.press("e\x03")
        confirm_edit(terminal, "Correct memory", first)
        terminal.expect("Corrected · Project · " + replacement)
        terminal.exit_cleanly()

    client.cli(workspace, "server", "restart")
    with client.terminal(workspace) as terminal:
        terminal.resume(follow_up)
        terminal.expect("Corrected · Project · " + replacement)
        terminal.press("/new\r")
        terminal.expect("New session", state="Ready")
        terminal.submit("Read current report preferences")
        call = provider.next("Read current report preferences")
        payload = json.dumps(call.request)
        assert replacement in payload and first not in payload and proposal not in payload
        call.text("Current preference confirmed.")
        terminal.expect("Current preference confirmed.", also=("1 supplied to main",))
        terminal.press("/memory\r\t")
        terminal.expect("On disk", also=(replacement, "F Forget"))
        terminal.press("f")
        terminal.expect("Forget memory", also=(replacement, "Enter Confirm"))
        terminal.press("\r")
        terminal.expect("Forgotten · Project · " + replacement)
        assert not on_disk(replacement)
        terminal.press("/memory\rm")
        terminal.expect("Suggest only · current", also=("Agent writes off",))
        terminal.press(down + "\r")
        terminal.expect("Memory · /memory", also=("Agent writes off",), absent=("Enter Apply",))
        update(terminal, "disabled-note", "Always include the author", blocked=True)
        terminal.press("/memory\rn")
        terminal.expect("Add project memory")
        confirm_edit(terminal, "Add project memory")
        terminal.expect("Saved · Project · " + replacement)
        assert on_disk(replacement)
        terminal.exit_cleanly()
    provider.assert_idle()
    print("Verified memory permissions, evidence, drafts, suggestions, undo, restart and manual edits.")


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--bridge", required=True, type=Path)
    directory = parser.add_mutually_exclusive_group(required=True)
    directory.add_argument("--directory", type=Path)
    directory.add_argument("--replay-review", type=Path, help="inspect a saved release-review case directory")
    parser.add_argument("--renderings", type=Path, help="write replay frames to this file")
    parser.add_argument("--browser", action="store_true")
    parser.add_argument("--cases", help="run only the comma-separated installed scenarios")
    parser.add_argument("--native-smoke", action="store_true")
    parser.add_argument("--stream-profile", action="store_true")
    parser.add_argument("--upgrade", nargs=2, type=Path, metavar=("OLD_ARCHIVE", "NEW_ARCHIVE"))
    parser.add_argument("--named-output", action="store_true", help="exercise keyboard naming and reopening")
    options = parser.parse_args()
    if options.cases is not None and any((options.native_smoke, options.browser, options.upgrade,
                                          options.named_output, options.stream_profile)):
        parser.error("--cases selects its own installed scenarios")
    if options.native_smoke and any((options.browser, options.upgrade, options.named_output)):
        parser.error("--native-smoke cannot be combined with other scenarios")
    options.binary = options.binary.resolve()
    options.bridge = options.bridge.resolve()
    if options.renderings is not None and options.replay_review is None:
        parser.error("--renderings requires --replay-review")
    if options.replay_review is not None:
        if any((options.cases, options.native_smoke, options.browser, options.upgrade,
                options.named_output, options.stream_profile)):
            parser.error("--replay-review selects its own saved Session")
        client = InstalledClient(options.binary, options.bridge, options.replay_review.resolve(), reopen=True)
        existing_service = client.discovery.is_file()
        try:
            frames = replay_release_review(client)
        finally:
            if not existing_service:
                client.stop()
        output = options.renderings or client.directory / "renderings.json"
        write_renderings(output, frames)
        print(f"Reopened the saved review at {', '.join(frames)} columns. Wrote {output}.")
        return
    options.directory = options.directory.resolve()
    def native(name, operation):
        with InstalledClient(options.binary, options.bridge, options.directory / name) as client:
            operation(client)

    if options.stream_profile:
        native("stream-profile", profile_markdown_stream)
        return
    if options.native_smoke:
        run_cases([
            ("startup-info", lambda: native("startup-info", startup_info)),
            ("composer-actions", lambda: native("composer-actions", composer_actions)),
            ("agent-setup", lambda: native("agent-setup", agent_setup)),
            ("paste", lambda: native("paste", editable_multiline_paste)),
            ("statusline", lambda: native("statusline", configure_statusline)),
            ("first-run", lambda: first_run_credential_repair(options.binary, options.bridge, options.directory / "settings")),
            ("model-setup", lambda: shared_model_editor(options.binary, options.bridge, options.directory / "model-setup")),
        ])
        return
    if options.named_output:
        native("named-output", named_output_cards)
        return
    if options.upgrade:
        native("upgrade", lambda client: installed_upgrade(client, *options.upgrade))
    cases = [(name, lambda name=name, operation=operation: native(name, operation))
             for name, operation in (
                 ("service-lifecycle", lambda client: wait_restart_and_recover_crash(
                     client, *two_workspaces_and_disconnect(client))),
                 ("fast-stream", fast_markdown_stream),
                 ("statusline", configure_statusline),
                 ("permissions", workspace_permissions),
                 ("memory", project_memory),
                 ("questions", inline_questions),
                 ("startup-info", startup_info),
                 ("composer-actions", composer_actions),
                 ("agent-setup", agent_setup),
                 ("interrupt", preserve_draft_after_interrupt),
                 ("job-cleanup", isolated_job_cleanup),
                 ("paste", editable_multiline_paste),
                 ("remote-and-script", lambda client: remote_authorization_and_script_json(
                     client, client.workspace("work-script"))),
                 ("skill-real-path", skill_real_path),
                 ("provider-failure", recover_from_provider_failure),
                 ("lost-receipt", lost_first_receipt),
                 ("send-status", send_status_and_recovery),
                 ("delegated-json", delegated_json),
                 ("agent-cards", delegated_agent_cards),
                 ("dense-transcript", dense_transcript),
                 ("reading-activities", reading_activity_history),
                 ("release-review", release_review),
                 ("markdown", markdown_document),
             )]
    lifecycle = lifecycle_checks(options.binary, options.bridge, options.directory)
    cases.extend([
        ("settings-and-history", lambda: run_cases(lifecycle)),
        ("rendering", lambda: rendering_cases(options.binary, options.bridge, options.directory)),
    ])

    def browser():
        from interactive_browser import browser_handoff
        native("browser", browser_handoff)

    if options.cases is not None:
        available = dict([*cases, *lifecycle, ("browser", browser)])
        available[UI_LAB] = lambda: native(UI_LAB, ui_lab)
        names = list(dict.fromkeys(options.cases.split(",")))
        unknown = [name for name in names if name not in available]
        if unknown:
            parser.error(f"unknown installed scenarios {unknown!r}")
        cases = [(name, available[name]) for name in names]
    elif options.browser:
        cases.append(("browser", browser))
    run_cases(cases)


if __name__ == "__main__":
    main()
