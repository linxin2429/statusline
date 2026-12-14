import io
import json
import sqlite3
import subprocess
import sys
import unittest
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import provider


def message(key, tokens, start, end):
    return dict(type="item_completed", thread_id="a", turn_id="one",
                item={"type": "AgentMessage", "id": key},
                content_token_count=tokens, started_at_ms=start, completed_at_ms=end)


def record(payload):
    return json.dumps({"type": "event_msg", "payload": payload}).encode() + b"\n"


def snapshot(state="ready", items=("model-with-reasoning", "used-tokens", "git-branch"), **thread):
    return {"app": {"cli_version": "0.177.4"},
            "config": {"statusline_items": list(items)},
            "thread": {"id": "a", "agent": {"state": state}, "workspace": {"cwd": "/"},
                       "model": {"display_name": "GPT", "reasoning_level": "high"},
                       "usage": {"context": {}, "total": {"total_input_tokens": 200,
                                 "cache_read_input_tokens": 100, "output_tokens": 50}}} | thread}


def texts(tree):
    return [child["children"][0] for child in tree["children"] if isinstance(child, dict)]


class Quiet(unittest.TestCase):
    def setUp(self):
        provider.reported.clear()
        provider.repository.cache_clear()
        provider.pull_request.cache_clear()
        stderr = patch("provider.sys.stderr", new_callable=io.StringIO)
        self.log = stderr.start()
        self.addCleanup(stderr.stop)


class RateTest(Quiet):
    def setUp(self):
        super().setUp()
        self.rate = provider.TurnRate("a")
        self.rate.consume(dict(type="task_started", turn_id="one"))

    def test_weighted_average(self):
        self.rate.consume(message("first", 18, 2000, 3000))
        self.assertEqual(self.rate.label("working"), "Working")
        self.rate.consume(message("first", 18, 2000, 3000))
        self.rate.consume(message("other", 100, 3500, 5000) | {"thread_id": "b"})
        self.rate.consume(message("tool", 100, 3500, 5000) | {"item": {"type": "CommandExecution"}})
        self.rate.consume(message("final", 42, 50000, 53000))
        self.rate.consume(dict(type="task_complete", turn_id="one"))
        self.assertEqual(self.rate.label("ready"), "15.0 tok/s avg")
        self.assertEqual(self.rate.label("waiting"), "Waiting")
        self.assertEqual(self.rate.label("thinking"), "Thinking")
        self.rate.consume(dict(type="task_started", turn_id="two"))
        self.rate.consume(message("late", 20, 0, 1000))
        self.assertEqual(self.rate.label("ready"), "")

    def test_burst_messages_excluded(self):
        # 本机真实记录：6 个 token 在 1 ms 内整段到达。
        self.rate.consume(message("burst", 6, 1000, 1001))
        self.assertEqual(self.rate.label("ready"), "")
        self.rate.consume(message("short", 29, 2000, 2004))
        self.rate.consume(message("final", 911, 3000, 21261))
        self.assertEqual(self.rate.label("ready"), "49.9 tok/s avg")
        self.rate.consume(message("edge", 10, 30000, 31000))
        self.assertEqual(self.rate.label("ready"), "47.8 tok/s avg")

    def test_incomplete_measurement(self):
        for tokens, start, end in [(20, 0, 0), (0, 0, 2000)]:
            self.rate.consume(message("ignored", tokens, start, end))
            self.assertEqual(self.rate.label("ready"), "")
        for tokens, start, end in [(None, 0, 2500), (20, 0, None), (20, None, 3000), (20, 3000, 2000)]:
            self.rate.messages.clear()
            self.rate.consume(message("bad", tokens, start, end))
            self.assertEqual(self.rate.label("ready"), "计时不可用")

    def test_events_before_turn_ignored(self):
        rate = provider.TurnRate("a")
        rate.consume(message("early", 30, 0, 2000))
        self.assertEqual(rate.label("ready"), "")


