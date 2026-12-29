import copy
import gzip
import hashlib
import json
from pathlib import Path, PureWindowsPath
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from unittest.mock import patch

from benchmark_pi import inspect_pi
from evidence import comparison_path, inspect_sdk, session_events, SessionFacts


class SessionArchiveEvidenceTests(unittest.TestCase):
    def test_logical_digest_covers_split_frames_and_plain_tail(self):
        history = b'{"id":1}\n{"id":2}\n'
        tail = b'{"id":3}\n'
        blocks = [history[:6], history[6:]]
        encoded = [gzip.compress(block) for block in blocks]
        table = b"".join(struct.pack("<II", len(block), len(frame)) for block, frame in zip(blocks, encoded))
        header = struct.pack("<8sIIQQ", b"KUKUJNL1", len(blocks), 0, 2, 0)
        prefix = header + struct.pack("<I", zlib.crc32(table, zlib.crc32(header))) + table
        digest = hashlib.sha256(history + tail).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            journal = Path(directory) / "events.jsonl"
            journal.write_bytes(prefix + b"".join(encoded) + tail)
            self.assertEqual(list(session_events(journal, digest)), [{"id": 1}, {"id": 2}, {"id": 3}])
            broken = bytearray(encoded[0])
            broken[-8] ^= 1
            journal.write_bytes(prefix + broken + encoded[1] + tail)
            with self.assertRaisesRegex(ValueError, "damaged Session archive frame"):
                list(session_events(journal))


class PiEvidenceTests(unittest.TestCase):
    def test_original_prompt_and_completed_tool_continuation_are_required(self):
        messages = [
            {"role": "user", "content": [{"type": "text", "text": "original prompt"}]},
            {"role": "assistant", "content": [{"type": "toolCall", "id": "fixture"},
                                               {"type": "toolCall", "id": "other"}], "stopReason": "toolUse"},
            {"role": "toolResult", "toolCallId": "fixture"},
            {"role": "toolResult", "toolCallId": "other"},
            {"role": "assistant", "content": [], "stopReason": "stop"},
        ]
        with tempfile.TemporaryDirectory() as temporary:
            data = Path(temporary)
            session = data / "sessions" / "fixture.jsonl"
            session.parent.mkdir()

            def write(entries):
                session.write_text("".join(json.dumps({"type": "message", "message": entry}) + "\n" for entry in entries))

            write(messages)
            report = inspect_pi(data, "original prompt")
            self.assertTrue(report["passed"])
            self.assertEqual(report["tool_batches"],
                             {"without_tools": 1, "single_call": 0, "multiple_calls": 1, "max_calls": 2})
            self.assertFalse(inspect_pi(data, "different prompt")["passed"])
            write(messages[:2] + messages[3:])
            self.assertFalse(inspect_pi(data, "original prompt")["passed"])


