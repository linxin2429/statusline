# 在隔离 CODEX_HOME、隔离共享 Daemon 和回环地址上的模拟模型中验证状态栏，不连接用户会话或付费模型。
# 运行：.venv/bin/python -EsB -m unittest -v integration_test
# 需要 PATH 中的 codex。真实 TUI 用例另需 tmux，缺少时跳过。升级 Codex 后应重新运行。
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

from websockets.sync.client import unix_connect

ROOT = Path(__file__).resolve().parent
APPROVAL = "item/commandExecution/requestApproval"
TOOL = "item/tool/call"
DELTA = "item/agentMessage/delta"
DONE = "turn/completed"
DELTAS = 12
VERSION = subprocess.run(["codex", "--version"], capture_output=True, text=True,
                         check=True).stdout.split()[-1]
HOME = WORK = SOCKET = None


class Model(BaseHTTPRequestHandler):
    # 每次请求取一个模式。calls 记录模式和标识请求来源的头部。
    modes = []
    calls = []

    def log_message(self, *args):
        pass

    def do_POST(self):
        try:
            self.reply()
        except (BrokenPipeError, ConnectionResetError):
            return

    def reply(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        mode = Model.modes.pop(0) if Model.modes else "plain"
        Model.calls.append({"mode": mode, "user-agent": self.headers.get("user-agent"),
                            "originator": self.headers.get("originator")})
        index = len(Model.calls)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def send(kind, **params):
            self.wfile.write(("data: " + json.dumps({"type": "response." + kind, **params}) + "\n\n").encode())
            self.wfile.flush()

        response = dict(id=f"resp_{index}", status="in_progress")
        send("created", response=response)
        time.sleep(.3)
        if mode in ("tool", "approval"):
            name, args = ("test_echo", {}) if mode == "tool" else ("exec_command", {
                "cmd": "printf 'approval-test\\n'", "sandbox_permissions": "require_escalated",
                "justification": "Local test of approval notifications with printf only"})
            item = dict(type="function_call", name=name, id=f"fc_{index}", call_id=f"call_{index}",
                        arguments=json.dumps(args))
        else:
            item = dict(id=f"msg_{index}", type="message", role="assistant", phase="final_answer", content=[])
            send("output_item.added", output_index=0, item=item)
            text = ""
            for _ in range(40 if mode == "long" else DELTAS):
                text += " test test test"
                send("output_text.delta", output_index=0, content_index=0, item_id=item["id"],
                     delta=" test test test")
                time.sleep(.1)
            item.update(content=[dict(type="output_text", text=text)],
                        internal_chat_message_metadata_passthrough={"content_token_count": len(text.split())})
        send("output_item.done", output_index=0, item=item)
        response.update(status="completed", output=[item],
                        usage={"input_tokens": 10000, "output_tokens": 30, "total_tokens": 10030})
        send("completed", response=response)


class Client:
    def __init__(self, name, version=VERSION):
        self.ws = unix_connect(str(SOCKET), proxy=None, compression=None, max_size=16 * 1024 * 1024)
        self.events = []
        self.sequence = 0
        self.call("initialize", clientInfo={"name": name, "version": version},
                  capabilities={"experimentalApi": True})
        self.ws.send(json.dumps({"method": "initialized", "params": {}}))

    def recv(self, timeout=20):
        message = json.loads(self.ws.recv(timeout=timeout))
        if "method" in message:
            self.events.append(message)
        return message

    def call(self, method, **params):
        self.sequence += 1
        self.ws.send(json.dumps({"id": self.sequence, "method": method, "params": params}))
        while True:
            message = self.recv()
            if message.get("id") == self.sequence and "method" not in message:
                if "error" in message:
                    raise AssertionError((method, message["error"]))
                return message["result"]

    def expect(self, method):
        while True:
            message = self.recv()
            if message.get("method") == method:
                return message
            if message.get("method") == DONE and method != DONE:
                raise AssertionError((method, message["params"]["turn"]["status"]))

    def make(self):
        return self.call("thread/start", cwd=str(WORK), approvalPolicy="on-request", approvalsReviewer="user",
                         sandbox="read-only", dynamicTools=[dict(
                             type="function", name="test_echo", description="test only",
                             inputSchema={"type": "object", "properties": {}})])["thread"]["id"]

    def start(self, thread, text="test rate"):
        return self.call("turn/start", threadId=thread, input=[{"type": "text", "text": text}])["turn"]["id"]

    def queue(self, thread):
        self.call("thread/queue/add", threadId=thread, input=[{"type": "text", "text": "queued"}],
                  clientUserMessageId=str(uuid.uuid4()))

    def finish(self):
        return self.expect(DONE)["params"]["turn"]["status"]

    def sample(self, read):
        # 轮次进行中反复读取状态，直到收到 turn/completed。
        values = []
        while True:
            values.append(read())
            try:
                if self.recv(timeout=.25).get("method") == DONE:
                    return values
            except TimeoutError:
                continue

    def respond(self, request, decision):
        result = {"decision": decision} if request["method"] == APPROVAL else {
            "success": True, "contentItems": [{"type": "inputText", "text": "ok"}]}
        self.ws.send(json.dumps({"id": request["id"], "result": result}))

    def close(self):
        self.ws.close()


def watcher(thread):
    import live_rate

    class Watch(live_rate.Observer):
        def __init__(self):
            super().__init__(thread)
            self.seen = []

        def consume(self, method, params):
            if method == DELTA:
                self.seen.append((params["turnId"], params["itemId"]))
            super().consume(method, params)

    return Watch()


def until(predicate, timeout=5):
    limit = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() > limit:
            raise AssertionError("等待超时")
        time.sleep(.02)


def notifications():
    path = HOME / "notify.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def daemon(action):
    result = subprocess.run(["codex", "app-server", "daemon", action], capture_output=True, text=True,
                            env={**os.environ, "CODEX_HOME": str(HOME)}, timeout=60)
    if result.returncode:
        raise RuntimeError(result.stderr)


def setUpModule():
    global HOME, WORK, SOCKET
    sys.path.insert(0, str(ROOT))
    base = Path(tempfile.mkdtemp(prefix="codex-rate-it-"))
    HOME, WORK = base / "home", base / "project"
    HOME.mkdir(mode=0o700)
    WORK.mkdir()
    SOCKET = HOME / "app-server-control/app-server-control.sock"
    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    (HOME / "notify.sh").write_text('printf \'%s\\n\' "$1" >> "$(dirname "$0")/notify.jsonl"\n')
    (HOME / "config.toml").write_text(f'''model = "gpt-5.4"
model_provider = "localtest"
suppress_unstable_features_warning = true
check_for_update_on_startup = false
notify = ["/bin/sh", "{HOME}/notify.sh"]
[model_providers.localtest]
name = "Local test"
base_url = "http://127.0.0.1:{server.server_port}/v1"
wire_api = "responses"
[projects."{WORK}"]
trust_level = "trusted"
[features]
tui_extensions_statusline = true
[mcp_servers.token_rate]
command = "{sys.executable}"
args = ["-EsB", "{ROOT}/provider.py"]
env_vars = ["CODEX_HOME"]
omit_tools_from = ["direct", "deferred", "code_mode"]
[tui]
status_line_provider = {{ server = "token_rate", tool = "token_rate" }}
status_line = ["model-with-reasoning", "project-name", "used-tokens"]
''')
    (HOME / "app-server-daemon").mkdir()
    (HOME / "app-server-daemon/settings.json").write_text('{"updater":{"autoUpdateEnabled":false}}')
    daemon("start")


def tearDownModule():
    try:
        for pid in services():
            os.kill(pid, signal.SIGTERM)
        until(lambda: not services())
        daemon("stop")
    finally:
        # Daemon 停止命令返回后，子进程可能还在写入插件目录，短暂重试删除。
        limit = time.monotonic() + 10
        while True:
            try:
                shutil.rmtree(HOME.parent)
                break
            except OSError:
                if time.monotonic() > limit:
                    raise
                time.sleep(.2)


class ObserverTest(unittest.TestCase):
    def setUp(self):
        import live_rate
        self.owner = Client("codex-tui")
        self.addCleanup(self.owner.close)
        for target, value in (("live_rate.sys.stderr", None), ("live_rate.LEASE", 2.0)):
            patcher = patch(target, value) if value else patch(target)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.live_rate = live_rate

    def watch(self, thread):
        # 像 TUI 一样每 0.5 秒读取一次状态栏，维持观察端租约。
        observer = watcher(thread)
        stop = threading.Event()

        def keep():
            while not stop.wait(.5):
                observer.label(SOCKET, "ready", VERSION)

        def close():
            if not stop.is_set():
                stop.set()
                observer.deadline = 0
                observer.worker.join(10)

        observer.label(SOCKET, "ready", VERSION)
        threading.Thread(target=keep, daemon=True).start()
        self.addCleanup(close)
        time.sleep(.3)
        observer.close = close
        return observer

    def test_identity_unchanged(self):
        thread = self.owner.make()
        self.owner.start(thread)
        self.assertEqual(self.owner.finish(), "completed")
        baseline = Model.calls[-1]
        observer = self.watch(thread)
        self.owner.start(thread)
        until(lambda: observer.joined)
        # 排队的轮次不经过 turn/start，沿用会话里当前记录的客户端信息。
        self.owner.queue(thread)
        self.assertEqual([self.owner.finish(), self.owner.finish()], ["completed", "completed"])
        until(lambda: not observer.joined)
        self.assertEqual(len(observer.seen), 2 * DELTAS)
        for call in Model.calls[-2:]:
            self.assertEqual((call["user-agent"], call["originator"]),
                             (baseline["user-agent"], baseline["originator"]))
        until(lambda: len([n for n in notifications() if n["thread-id"] == thread]) == 3)
        self.assertEqual({n["client"] for n in notifications() if n["thread-id"] == thread}, {"codex-tui"})

        # 对照：使用其他客户端名称恢复会话会改写排队轮次的客户端和 User-Agent，说明上面的检查有效。
        observer.close()
        other = Client("codex_rate_meter", "1.0")
        try:
            self.owner.start(thread)
            other.call("thread/resume", threadId=thread, excludeTurns=True)
            self.owner.queue(thread)
            self.assertEqual([self.owner.finish(), self.owner.finish()], ["completed", "completed"])
        finally:
            other.close()
        until(lambda: len([n for n in notifications() if n["thread-id"] == thread]) == 5)
        self.assertEqual(notifications()[-1]["client"], "codex_rate_meter")
        self.assertNotEqual(Model.calls[-1]["user-agent"], baseline["user-agent"])
        Client("codex-tui").close()

    def test_first_turn_of_new_thread(self):
        thread = self.owner.make()
        observer = self.watch(thread)
        self.owner.start(thread)
        self.assertEqual(self.owner.finish(), "completed")
        until(lambda: not observer.joined)
        self.assertEqual(len(observer.seen), DELTAS)
        self.assertFalse(observer.error)

    def test_live_label_during_turn(self):
        thread = self.owner.make()
        observer = self.watch(thread)
        Model.modes.append("long")
        self.owner.start(thread)
        until(lambda: observer.joined)
        labels = self.owner.sample(lambda: observer.label(SOCKET, "working", VERSION))
        live = [label for label in labels if label]
        self.assertTrue(live)
        self.assertTrue(all(label.startswith("~") and label.endswith(" tok/s") for label in live), live)
        self.assertIsNone(labels[0])

    def test_interactive_requests_stay_with_owner(self):
        thread = self.owner.make()
        observer = self.watch(thread)
        for mode, method, decision, status in [("approval", APPROVAL, "decline", "declined"),
                                               ("approval", APPROVAL, "accept", "completed"),
                                               ("tool", TOOL, "", "completed")]:
            before = len(Model.calls)
            Model.modes.append(mode)
            self.owner.start(thread)
            request = self.owner.expect(method)
            until(lambda: observer.joined)
            time.sleep(.2)
            self.owner.respond(request, decision)
            self.assertEqual(self.owner.finish(), "completed")
            until(lambda: not observer.joined)
            items = self.owner.call("thread/read", threadId=thread, includeTurns=True)["thread"]["turns"][-1]["items"]
            record = next(i for i in items if i["type"] in ("commandExecution", "dynamicToolCall"))
            self.assertEqual(record["status"], status, mode)
            self.assertEqual(len(Model.calls) - before, 2)
        turn = self.owner.start(thread)
        self.owner.expect(DELTA)
        self.owner.call("turn/interrupt", threadId=thread, turnId=turn)
        self.assertEqual(self.owner.finish(), "interrupted")
        until(lambda: not observer.joined)
        self.assertIsNone(observer.item)
        self.assertFalse(observer.window.parts)

    def test_lease_expiry_and_reconnect(self):
        thread = self.owner.make()
        observer = watcher(thread)
        with patch.object(self.live_rate, "LEASE", .8):
            observer.label(SOCKET, "ready", VERSION)
            time.sleep(.2)
            self.owner.start(thread)
            until(lambda: observer.joined)
            until(lambda: not observer.worker.is_alive())
            self.assertFalse(observer.joined)
            self.assertEqual(self.owner.finish(), "completed")
        before = len(observer.seen)
        observer.label(SOCKET, "ready", VERSION)
        time.sleep(.2)
        self.owner.start(thread)
        until(lambda: observer.joined)
        self.assertEqual(self.owner.finish(), "completed")
        until(lambda: not observer.joined)
        self.assertEqual(len(observer.seen) - before, DELTAS)
        observer.deadline = 0
        observer.worker.join(10)

    def test_missing_daemon_socket(self):
        observer = watcher("none")
        observer.label(HOME / "missing.sock", "working", VERSION)
        observer.worker.join(5)
        self.assertFalse(observer.error)
        self.assertIsNone(observer.label(HOME / "missing.sock", "working", VERSION))


class Provider:
    # 以 Codex 的方式启动状态栏进程：stdio MCP，只带少量环境变量。
    def __init__(self, cwd):
        self.process = subprocess.Popen([sys.executable, "-EsB", str(ROOT / "provider.py")], cwd=cwd,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                        env={"PATH": os.environ["PATH"], "HOME": os.environ["HOME"],
                                             "CODEX_HOME": str(HOME)}, text=True)
        self.sequence = 0
        self.stderr = None
        self.request("initialize", protocolVersion="2025-06-18")

    def stop(self):
        if self.process.stdin.closed:
            return self.stderr
        self.process.stdin.close()
        self.process.wait(10)
        self.stderr = self.process.stderr.read()
        self.process.stderr.close()
        self.process.stdout.close()
        return self.stderr

    def request(self, method, **params):
        self.sequence += 1
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.sequence, "method": method,
                                            "params": params}) + "\n")
        self.process.stdin.flush()
        response = json.loads(self.process.stdout.readline())
        assert response["id"] == self.sequence, response
        return response

    def read(self, thread, state):
        snapshot = {"app": {"cli_version": VERSION}, "config": {"statusline_items": ["used-tokens"]},
                    "thread": {"id": thread, "agent": {"state": state}, "workspace": {"cwd": str(WORK)},
                               "model": {"display_name": "gpt-5.4"}, "usage": {"context": {}}}}
        result = self.request("resources/read", uri="ui://token-rate/status",
                              _meta={"com.openai/codex-statusline-state": snapshot})["result"]
        return [c["children"][0] for c in json.loads(result["contents"][0]["text"])["children"]
                if isinstance(c, dict)]

    def mapped(self, name):
        return name in Path(f"/proc/{self.process.pid}/maps").read_text()


