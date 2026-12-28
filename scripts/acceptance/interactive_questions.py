"""Exercise asynchronous questions through the installed terminal and service."""

from concurrent.futures import ThreadPoolExecutor
import time

from interactive_fixture import delegate_reviewer, eventually, history
from interactive_permissions import DOWN


def expect_decision(call, question, text, *, default=False):
    tag = "kuku_question_default" if default else "kuku_question_reply"
    envelope = (f'<{tag} request="{question["id"]}" turn="{question["turn"]}" question="{question["text"]}">\n'
                f'{text}\n</{tag}>')
    messages = call.user_texts()
    assert messages.count(envelope) == 1, messages
    assert text not in messages, "The decision also arrived as a normal message"


def reply(client, workspace, session, question, command_id, text, *, channel=None):
    return client.request("POST", f"/sessions/{session}/commands", payload={
        "workspace": str(workspace), "agent": question["agent"], "type": "reply_question",
        "command_id": command_id, "request_id": question["id"], "text": text,
        **({"channel": channel} if channel is not None else {}),
    })


def inline_questions(client):
    workspace = client.workspace("work-questions")
    prompt = "Choose the report timezone"
    question = "报表用哪个时区？"
    options = ["按客户端所在地区的当地时间显示，并在夏令时切换时自动调整", "UTC"]
    draft, answer, final = "unfinished draft", "使用项目时区", "Report prepared."
    provider = client.provider
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        opening = provider.next(prompt)
        terminal.type(draft)
        provider.ask(opening, "timezone", question, options)
        terminal.expect("Tab Reply", also=(draft, question))
        terminal.press("!")
        terminal.expect(draft + "!")
        session = client.session(workspace)
        waiting = eventually("the original Turn to pause", lambda: (
            agent if (agent := client.snapshot(workspace, session))["status"] == "waiting" else None
        ))
        request, = waiting["questions"]
        assert request["options"] == options and request["turn"] == waiting["turn"]
        terminal.request("resize", rows=28, cols=42)
        terminal.press("\t")
        terminal.expect("Enter reply", also=(question, "客户端"), rows=28)
        terminal.type(answer)
        terminal.press("\x1b")
        terminal.expect(draft + "!", also=("Tab Reply",))
        terminal.press("\t")
        terminal.expect(answer, also=("Enter reply",))
        provider.assert_idle(0.15)
        terminal.request("resize", rows=56, cols=120)
        terminal.expect(answer, rows=56)
        terminal.press("\r\r")
        continued = provider.next(answer)
        expect_decision(continued, request, answer)
        assert all(draft not in text for text in continued.user_texts())
        continued.text(final)
        screen = terminal.expect(final, also=("Answer", answer, draft + "!", "Turn 1"), absent=("Turn 2",))["screen"]
        assert screen.count(answer) == 1, screen
        terminal.press("\x03")
        terminal.expect(final, absent=(draft,))
        terminal.exit_cleanly()

    agent = client.snapshot(workspace, session)
    assert agent["turn"] == request["turn"] and not agent["questions"] and agent["usage"]["model_requests"] == 3
    entries = history(client, workspace, session)
    assert [e["text"] for e in entries if e["type"] == "user"] == [prompt]
    decision, = [e for e in entries if e["type"] == "question_reply"]
    assert decision["request_id"] == request["id"] and decision["text"] == answer
    summary, = [e for e in entries if e["type"] == "turn_summary"]
    assert decision["turn"] == summary["turn"] == request["turn"] and summary["turn_summary"]["tool_calls"] == 1

    with client.terminal(workspace) as terminal:
        terminal.request("resize", rows=56, cols=120)
        terminal.resume(prompt)
        screen = terminal.expect(final, also=(answer, "Answer"), absent=("Tab Reply", "Turn 2"))["screen"]
        assert screen.count(answer) == 1, screen
        # Reusing a command ID requires the original input channel as well as the answer.
        assert reply(client, workspace, session, request, decision["command_id"], answer).status == 409
        replay = reply(client, workspace, session, request, decision["command_id"], answer,
                       channel="kuku TUI").as_json()
        assert replay["replayed"] and replay["receipt"]["command_id"] == decision["command_id"]
        provider.assert_idle(0.15)
        terminal.submit(answer)
        normal = provider.next(answer)
        assert normal.user_texts().count(answer) == 1
        normal.text("Received the separate message.")
        screen = terminal.expect("Received the separate message.", also=("Turn 2",))["screen"]
        assert screen.count(answer) == 2, screen
        terminal.exit_cleanly()
    entries = history(client, workspace, session)
    assert [e["text"] for e in entries if e["type"] == "user"] == [prompt, answer]
    assert [e for e in entries if e["type"] == "question_reply"] == [decision]
    provider.assert_idle()
    print("One decision continued the original Turn. Reopening, retrying and sending identical ordinary text verified.")
    delegated_questions(client)