class Fixture:
    def __init__(self, directory):
        self.directory = directory
        self.data = directory / "session-data"
        self.events = self.data / "p" / "app" / "sessions" / "fixture" / "events.jsonl"
        self.report_path = directory / "sdk-result.json"
        self.records = []
        self.add("session.created", session_id="fixture")
        self.config = {"connection": "fixture", "max_output_tokens": 4096, "no_agents": True}
        self.operation("agent_created", address="main", config=self.config)
        delivery = self.operation("input_delivered", input={"command_id": "input", "target": "main"})
        self.turn = self.operation("inputs_accepted", address="main", receipt_ids=[delivery["id"]])["id"]
        self.add("turn.started", conversation="main", turn=self.turn)
        self.segment = self.add("runtime.context_segment", agent="main")["id"]
        self.admit(0, {"role": "User", "blocks": [{"Text": "private workload must stay in original facts"}]})
        first = self.step("request-1", 1)
        self.args = {"program": "printf", "args": ["done"], "cwd": ".", "timeout": 3}
        self.tool_batch()
        self.output_id = hashlib.sha256(f"main:{self.turn}:call-1".encode()).hexdigest()
        self.output = self.events.parent / "outputs" / f"{self.output_id}.output"
        self.output.parent.mkdir(parents=True)
        metadata = {"complete": True, "stored_bytes": 5, "stdout_bytes": 5, "stderr_bytes": 0,
                    "quota_truncated": False, "cleanup_incomplete": False, "summary": []}
        raw = json.dumps(metadata, separators=(",", ":")).encode()
        header = b"KUKUOUT1" + len(raw).to_bytes(4, "little") + raw
        self.output.write_bytes(header.ljust(4096, b"\0") + b"\1" + (5).to_bytes(4, "little") + b"done\n")
        self.result = {"tool_call_id": "call-1", "status": "ok", "summary": "command finished", "truncated": False,
                       "model_content": "done\n", "structured": {"kind": "command_result", "exit_code": 0,
                       "output_id": self.output_id, "output_ref": {"id": self.output_id, "offset": 0, "bytes": 5},
                       "stdout_bytes": 5, "stderr_bytes": 0, "quota_truncated": False,
                       "cleanup_incomplete": False, "capture_complete": True}}
        self.add("tool.result", conversation="main", turn=self.turn, **self.result)
        self.admit(1, {"role": "Assistant", "blocks": [{"ToolUse": {"id": "call-1", "name": "run_command", "args": self.args}}]})
        self.admit(2, {"role": "User", "blocks": [{"ToolResult": copy.deepcopy(self.result)}]})
        second = self.step("request-2", 3)
        self.model("request-2", "end_turn", "done")
        self.totals = {"input_tokens": 200, "output_tokens": 40, "cache_read_input_tokens": 20,
                       "cache_creation_input_tokens": 0, "model_requests": 2, "unreported_requests": 0}
        self.operation("turn_settled", address="main", status="idle", output="done", error=None,
                       turn=self.turn, usage=self.totals)
        self.operation("session_closed")
        self.report = {"session_id": "fixture", "agent": {"address": "main", "config": self.config,
                       "status": "idle", "pending_inputs": 0, "turn": self.turn, "last_output": "done", "usage": self.totals},
                       "events_path": "/kuku/data/p/app/sessions/fixture/events.jsonl", "last_event_id": len(self.records),
                       "facts": {"tool_calls": 1, "tool_results": 1, "model_responses": 2, "prepared_steps": 2, "turns_completed": 1},
                       "provider_settings": [first, second], "provider_reports": [], "limits": {"max_steps": 12,
                       "max_request_bytes": 65536, "max_context_tokens": 131072, "max_output_tokens": 4096,
                       "automatic_retries": 0},
                       "runtime_completed": True, "error": None, "cleanup": {"closed": True}}

    def add(self, kind, **fields):
        event = {"id": len(self.records) + 1, "kind": kind, "ts": "fixture-time", **fields}
        self.records.append(event)
        return event

    def operation(self, operation, **fields):
        return self.add("runtime.operation", record={"operation": operation, **fields})

    def admit(self, ordinal, message):
        return self.add("runtime.context_admitted", agent="main", segment=self.segment, turn=self.turn,
                        ordinal=ordinal, message=message)

    def step(self, request, head):
        return self.add("runtime.step_prepared", agent="main", turn=self.turn, request_id=request, segment=self.segment,
                        context_head=head, connection="fixture", model="fixture-model", url="http://127.0.0.1/chat/completions",
                        body_hash="a" * 64, settings={"reasoning_effort": "low"})

    def tool_batch(self):
        self.add("tool.call", conversation="main", turn=self.turn, request_id="request-1",
                 tool_call_id="call-1", tool="run_command", args=self.args, index=0)
        self.model("request-1", "tool_use", "")
        self.add("runtime.tool_batch_submitted", agent="main", turn=self.turn, request_id="request-1",
                 origin="model", tool_call_ids=["call-1"], definitions={"run_command": "b" * 64})
        self.add("runtime.tool_prepared", agent="main", turn=self.turn, tool_call_id="call-1",
                 args=self.args, source_fingerprint="c" * 64, workspace="/project")
        self.add("runtime.tool_dispatched", agent="main", turn=self.turn, tool_call_id="call-1", tool="run_command")

    def model(self, request, stop_reason, text):
        self.add("runtime.model_usage", agent="main", turn=self.turn, request_id=request,
                 usage={"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 10, "cache_creation_input_tokens": 0})
        self.add("model.response", conversation="main", turn=self.turn, request_id=request,
                 text=text, stop_reason=stop_reason, input_tokens_total=100, output_tokens_total=20)

    def write(self):
        self.events.write_text("".join(json.dumps(event) + "\n" for event in self.records))
        self.report_path.write_text(json.dumps(self.report))

    def renumber(self):
        for identity, event in enumerate(self.records, 1):
            event["id"] = identity
        self.report["last_event_id"] = len(self.records)

    def fragmented_batch(self, result_size=16):
        """Two proposed calls and two results, each logical message in two records."""
        def find(kind):
            return next(event for event in self.records if event["kind"] == kind)

        find("runtime.tool_batch_submitted")["tool_call_ids"].append("call-2")
        for kind in ("tool.call", "runtime.tool_prepared", "runtime.tool_dispatched", "tool.result"):
            first = find(kind)
            second = dict(first, tool_call_id="call-2")
            if kind == "tool.call":
                second["index"] = 1
            if kind == "tool.result":
                first["model_content"] = "a" * result_size
                second.update(model_content="b" * result_size, structured=None)
            self.records.insert(self.records.index(first) + 1, second)
        self.renumber()
        results = [event for event in self.records if event["kind"] == "tool.result"]
        source = results[-1]["id"]
        self.report["provider_settings"][-1]["source_head"] = source
        self.report["facts"].update(tool_calls=2, tool_results=2)
        use, result = [event for event in self.records if event["kind"] == "runtime.context_admitted"
                       and event["ordinal"] > 0]
        use.update(source_head=source, admitted_at=find("model.response")["id"], origin="response",
                   block_offset=0, block_count=3)
        use2 = copy.deepcopy(use)
        use["message"]["blocks"].insert(0, {"Thinking": "two calls"})
        use2["block_offset"] = 2
        use2["message"]["blocks"][0]["ToolUse"]["id"] = "call-2"
        self.records.insert(self.records.index(use) + 1, use2)
        result.update(source_head=source, admitted_at=source, origin="tool_results", block_offset=0, block_count=2)
        result2 = copy.deepcopy(result)
        result2["block_offset"] = 1
        for fragment, durable in zip((result, result2), results):
            view = fragment["message"]["blocks"][0]["ToolResult"]
            view.update(tool_call_id=durable["tool_call_id"], model_content=durable["model_content"], structured=None)
        self.records.insert(self.records.index(result) + 1, result2)
        self.renumber()
        return use, use2, result, result2

    def unprepared_retry(self, source_heads=True, partial=False):
        admitted = [event for event in self.records if event["kind"] == "runtime.context_admitted" and event["ordinal"] > 0]
        index = self.records.index(admitted[0])
        abandoned = copy.deepcopy(admitted)
        abandoned[1]["message"]["blocks"][0]["ToolResult"]["model_content"] = "unconfirmed dynamic handoff notice"
        abandoned.append(dict(copy.deepcopy(abandoned[0]), ordinal=3,
                              message={"role": "User", "blocks": [{"Text": "abandoned runtime suffix"}]}))
        self.records[index:index] = abandoned[:1] if partial else abandoned
        self.renumber()
        if source_heads:
            previous = self.records[index - 1]["id"]
            for event in abandoned[:1] if partial else abandoned:
                event["source_head"] = previous
            current = previous if source_heads == "same" else (abandoned[0] if partial else abandoned[-1])["id"]
            for event in admitted:
                event["source_head"] = current
            self.report["provider_settings"][-1]["source_head"] = current
        return abandoned, admitted

    def repeat_turn(self):
        self.records.pop()
        delivery = self.operation("input_delivered", input={"command_id": "input-2", "target": "main"})
        self.turn = self.operation("inputs_accepted", address="main", receipt_ids=[delivery["id"]])["id"]
        self.add("turn.started", conversation="main", turn=self.turn)
        self.admit(3, {"role": "Assistant", "blocks": [{"Text": "done"}]})
        self.admit(4, {"role": "User", "blocks": [{"Text": "second turn"}]})
        first = self.step("request-1", 5)
        self.tool_batch()
        result = dict(self.result, model_content="second durable view")
        self.add("tool.result", conversation="main", turn=self.turn, **result)
        self.admit(5, {"role": "Assistant", "blocks": [{"ToolUse": {"id": "call-1", "name": "run_command", "args": self.args}}]})
        self.admit(6, {"role": "User", "blocks": [{"ToolResult": copy.deepcopy(result)}]})
        second = self.step("request-2", 7)
        self.model("request-2", "end_turn", "done")
        self.totals.update(input_tokens=400, output_tokens=80, cache_read_input_tokens=40, model_requests=4)
        self.operation("turn_settled", address="main", status="idle", output="done", error=None,
                       turn=self.turn, usage=self.totals)
        for turn in (4, self.turn):
            for request in ("request-1", "request-2"):
                event = self.add("runtime.provider_report", agent="main", turn=turn,
                                 request_id=request, report={"cost_usd": 0.01, "provider": "fixture"})
                self.report["provider_reports"].append(event)
        self.operation("session_closed")
        self.report["last_event_id"] = len(self.records)
        self.report["provider_settings"].extend([first, second])
        self.report["facts"] = {key: value * 2 for key, value in self.report["facts"].items()}
        self.report["agent"]["turn"] = self.turn

    def inspect(self, **options):
        self.write()
        return inspect_sdk(self.report_path, self.data, "fixture", "/kuku/data", "fixture", **options)


class EvidenceTests(unittest.TestCase):
    def test_completion_requires_the_selected_agents_settled_turn_and_output(self):
        fixture = self.fixture
        fixture.records.pop()
        settlement = fixture.records[-1]["record"]
        fixture.operation("turn_settled", address="review", status="idle", turn=fixture.turn, output="peer")
        fixture.operation("turn_settled", address="main", status="idle", turn=None, output=None)
        fixture.operation("session_closed")
        fixture.renumber()
        result = fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertEqual(1, result["facts"]["turns_completed"])
        for field, invalid in (("turn", fixture.turn + 1), ("output", None), ("status", "stopped")):
            with self.subTest(field=field):
                original = settlement[field]
                settlement[field] = invalid
                self.assertFalse(fixture.inspect()["passed"])
                settlement[field] = original

    def test_request_byte_limit_must_match_the_selected_sdk_setting(self):
        limits = self.fixture.report["limits"]
        limits["max_request_bytes"] = None
        self.assertTrue(self.fixture.inspect()["passed"])
        for reported in (None, True, 65535):
            with self.subTest(reported=reported):
                limits["max_request_bytes"] = reported
                evidence = self.fixture.inspect(expected_max_request_bytes=65536)
                self.assertFalse(evidence["passed"])
                self.assertIn("selected request byte limit", evidence["error"])
        limits["max_request_bytes"] = 65536
        self.assertTrue(self.fixture.inspect(expected_max_request_bytes=65536)["passed"])

    def test_command_deadline_must_match_the_selected_sdk_setting(self):
        for setting in (None, True, 59):
            with self.subTest(setting=setting):
                self.fixture.report["limits"]["max_command_seconds"] = setting
                evidence = self.fixture.inspect(expected_max_command_seconds=60)
                self.assertFalse(evidence["passed"])
                self.assertIn("selected command deadline", evidence["error"])
        self.fixture.report["limits"]["max_command_seconds"] = 60
        self.assertTrue(self.fixture.inspect(expected_max_command_seconds=60)["passed"])

    def test_metered_limits_allow_declared_automatic_retries(self):
        limits = self.fixture.report["limits"]
        limits.pop("max_steps")
        limits["max_requests"] = None
        for retries in (1, 5):
            limits["automatic_retries"] = retries
            evidence = self.fixture.inspect()
            self.assertTrue(evidence["passed"], evidence.get("error"))
            self.assertIsNone(evidence["limits"]["max_requests"])
            self.assertEqual(evidence["limits"]["max_request_bytes"], 65536)
            self.assertEqual(evidence["limits"]["max_context_tokens"], 131072)
            self.assertEqual(evidence["limits"]["automatic_retries"], retries)
        self.assertFalse(self.fixture.inspect(require_fixed_limits=True)["passed"])
        limits["max_requests"] = 22
        self.assertFalse(self.fixture.inspect(require_fixed_limits=True)["passed"])
        limits["automatic_retries"] = 0
        self.assertTrue(self.fixture.inspect(require_fixed_limits=True)["passed"])

    def test_ordinary_inspection_allows_no_host_output_ceiling(self):
        self.fixture.report["limits"].update(max_requests=12, max_output_tokens=None)
        evidence = self.fixture.inspect()
        self.assertTrue(evidence["passed"], evidence.get("error"))
        self.assertIsNone(evidence["limits"]["max_output_tokens"])
        for options in ({"require_fixed_limits": True}, {"require_output_limit": True}):
            evidence = self.fixture.inspect(**options)
            self.assertFalse(evidence["passed"])
            self.assertIn("requires a finite output token limit", evidence["error"])

    def test_windows_extended_paths_preserve_drive_and_share_containment(self):
        def within(path, root):
            return comparison_path(PureWindowsPath(path)).is_relative_to(comparison_path(PureWindowsPath(root)))

        self.assertTrue(within(r"\\?\W:\accept\sessions\events.jsonl", r"w:\accept"))
        self.assertTrue(within(r"w:\accept\events.jsonl", r"\\?\W:\accept"))
        self.assertFalse(within(r"\\?\W:\accept-other\events.jsonl", r"w:\accept"))
        self.assertFalse(within(r"\\?\C:\accept\events.jsonl", r"w:\accept"))
        self.assertTrue(within(r"\\?\UNC\host\share\data\events.jsonl", r"\\host\share\data"))
        self.assertFalse(within(r"\\?\UNC\host\other\data\events.jsonl", r"\\host\share\data"))
        self.assertFalse(within(r"\\?\UNC\other\share\data\events.jsonl", r"\\host\share\data"))

    def test_only_complete_submitted_proposals_may_dispatch(self):
        for kind, field, bad_value, error in (
            ("runtime.tool_batch_submitted", "tool_call_ids", [], "complete model proposal"),
            ("runtime.tool_batch_submitted", "definitions", {"unknown": "a" * 64}, "submitted definitions"),
            ("runtime.tool_batch_submitted", "definitions", {"run_command": None}, "submitted call"),
            ("runtime.tool_prepared", "source_fingerprint", None, "review context"),
            ("runtime.tool_prepared", "source_fingerprint", "x" * 64, "review context"),
            ("runtime.tool_dispatched", "tool", "write_file", "matching preparation"),
        ):
            with self.subTest(field=field):
                event = next(item for item in self.fixture.records if item["kind"] == kind)
                previous, event[field] = event[field], bad_value
                self.assertIn(error, self.fixture.inspect()["error"])
                event[field] = previous

    def test_tool_use_requires_a_proposal_even_when_another_request_dispatched_tools(self):
        response = next(event for event in self.fixture.records
                        if event["kind"] == "model.response" and event["request_id"] == "request-2")
        response["stop_reason"] = "tool_use"
        self.assertIn("proposal", self.fixture.inspect()["error"])

    def test_declined_proposal_still_requires_tool_use_but_no_submission(self):
        fixture = self.fixture
        fixture.repeat_turn()
        response = next(event for event in fixture.records
                        if event["kind"] == "model.response" and event["turn"] == fixture.turn)
        fixture.records = [event for event in fixture.records if event.get("turn") != fixture.turn
                           or event["kind"] not in ("runtime.tool_batch_submitted", "runtime.tool_prepared",
                                                    "runtime.tool_dispatched")]
        blocked = dict(status="blocked", summary="declined", model_content="Not executed.",
                       structured={"kind": "not_dispatched", "source": "harness"})
        next(event for event in fixture.records if event["kind"] == "tool.result" and event["turn"] == fixture.turn).update(blocked)
        admission = next(event for event in fixture.records
                         if event["kind"] == "runtime.context_admitted" and event["ordinal"] == 6)
        admission["message"]["blocks"][0]["ToolResult"].update(blocked)
        fixture.renumber()
        evidence = fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)
        for reason in ("end_turn", "invalid_response"):
            with self.subTest(reason=reason):
                response["stop_reason"] = reason
                self.assertIn("proposal", fixture.inspect()["error"])

    def test_agent_overview_can_be_a_valid_tool_result(self):
        for event in self.fixture.records:
            if event["kind"] == "tool.call":
                event.update(tool="list_agents", args={})
            elif event["kind"] == "runtime.tool_batch_submitted":
                event["definitions"] = {"list_agents": "e" * 64}
            elif event["kind"] == "runtime.tool_prepared":
                event["args"] = {}
            elif event["kind"] == "runtime.tool_dispatched":
                event["tool"] = "list_agents"
            elif event["kind"] == "tool.result":
                event["structured"] = [{"address": "reviewer", "status": "idle"}]
            elif event["kind"] == "runtime.context_admitted":
                for block in event["message"]["blocks"]:
                    if "ToolUse" in block:
                        block["ToolUse"].update(name="list_agents", args={})
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.fixture = Fixture(Path(self.temporary.name))

    def tearDown(self):
        self.temporary.cleanup()

    def test_original_facts_and_retained_output_establish_sdk_execution(self):
        evidence = self.fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)
        self.assertEqual(evidence["usage"]["input_tokens"], 200)
        self.assertEqual(evidence["usage"]["uncached_input_tokens"], 180)
        self.assertEqual(evidence["output_references"][0]["stored_bytes"], 5)
        self.assertNotIn("private workload", json.dumps(evidence))
        self.assertIsNone(evidence["usage"]["provider_reported_cost_usd"])

    def test_unprepared_same_segment_suffix_is_replaced_only_when_the_retry_is_prepared(self):
        for source in (True, False, "same"):
            with self.subTest(source=source):
                self.fixture = Fixture(Path(self.temporary.name) / str(source))
                self.fixture.unprepared_retry(source_heads=source)
                evidence = self.fixture.inspect()
                self.assertTrue(evidence["passed"], evidence)
                self.assertEqual(evidence["facts"]["prepared_steps"], 2)
                self.assertEqual(evidence["facts"]["tool_results"], 1)

    def test_partial_unprepared_tool_use_does_not_leave_a_pending_pair(self):
        self.fixture.unprepared_retry(partial=True)
        evidence = self.fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)

    def test_fragmented_tool_views_larger_than_a_record_confirm_once_per_message(self):
        self.fixture.fragmented_batch(result_size=540_000)
        evidence = self.fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)
        self.assertEqual(evidence["tool_batches"]["multiple_calls"], 1)
        self.assertEqual(evidence["facts"]["tool_results"], 2)

    def test_fragmented_retry_discards_a_torn_suffix_and_reclaims_its_fingerprints(self):
        for cut in (1, 3):
            with self.subTest(cut=cut):
                fixture = Fixture(Path(self.temporary.name) / str(cut))
                parts = fixture.fragmented_batch()
                abandoned = copy.deepcopy(parts[:cut])
                abandoned[0]["message"]["blocks"][-1]["ToolUse"]["args"] = {"stale": True}
                index = fixture.records.index(parts[0])
                fixture.records[index:index] = abandoned
                fixture.renumber()
                with patch("evidence.MAX_STAGED_TOOL_BLOCKS", 4):
                    result = fixture.inspect()
                self.assertTrue(result["passed"], result)
                with patch("evidence.MAX_STAGED_TOOL_BLOCKS", 3):
                    self.assertIn("diagnostic limit", fixture.inspect()["error"])

    def test_fragmented_admission_rejects_missing_reordered_or_unrelated_parts(self):
        for change in ("truncated", "swapped", "empty", "offset", "count", "missing_offset", "missing_count",
                       "turn", "origin", "admitted_at", "role", "source_head", "segment", "ordinal", "agent"):
            with self.subTest(change=change):
                fixture = Fixture(Path(self.temporary.name) / change)
                first, second, _, last = fixture.fragmented_batch()
                if change == "truncated":
                    fixture.records.remove(last)
                elif change == "swapped":
                    index = fixture.records.index(first)
                    fixture.records[index:index + 2] = [second, first]
                elif change == "empty":
                    second["message"]["blocks"].clear()
                elif change == "offset":
                    second["block_offset"] = 1
                elif change == "count":
                    second["block_count"] += 1
                elif change.startswith("missing_"):
                    del first["block_" + change.removeprefix("missing_")]
                elif change == "origin":
                    second["origin"] = "runtime"
                elif change == "role":
                    second["message"]["role"] = "User"
                elif change == "agent":
                    second["agent"] = "reviewer"
                else:
                    second[change] += 1
                fixture.renumber()
                self.assertFalse(fixture.inspect()["passed"])

    def test_preparation_cannot_confirm_a_complete_message_plus_a_partial_one(self):
        fixture = self.fixture
        *_, last = fixture.fragmented_batch()
        fixture.records.remove(last)
        fixture.renumber()
        fixture.report["provider_settings"][-1]["context_head"] = 2
        self.assertIn("exact candidate", fixture.inspect()["error"])

    def test_fragmented_views_cannot_borrow_another_turn_or_a_later_result(self):
        parts = self.fixture.fragmented_batch()
        for part in parts:
            part["turn"] += 1
        self.assertIn("durable model call", self.fixture.inspect()["error"])
        for part in parts:
            part["turn"] -= 1
            part["source_head"] -= 1
            part["admitted_at"] = min(part["admitted_at"], part["source_head"])
        self.fixture.report["provider_settings"][-1]["source_head"] -= 1
        self.assertIn("first view", self.fixture.inspect()["error"])

    def test_each_fragment_preserves_the_durable_tool_view(self):
        for index in range(4):
            with self.subTest(index=index):
                fixture = Fixture(Path(self.temporary.name) / str(index))
                part = fixture.fragmented_batch()[index]
                block = part["message"]["blocks"][-1]
                if "ToolUse" in block:
                    block["ToolUse"]["args"] = {"rewritten": True}
                    error = "durable model call"
                else:
                    block["ToolResult"]["model_content"] = "rewritten"
                    error = "first view"
                self.assertIn(error, fixture.inspect()["error"])

    def test_unconfirmed_tool_fingerprints_are_bounded_and_reclaimed_on_retry(self):
        for limit, passes in ((1, False), (2, True)):
            with self.subTest(limit=limit):
                self.fixture = Fixture(Path(self.temporary.name) / str(limit))
                self.fixture.unprepared_retry()
                with patch("evidence.MAX_STAGED_TOOL_BLOCKS", limit):
                    evidence = self.fixture.inspect()
                self.assertEqual(evidence["passed"], passes, evidence)
                if not passes:
                    self.assertIn("diagnostic limit", evidence["error"])

    def test_unprepared_tail_is_not_validated_as_a_model_view(self):
        candidate = copy.deepcopy(next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"))
        candidate.update(ordinal=3, message={"blocks": [{"ToolUse": {"id": "never-called", "name": "run_command", "args": {}}}]})
        self.fixture.records.insert(-1, candidate)
        self.fixture.renumber()
        evidence = self.fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)

    def test_unchanged_prepared_head_discards_an_unconfirmed_suffix(self):
        segment = next(event for event in self.fixture.records if event["kind"] == "runtime.context_segment")
        candidate = copy.deepcopy(next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"))
        candidate["message"] = {"blocks": [{"ToolUse": {"id": "never-called", "name": "run_command", "args": {}}}]}
        prepared = dict(copy.deepcopy(self.fixture.report["provider_settings"][0]), context_head=0)
        facts = SessionFacts("main", self.fixture.events, "fixture")
        for event in (segment, candidate, prepared):
            facts.accept(event)
        self.assertEqual(facts.segments[segment["id"]], 0)
        self.assertFalse(facts.context_candidates)
        self.assertFalse(facts.admitted_results)

    def test_abandoned_tool_results_do_not_count_as_committed_model_context(self):
        abandoned, admitted = self.fixture.unprepared_retry()
        abandoned[1]["message"]["blocks"][0]["ToolResult"] = copy.deepcopy(self.fixture.result)
        for event in admitted:
            event["message"] = {"role": "User", "blocks": [{"Text": "retry omitted the tool pair"}]}
        evidence = self.fixture.inspect()
        self.assertFalse(evidence["passed"])
        self.assertIn("not admitted", evidence["error"])

    def test_retry_cannot_rewrite_a_previously_prepared_prefix(self):
        abandoned, _ = self.fixture.unprepared_retry()
        abandoned[0]["ordinal"] = 0
        evidence = self.fixture.inspect()
        self.assertFalse(evidence["passed"])
        self.assertIn("confirmed prefix", evidence["error"])

    def test_prepared_context_must_confirm_the_exact_candidate_and_source(self):
        for mutation, error in (("head", "exact candidate"), ("source", "source watermark"), ("source-regression", "source watermark")):
            with self.subTest(mutation=mutation):
                self.fixture = Fixture(Path(self.temporary.name) / mutation)
                abandoned, admitted = self.fixture.unprepared_retry()
                prepared = self.fixture.report["provider_settings"][-1]
                if mutation == "head":
                    prepared["context_head"] -= 1
                elif mutation == "source":
                    prepared["source_head"] = abandoned[0]["source_head"]
                else:
                    admitted[0]["source_head"] = abandoned[0]["source_head"] - 1
                evidence = self.fixture.inspect()
                self.assertFalse(evidence["passed"])
                self.assertIn(error, evidence["error"])

    def test_deferred_confirmation_cannot_use_tool_facts_written_after_the_admission(self):
        for kind, ordinal, error in (("tool.call", 1, "durable model call"), ("tool.result", 2, "first view")):
            with self.subTest(kind=kind):
                self.fixture = Fixture(Path(self.temporary.name) / kind)
                record = next(event for event in self.fixture.records if event["kind"] == kind)
                admitted = next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"
                                and event["ordinal"] == ordinal)
                if kind == "tool.call":
                    self.fixture.records.remove(admitted)
                    self.fixture.records.insert(self.fixture.records.index(record), admitted)
                else:
                    self.fixture.records.remove(record)
                    self.fixture.records.insert(self.fixture.records.index(admitted) + 1, record)
                self.fixture.renumber()
                evidence = self.fixture.inspect()
                self.assertFalse(evidence["passed"])
                self.assertIn(error, evidence["error"])

    def test_sdk_self_report_cannot_replace_mismatching_durable_counters(self):
        self.fixture.report["facts"]["tool_results"] = 9
        result = self.fixture.inspect()
        self.assertFalse(result["passed"])
        self.assertIn("counters", result["error"])

    def test_turn_scoped_request_ids_and_billing_do_not_collide(self):
        self.fixture.repeat_turn()
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertEqual(result["usage"]["requests"], 4)
        self.assertAlmostEqual(result["usage"]["provider_reported_cost_usd"], 0.04)
        self.assertAlmostEqual(result["session_usage"]["provider_reported_cost_usd"], 0.04)

    def test_reused_tool_identity_cannot_admit_the_previous_turns_result(self):
        self.fixture.repeat_turn()
        admitted = next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"
                        and event["ordinal"] == 6)
        admitted["message"]["blocks"][0]["ToolResult"] = copy.deepcopy(self.fixture.result)
        result = self.fixture.inspect()
        self.assertFalse(result["passed"])
        self.assertIn("first view", result["error"])

    def test_session_billing_includes_another_agents_same_request_identity(self):
        self.fixture.records.pop()
        self.fixture.operation("agent_created", address="reviewer", config={})
        self.fixture.add("runtime.step_prepared", agent="reviewer", turn=4, request_id="request-1",
                         connection="second-connection", model="fixture-model")
        self.fixture.add("runtime.model_usage", agent="reviewer", turn=4, request_id="request-1",
                         usage={"input_tokens": 50, "output_tokens": 10, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0})
        self.fixture.operation("session_closed")
        self.fixture.report["last_event_id"] = len(self.fixture.records)
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertEqual(result["usage"]["input_tokens"], 200)
        self.assertEqual(result["session_usage"]["input_tokens"], 250)
        self.assertEqual(result["other_agents"], ["reviewer"])
        self.assertEqual(result["tool_batches"],
                         {"without_tools": 1, "single_call": 1, "multiple_calls": 0, "max_calls": 1})

    def streaming(self):
        self.fixture.report["elapsed_ms"] = 10
        self.fixture.report["streaming"] = {"model_text_chunks": 1, "model_thinking_chunks": 0,
            "tool_output_chunks": 1, "model_text_bytes": 4, "model_thinking_bytes": 0, "tool_output_bytes": 5,
            "first_model_text_ms": 5, "first_model_thinking_ms": None, "first_tool_output_ms": 3,
            "first_model_request_ms": 1, "model_request_events": 2, "committed_events": 20, "lagged_updates": 0}

    def test_streaming_observations_are_checked_against_durable_count_and_byte_bounds(self):
        self.streaming()
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertTrue(result["streaming"]["coverage_complete"])
        self.fixture.report["streaming"]["model_text_bytes"] = 99
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_streaming_first_output_time_cannot_exceed_the_run(self):
        self.streaming()
        self.fixture.report["streaming"]["first_model_text_ms"] = 11
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_explicit_streaming_selection_rejects_missing_or_lagged_coverage(self):
        self.fixture.write()
        result = inspect_sdk(self.fixture.report_path, self.fixture.data, "fixture", "/kuku/data", require_streaming=True)
        self.assertFalse(result["passed"])
        self.streaming()
        self.fixture.report["streaming"]["lagged_updates"] = 1
        self.fixture.write()
        result = inspect_sdk(self.fixture.report_path, self.fixture.data, "fixture", "/kuku/data", require_streaming=True)
        self.assertFalse(result["passed"])
        self.assertTrue(result["streaming"]["validated"])

    def test_report_cannot_substitute_a_different_session_identity(self):
        self.fixture.report["session_id"] = "another-session"
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_exact_admitted_tool_view_cannot_be_rewritten(self):
        admitted = next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"
                        and event["ordinal"] == 2)
        admitted["message"]["blocks"][0]["ToolResult"]["model_content"] = "rewritten"
        result = self.fixture.inspect()
        self.assertFalse(result["passed"])
        self.assertIn("first view", result["error"])

    def test_model_view_ignores_diagnostic_structure_but_still_validates_raw_output_references(self):
        admitted = next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"
                        and event["ordinal"] == 2)
        admitted["message"]["blocks"][0]["ToolResult"]["structured"] = None
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertEqual(result["output_references"][0]["stored_bytes"], 5)
        self.fixture.output.unlink()
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_all_canonical_result_view_fields_remain_strict(self):
        admitted = next(event for event in self.fixture.records if event["kind"] == "runtime.context_admitted"
                        and event["ordinal"] == 2)
        original = copy.deepcopy(admitted["message"]["blocks"][0]["ToolResult"])
        for field, value in (("tool_call_id", "other"), ("status", "error"), ("summary", "changed"),
                             ("model_content", "changed"), ("truncated", True)):
            with self.subTest(field=field):
                changed = dict(original, **{field: value, "structured": None})
                admitted["message"]["blocks"][0]["ToolResult"] = changed
                self.assertFalse(self.fixture.inspect()["passed"])

    def test_missing_retained_output_cannot_pass(self):
        self.fixture.output.unlink()
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_missing_durable_tool_result_cannot_be_replaced_by_an_admitted_view(self):
        self.fixture.records = [event for event in self.fixture.records if event["kind"] != "tool.result"]
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_partially_written_retained_output_cannot_pass(self):
        self.fixture.output.write_bytes(self.fixture.output.read_bytes()[:-1])
        result = self.fixture.inspect()
        self.assertFalse(result["passed"])
        self.assertIn("incomplete frame", result["error"])

    def test_missing_usage_stays_unknown_and_keeps_conservative_accounting(self):
        usage = next(event for event in self.fixture.records if event["kind"] == "runtime.model_usage"
                     and event["request_id"] == "request-2")
        usage["usage"] = None
        self.fixture.totals.update(input_tokens=100, output_tokens=20, cache_read_input_tokens=10, unreported_requests=1)
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertFalse(result["usage"]["complete"])
        self.assertEqual(result["usage"]["unreported_requests"], 1)
        self.assertIsNone(result["usage"]["input_tokens"])
        self.assertIsNone(result["usage"]["provider_reported_cost_usd"])
        self.assertEqual(result["usage"]["cost_ledger_basis"], "conservative_upper_bound")

    def test_pre_stream_retry_counts_an_attempt_without_a_second_prepared_step(self):
        fixture = self.fixture
        index = next(i for i, event in enumerate(fixture.records) if event["kind"] == "runtime.model_usage")
        retry = {"kind": "runtime.model_retry", "agent": "main", "turn": fixture.turn,
                 "request_id": "request-1", "attempt": 2, "failed_attempt": 1, "max_attempts": 6, "will_retry": True}
        fixture.records[index:index] = [{**retry, "phase": "waiting"}, {**retry, "phase": "started"}]
        fixture.renumber()
        fixture.report["limits"]["automatic_retries"] = 1
        fixture.totals.update(model_requests=3, unreported_requests=1)
        result = fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertEqual(2, result["facts"]["prepared_steps"])
        for usage in (result["usage"], result["session_usage"]):
            self.assertEqual(3, usage["requests"])
            self.assertEqual(1, usage["unreported_requests"])
            self.assertIsNone(usage["input_tokens"])
            self.assertEqual(200, usage["reported_partial"]["input_tokens"])

    def test_terminal_first_attempt_has_a_valid_stop_fact_before_or_after_usage(self):
        fixture = self.fixture
        fixture.report["runtime_completed"] = False
        original = copy.deepcopy(fixture.records)
        usage = next(i for i, event in enumerate(original) if event["kind"] == "runtime.model_usage")
        for already_reported in (False, True):
            with self.subTest(already_reported=already_reported):
                stop = {"kind": "runtime.model_retry", "agent": "main", "turn": fixture.turn,
                        "request_id": "request-1", "attempt": 1, "failed_attempt": 1, "max_attempts": 6,
                        "phase": "stopped", "will_retry": False}
                index = usage + int(already_reported)
                fixture.records = copy.deepcopy(original)
                fixture.records[index:index] = [stop]
                fixture.renumber()
                evidence = fixture.inspect()
                self.assertFalse(evidence["passed"])
                self.assertEqual("SDK runtime did not complete successfully", evidence["error"])

    def test_closed_timeout_reports_cleanup_independent_of_runtime_success(self):
        fixture = self.fixture
        fixture.report.update(runtime_completed=False, error="task exceeded 1s")
        fixture.report["agent"]["status"] = "stopped"
        settled = next(e["record"] for e in fixture.records if e.get("record", {}).get("operation") == "turn_settled")
        settled["status"] = "stopped"
        evidence = fixture.inspect()
        self.assertFalse(evidence["passed"])
        self.assertTrue(evidence["durable_cleanup_closed"])
        fixture.add("diagnostic.after_close")
        fixture.renumber()
        evidence = fixture.inspect()
        self.assertFalse(evidence["durable_cleanup_closed"])

    def test_completed_tool_argument_regeneration_counts_attempts_in_each_step(self):
        fixture = self.fixture
        for request, retries in (("request-2", 1), ("request-1", 2)):
            index = next(i for i, event in enumerate(fixture.records)
                         if event["kind"] == "runtime.step_prepared" and event["request_id"] == request)
            rejected_records = []
            for failed_attempt in range(1, retries + 1):
                rejected = f"{request}-rejected-{failed_attempt}"
                prepared, usage, response = [
                    {**next(event for event in fixture.records[index:]
                            if event["kind"] == kind and event["request_id"] == request), "request_id": rejected}
                    for kind in ("runtime.step_prepared", "runtime.model_usage", "model.response")
                ]
                response["stop_reason"] = "invalid_response"
                retry = {"kind": "runtime.model_retry", "agent": "main", "turn": fixture.turn, "request_id": rejected,
                         "recovery": "regenerate_tool_arguments", "will_retry": True, "failed_kind": "invalid_response",
                         "provider_stop_reason": "tool_use", "attempt": failed_attempt + 1,
                         "failed_attempt": failed_attempt, "max_attempts": 6}
                rejected_records.extend((prepared, usage, response, retry))
            fixture.records[index:index] = rejected_records
        fixture.renumber()
        fixture.report["provider_settings"] = [event for event in fixture.records if event["kind"] == "runtime.step_prepared"]
        fixture.report["facts"].update(prepared_steps=5, model_responses=5)
        fixture.report["limits"]["automatic_retries"] = 1
        fixture.totals.update(model_requests=5, input_tokens=500, output_tokens=100, cache_read_input_tokens=50)
        result = fixture.inspect()
        self.assertTrue(result["passed"], result)
        for accounting in (result["usage"], result["session_usage"]):
            self.assertEqual(5, accounting["requests"])
            self.assertEqual(0, accounting["unreported_requests"])
            self.assertEqual(500, accounting["input_tokens"])

        response["stop_reason"] = "end_turn"
        self.assertIn("no eligible rejected response", fixture.inspect()["error"])
        response["stop_reason"] = "invalid_response"
        call = next(event for event in fixture.records if event["kind"] == "tool.call")
        call["request_id"] = rejected
        self.assertIn("discarded model response admitted a tool call", fixture.inspect()["error"])

    def test_context_rejection_and_checkpoint_preserve_missing_usage(self):
        fixture = self.fixture
        index = next(i for i, event in enumerate(fixture.records) if event["kind"] == "runtime.step_prepared")
        source = "request-overflow"
        checkpoint = "compact-overflow"
        tags = dict(agent="main", turn=fixture.turn)
        rejected = dict(fixture.records[index], request_id=source)
        rejection = dict(tags, kind="runtime.model_rejected", request_id=source,
                         reason="context_too_large", attempt=1)
        start = dict(tags, kind="runtime.compaction_started", request_id=checkpoint,
                     rejected_request_id=source, connection="fixture", model="fixture-model")
        usage = dict(tags, kind="runtime.model_usage", request_id=checkpoint,
                     usage={"input_tokens": 30, "output_tokens": 4, "cache_read_input_tokens": 5,
                            "cache_creation_input_tokens": 0})
        segment = dict(tags, kind="runtime.context_segment")
        admitted = copy.deepcopy(fixture.records[index - 1])
        finished = dict(tags, kind="runtime.compaction_finished", request_id=checkpoint,
                        status="completed", context_head=1, after_bytes=4096)
        fixture.records[index:index] = [rejected, rejection, start, usage, segment, admitted, finished]
        fixture.renumber()
        for event in fixture.records[fixture.records.index(admitted):]:
            if "segment" in event or event is finished:
                event["segment"] = segment["id"]
        fixture.report["facts"].update(prepared_steps=3)
        fixture.report["provider_settings"].insert(0, rejected)
        fixture.totals.update(model_requests=4, unreported_requests=1, input_tokens=230,
                              output_tokens=44, cache_read_input_tokens=25)
        evidence = fixture.inspect()
        self.assertTrue(evidence["passed"], evidence)
        for totals in (evidence["usage"], evidence["session_usage"]):
            self.assertEqual(4, totals["requests"])
            self.assertEqual(1, totals["unreported_requests"])
            self.assertIsNone(totals["input_tokens"])
            self.assertEqual(230, totals["reported_partial"]["input_tokens"])
        start["rejected_request_id"] = "other-request"
        self.assertIn("unique rejected request", fixture.inspect()["error"])

    def test_zero_usage_for_nonempty_requests_does_not_establish_free_work(self):
        for event in self.fixture.records:
            if event["kind"] == "runtime.model_usage":
                event["usage"] = {field: 0 for field in event["usage"]}
        self.fixture.totals.update(input_tokens=0, output_tokens=0, cache_read_input_tokens=0)
        result = self.fixture.inspect()
        self.assertTrue(result["passed"], result)
        self.assertFalse(result["usage"]["complete"])
        self.assertEqual(result["usage"]["zero_input_requests"], 2)
        self.assertIsNone(result["usage"]["provider_reported_cost_usd"])

    def test_sdk_cleanup_and_durable_cursor_are_required(self):
        self.fixture.report["cleanup"]["closed"] = False
        result = self.fixture.inspect()
        self.assertFalse(result["passed"])
        self.assertFalse(result["cleanup_closed"])
        self.fixture.report["cleanup"]["closed"] = True
        self.fixture.report["last_event_id"] += 1
        self.assertIn("cursor", self.fixture.inspect()["error"])

    def test_report_cannot_read_events_outside_the_data_mount(self):
        self.fixture.report["events_path"] = "/kuku/data/../../private/events.jsonl"
        self.assertFalse(self.fixture.inspect()["passed"])

    def test_incomplete_event_tail_cannot_pass_closed_sdk_acceptance(self):
        self.fixture.write()
        with self.fixture.events.open("ab") as handle:
            handle.write(b'{"id":999')
        result = inspect_sdk(self.fixture.report_path, self.fixture.data, "fixture", "/kuku/data")
        self.assertFalse(result["passed"])
        self.assertIn("incomplete tail", result["error"])

    def test_inspect_entrypoint_needs_no_credentials_or_budget(self):
        self.fixture.write()
        process = subprocess.run([sys.executable, str(Path(__file__).with_name("run.py")),
                                  "--output", str(Path(self.temporary.name) / "inspection"),
                                  "inspect", "--sdk-result", str(self.fixture.report_path),
                                  "--session-data", str(self.fixture.data), "--connection", "fixture",
                                  "--container-data", "/kuku/data"], capture_output=True, text=True)
        self.assertEqual(process.returncode, 0, process.stdout + process.stderr)
        self.assertTrue(json.loads(process.stdout)["passed"])


if __name__ == "__main__":
    unittest.main()
