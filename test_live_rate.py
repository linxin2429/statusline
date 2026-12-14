import base64
import hashlib
import io
import json
import time
import unittest
from pathlib import Path
from unittest.mock import patch

import tiktoken

import live_rate
from live_rate import CLIENT, Observer, Window, tokenizer


def status(thread, kind):
    return {"method": "thread/status/changed", "params": {"threadId": thread, "status": {"type": kind}}}


def notice(method, **params):
    return {"method": method, "params": {"threadId": "a", **params}}


def delta(turn, item, text):
    return notice("item/agentMessage/delta", turnId=turn, itemId=item, delta=text)


def started(turn, item):
    return notice("item/started", turnId=turn, item={"id": item, "type": "agentMessage"})


def thread_result(kind, thread="a"):
    return {"result": {"thread": {"id": thread, "status": {"type": kind}}}}


# 按请求方法回放响应的假 App Server 连接。
class Server:
    def __init__(self, observer, inbox, replies=None, stop=None):
        self.observer = observer
        self.inbox = list(inbox)
        self.replies = {"initialize": [{"result": {}}], **(replies or {})}
        self.stop = stop or (lambda server: not server.inbox)
        self.sent = []
        self.windows = []

    def send(self, raw):
        message = json.loads(raw)
        self.sent.append(message)
        if "id" in message:
            queue = self.replies.get(message["method"])
            if queue:
                self.inbox.insert(0, {"id": message["id"], **queue.pop(0)})

    def recv(self, timeout):
        self.windows.append("".join(text for _, text in self.observer.window.parts))
        if self.inbox:
            return json.dumps(self.inbox.pop(0))
        if self.stop(self):
            self.observer.deadline = 0
        time.sleep(min(timeout, 0.005))
        raise TimeoutError

    def methods(self):
        return [message["method"] for message in self.sent]


def listen(observer, server, working=False, version="9.9.9"):
    observer.deadline = time.monotonic() + 5
    with patch("live_rate.sys.stderr", new_callable=io.StringIO) as log:
        observer.listen(server, working, version)
    return log.getvalue()


class WindowTests(unittest.TestCase):
    def test_five_seconds(self):
        window = Window()
        window.add(0, " fast" * 50)
        self.assertIsNone(window.sample(.99))
        self.assertEqual(window.sample(1)[1], 1)
        for second in range(1, 6):
            window.add(second, " test" * 10)
        text, duration = window.sample(5)
        self.assertEqual(text, " test" * 50)
        self.assertEqual(duration, 5)
        self.assertIsNone(window.sample(7))

    def test_pause_starts_new_sample(self):
        window = Window()
        window.add(0, "old")
        window.add(2.01, "new")
        self.assertIsNone(window.sample(2.3))
        self.assertEqual(window.sample(3.1)[0], "new")

    def test_empty_delta_ignored(self):
        window = Window()
        window.add(0, "")
        self.assertIsNone(window.first)