def delegated_questions(client):
    workspace = client.workspace("work-optional")
    (workspace / "build.txt").write_text("build 417", encoding="utf-8")
    prompt, result = "Check the release and ask for feedback", "Build number is 417."
    provider = client.provider
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        parent, child, delegation = delegate_reviewer(provider, prompt, "Review the build.", "Read build.txt.")
        parent.text("Review requested.")
        child.tool("ask_user", "language", question="Next report language?", options=["Chinese", "English"],
                   if_unanswered="skip")
        provider.next("language").expect_tool_output("language", "pending").tool("read_file", "build", path="build.txt")
        provider.next("build").expect_tool_output("build", "build 417").text(result)
        returned = provider.delegation_result("reviewer", delegation, result)
        session = client.session(workspace)
        child_state = client.snapshot(workspace, session, "reviewer")
        optional, = child_state["questions"]
        assert child_state["status"] == "idle" and optional["deadline_ms"] is None

        # The parent's approval and the reviewer's question have separate targets.
        terminal.press("/permissions ask\r")
        terminal.expect("Permissions · Ask")
        returned.tool("write_file", "save-build", path="report.txt", content=result)
        terminal.expect("Tool approvals (1) · Tab Review", also=("Shift+Tab Reply",))
        terminal.press("\x1b[Z")
        terminal.expect("Enter reply", also=("Next report language?", "reviewer", "English"))
        terminal.press("\x1b")
        terminal.expect("Shift+Tab Reply", absent=("Enter reply",))
        terminal.press("\t")
        terminal.expect("n  Deny", also=("Tool approval", "report.txt"))
        terminal.press("n")
        denied = provider.next("save-build")
        assert "denied" in denied.tool_result("save-build", error=True)["content"]
        assert not (workspace / "report.txt").exists()
        assert client.snapshot(workspace, session, "reviewer")["questions"] == [optional]
        terminal.press("/permissions full\r")
        terminal.expect("Permissions · Full access")
        provider.ask(denied, "format", "Which format?", ["JSON", "CSV"])
        required, = client.snapshot(workspace, session)["questions"]
        terminal.expect("Tab Reply", also=("Which format?",), absent=("Shift+Tab Reply",))
        terminal.press("\t")
        terminal.expect("Enter reply", also=("CSV",))
        terminal.press("\t")
        terminal.expect("Next report language?", also=("reviewer", "English"))
        terminal.press("\x1b[Z")
        terminal.expect("Enter reply", also=("CSV",), absent=("English",))
        terminal.press(DOWN + DOWN + "\r")
        continued = provider.next("CSV")
        expect_decision(continued, required, "CSV")
        continued.text("Build 417 delivered.")
        terminal.expect("Build 417 delivered.", also=("Tab Reply",))
        terminal.exit_cleanly()
    client.cli(workspace, "server", "restart")
    with client.terminal(workspace) as terminal:
        terminal.resume(prompt)
        terminal.expect("Tab Reply", also=("reviewer",))
        terminal.press("\t")
        terminal.expect("Next report language?", also=("English",))
        terminal.press("\x1b")
        terminal.expect("Tab Reply")
        provider.assert_idle(0.2)
        terminal.press("\t")
        terminal.expect("Enter reply")
        terminal.submit("Bilingual")
        awakened = provider.next("Bilingual")
        expect_decision(awakened, optional, "Bilingual")
        awakened.text("Preference received.")
        eventually("the original reviewer alone to resume", lambda: (
            client.snapshot(workspace, session, "reviewer")["last_output"] == "Preference received."
        ))
        assert client.snapshot(workspace, session)["last_output"] == "Build 417 delivered."
        assert not client.snapshot(workspace, session, "reviewer")["questions"]
        provider.assert_idle(0.2)
        terminal.exit_cleanly()
    print("Required choice preceded older feedback. Late feedback woke only the original reviewer after restart.")


