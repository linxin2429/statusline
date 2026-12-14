import json
import time
import unittest
from unittest.mock import patch

from live_rate import Observer, Window, tokenizer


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

    def test_tokenize_across_delta_boundaries(self):
        encoding = tokenizer()
        self.assertEqual(len(encoding.encode_ordinary(" test test test")), 3)
        observer = Observer("a")
        now = time.monotonic()
        observer.window.add(now-1.5, " hel")
        observer.window.add(now-.1, "lo")
        with patch.object(observer, "worker"):
            self.assertEqual(observer.label(None, "working"), "~0.7 tok/s")
            self.assertIsNone(observer.label(None, "ready"))


class ProtocolTests(unittest.TestCase):
    def test_message_and_turn_isolation(self):
        observer = Observer("a")
        observer.consume("item/started", {"turnId":"t", "item":{"id":"m", "type":"agentMessage"}})
        chunk = {"turnId":"t", "itemId":"m", "delta":" text"}
        for update in ({"turnId":"other"}, {"itemId":"other"}, {}):
            observer.consume("item/agentMessage/delta", chunk | update)
        self.assertEqual(len(observer.window.parts), 1)
        observer.consume("item/completed", {"turnId":"t", "item":{"id":"m"}})
        self.assertFalse(observer.window.parts)

    def test_control_messages_never_receive_rpc_responses(self):
        observer = Observer("a")
        observer.deadline = time.monotonic()+5
        def status(thread, state):
            return {"method":"thread/status/changed",
                    "params":{"threadId":thread, "status":{"type":state}}}
        inbox = [
            {"id":1,"result":{}},
            status("other","active"), status("a","active"), status("a","active"),
            {"method":"item/commandExecution/requestApproval","id":2,"params":{"threadId":"a"}},
            {"method":"item/tool/call","id":8,"params":{"threadId":"a"}},
            {"method":"unknown","id":14,"params":{}},
            {"id":2,"result":{"thread":{"id":"a","status":{"type":"active"}}}},
            status("a","idle"), {"method":"turn/completed","params":{"threadId":"a"}},
            {"id":3,"result":{"status":"unsubscribed"}},
        ]
        class Socket:
            sent = []
            def send(self, raw):
                self.sent.append(json.loads(raw))
            def recv(self, timeout):
                if not inbox:
                    observer.deadline = 0
                    raise TimeoutError
                return json.dumps(inbox.pop(0))
        ws = Socket()
        observer.listen(ws, False)
        self.assertEqual([m["method"] for m in ws.sent],
                         ["initialize","initialized","thread/resume","thread/unsubscribe"])
        self.assertEqual(ws.sent[2]["params"], {"threadId":"a","excludeTurns":True})
        self.assertFalse(observer.joined)

    def test_unavailable_socket(self):
        observer = Observer("a")
        with patch("live_rate.unix_connect", side_effect=FileNotFoundError), \
                patch("live_rate.sys.stderr"):
            observer.label("/not-present", "working")
            observer.worker.join(timeout=1)
            self.assertTrue(observer.error)
            self.assertEqual(observer.label("/not-present", "working"), "实时速率不可用")
            self.assertIsNone(observer.label("/not-present", "ready"))


if __name__ == "__main__":
    unittest.main()