def services():
    # 属于本次隔离 CODEX_HOME 的共享实时速率服务进程。
    found = []
    for entry in Path("/proc").iterdir():
        try:
            if (entry.name.isdigit() and b"rate_service.py" in (entry / "cmdline").read_bytes() and
                    f"CODEX_HOME={HOME}".encode() in (entry / "environ").read_bytes().split(b"\0")):
                found.append(int(entry.name))
        except OSError:
            continue
    return found


class ProviderTest(unittest.TestCase):
    def setUp(self):
        self.owner = Client("codex-tui")
        self.addCleanup(self.owner.close)
        self.provider = Provider(WORK)
        self.addCleanup(self.provider.stop)

    def warm(self, provider, thread):
        # 第一次读取启动共享服务，再读一次让服务为该会话建立观察连接。
        provider.read(thread, "ready")
        until(lambda: (HOME / "statusline-rate/rate.sock").exists())
        provider.read(thread, "ready")
        time.sleep(.3)

    def test_live_and_average(self):
        thread = self.owner.make()
        self.assertEqual(self.provider.read(thread, "ready"), [])
        self.assertIn("token_rate", json.dumps(self.provider.request("tools/list")))
        self.assertIn("ui://token-rate/status", json.dumps(self.provider.request("tools/call", name="token_rate")))
        self.warm(self.provider, thread)
        Model.modes.append("long")
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(any(label and re.fullmatch(r"~\d+\.\d tok/s", label[0]) for label in labels), labels)
        until(lambda: re.fullmatch(r"\d+\.\d tok/s avg", "".join(self.provider.read(thread, "ready"))))
        # 状态栏进程本身不加载分词器和 websockets。
        self.assertFalse(self.provider.mapped("tiktoken"))
        self.assertEqual(len(services()), 1)
        self.assertEqual(self.provider.stop(), "")

    def test_providers_share_one_service(self):
        other_dir = WORK.parent / "project2"
        other_dir.mkdir(exist_ok=True)
        other = Provider(other_dir)
        self.addCleanup(other.stop)
        first, second = self.owner.make(), self.owner.make()
        self.warm(self.provider, first)
        self.warm(other, second)
        Model.modes.extend(["long", "long"])
        self.owner.start(first)
        self.owner.start(second)
        labels = self.owner.sample(lambda: (self.provider.read(first, "working"), other.read(second, "working")))
        self.owner.finish()
        self.assertTrue(any(a and a[0].startswith("~") for a, _ in labels), labels)
        self.assertTrue(any(b and b[0].startswith("~") for _, b in labels), labels)
        self.assertEqual(len(services()), 1)
        self.assertFalse(other.mapped("tiktoken"))
        self.assertEqual(other.stop(), "")