def question_timeout(client):
    workspace = client.workspace("work-question-timeout")
    provider = client.provider
    prompt = "Wait for review and choose a label"
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(prompt)
        parent, child, delegation = delegate_reviewer(provider, prompt, "Check the name.", "Ask which name.")
        provider.ask(child, "review-name", "Which name?", ["Alex", "Sam"])
        started_ms = time.time_ns() // 1_000_000
        provider.ask(parent, "label", "Which label?", ["gamma", "omega"], if_unanswered="use_first")
        session = client.session(workspace)
        required, = client.snapshot(workspace, session, "reviewer")["questions"]
        original, = client.snapshot(workspace, session)["questions"]
        assert started_ms <= original["deadline_ms"] - 30_000 <= time.time_ns() // 1_000_000
        terminal.expect("Tab Reply", also=("Question 1/2", "Option 1 in"))
        terminal.press("\t")
        terminal.expect("Enter reply", also=("omega",))
        terminal.type("late")
        extended = eventually("first typed input to extend the deadline", lambda: next(
            (q for q in client.snapshot(workspace, session)["questions"] if q["extended"]), None))
        assert extended["deadline_ms"] - original["deadline_ms"] == 30_000
        terminal.press("-draft")
        terminal.expect("late-draft")
        # Bound the wait independently of the service's wall-clock deadline.
        # The first provider request must be the permitted assumption.
        default = provider.next(timeout=90)
        assert default.received_ms >= extended["deadline_ms"]
        print(f'Deadline {extended["deadline_ms"]} ms, next provider request {default.received_ms} ms.')
        expect_decision(default, original, "gamma", default=True)
        default.text("Using the default label.")
        terminal.expect("Closed · draft kept", also=("late-draft",))
        terminal.press("\r")
        terminal.expect("Tab Reply", absent=("late-draft",))
        terminal.press("\t")
        terminal.expect("Enter reply", also=("Which name?",))
        terminal.press("\t")
        terminal.expect("Closed · draft kept", also=("late-draft",))
        terminal.press("\x1b")
        terminal.expect("Tab Reply")
        assert reply(client, workspace, session, original, "late", "omega").status == 409
        entries = history(client, workspace, session)
        assumed, = [e for e in entries if e["type"] == "question_defaulted"]
        assert assumed["request_id"] == original["id"] and assumed["text"] == "gamma"
        assert not any(e["type"] == "question_reply" for e in entries)
        assert client.snapshot(workspace, session, "reviewer")["questions"] == [required]
        provider.assert_idle(0.2)

        def compete(name):
            return reply(client, workspace, session, required, name, name)

        with ThreadPoolExecutor(max_workers=2) as pool:
            left, right = pool.map(compete, ["Alice", "Bob"])
        assert sorted([left.status, right.status]) == [200, 409]
        winner = "Alice" if left.status == 200 else "Bob"
        continued = provider.next(winner)
        expect_decision(continued, required, winner)
        continued.text("Name resolved.")
        provider.delegation_result("reviewer", delegation, "Name resolved.").text("Review complete.")
        terminal.expect("Review complete.", also=("Assumed",))
        provider.assert_idle(0.2)
        terminal.exit_cleanly()
    print("Typing extended the real deadline once. A default kept the draft and only one competing reply resumed review.")
