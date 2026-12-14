import io
import json
import os
import socket
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import MagicMock, patch

import rate_service


class FakeObserver:
    instances = []

    def __init__(self, thread):
        self.thread = thread
        self.worker = None
        self.reply = None
        self.calls = []
        FakeObserver.instances.append(self)

    def label(self, socket_path, state, version):
        self.calls.append((socket_path, state, version))
        self.threads.add(threading.get_ident())
        return self.reply

    threads = set()


class ServiceTest(unittest.TestCase):
    def setUp(self):
        FakeObserver.instances.clear()
        patcher = patch("rate_service.live_rate.Observer", FakeObserver)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.clock = [1000.0]
        clock = patch("rate_service.time.monotonic", lambda: self.clock[0])
        clock.start()
        self.addCleanup(clock.stop)
        self.service = rate_service.Service()

    def test_one_observer_per_thread(self):
        self.assertIsNone(self.service.label("a", "ready", "1"))
        self.service.label("a", "working", "1")
        self.service.label("b", "ready", "2")
        self.assertEqual([o.thread for o in FakeObserver.instances], ["a", "b"])
        self.assertEqual(FakeObserver.instances[0].calls,
                         [(rate_service.DAEMON_SOCKET, "ready", "1"), (rate_service.DAEMON_SOCKET, "working", "1")])

    def test_forget_finished_observers(self):
        self.service.label("a", "ready", "1")
        self.service.label("b", "ready", "1")
        a, b = FakeObserver.instances
        b.worker = MagicMock(is_alive=MagicMock(return_value=True))
        self.clock[0] += rate_service.FORGET_AFTER + 1
        self.service.last_request = self.clock[0]
        self.assertTrue(self.service.tidy())
        self.assertEqual(list(self.service.observers), ["b"])

    def test_release_tokenizer_after_quiet_period(self):
        FakeObserver.instances.clear()
        self.service.label("a", "working", "1")
        FakeObserver.instances[0].reply = "~9.0 tok/s"
        self.service.label("a", "working", "1")
        with patch("rate_service.live_rate.release_tokenizer") as release:
            self.clock[0] += rate_service.RELEASE_AFTER
            self.service.last_request = self.clock[0]
            self.service.tidy()
            release.assert_not_called()
            self.clock[0] += 1
            self.service.last_request = self.clock[0]
            self.service.tidy()
            self.service.tidy()
        release.assert_called_once()

    def test_idle_exit_shuts_down(self):
        server = MagicMock()
        self.service.label("a", "ready", "1")
        self.assertTrue(self.service.tidy())
        self.clock[0] += rate_service.IDLE_EXIT + 1
        self.service.watch(server, interval=0)
        server.shutdown.assert_called_once()


class ProcessTest(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        run = Path(temp.name) / "run"
        self.paths = {"RUN": run, "SERVICE_SOCKET": run / "rate.sock", "SERVICE_LOCK": run / "service.lock"}
        for name, value in self.paths.items():
            patcher = patch.object(rate_service, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def request(self, payload):
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(5)
            conn.connect(str(self.paths["SERVICE_SOCKET"]))
            conn.sendall(payload + b"\n")
            return json.loads(conn.makefile("rb").readline())

    def test_serve_until_idle(self):
        FakeObserver.threads.clear()
        with patch.object(rate_service, "IDLE_EXIT", .5), patch.object(rate_service, "REQUEST_TIMEOUT", .2), \
                patch("rate_service.live_rate.Observer", FakeObserver), \
                patch("rate_service.sys.stderr", new_callable=io.StringIO):
            worker = threading.Thread(target=rate_service.main)
            worker.start()
            deadline = time.monotonic() + 5
            while not self.paths["SERVICE_SOCKET"].exists():
                self.assertLess(time.monotonic(), deadline)
                time.sleep(.01)
            self.assertEqual(self.paths["RUN"].stat().st_mode & 0o777, 0o700)
            self.assertEqual(self.paths["SERVICE_LOCK"].read_text().strip(), str(os.getpid()))
            # 连接后不发送请求的客户端超时断开，不阻塞后续请求。
            with socket.socket(socket.AF_UNIX) as stuck:
                stuck.connect(str(self.paths["SERVICE_SOCKET"]))
                for thread in ("a", "b", "a"):
                    reply = self.request(json.dumps({"thread": thread, "state": "ready", "version": "1"}).encode())
                    self.assertEqual(reply, {"label": None})
            for payload in (b"{broken", b'{"thread": "a"}'):
                self.assertIn("error", self.request(payload))
            worker.join(10)
        # 分词只在同一线程中进行。
        self.assertEqual(len(FakeObserver.threads), 1)
        self.assertFalse(worker.is_alive())
        self.assertFalse(self.paths["SERVICE_SOCKET"].exists())

    def test_single_instance(self):
        self.paths["RUN"].mkdir(mode=0o700)
        # 另一个进程持有锁时，新实例等待后退出，不删除正在使用的 socket。
        holder = subprocess.Popen([sys.executable, "-c", HOLD_LOCK, str(self.paths["SERVICE_LOCK"])],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.addCleanup(holder.stdout.close)
        self.addCleanup(holder.wait, 5)
        self.addCleanup(holder.stdin.close)
        self.assertEqual(holder.stdout.readline().strip(), "locked")
        self.paths["SERVICE_SOCKET"].write_text("busy")
        with patch.object(rate_service, "LOCK_WAIT", .2), \
                patch("rate_service.sys.stderr", new_callable=io.StringIO) as log:
            rate_service.main()
        self.assertIn("已在运行", log.getvalue())
        self.assertEqual(self.paths["SERVICE_SOCKET"].read_text(), "busy")


HOLD_LOCK = """
import fcntl, sys
with open(sys.argv[1], "a+") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    print("locked", flush=True)
    sys.stdin.read()
"""


if __name__ == "__main__":
    unittest.main()
