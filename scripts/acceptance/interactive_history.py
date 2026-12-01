"""Exercise conversation switches and their optional workspace effects through the installed TUI."""

import json
import sys
from urllib.parse import urlencode

from interactive_fixture import eventually, is_composer_heading


def expect_draft(terminal, prompt, reply, replaced_reply):
    screen = terminal.expect(reply, state="Finished", also=("Draft",), absent=(replaced_reply,))["screen"]
    rows = screen.splitlines()
    heading = next(index for index, row in enumerate(rows) if is_composer_heading(row))
    assert prompt in "\n".join(rows[heading:]), screen
    return screen


def open_branches(terminal):
    screen = terminal.expect("Messages")["screen"]
    terminal.click_text(screen, "Messages")
    picker = terminal.expect("Conversation branches", state="Active messages")["screen"]
    terminal.click_text(picker, "Conversation branches")
    return terminal.expect("Conversation history")["screen"]


def paginated_rewind(client):
    workspace = client.workspace("work-rewind-history")
    prompts = [f"HISTORY-PAGE-USER-{index:02d}" for index in range(1, 27)]
    replies = [f"HISTORY-PAGE-ANSWER-{index:02d}" for index in range(1, 27)]
    query = {"workspace": workspace, "agent": "main", "limit": 48}

    def history():
        return client.request("GET", f"/sessions/{session}/history?{urlencode(query)}").as_json()

    def oldest_message(terminal):
        terminal.press("/tree\r")
        terminal.expect("Conversation history", also=(f"Preview  ·  Turn {len(prompts)}", prompts[-1]))
        for turn in range(len(prompts) - 1, 0, -1):
            terminal.press("\x1b[A")
            screen = terminal.expect(f"Preview  ·  Turn {turn}", also=(prompts[turn - 1],))["screen"]
        return len(prompts) - 1, screen

    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        first_id = None
        for prompt, reply in zip(prompts, replies):
            terminal.submit(prompt)
            client.provider.next(prompt).text(reply)
            terminal.expect(reply, state="Finished")
            if first_id is None:
                session = client.session(workspace)
                first_id = next(entry["id"] for entry in history()["entries"]
                                if entry["type"] == "user" and entry["text"] == prompt)
        terminal.exit_cleanly()
    before = history()
    assert before["next_before"] is not None
    assert all(entry["id"] != first_id for entry in before["entries"])
    with client.terminal(workspace) as terminal:
        terminal.resume(prompts[0])
        terminal.expect(replies[-1], state="Finished")
        cancelled_steps, cancelled = oldest_message(terminal)
        assert cancelled_steps > 0
        terminal.press("\x1b")
        terminal.expect("Finished", absent=("Conversation history",))
        assert history() == before, "Browsing and cancelling rewind changed durable history"
        client.provider.assert_idle()
        confirmed_steps, selected = oldest_message(terminal)
        terminal.press("\r\r")
        confirmation = terminal.expect("Switch to Turn 1", also=(prompts[0], "Tab then Enter Switch"))["screen"]
        assert history() == before, "Repeated Enter crossed the branch preview"
        terminal.press("\t\r")
        terminal.expect(replies[0], state="Finished", also=("Enter send",), absent=(replies[-1], "Draft"))
        rewound = history()
        assert [entry["id"] for entry in rewound["entries"] if entry["type"] == "user"] == [first_id]
        terminal.submit("Continue after the earliest paginated rewind")
        call = client.provider.next("Continue after the earliest paginated rewind")
        context = json.dumps(call.request["messages"])
        assert prompts[0] in context and replies[0] in context
        assert all(text not in context for text in prompts[1:] + replies[1:])
        call.text("The earliest message was selected across history pages.")
        terminal.press("\x1b[1;5F")
        terminal.expect("The earliest message was selected across history pages.", state="Finished")
        terminal.exit_cleanly()
    client.provider.assert_idle()
    (client.directory / "rewind-history.json").write_text(json.dumps({
        "session": session, "committed_messages": len(prompts) + len(replies),
        "initial_next_before": before["next_before"], "target_event_id": first_id,
        "cancelled_page_steps": cancelled_steps, "confirmed_page_steps": confirmed_steps,
        "cancelled_selection_screen": cancelled, "confirmed_selection_screen": selected,
        "confirmation_screen": confirmation,
        "discarded_content_in_next_request": any(text in context for text in prompts[1:] + replies[1:]),
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Rewind loaded beyond 48 committed messages, cancelled safely and confirmed the exact earliest event.")


def rewind_failed_input(client):
    for name, key in (("enter", "\r"), ("alt-enter", "\x1b[13;3u")):
        workspace = client.workspace(f"work-rewind-failed-{name}")
        first = "Retain the successful turn before the failure"
        prior_reply = "This earlier answer stays in the conversation."
        failed = "Resend this input after rewinding the interrupted turn"
        with client.terminal(workspace) as terminal:
            terminal.expect("New session", state="Ready")
            terminal.submit(first)
            client.provider.next(first).text(prior_reply)
            terminal.expect(prior_reply, state="Finished")
            session = client.session(workspace)

            terminal.submit(failed)
            client.provider.next(failed).fail()
            retry_banner = "F2 Continue"
            terminal.expect(retry_banner, state="Model request failed",
                            also=("Reply interrupted", "HTTP 400", "Enter queue only"))
            terminal.press("/rewind\r")
            terminal.expect("Enter Edit · Esc Back", also=(failed,))
            terminal.press("\r")
            screen = terminal.expect("Editing past message", also=(failed, retry_banner))["screen"]
            assert client.snapshot(workspace, session)["status"] == "interrupted"
            rows = screen.splitlines()
            heading = next(index for index, row in enumerate(rows) if is_composer_heading(row))
            assert failed in "\n".join(rows[heading:]), screen
            client.provider.assert_idle(duration=0.2)
            terminal.press("\r\r")
            terminal.expect("Tab then Enter to send", also=("Editing past message",))
            assert client.snapshot(workspace, session)["status"] == "interrupted"
            client.provider.assert_idle(duration=0.2)
            terminal.press("\t")
            terminal.press(key)
            call = client.provider.next(failed)
            context = json.dumps(call.request["messages"])
            assert prior_reply in context and context.count(failed) == 1
            call.text("The rewound input was sent once.")
            terminal.expect("The rewound input was sent once.", state="Finished")
            terminal.exit_cleanly()
        client.provider.assert_idle()
    print("After a provider HTTP 400, rewind restored the draft; Enter and Alt+Enter sent it without Continue.")


def rewind_files(client):
    workspace = client.workspace("work-rewind-files")
    notes = workspace / "notes.txt"
    created = workspace / "created.txt"
    script_only = workspace / "script-only.txt"
    command_only = workspace / "command-only.txt"
    first, second = "Set up the original workspace notes", "Change the workspace for the next report"

    def switch_to(terminal, turn, *, steps=()):
        open_branches(terminal)
        terminal.expect("Conversation history", also=("Preview  ·  Turn 2",))
        for step in steps:
            terminal.press(step)
        terminal.expect(f"Preview  ·  Turn {turn}")
        terminal.press("\r")
        return terminal.expect(f"Switch to Turn {turn}", also=("Enter Switch",))["screen"]

    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.submit(first)
        client.provider.next(first).tool("write_file", "base-notes", path=notes.name, content="original\n")
        client.provider.next("base-notes").text("Original workspace note recorded.")
        terminal.expect("Original workspace note recorded.", state="Finished")

        terminal.submit(second)
        client.provider.next(second).tool(
            "edit_file", "change-notes", path=notes.name, old_text="original", new_text="updated\nextra",
        )
        client.provider.next("change-notes").tool(
            "write_file", "create-file", path=created.name, content="one\ntwo\n",
        )
        client.provider.next("create-file").tool(
            "run_js", "script-file", code='return await tools.write_file({path:"script-only.txt",content:"script\\n"});',
        )
        client.provider.next("script-file").tool(
            "run_command", "command-file", program=sys.executable, background=False,
            args=["-c", "from pathlib import Path; Path('command-only.txt').write_bytes(b'command\\n')"],
        )
        client.provider.next("command-file").text("The next report is ready.")
        terminal.expect("The next report is ready.", state="Finished")
        assert notes.read_bytes() == b"updated\nextra\n"
        assert created.read_bytes() == b"one\ntwo\n"
        assert script_only.read_bytes() == b"script\n"
        assert command_only.read_bytes() == b"command\n"

        switch_to(terminal, 2)
        terminal.press(" ")
        empty_preview = terminal.expect("No files to restore.", also=(
            "[ ] Restore files", "Enter Switch",
        ))["screen"]
        terminal.press("\t\r")
        terminal.expect("The next report is ready.", state="Finished", also=("Enter send",), absent=("Switch to Turn 2", "Draft"))
        assert notes.read_bytes() == b"updated\nextra\n" and created.is_file()

        default_screen = switch_to(terminal, 1, steps=("\x1b[A",))
        assert "[ ] Restore files" in default_screen
        terminal.press("\t\r")
        terminal.expect("Original workspace note recorded.", state="Finished", also=("Enter send",), absent=("The next report is ready.", "Draft"))
        assert notes.read_bytes() == b"updated\nextra\n" and created.is_file()
        draft = "Keep my independent draft across branch changes"
        terminal.type(draft)
        saved = switch_to(terminal, 2)
        assert "Keep current files" in saved and "Your draft stays" in saved
        terminal.press("\t\r")
        expect_draft(terminal, draft, "The next report is ready.", "Switch to Turn 2")

        switch_to(terminal, 1, steps=("\x1b[A",))
        terminal.press(" ")
        preview = terminal.expect("[x] Restore files", also=(
            "notes.txt", "Restore   +1 −2", "created.txt", "Remove   +0 −2",
            "Script and shell changes stay as they are.", "Enter Switch",
        ))["screen"]
        terminal.press("\r\r")
        assert notes.read_bytes() == b"updated\nextra\n" and created.is_file()
        terminal.press("\t\r")
        expect_draft(terminal, draft, "Original workspace note recorded.", "The next report is ready.")
        assert notes.read_bytes() == b"original\n" and not created.exists()
        assert script_only.read_bytes() == b"script\n"
        assert command_only.read_bytes() == b"command\n"
        terminal.press("\x03")
        terminal.exit_cleanly()
    client.provider.assert_idle()
    (client.directory / "rewind-files.json").write_text(json.dumps({
        "default": default_screen, "empty_preview": empty_preview,
        "saved_turn": saved, "approved_preview": preview,
        "restored_file": notes.name, "removed_file": created.name,
        "kept_script_file": script_only.name, "kept_command_file": command_only.name,
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    print("Conversation switching kept files by default and applied only the approved native file preview.")


def edit_message_in_transcript(client):
    workspace = client.workspace('work-message-edit')
    (workspace / 'anchor.txt').write_text('Keep the earlier tool result\n', encoding='utf-8')
    first, before_edit, original = (
        'Start the work in the current Turn',
        'Keep this first steering message',
        'Edit this second steering message',
    )
    old_answer = 'Answer to the unedited messages'
    replacement = 'Send the second message with this edit'
    with client.terminal(workspace) as terminal:
        terminal.expect('New session', state='Ready', also=('Enter send',))
        terminal.submit(first)
        opening = client.provider.next(first)
        session = client.session(workspace)
        query = urlencode({'workspace': workspace, 'agent': 'main'})
        path = f'/sessions/{session}'

        def history():
            return client.request('GET', f'{path}/history?{query}').as_json()['entries']

        terminal.submit(before_edit)
        terminal.expect(before_edit, state='Queued · next step')
        terminal.submit(original)
        terminal.expect(original, state='Queued · next step')
        opening.tool('read_file', 'edit-anchor-read', path='anchor.txt')
        client.provider.next().text(old_answer)
        terminal.expect(old_answer, state='Finished', also=('You · Steer · Turn 1',))
        baseline = history()
        user_entries = [entry for entry in baseline if entry['type'] == 'user']
        assert [entry['text'] for entry in user_entries] == [first, before_edit, original]
        assert len({entry['turn'] for entry in user_entries}) == 1
        assert len({entry['id'] for entry in user_entries}) == 3

        def selected_card():
            screen = terminal.request('screen')['screen']
            rows = screen.splitlines()
            return next((text for marker, text in zip(rows, rows[1:]) if '▸ You' in marker), '')

        normal_size = {'rows': terminal.rows, 'cols': terminal.cols}
        terminal.request('resize', rows=17, cols=68)
        terminal.press('\x1b[27u\x1b[27u')
        terminal.expect('↑↓ Select', also=('▸ You',))
        terminal.press('\x1b[A')
        eventually('the preceding steer selected with Up', lambda: before_edit in selected_card())
        terminal.press('\x1b[B')
        eventually('the next steer selected with Down', lambda: original in selected_card())
        terminal.press('\x1b[A\x1b[A')
        eventually('the first message selected with Up', lambda: first in selected_card())
        terminal.press('\x1b[<65;10;5M')
        eventually('wheel scroll moved the selected card offscreen', lambda: not selected_card())
        terminal.press('\r')
        screen = terminal.expect('Editing past message', also=('▸ You', first))['screen']
        rows = screen.splitlines()
        marker = next(index for index, row in enumerate(rows) if '▸ You' in row)
        heading = next(index for index, row in enumerate(rows) if is_composer_heading(row))
        assert marker < heading and first in rows[marker + 1], screen
        assert first in '\n'.join(rows[heading:]), screen
        terminal.press('\x1b[27u')
        terminal.expect(old_answer, absent=('Editing past message', '▸ You'))
        assert history() == baseline
        terminal.request('resize', **normal_size)

        def open_edit(keys):
            terminal.press(keys)
            terminal.expect('Enter Edit · Esc Back', also=(original, old_answer))
            terminal.press('\r')
            screen = terminal.expect('Editing past message', also=(original, old_answer))['screen']
            rows = screen.splitlines()
            heading = next(index for index, row in enumerate(rows) if is_composer_heading(row))
            assert original in '\n'.join(rows[heading:]), screen
            assert history() == baseline
            client.provider.assert_idle()

        open_edit('\x1b[27u\x1b[27u')
        terminal.press('\x1b[27u')
        terminal.expect(old_answer, also=('Enter send',), absent=('Editing past message',))
        assert history() == baseline
        prior_draft = 'Keep this separate unsent draft'
        terminal.type(prior_draft)
        terminal.press('\x10/rewind\r')
        terminal.expect('↑↓ Select', also=('▸ You',))
        terminal.press('\x03')
        terminal.expect(prior_draft, also=(old_answer,), absent=('↑↓ Select', '▸ You'))
        assert history() == baseline
        open_edit('\x10/rewind\r')
        terminal.press('\x1b[27u')
        terminal.expect(prior_draft, also=(old_answer,), absent=('Editing past message',))
        assert history() == baseline
        terminal.press('\x03')
        ready = terminal.expect('Messages', also=(old_answer,))['screen']
        terminal.click_text(ready, 'Messages')
        picker = terminal.expect('Active messages', also=(original,))['screen']
        terminal.click_text(picker, original)
        actions = terminal.expect('Edit message', also=('Open as a draft',))['screen']
        terminal.click_text(actions, 'Edit message')
        terminal.expect('Editing past message', also=('▸ You', original))
        assert history() == baseline
        terminal.press('\x03')
        terminal.submit(replacement)
        call = client.provider.next(replacement)
        terminal.expect('Original branch saved · Open Messages')
        context = json.dumps(call.request['messages'], ensure_ascii=False)
        assert all(text in context for text in (first, before_edit, 'Keep the earlier tool result'))
        assert original not in context and old_answer not in context
        assert context.count(replacement) == 1
        call.text('Answer after the edited message')
        terminal.expect('Answer after the edited message', state='Finished')
        assert [entry['text'] for entry in history() if entry['type'] == 'user'] == [
            first, before_edit, replacement,
        ]
        open_branches(terminal)
        terminal.press('\x1b[27u')
        terminal.expect('› Conversation branches', state='Active messages')
        terminal.press('\r')
        branches = terminal.expect('Saved', state='Conversation history')['screen']
        terminal.click_text(branches, 'Saved')
        terminal.press('\r')
        terminal.expect('Enter Switch')
        terminal.press('\t\r')
        terminal.expect(old_answer, state='Finished', absent=('Answer after the edited message',))
        terminal.exit_cleanly()
    client.provider.assert_idle()
    print('Edited a same-step steering message in place, preserved the earlier message and tool result, and restored the saved branch.')


def cross_session_input_history(client):
    workspace = client.workspace("work-input-history")
    first_line = "交接记录草稿"
    tail = "用这句检索完整的跨会话历史"
    full = first_line + "\n" + "正文" * 6800 + "\n" + tail
    recent = "先确认仓库联系人"
    preserved = "这段还没发送的草稿"

    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.press(f"\x1b[200~{full}\x1b[201~")
        terminal.expect(tail, also=("Draft",))
        terminal.press("\r")
        terminal.expect("Waiting for model")
        client.provider.next(tail).text("已接收多行输入。")
        terminal.expect("已接收多行输入。", state="Finished")
        terminal.submit(recent)
        client.provider.next(recent).text("已接收最近输入。")
        terminal.expect("已接收最近输入。", state="Finished")
        terminal.exit_cleanly()

    client.cli(workspace, "server", "restart")
    with client.terminal(workspace) as terminal:
        terminal.expect("New session", state="Ready")
        terminal.type(preserved)
        terminal.press("\x1b[A")
        terminal.expect(recent, also=("Draft", "Esc restores previous draft"), absent=(preserved,))
        terminal.press("\x1b[B")
        terminal.expect(preserved, absent=(recent,))
        terminal.press("\x1b[1;5A")
        terminal.expect(recent, also=("Draft",))
        terminal.press("\x1b[27u")
        terminal.expect(preserved, absent=(recent,))
        assert len(client.sessions(workspace)) == 1
        client.provider.assert_idle()

        terminal.press("\x10")
        terminal.expect("Help and shortcuts")
        terminal.type("/input")
        terminal.expect("/input-history", also=("Find previously sent inputs",))
        terminal.press("\r")
        terminal.expect("Input history", also=("Type to search",))
        terminal.type(tail)
        terminal.expect(first_line, state="Input history", absent=(recent,))
        terminal.press("\r\r")
        terminal.expect(tail, also=("Draft", "Tab then Enter to send"), absent=("Input history",))
        assert len(client.sessions(workspace)) == 1
        client.provider.assert_idle()
        terminal.press("\x1b[27u\r\r")
        terminal.expect(preserved, also=("Draft", "Tab then Enter to send"), absent=(tail,))
        assert len(client.sessions(workspace)) == 1
        client.provider.assert_idle()
        terminal.press("\x03/input-history\r")
        terminal.expect("Input history")
        terminal.type(tail)
        terminal.press("\r")
        terminal.expect(tail, also=("Draft",), absent=("Input history",))
        terminal.press("\t\r")
        call = client.provider.next(tail)
        body = json.dumps(call.request["messages"], ensure_ascii=False)
        assert json.dumps(full, ensure_ascii=False) in body
        call.text("新 Session 收到了完整输入。")
        terminal.expect("新 Session 收到了完整输入。", state="Finished")
        assert len(client.sessions(workspace)) == 2
        terminal.exit_cleanly()

    other = client.workspace("work-input-history-isolated")
    with client.terminal(other) as terminal:
        terminal.expect("New session", state="Ready", also=("Enter send",))
        terminal.press("/input-history\r")
        terminal.expect("Input history", also=("No matching entries",), absent=(first_line, recent))
        terminal.press("\x1b[27u")
        terminal.exit_cleanly()

    client.provider.assert_idle()
    print("Cross-Session input history restored the draft after restart, searched beyond the preview, and isolated other workspaces.")