@unittest.skipUnless(shutil.which("tmux"), "需要 tmux")
class TuiTest(unittest.TestCase):
    def tmux(self, *args):
        # socket 放在临时目录中，测试结束后随目录删除。
        return subprocess.run(["tmux", "-S", str(HOME / "tmux.sock"), *args], capture_output=True,
                              text=True, check=True).stdout

    def test_status_line(self):
        self.tmux("new-session", "-d", "-s", "demo", "-x", "150", "-y", "30", "-c", str(WORK),
                  "-e", f"CODEX_HOME={HOME}", "codex")
        self.addCleanup(self.tmux, "kill-server")
        until(lambda: "gpt-5.4" in self.tmux("capture-pane", "-p", "-t", "demo"), timeout=20)
        self.tmux("send-keys", "-t", "demo", "test rate")
        time.sleep(.3)
        Model.modes.append("long")
        self.tmux("send-keys", "-t", "demo", "Enter")
        lines = []
        limit = time.monotonic() + 20
        while time.monotonic() < limit and not any("tok/s avg" in line for line in lines[-1:]):
            time.sleep(.5)
            lines.append(next((line.strip() for line in self.tmux("capture-pane", "-p", "-t", "demo").splitlines()
                               if "gpt-5.4" in line), ""))
        self.assertTrue(any("~" in line and "tok/s" in line and "avg" not in line for line in lines), lines)
        # 平均值来自隔离 CODEX_HOME 的会话记录，说明 Codex 已把 CODEX_HOME 转发给状态栏进程。
        self.assertRegex(lines[-1], r"\d+\.\d tok/s avg")


if __name__ == "__main__":
    unittest.main()
