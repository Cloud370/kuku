"""A strict, offline MCP peer. Only the integration test needs Python."""

import json
import os
from pathlib import Path
import sys
import time


def read():
    line = sys.stdin.buffer.readline()
    if not line:
        Path("closed").touch()
        sys.exit()
    message = json.loads(line)
    assert message["jsonrpc"] == "2.0"
    return message


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def request(method):
    msg = read()
    assert msg["method"] == method
    assert msg["id"] not in ids
    ids.add(msg["id"])
    return msg["id"], msg["params"]


def tool(name):
    return {
        "name": name,
        "description": "Test tool",
        "annotations": {"readOnlyHint": True},
        "inputSchema": {
            "type": "object",
            "properties": {"operation": {"type": "string"}},
            "required": ["operation"],
        },
    }


mode, secret = sys.argv[1:]
assert os.environ["MCP_FIXTURE"] == "test-env-secret"
print(secret, file=sys.stderr)
ids = set()
init, params = request("initialize")
assert params["protocolVersion"] == "2025-11-25" and params["capabilities"] == {}
assert params["clientInfo"]["name"] == "kuku"
send(id=init, method="ping")
assert read() == {"jsonrpc": "2.0", "id": init, "result": {}}
send(id=init, result={
    "protocolVersion": {"version": "unknown", "negotiate": "2025-06-18"}.get(
        mode, params["protocolVersion"]
    ),
    "serverInfo": {"name": "fixture", "version": "1"},
    "capabilities": {"tools": {"listChanged": True}},
})
initialized = read()
assert initialized["method"] == "notifications/initialized" and "id" not in initialized
first, params = request("tools/list")
assert "cursor" not in params
cursor = "opaque +/= 2"
send(id=first, result={"tools": [tool("first")], "nextCursor": cursor})
second, params = request("tools/list")
assert params == {"cursor": cursor}
if mode == "oversized":
    sys.stdout.buffer.write(b"x" * (1024 * 1024 + 1))
    sys.stdout.buffer.flush()
    read()
    sys.exit()
page = {"tools": [tool("first" if mode == "duplicate" else "Second.echo")]}
if mode == "cycle":
    page["nextCursor"] = cursor
if mode == "rebind" and Path("revision").exists():
    # Keep launch settings and identity unchanged across the two connections.
    page["tools"].append(tool("added"))
    if Path("revision").read_text() == "changed":
        page["tools"][0]["inputSchema"]["properties"]["extra"] = {"type": "string"}
send(id=second, result=page)
if mode in ("idle-exit", "refresh-exit"):
    import subprocess

    while not Path("exit").exists():
        time.sleep(0.01)
    if mode == "refresh-exit":
        send(method="notifications/tools/list_changed")
        request("tools/list")
    # Hold the pipes open after the server itself has exited.
    child = subprocess.Popen([sys.executable, "-I", "-c", "import time; time.sleep(60)"])
    Path("pids").write_text(f"{os.getpid()} {child.pid}")
    Path("exiting").touch()
    sys.exit()
if mode in ("watch", "burst", "growth", "stall", "empty"):
    while not Path("refresh").exists():
        time.sleep(0.01)
    send(method="notifications/tools/list_changed")
    if mode == "burst":
        send(method="notifications/tools/list_changed")
        stale, params = request("tools/list")
        assert params == {}
        send(id=stale, result={"tools": [tool("stale")]})
        stale, params = request("tools/list")
        assert params == {}
        send(id=stale, result={"tools": [tool("partial")], "nextCursor": cursor})
        stale, params = request("tools/list")
        assert params == {"cursor": cursor}
        send(method="notifications/tools/list_changed")
        send(id=stale, result={"tools": []})
    request_id, params = request("tools/list")
    assert params == {}
    if mode == "stall":
        Path("refreshing").touch()
        cancel = read()
        assert cancel["method"] == "notifications/cancelled"
        assert cancel["params"]["requestId"] == request_id
        Path("cancelled").touch()
        read()
        sys.exit(1)
    if mode == "growth":
        # Even the unchanged tool must be unavailable when this source is excluded.
        tools = [tool("Second.echo")] + [tool(f"item{i}") for i in range(126)]
        send(id=request_id, result={"tools": tools})
    elif mode == "empty":
        send(id=request_id, result={"tools": []})
    else:
        send(id=request_id, result={"tools": [tool("added")], "nextCursor": cursor})
        request_id, params = request("tools/list")
        assert params == {"cursor": cursor}
        updated = tool("Second.echo")
        updated["inputSchema"]["properties"]["extra"] = {"type": "string"}
        send(id=request_id, result={"tools": [updated]})
    # Ping acknowledges that the client returned to the idle loop.
    send(id="updated", method="ping")
    assert read() == {"jsonrpc": "2.0", "id": "updated", "result": {}}
    Path("updated").touch()
if mode == "idle":
    for ping in range(128):
        send(id=1000 + ping, method="ping")
        assert read() == {"jsonrpc": "2.0", "id": 1000 + ping, "result": {}}
    Path("alive").touch()
while True:
    index, params = request("tools/call")
    assert params["name"] == "Second.echo"
    op = params["arguments"]["operation"]
    if op != "argument-echo":
        assert params == {"name": "Second.echo", "arguments": {"operation": op}}
    with Path("calls").open("a", encoding="utf-8") as log:
        print(op, file=log)
    if op == "argument-echo":
        send(id=index, result={"structuredContent": params["arguments"]})
        continue
    if op == "disconnect":
        sys.exit()
    if op in ("wait", "stubborn"):
        cancel = read()
        assert cancel["method"] == "notifications/cancelled"
        assert cancel["params"]["requestId"] == index
        Path("cancelled").touch()
        if op == "stubborn":
            # Force the client to stop and reap this process after its grace period.
            time.sleep(60)
        read()
        sys.exit(1)
    if op == "rpc-error":
        send(id=index, error={"code": -32602, "message": secret})
        continue
    if op in ("structured-large", "multi-frame"):
        size = 6000 if op == "structured-large" else 40000
        send(id=index, result={"structuredContent": {"payload": "x" * size}})
        continue
    if op == "resource":
        send(id=index, result={
            "content": [{"type": "resource_link", "name": "ticket", "uri": "test://42"}],
            "structuredContent": {"ticket": 42},
        })
        continue
    if op == "safe":
        send(id=index, result={"structuredContent": {
            "id": 2**53 - 1, "quoted": '"123456789012345678901234567890"', "fraction": 1.2345678901234567e-30,
        }})
        continue
    if op == "limits":
        send(id=index, result={"structuredContent": {"ids": [-(2**63), 2**64 - 1]}})
        continue
    if op in ("overflow", "underflow", "long"):
        number = {"overflow": 2**64, "underflow": -(2**63) - 1,
                  "long": 123456789012345678901234567890}[op]
        send(id=index, result={"structuredContent": {"items": [{"id": number}]}})
        continue
    if op in ("changed", "broken-refresh"):
        send(method="notifications/tools/list_changed")
    text = [{"type": "text", "text": s} for s in ("first line", "second line")]
    send(id=index, result={
        "content": [] if op == "structured" else text,
        "structuredContent": {"operation": op},
        "isError": op == "tool-error",
    })
    if op == "final-reply":
        sys.exit()
    if op in ("changed", "broken-refresh"):
        request_id, params = request("tools/list")
        assert params == {}
        updated = tool("Second.echo")
        updated["description"] = "Revised definition"
        if op == "broken-refresh":
            send(id=request_id, result={"tools": [updated, updated]})
        else:
            send(id=request_id, result={"tools": [updated]})
