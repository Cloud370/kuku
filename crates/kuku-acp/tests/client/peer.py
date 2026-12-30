"""Independent, strict newline-delimited ACP v1 stdio agent for client tests."""

import json
import os
from pathlib import Path
import sys
import time


def send(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)


def receive():
    frame = json.loads(input())
    assert frame.pop("jsonrpc") == "2.0"
    return frame


def update(session, text, kind="agent_message_chunk"):
    send(method="session/update", params={
        "sessionId": session,
        "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}},
    })


def permission(session):
    send(method="session/request_permission", id="permission", params={
        "sessionId": session,
        "toolCall": {"toolCallId": "write-1", "title": "Write a file"},
        "options": [{"name": "Allow once", "kind": "allow_once", "optionId": "once"}],
    })


def check_permission(selected=False):
    result = {"outcome": "selected", "optionId": "once"} if selected else {"outcome": "cancelled"}
    assert receive() == {"id": "permission", "result": {"outcome": result}}


def prompt(request, session, text):
    with open("calls", "a", encoding="utf8") as calls:
        print(text, file=calls)
    if text == "crash":
        sys.exit(1)
    if text == "hang":
        time.sleep(60)
    if text == "mispaired":
        send(id=str(request), result={"stopReason": "end_turn"})
        return
    if text == "huge":
        print("x" * (8 * 1024 * 1024 + 1), flush=True)
        return
    if text == "partial":
        sys.stdout.write('{"jsonrpc":"2.0"')
        sys.exit(1)
    if text == "error":
        send(id=request, error={"code": -32602, "message": sys.argv[2]})
        return
    if text in ("withdraw", "stop-early"):
        permission(session)
        if text == "withdraw":
            send(method="$/cancel_request", params={"requestId": "permission"})
            check_permission()
            permission(session)
            send(method="$/cancel_request", params={"requestId": "unrelated"})
            update(session, "decide now")
            check_permission(selected=True)
        else:
            send(id=request, result={"stopReason": "cancelled"})
            check_permission()
            return
    if text in ("wait", "approve", "default"):
        permission("another-session")
        check_permission()
        if text == "approve":
            valid = {"name": "Allow once", "kind": "allow_once", "optionId": "once"}
            for options in ([], [{"optionId": "once"}], [dict(valid, kind=None)],
                            [dict(valid, name="")], [valid, dict(valid, kind="reject_once")]):
                send(method="session/request_permission", id="permission", params={
                    "sessionId": session, "toolCall": {"toolCallId": "invalid"}, "options": options,
                })
                check_permission()
        permission(session)
        if text == "wait":
            assert receive() == {"method": "session/cancel", "params": {"sessionId": session}}
            check_permission()
            Path("cancelled").touch()
            send(id=request, result={"stopReason": "cancelled"})
            return
        check_permission(text == "approve")
    send(id=request, method="fs/read_text_file", params={"sessionId": session, "path": "/secret"})
    rejected = receive()
    assert rejected["id"] == request and rejected["error"]["code"] == -32601
    update(session, "private thoughts", "agent_thought_chunk")
    update("another-session", "unrelated text")
    update(session, "Reply ")
    update(session, "x" * 40000 if text == "long" else text)
    send(id=request, result={"stopReason": "max_tokens" if text == "limited" else "end_turn"})


def main():
    mode = sys.argv[1]
    assert os.environ["PEER_EXPLICIT"] == "private child value"
    assert "CARGO_MANIFEST_DIR" not in os.environ
    first = receive()
    assert first["method"] == "initialize"
    assert first["params"]["protocolVersion"] == 1
    assert first["params"]["clientCapabilities"] == {"session": {"configOptions": {"boolean": {}}}}
    caps = {"loadSession": mode == "normal"}
    if mode in ("resume-only", "reject-close"):
        caps["sessionCapabilities"] = {"options": {}, "list": {}, "resume": {}, "close": {}}
    if mode == "wrong-workspace":
        caps["sessionCapabilities"] = {"list": {}}
    if mode == "options-only":
        caps["sessionCapabilities"] = {"options": {}, "list": None, "resume": None, "close": None}
    send(id=first["id"], result={
        "protocolVersion": 2 if mode == "wrong-version" else 1,
        "agentCapabilities": caps,
        "agentInfo": {"name": mode, "version": "1"},
    })
    previous = first["id"]
    opened = set()
    reject_close = mode == "reject-close"
    while True:
        frame = receive()
        request, method, params = frame["id"], frame["method"], frame["params"]
        assert request > previous
        previous = request
        if method in ("session/new", "session/load", "session/resume", "session/options", "session/list"):
            assert os.path.isabs(params["cwd"]) and os.path.samefile(".", params["cwd"])
        if method == "session/list":
            if mode == "wrong-workspace":
                row = {"sessionId": "elsewhere", "cwd": os.path.join(params["cwd"], "other")}
                send(id=request, result={"sessions": [row]})
                continue
            assert mode == "resume-only"
            if "cursor" in params:
                assert params["cursor"] == "opaque/ +="
                send(id=request, result={"sessions": [], "nextCursor": None})
            else:
                row = {"sessionId": "loaded", "cwd": params["cwd"]}
                send(id=request, result={"sessions": [row], "nextCursor": "opaque/ +="})
        elif method == "session/options":
            assert mode in ("resume-only", "options-only")
            assert set(params) <= {"cwd", "sessionId"}
            if "sessionId" in params:
                assert mode == "resume-only" and params["sessionId"] == "loaded"
            value = "saved" if "sessionId" in params else "default"
            send(id=request, result={"configOptions": [{
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": value, "options": [{"value": value, "name": value}],
            }]})
        elif method == "session/close":
            assert "close" in caps["sessionCapabilities"]
            assert set(params) == {"sessionId"} and params["sessionId"] in opened
            if reject_close:
                reject_close = False
                send(id=request, error={"code": -32603, "message": "retry"})
                continue
            opened.remove(params["sessionId"])
            send(id=request, result={})
        elif method in ("session/new", "session/load", "session/resume"):
            assert params["mcpServers"] == []
            setup = {"configOptions": []}
            if method == "session/load":
                assert caps["loadSession"]
                update(params["sessionId"], "history")
            elif method == "session/resume":
                assert "resume" in caps["sessionCapabilities"] and params["sessionId"] == "loaded"
                if params["sessionId"] in opened:
                    send(id=request, error={"code": -32600, "message": "busy"})
                    continue
            else:
                setup["sessionId"] = "fresh"
            opened.add(setup.get("sessionId") or params["sessionId"])
            send(id=request, result=setup)
        elif method == "session/set_config_option":
            if isinstance(params["value"], bool):
                assert params["type"] == "boolean"
            send(id=request, result={"configOptions": [
                {"id": params["configId"], "currentValue": params["value"]},
            ]})
        else:
            assert method == "session/prompt"
            assert params["sessionId"] in opened
            assert set(params) == {"sessionId", "prompt"}
            block, = params["prompt"]
            assert block["type"] == "text"
            prompt(request, params["sessionId"], block["text"])


try:
    main()
except EOFError:
    Path("closed").touch()