class TokenizerTests(unittest.TestCase):
    def tearDown(self):
        live_rate.verified_vocabulary.cache_clear()

    def test_tokenize_across_delta_boundaries(self):
        self.assertEqual(len(tokenizer().encode_ordinary(" test test test")), 3)
        observer = Observer("a")
        observer.window.add(100, " hel")
        observer.window.add(101.4, "lo")
        with patch.object(observer, "worker"), patch("live_rate.time.monotonic", return_value=101.5):
            self.assertEqual(observer.label(None, "working", "1"), "~0.7 tok/s")
            self.assertIsNone(observer.label(None, "ready", "1"))

    def test_python_ranks_released_without_changing_tokens(self):
        encoding = tokenizer()
        self.assertIs(tokenizer(), encoding)
        self.assertFalse(hasattr(encoding, "_mergeable_ranks"))
        data = (live_rate.verified_vocabulary() / live_rate.VOCABULARY).read_bytes()
        ranks = {base64.b64decode(token): int(rank) for token, rank in
                 (line.split() for line in data.splitlines() if line)}
        reference = tiktoken.Encoding("reference", pat_str=encoding._pat_str, mergeable_ranks=ranks,
                                      special_tokens=encoding._special_tokens)
        text = Path(live_rate.__file__).read_text() + "中文与 English 混合的速率估算文本。🙂\n" * 20
        self.assertEqual(encoding.encode_ordinary(text), reference.encode_ordinary(text))

    def test_release_and_reload(self):
        encoding = tokenizer()
        with patch("live_rate.ctypes.CDLL") as libc:
            live_rate.release_tokenizer()
        libc.return_value.malloc_trim.assert_called_once_with(0)
        self.assertNotIn("o200k_base", tiktoken.registry.ENCODINGS)
        reloaded = tokenizer()
        self.assertIsNot(reloaded, encoding)
        self.assertEqual(reloaded.encode_ordinary(" test test"), encoding.encode_ordinary(" test test"))

    def test_checksum_failure_is_checked_once(self):
        live_rate.verified_vocabulary.cache_clear()
        with patch.object(live_rate, "VOCABULARY_SHA256", "0"), \
                patch("live_rate.hashlib.sha256", wraps=hashlib.sha256) as digest:
            for _ in range(3):
                with self.assertRaisesRegex(ValueError, "词表校验失败"):
                    tokenizer()
        self.assertEqual(digest.call_count, 1)


class LabelTests(unittest.TestCase):
    def test_states(self):
        observer = Observer("a")
        with patch.object(observer, "worker"):
            self.assertIsNone(observer.label(None, "working", "1"))
            observer.error = True
            self.assertEqual(observer.label(None, "thinking", "1"), "实时速率不可用")
            self.assertIsNone(observer.label(None, "ready", "1"))

    def test_worker_started_after_retry_delay(self):
        observer = Observer("a")
        observer.retry_at = time.monotonic() + 60
        observer.label(None, "working", "1")
        self.assertIsNone(observer.worker)
        observer.retry_at = 0
        with patch.object(observer, "run") as run:
            observer.label("/socket", "working", "1.2")
            observer.worker.join(timeout=1)
        run.assert_called_once_with("/socket", True, "1.2")


class ConnectionTests(unittest.TestCase):
    def run_with(self, error, attempts=2):
        observer = Observer("a")
        with patch("live_rate.unix_connect", side_effect=error), \
                patch("live_rate.sys.stderr", new_callable=io.StringIO) as log:
            for _ in range(attempts):
                observer.run("/not-present", True, "1")
        return observer, log.getvalue()

    def test_missing_daemon_keeps_state_label(self):
        for error in (FileNotFoundError, ConnectionRefusedError):
            observer, log = self.run_with(error)
            self.assertFalse(observer.error)
            self.assertGreater(observer.retry_at, time.monotonic())
            self.assertEqual(log.count("未连接共享 App Server"), 1)
            with patch.object(observer, "worker"):
                self.assertIsNone(observer.label("/not-present", "working", "1"))

    def test_connect_failure(self):
        observer, log = self.run_with(PermissionError)
        self.assertTrue(observer.error)
        self.assertEqual(log.count("PermissionError"), 1)

    def test_session_failure_releases_state(self):
        observer = Observer("a")
        observer.joined = True
        observer.window.add(0, "text")

        class Socket:
            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        with patch("live_rate.unix_connect", return_value=Socket()), \
                patch.object(observer, "listen", side_effect=RuntimeError("initialize 失败，错误码 -1")), \
                patch("live_rate.sys.stderr", new_callable=io.StringIO) as log:
            observer.run("/socket", True, "1")
        self.assertTrue(observer.error)
        self.assertFalse(observer.joined)
        self.assertFalse(observer.window.parts)
        self.assertIn("错误码 -1", log.getvalue())