class RolloutTest(Quiet):
    def setUp(self):
        super().setUp()
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        home = patch.object(provider, "HOME", self.home)
        home.start()
        self.addCleanup(home.stop)
        self.rollout = self.home / "rollout.jsonl"
        with closing(sqlite3.connect(self.home / "state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)")
        with closing(sqlite3.connect(self.home / "thread_history_1.sqlite")) as db, db:
            db.execute("CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, "
                       "rollout_byte_offset INTEGER)")
        self.rate = provider.TurnRate("a")

    def register(self, *turns):
        with closing(sqlite3.connect(self.home / "state_5.sqlite")) as db, db:
            db.execute("INSERT OR REPLACE INTO threads VALUES ('a', ?)", (str(self.rollout),))
        with closing(sqlite3.connect(self.home / "thread_history_1.sqlite")) as db, db:
            db.execute("DELETE FROM thread_turns")
            db.executemany("INSERT INTO thread_turns VALUES ('a', ?, ?, ?)",
                           [(turn, ordinal, offset) for ordinal, (turn, offset) in enumerate(turns)])

    def test_seek_to_last_turn_and_follow(self):
        first = record({"type": "task_started", "turn_id": "zero"}) + record(message("old", 99, 0, 1000)
                                                                                | {"turn_id": "zero"})
        latest = b"noise\n" + record({"type": "task_started", "turn_id": "one"})
        self.rollout.write_bytes(first + latest)
        self.register(("zero", 0), ("one", len(first)))
        self.rate.update("ready")
        self.assertEqual(self.rate.turn, "one")
        self.assertEqual(self.rate.label("ready"), "")
        line = record(message("m", 30, 100, 1600))
        with self.rollout.open("ab") as output:
            output.write(line[:15])
        self.rate.update("ready")
        self.assertEqual(self.rate.label("ready"), "")
        with self.rollout.open("ab") as output:
            output.write(line[15:])
        with patch.object(provider, "lookup", wraps=provider.lookup) as lookup:
            self.rate.update("ready")
            self.rate.update("ready")
        lookup.assert_not_called()
        self.assertEqual(self.rate.label("ready"), "20.0 tok/s avg")

    def test_truncated_rollout_reseeks(self):
        self.rollout.write_bytes(record({"type": "task_started", "turn_id": "one"}) +
                                 record(message("m", 30, 0, 1500)))
        self.register(("one", 0))
        self.rate.update("ready")
        self.assertEqual(self.rate.label("ready"), "20.0 tok/s avg")
        self.rollout.write_bytes(record({"type": "task_started", "turn_id": "two"}))
        self.register(("two", 0))
        self.rate.update("ready")
        self.assertEqual((self.rate.turn, self.rate.label("ready")), ("two", ""))

    def test_missing_records_pause_lookups(self):
        with patch.object(provider, "lookup", wraps=provider.lookup) as lookup:
            for _ in range(3):
                self.rate.update("ready")
            self.assertEqual(lookup.call_count, 1)
            self.rate.update("working")
            self.rate.update("ready")
            self.assertEqual(lookup.call_count, 2)
            self.rollout.write_bytes(b"")
            self.register()
            self.rate.update("working")
            self.rate.update("ready")
            self.rollout.write_bytes(record({"type": "task_started", "turn_id": "one"}))
            for _ in range(3):
                self.rate.update("ready")
            self.assertEqual(lookup.call_count, 4)
            # 暂停到期后重新查询。
            self.rate.paused_until = 0
            self.rate.update("ready")
            self.assertEqual(lookup.call_count, 5)

    def test_null_offset_pauses(self):
        self.rollout.write_bytes(record({"type": "task_started", "turn_id": "one"}))
        self.register(("one", None))
        with patch.object(provider, "lookup", wraps=provider.lookup) as lookup:
            self.rate.update("ready")
            self.rate.update("ready")
        self.assertEqual(lookup.call_count, 2)
        self.assertEqual(self.rate.offset, 0)

    def test_statusline_reports_read_errors_once(self):
        self.register(("one", 0))
        with patch.object(provider, "rate_for", return_value=self.rate), \
                patch.object(self.rate.observer, "label", return_value=None), \
                patch.object(provider, "repository", return_value=None):
            for _ in range(3):
                tree = provider.statusline(snapshot())
        self.assertIn("计时不可用", texts(tree))
        self.assertEqual(self.log.getvalue().count("读取 Codex 计时失败"), 1)


class RepositoryTest(Quiet):
    def test_git_repository_and_plain_folder(self):
        with TemporaryDirectory() as temp:
            work = Path(temp) / "work"
            work.mkdir()
            self.assertEqual(provider.repository(str(work), 0), ("work", None))
            subprocess.run(["/usr/bin/git", "init", "-q", "-b", "main", str(work)], check=True)
            name, head = provider.repository(str(work), 1)
            self.assertEqual((name, head.read_text().strip()), ("work", "ref: refs/heads/main"))

    def test_failures_cached_and_reported_once(self):
        with patch("provider.subprocess.run", side_effect=FileNotFoundError("missing")) as run:
            for _ in range(3):
                self.assertIsNone(provider.repository("/missing", 7))
        self.assertEqual(run.call_count, 1)
        failure = subprocess.CompletedProcess([], 128, "", "fatal: not a work tree\n")
        unexpected = subprocess.CompletedProcess([], 0, "only-one-line\n", "")
        for result in (failure, unexpected):
            with patch("provider.subprocess.run", return_value=result):
                self.assertIsNone(provider.repository("/x", id(result)))
        log = self.log.getvalue()
        self.assertEqual(log.count("状态栏仓库信息查询失败"), 3)
        self.assertIn("not a work tree", log)

    def test_pull_request(self):
        cases = [
            (subprocess.CompletedProcess([], 0, '{"number":7,"url":"u","state":"OPEN"}', ""),
             {"type": "link", "props": {"href": "u"}, "children": ["PR #7"]}),
            (subprocess.CompletedProcess([], 0, '{"number":7,"url":"u","state":"MERGED"}', ""), None),
            (subprocess.CompletedProcess([], 1, "", "no pull requests found for branch"), None),
            (subprocess.CompletedProcess([], 1, "", "HTTP 502"), "PR 不可用"),
            (subprocess.CompletedProcess([], 0, "not json", ""), "PR 不可用"),
            (subprocess.TimeoutExpired("gh", 2), "PR 不可用"),
        ]
        for minute, (result, expected) in enumerate(cases):
            effect = {"side_effect": result} if isinstance(result, Exception) else {"return_value": result}
            with patch("provider.subprocess.run", **effect):
                self.assertEqual(provider.pull_request("/", "b", minute), expected)
        self.assertIn("HTTP 502", self.log.getvalue())


class StatuslineTest(Quiet):
    def render(self, state, repo=None, observer=None, **thread):
        rate = provider.TurnRate("a")
        rate.consume(dict(type="task_started", turn_id="one"))
        rate.consume(message("final", 24, 0, 1000))
        with patch.object(rate.observer, "label", return_value=observer) as label, \
                patch.object(provider, "rate_for", return_value=rate), \
                patch.object(rate, "refresh"), patch.object(provider, "repository", return_value=repo):
            tree = provider.statusline(state | {"thread": state["thread"] | thread})
        return tree, label

    def test_resource(self):
        state = snapshot()
        with patch.object(provider, "rate_for") as rate_for:
            rate = provider.TurnRate("a")
            rate.consume(dict(type="task_started", turn_id="one"))
            rate.consume(message("final", 24, 0, 1000))
            rate_for.return_value = rate
            with patch.object(rate.observer, "label", return_value=None) as label, patch.object(rate, "refresh"), \
                    patch.object(provider, "repository", return_value=("work", None)):
                result = provider.dispatch("resources/read", {
                    "uri": provider.URI, "_meta": {"com.openai/codex-statusline-state": state}})
        label.assert_called_once_with(provider.SOCKET, "ready", "0.177.4")
        self.assertEqual(texts(json.loads(result["contents"][0]["text"])),
                         ["GPT high", "150 used", "24.0 tok/s avg"])

    def test_live_rate_and_order(self):
        tree, _ = self.render(snapshot("working", items=("git-branch", "model-with-reasoning")),
                              observer="~40.0 tok/s")
        self.assertEqual(texts(tree), ["~40.0 tok/s", "GPT high"])

    def test_context_and_branch(self):
        with TemporaryDirectory() as temp:
            head = Path(temp) / "HEAD"
            head.write_text("0123456789abcdef\n")
            usage = {"context": {"used_percentage": 57.99}, "total": {
                "total_input_tokens": 5000, "cache_read_input_tokens": 1000, "output_tokens": 100}}
            items = ("context-remaining", "used-tokens", "project-name", "git-branch")
            tree, _ = self.render(snapshot(items=items), repo=("work", head), usage=usage)
        self.assertEqual(texts(tree), ["Context 42% left", "4.1K used", "24.0 tok/s avg", "work", "01234567"])

    def test_pull_request_needs_network(self):
        items = ("git-branch", "pull-request-number")
        with TemporaryDirectory() as temp:
            head = Path(temp) / "HEAD"
            head.write_text("ref: refs/heads/feature\n")
            with patch.object(provider, "pull_request", return_value="PR #3") as pr:
                tree, _ = self.render(snapshot(items=items), repo=("work", head),
                                      permissions={"type": "sandbox", "network": "restricted"})
                self.assertEqual(texts(tree), ["24.0 tok/s avg", "feature"])
                tree, _ = self.render(snapshot(items=items), repo=("work", head),
                                      permissions={"type": "sandbox", "network": "enabled"})
        self.assertEqual(texts(tree), ["24.0 tok/s avg", "feature", "PR #3"])
        self.assertEqual(pr.call_args.args[:2], ("/", "feature"))

    def test_missing_head_reported(self):
        tree, _ = self.render(snapshot(items=("project-name", "git-branch")),
                              repo=("work", Path("/missing/HEAD")))
        self.assertEqual(texts(tree), ["24.0 tok/s avg", "work"])
        self.assertIn("状态栏分支读取失败", self.log.getvalue())


class ProtocolTest(Quiet):
    def call(self, line):
        return provider.handle(line if isinstance(line, bytes) else json.dumps(line).encode())

    def test_methods(self):
        initialize = self.call({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                "params": {"protocolVersion": "2025-06-18"}})
        self.assertEqual(initialize["result"]["protocolVersion"], "2025-06-18")
        self.assertEqual(self.call({"id": 2, "method": "ping"})["result"], {})
        tools = self.call({"id": 3, "method": "tools/list"})["result"]["tools"]
        self.assertEqual(tools[0]["_meta"]["openai/ui"]["entrypoints"][0]["resourceUri"], provider.URI)
        called = self.call({"id": 4, "method": "tools/call", "params": {"name": "token_rate", "arguments": {}}})
        self.assertIn(provider.URI, called["result"]["content"][0]["text"])
        self.assertEqual(self.call({"id": 5, "method": "resources/list"})["result"]["resources"][0]["uri"],
                         provider.URI)
        self.assertEqual(self.call({"id": 6, "method": "resources/templates/list"})["result"],
                         {"resourceTemplates": []})
        self.assertIsNone(self.call({"method": "notifications/initialized"}))

    def test_errors(self):
        cases = [
            (b"{broken\n", None, -32700),
            (b"\xff\n", None, -32700),
            ([1], None, -32600),
            ({"id": 1}, None, -32600),
            ({"id": 2, "method": "missing"}, 2, -32601),
            ({"id": 3, "method": "tools/call", "params": {"name": "other"}}, 3, -32602),
            ({"id": 4, "method": "resources/read", "params": {"uri": "ui://other"}}, 4, -32602),
            ({"id": 5, "method": "resources/read", "params": []}, 5, -32602),
            ({"id": 6, "method": "resources/read", "params": {"uri": provider.URI, "_meta": {}}}, 6, -32602),
        ]
        for line, request_id, code in cases:
            response = self.call(line)
            self.assertEqual((response["id"], response["error"]["code"]), (request_id, code), line)

    def test_unexpected_error_keeps_serving(self):
        with patch.object(provider, "dispatch", side_effect=[RuntimeError("boom"), {}]):
            first = self.call({"id": 1, "method": "ping"})
            second = self.call({"id": 2, "method": "ping"})
        self.assertEqual(first["error"]["code"], -32603)
        self.assertEqual(second["result"], {})
        self.assertIn("RuntimeError: boom", self.log.getvalue())

    def test_stdio_process(self):
        lines = b"not json\n" + json.dumps({"method": "notifications/initialized"}).encode() + b"\n" + \
            json.dumps({"jsonrpc": "2.0", "id": 9, "method": "ping"}).encode() + b"\n"
        result = subprocess.run([sys.executable, "-EsB", str(Path(provider.__file__))], input=lines,
                                capture_output=True, timeout=20, check=True)
        responses = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertEqual([(r["id"], r.get("error", {}).get("code")) for r in responses], [(None, -32700), (9, None)])


if __name__ == "__main__":
    unittest.main()
