import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import provider


def message(key, tokens, start, end):
    return dict(type="item_completed", thread_id="a", turn_id="one",
                item={"type": "AgentMessage", "id": key},
                content_token_count=tokens, started_at_ms=start, completed_at_ms=end)


class RateTest(unittest.TestCase):
    def setUp(self):
        self.rate = provider.TurnRate("a")
        self.rate.consume(dict(type="task_started", turn_id="one"))

    def test_weighted_average(self):
        self.rate.consume(message("first", 18, 2000, 3000))
        self.assertEqual(self.rate.label("working"), "Working")
        self.rate.consume(message("first", 18, 2000, 3000))
        self.rate.consume(message("other", 100, 3500, 4000) | {"thread_id": "b"})
        self.rate.consume(message("tool", 100, 3500, 4000) | {"item": {"type": "CommandExecution"}})
        self.rate.consume(message("final", 42, 50000, 53000))
        self.rate.consume(dict(type="task_complete", turn_id="one"))
        self.assertEqual(self.rate.label("ready"), "15.0 tok/s avg")
        self.assertEqual(self.rate.label("working"), "Working")
        self.assertEqual(self.rate.label("thinking"), "Thinking")
        self.rate.consume(dict(type="task_started", turn_id="two"))
        self.rate.consume(message("late", 20, 0, 1000))
        self.assertEqual(self.rate.label("ready"), "")

    def test_incomplete_measurement(self):
        for tokens, end in [(None, 250), (20, 0), (20, None)]:
            self.rate.consume(message("bad", tokens, 0, end))
            self.assertEqual(self.rate.label("ready"), "计时不可用")

    def test_partial_record(self):
        with TemporaryDirectory() as tmp, patch.object(provider, "lookup", return_value=(5,)):
            file = Path(tmp) / "events"
            self.rate.path = file
            data = b"skip\n" + json.dumps({"type": "event_msg", "payload":
                {"type": "task_started", "turn_id": "one"}}).encode() + b"\n"
            line = json.dumps({"type": "event_msg", "payload": message("m", 30, 100, 600)}).encode()
            file.write_bytes(data + line[:15])
            self.rate.refresh()
            self.assertEqual(self.rate.label("ready"), "")
            with file.open("ab") as output:
                output.write(line[15:] + b"\n")
            self.rate.refresh()
            self.rate.refresh()
            self.assertEqual(self.rate.label("ready"), "60.0 tok/s avg")

    def test_resource(self):
        state = {"config": {"statusline_items": ["model-with-reasoning","used-tokens","git-branch"]},
                 "thread": {"id": "a", "agent": {"state": "ready"}, "workspace": {"cwd": "/"},
                            "model": {"display_name": "GPT", "reasoning_level": "high"},
                            "usage": {"context": {}, "total": {"total_input_tokens": 200,
                                      "cache_read_input_tokens": 100, "output_tokens": 50}}}}
        self.rate.consume(message("final", 12, 0, 500))
        with patch.object(self.rate.observer, "label", return_value=None), \
                patch.object(provider, "rate_for", return_value=self.rate), \
                patch.object(self.rate, "refresh"), patch.object(provider, "repository", return_value=("work", None)):
            result = provider.dispatch("resources/read", {
                "uri": provider.URI, "_meta": {"com.openai/codex-statusline-state": state}})
        text = result["contents"][0]["text"]
        for label in ("GPT high", "150 used", "24.0 tok/s avg"):
            self.assertIn(label, text)


if __name__ == "__main__":
    unittest.main()