class ProtocolTests(unittest.TestCase):
    def test_message_and_turn_isolation(self):
        observer = Observer("a")
        observer.consume("item/started", {"turnId": "t", "item": {"id": "m", "type": "agentMessage"}})
        chunk = {"turnId": "t", "itemId": "m", "delta": " text"}
        for update in ({"turnId": "other"}, {"itemId": "other"}, {}):
            observer.consume("item/agentMessage/delta", chunk | update)
        self.assertEqual(len(observer.window.parts), 1)
        observer.consume("item/completed", {"turnId": "t", "item": {"id": "other"}})
        self.assertEqual(len(observer.window.parts), 1)
        observer.consume("item/completed", {"turnId": "t", "item": {"id": "m"}})
        self.assertFalse(observer.window.parts)

    def test_joining_mid_message_starts_at_first_delta(self):
        observer = Observer("a")
        observer.consume("item/agentMessage/delta", {"turnId": "t", "itemId": "m", "delta": "x"})
        self.assertEqual(observer.item, ("t", "m"))
        observer.consume("item/started", {"turnId": "t", "item": {"id": "c", "type": "commandExecution"}})
        self.assertEqual(len(observer.window.parts), 1)

    def test_identity_matches_tui(self):
        observer = Observer("a")
        server = Server(observer, [])
        listen(observer, server, version="0.177.4")
        initialize = server.sent[0]
        self.assertEqual(initialize["params"]["clientInfo"], {"name": CLIENT, "version": "0.177.4"})
        self.assertEqual(CLIENT, "codex-tui")
        self.assertIn("item/reasoning/textDelta", initialize["params"]["capabilities"]["optOutNotificationMethods"])

    def test_live_turns_without_status_change(self):
        observer = Observer("a")
        server = Server(observer, [
            status("other", "active"), status("a", "active"), status("a", "active"),
            started("t1", "m1"), delta("t1", "m1", " one"), delta("t1", "m1", " two"),
            notice("turn/completed"),
            # 排队的下一轮直接开始，状态保持 active。
            delta("t2", "m2", " three"),
            notice("item/completed", turnId="t2", item={"id": "m2"}),
            status("a", "idle"),
        ], replies={"thread/resume": [thread_result("active")],
                    "thread/unsubscribe": [{"result": {"status": "unsubscribed"}}]})
        listen(observer, server)
        self.assertEqual(server.methods(), ["initialize", "initialized", "thread/resume", "thread/unsubscribe"])
        self.assertEqual(server.sent[2]["params"], {"threadId": "a", "excludeTurns": True})
        self.assertIn(" one two", server.windows)
        self.assertIn(" three", server.windows)
        self.assertNotIn(" one two three", server.windows)
        self.assertFalse(observer.joined)
        self.assertFalse(observer.window.parts)

    def test_server_requests_never_answered(self):
        observer = Observer("a")
        server = Server(observer, [
            status("a", "active"),
            {"method": "item/commandExecution/requestApproval", "id": 2, "params": {"threadId": "a"}},
            {"method": "item/tool/call", "id": 8, "params": {"threadId": "a"}},
            {"method": "unknown", "id": 14, "params": {}},
            {"method": "unknown", "params": None},
        ], replies={"thread/resume": [thread_result("active")]})
        listen(observer, server)
        self.assertEqual(server.methods(), ["initialize", "initialized", "thread/resume", "thread/unsubscribe"])
        self.assertTrue(all("id" in message or message["method"] == "initialized" for message in server.sent))

    def test_resume_error_retries_while_active(self):
        observer = Observer("a")
        server = Server(observer, [status("a", "active")], replies={
            "thread/resume": [{"error": {"code": -32600, "message": "no rollout found"}},
                              thread_result("active")]},
            stop=lambda server: server.methods().count("thread/resume") == 2 and not server.inbox)
        with patch.object(live_rate, "RESUME_RETRY", 0.01):
            log = listen(observer, server)
        self.assertEqual(server.methods().count("thread/resume"), 2)
        self.assertFalse(observer.error)
        self.assertIn("thread/resume 失败，错误码 -32600", log)
        self.assertEqual(server.methods()[-1], "thread/unsubscribe")

    def test_resume_retries_are_bounded(self):
        observer = Observer("a")
        failure = {"error": {"code": -32600, "message": "no"}}
        server = Server(observer, [status("a", "active")],
                        replies={"thread/resume": [dict(failure) for _ in range(9)]},
                        stop=lambda server: time.monotonic() > started_at + 0.2)
        started_at = time.monotonic()
        with patch.object(live_rate, "RESUME_RETRY", 0.01):
            log = listen(observer, server)
        self.assertEqual(server.methods().count("thread/resume"), live_rate.RESUME_ATTEMPTS)
        self.assertEqual(log.count("thread/resume 失败"), 1)
        self.assertNotIn("thread/unsubscribe", server.methods())

    def test_resume_retry_cancelled_when_idle(self):
        observer = Observer("a")
        server = Server(observer, [status("a", "active")], replies={
            "thread/resume": [{"error": {"code": -1, "message": "no"}}]})
        # 失败响应插在队首，随后状态变为空闲，取消重试。
        server.inbox.append(status("a", "idle"))
        with patch.object(live_rate, "RESUME_RETRY", 0.01):
            listen(observer, server)
        self.assertEqual(server.methods().count("thread/resume"), 1)

    def test_read_when_opened_mid_turn(self):
        for kind, expected in (("active", ["thread/read", "thread/resume"]), ("idle", ["thread/read"])):
            observer = Observer("a")
            server = Server(observer, [], replies={
                "thread/read": [thread_result(kind)], "thread/resume": [thread_result("active")]})
            listen(observer, server, working=True)
            self.assertEqual([m for m in server.methods() if m.startswith("thread/")][:2], expected)
            self.assertEqual(server.sent[2]["params"], {"threadId": "a", "includeTurns": False})

    def test_resume_on_finished_turn_leaves(self):
        observer = Observer("a")
        server = Server(observer, [status("a", "active")], replies={
            "thread/resume": [thread_result("idle")],
            "thread/unsubscribe": [{"error": {"code": -1, "message": "x"}}]})
        log = listen(observer, server)
        self.assertEqual(server.methods()[-2:], ["thread/resume", "thread/unsubscribe"])
        self.assertIn("thread/unsubscribe 失败", log)
        self.assertFalse(observer.joined)

    def test_read_error_is_not_fatal(self):
        observer = Observer("a")
        server = Server(observer, [], replies={"thread/read": [{"error": {"code": -32600, "message": "x"}}]})
        log = listen(observer, server, working=True)
        self.assertIn("thread/read 失败", log)
        self.assertNotIn("thread/resume", server.methods())

    def test_protocol_violations_raise(self):
        cases = [
            ({"initialize": [{"error": {"code": -32600, "message": "x"}}]}, False, RuntimeError),
            ({"thread/read": [thread_result("active", thread="b")]}, True, ValueError),
        ]
        for replies, working, error in cases:
            observer = Observer("a")
            with self.assertRaises(error):
                listen(observer, Server(observer, [], replies=replies), working=working)

    def test_unanswered_request_times_out(self):
        observer = Observer("a")
        server = Server(observer, [], replies={"initialize": []}, stop=lambda server: False)
        with patch.object(live_rate, "RPC_TIMEOUT", 0.02), self.assertRaisesRegex(TimeoutError, "RPC"):
            listen(observer, server)

    def test_lease_expiry_leaves(self):
        observer = Observer("a")
        server = Server(observer, [status("a", "active")], replies={"thread/resume": [thread_result("active")]},
                        stop=lambda server: False)
        observer.deadline = time.monotonic() + 0.05
        with patch("live_rate.sys.stderr"):
            observer.listen(server, False, "1")
        self.assertEqual(server.methods()[-1], "thread/unsubscribe")
        self.assertFalse(observer.joined)


if __name__ == "__main__":
    unittest.main()
