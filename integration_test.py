# 在隔离 CODEX_HOME、隔离共享 Daemon 和回环地址上的模拟模型中验证 Rust 状态栏，不连接用户会话或付费模型。
# 直接启动的进程使用 --config，TUI 从本地市场安装插件，读取隔离 HOME 的 ccstatusline 配置。
# 先构建 release 可执行文件，再运行：.venv/bin/python -EsB -m unittest -v integration_test
# STATUSLINE 环境变量可指定其他可执行文件。需要 PATH 中的 codex。真实 TUI 用例另需 tmux，缺少时跳过。
# 升级 Codex 后应重新运行。
import ctypes
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from websockets.sync.client import unix_connect

from scripts.codex_client import StatuslineClient

ROOT = Path(__file__).resolve().parent
BINARY = Path(os.environ.get("STATUSLINE", ROOT / "target/x86_64-unknown-linux-gnu/release/statusline"))
APPROVAL = "item/commandExecution/requestApproval"
TOOL = "item/tool/call"
DELTA = "item/agentMessage/delta"
DONE = "turn/completed"
DELTAS = 12
# 与状态栏的观察端租约、RPC 超时相同。
LEASE = 6.0
RPC_TIMEOUT = 3.0
LIBC = ctypes.CDLL(None, use_errno=True)
PIDFD_GETFD = 438
# output-speed（rawValue）显示的速率：有实时样本时为实时速率，否则为本轮平均值。
LIVE = re.compile(r"~\d+\.\d t/s")
AVERAGE = re.compile(r"(?<![~\d.])\d+\.\d t/s")
# Provider 只显示 output-speed。
SPEED_LINES = [[{"id": "speed", "type": "output-speed", "rawValue": True}]]
MARK = "statusline-it"
VERSION = HOME = USER = WORK = SOCKET = SERVER = None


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
    def __init__(self, name, version=None):
        self.ws = unix_connect(str(SOCKET), proxy=None, compression=None, max_size=16 * 1024 * 1024)
        self.events = []
        self.sequence = 0
        self.call("initialize", clientInfo={"name": name, "version": version or VERSION},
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


def until(predicate, timeout=5):
    limit = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() > limit:
            raise AssertionError("等待超时")
        time.sleep(.02)


def notifications():
    path = HOME / "notify.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def provider_settings():
    return HOME / "provider-settings.json"


def tui_settings():
    return USER / ".config/ccstatusline/settings.json"


def write_settings(path, settings):
    # 先写临时文件再改名：状态栏每秒读取一次，不会读到写了一半的配置。
    temp = path.with_suffix(".tmp")
    temp.write_text(settings if isinstance(settings, str) else json.dumps(settings))
    temp.rename(path)


def codex(*args):
    result = subprocess.run(["codex", *args], capture_output=True, text=True,
                            env={**os.environ, "HOME": str(USER), "CODEX_HOME": str(HOME)}, timeout=60)
    if result.returncode:
        raise RuntimeError(result.stderr)


def install_plugin(base):
    # 临时市场使用本次指定的可执行文件，不依赖工作树里是否构建过插件。
    market = base / "market"
    shutil.copytree(ROOT / ".agents/plugins", market / ".agents/plugins")
    plugin = market / "plugins/statusline"
    shutil.copytree(ROOT / "plugins/statusline", plugin, ignore=shutil.ignore_patterns("bin"))
    (plugin / "bin").mkdir()
    shutil.copy2(BINARY, plugin / "bin/statusline")
    codex("plugin", "marketplace", "add", str(market))
    codex("plugin", "add", "statusline@statusline-local")


def setUpModule():
    global VERSION, HOME, USER, WORK, SOCKET, SERVER
    if not os.access(BINARY, os.X_OK):
        raise RuntimeError(f"找不到状态栏可执行文件 {BINARY}，先运行 cargo build --release")
    if not shutil.which("codex"):
        raise unittest.SkipTest("需要 PATH 中的 codex")
    result = subprocess.run(["codex", "--version"], capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError(f"codex --version 失败：{result.stderr.strip()}")
    VERSION = result.stdout.split()[-1]
    base = Path(tempfile.mkdtemp(prefix="codex-rate-it-"))
    # HOME 为隔离的 CODEX_HOME；USER 为测试直接启动的状态栏进程的主目录（widget 缓存）。
    HOME, USER, WORK = base / "home", base / "user", base / "project"
    HOME.mkdir(mode=0o700)
    tui_settings().parent.mkdir(parents=True)
    WORK.mkdir()
    SOCKET = HOME / "app-server-control/app-server-control.sock"
    SERVER = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=SERVER.serve_forever, daemon=True).start()
    (HOME / "notify.sh").write_text('printf \'%s\\n\' "$1" >> "$(dirname "$0")/notify.jsonl"\n')
    (HOME / "config.toml").write_text(f'''model = "gpt-5.4"
model_provider = "localtest"
suppress_unstable_features_warning = true
check_for_update_on_startup = false
notify = ["/bin/sh", "{HOME}/notify.sh"]
[model_providers.localtest]
name = "Local test"
base_url = "http://127.0.0.1:{SERVER.server_port}/v1"
wire_api = "responses"
[projects."{WORK}"]
trust_level = "trusted"
[features]
tui_extensions_statusline = true
[tui]
status_line_provider = {{ server = "token_rate", tool = "token_rate" }}
''')
    write_settings(provider_settings(), {"version": 3, "colorLevel": 0, "codex": {"lines": SPEED_LINES}})
    (HOME / "app-server-daemon").mkdir()
    (HOME / "app-server-daemon/settings.json").write_text('{"updater":{"autoUpdateEnabled":false}}')
    try:
        install_plugin(base)
        codex("app-server", "daemon", "start")
    except BaseException:
        cleanup()
        raise


def tearDownModule():
    try:
        codex("app-server", "daemon", "stop")
    finally:
        cleanup()


def cleanup():
    SERVER.shutdown()
    SERVER.server_close()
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


class Provider(StatuslineClient):
    # 测试用的状态栏进程：读取时使用隔离环境中 codex 的版本号，并能检查观察端的线程与连接。
    def __init__(self, cwd, home=None):
        self.keepers = []
        super().__init__([str(BINARY), "codex", "--config", str(provider_settings())], cwd, home or HOME, USER)

    def stop(self):
        if not self.process.stdin.closed:
            for close in self.keepers:
                close()
        return super().stop()

    def read(self, thread, state):
        return super().read(thread, state, VERSION)

    def threads(self):
        # 主线程之外每个观察端连接一个线程，连接结束后线程退出。
        return len(os.listdir(f"/proc/{self.process.pid}/task"))

    def observing(self):
        # 观察端处于稳定等待：已完成 initialize 且没有待响应的请求，之后的会话状态通知不会遗漏。
        # 观察端每次等待前设置读超时：握手时 2 秒，有待响应请求时不超过 RPC 超时，稳定等待时为租约剩余时间。
        # 用 pidfd_getfd 复制状态栏进程里唯一的 socket（观察端连接）读取这个值。
        pid = self.process.pid
        sockets = [int(fd) for fd in os.listdir(f"/proc/{pid}/fd")
                   if os.readlink(f"/proc/{pid}/fd/{fd}").startswith("socket:")]
        if not sockets:
            return False
        assert len(sockets) == 1, sockets
        pidfd = os.pidfd_open(pid)
        try:
            fd = LIBC.syscall(PIDFD_GETFD, pidfd, sockets[0], 0)
            if fd < 0:
                raise OSError(ctypes.get_errno(), "pidfd_getfd 失败")
        finally:
            os.close(pidfd)
        with socket.socket(fileno=fd) as copy:
            seconds, micros = struct.unpack("ll", copy.getsockopt(socket.SOL_SOCKET, socket.SO_RCVTIMEO, 16))
        return seconds + micros / 1e6 > RPC_TIMEOUT

    def keep(self, thread):
        # 像 TUI 一样每 0.5 秒读取一次状态栏，维持观察端租约，直到进程停止。
        stop = threading.Event()

        def loop():
            while not stop.wait(.5):
                self.read(thread, "ready")

        self.read(thread, "ready")
        worker = threading.Thread(target=loop, daemon=True)
        worker.start()

        def close():
            stop.set()
            worker.join(5)

        self.keepers.append(close)


def live(labels):
    # 生成中读取到速率的那些次。没有实时样本时没有速率行。
    return [label for label in labels if label and LIVE.fullmatch(label[0])]


class Case(unittest.TestCase):
    # 模拟模型的模式队列和调用记录每个测试重新开始，失败测试剩下的模式不影响后续测试。
    def setUp(self):
        Model.modes.clear()
        Model.calls.clear()


class ObserverTest(Case):
    # 通过状态栏进程的输出黑盒验证观察端。
    def setUp(self):
        super().setUp()
        self.owner = Client("codex-tui")
        self.addCleanup(self.owner.close)
        self.provider = Provider(WORK)
        self.addCleanup(self.provider.stop)

    def watch(self, thread):
        self.provider.keep(thread)
        until(self.provider.observing)

    def test_identity_unchanged(self):
        thread = self.owner.make()
        self.owner.start(thread)
        self.assertEqual(self.owner.finish(), "completed")
        baseline = Model.calls[-1]
        self.watch(thread)
        Model.modes.append("long")
        self.owner.start(thread)
        # 出现实时速率说明观察端已接入并收到增量。
        until(lambda: live([self.provider.read(thread, "working")]), timeout=10)
        # 排队的轮次不经过 turn/start，沿用会话里当前记录的客户端信息。
        self.owner.queue(thread)
        self.assertEqual([self.owner.finish(), self.owner.finish()], ["completed", "completed"])
        for call in Model.calls[-2:]:
            self.assertEqual((call["user-agent"], call["originator"]),
                             (baseline["user-agent"], baseline["originator"]))
        until(lambda: len([n for n in notifications() if n["thread-id"] == thread]) == 3)
        self.assertEqual({n["client"] for n in notifications() if n["thread-id"] == thread}, {"codex-tui"})
        self.assertNotIn("连接中断", self.provider.stop())

        # 对照：使用其他客户端名称恢复会话会改写排队轮次的客户端和 User-Agent，说明上面的检查有效。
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
        self.watch(thread)
        Model.modes.append("long")
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(live(labels), labels)
        self.assertFalse([label for label in labels if "实时速率不可用" in "".join(label)], labels)

    def test_live_label_during_turn(self):
        thread = self.owner.make()
        self.watch(thread)
        Model.modes.append("long")
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(live(labels), labels)
        # 样本不足 1 秒时没有速率。消息完成后、轮次结束前没有实时样本，显示本轮平均值。
        self.assertEqual(labels[0], [])
        self.assertTrue(all(label == [] or LIVE.fullmatch(label[0]) or AVERAGE.fullmatch(label[0])
                            for label in labels), labels)

    def test_interactive_requests_stay_with_owner(self):
        thread = self.owner.make()
        self.watch(thread)
        for mode, method, decision, status in [("approval", APPROVAL, "decline", "declined"),
                                               ("approval", APPROVAL, "accept", "completed"),
                                               ("tool", TOOL, "", "completed")]:
            before = len(Model.calls)
            Model.modes.append(mode)
            self.owner.start(thread)
            request = self.owner.expect(method)
            # active 状态先于请求发出。等观察端处理完订阅（没有待响应的 resume），请求只由会话所有者回复。
            until(self.provider.observing)
            self.assertEqual(self.provider.threads(), 2)
            self.owner.respond(request, decision)
            self.assertEqual(self.owner.finish(), "completed")
            items = self.owner.call("thread/read", threadId=thread, includeTurns=True)["thread"]["turns"][-1]["items"]
            record = next(i for i in items if i["type"] in ("commandExecution", "dynamicToolCall"))
            self.assertEqual(record["status"], status, mode)
            self.assertEqual(len(Model.calls) - before, 2)
        turn = self.owner.start(thread)
        self.owner.expect(DELTA)
        self.owner.call("turn/interrupt", threadId=thread, turnId=turn)
        self.assertEqual(self.owner.finish(), "interrupted")
        # 中断后窗口清空，没有速率。
        until(lambda: self.provider.read(thread, "working") == [])
        self.assertNotIn("连接中断", self.provider.stop())

    def test_lease_expiry_and_reconnect(self):
        thread = self.owner.make()
        self.provider.read(thread, "ready")
        until(self.provider.observing)
        Model.modes.append("long")
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(live(labels), labels)
        # 停止读取后租约到期，观察端退订并断开，线程退出。
        until(lambda: self.provider.threads() == 1, timeout=LEASE + 3)
        Model.modes.append("long")
        self.provider.read(thread, "ready")
        until(self.provider.observing)
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(live(labels), labels)
        self.assertNotIn("连接中断", self.provider.stop())

    def test_missing_daemon_socket(self):
        empty = HOME.parent / "no-daemon"
        empty.mkdir(exist_ok=True)
        provider = Provider(WORK, home=empty)
        self.addCleanup(provider.stop)
        for _ in range(3):
            self.assertEqual(provider.read("none", "working"), [])
            time.sleep(.1)
        # 连接失败后观察端线程退出。
        until(lambda: provider.threads() == 1)
        self.assertEqual(provider.stop().count("状态栏实时速率 未连接共享 App Server"), 1)


class ProviderTest(Case):
    def setUp(self):
        super().setUp()
        self.owner = Client("codex-tui")
        self.addCleanup(self.owner.close)
        self.provider = Provider(WORK)
        self.addCleanup(self.provider.stop)

    def warm(self, provider, thread):
        # 第一次读取为该会话建立观察连接。
        provider.read(thread, "ready")
        until(provider.observing)

    def test_live_and_average(self):
        thread = self.owner.make()
        self.assertEqual(self.provider.read(thread, "ready"), [])
        self.assertIn("token_rate", json.dumps(self.provider.request("tools/list")))
        self.assertIn("ui://token-rate/status", json.dumps(self.provider.request("tools/call", name="token_rate")))
        self.warm(self.provider, thread)
        Model.modes.append("long")
        self.owner.start(thread)
        labels = self.owner.sample(lambda: self.provider.read(thread, "working"))
        self.assertTrue(live(labels), labels)
        until(lambda: AVERAGE.fullmatch("".join(self.provider.read(thread, "ready"))))
        stderr = self.provider.stop()
        self.assertNotIn("连接中断", stderr)
        self.assertNotIn("计时失败", stderr)

    def test_providers_in_parallel(self):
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
        self.assertTrue(live(a for a, _ in labels), labels)
        self.assertTrue(live(b for _, b in labels), labels)
        self.assertNotIn("连接中断", other.stop())


# tmux capture-pane -e 输出中的 SGR 序列。
SGR = re.compile(r"\x1b\[([\d;]*)m")


def cells(line):
    # capture-pane -e 的一行拆成 (字符, 前景色, 背景色)。RGB 颜色为三元组，默认色为 None；只跟踪颜色，忽略其他属性。
    fg = bg = None
    result, position = [], 0
    for match in [*SGR.finditer(line), None]:
        end = match.start() if match else len(line)
        result += [(char, fg, bg) for char in line[position:end]]
        if match is None:
            return result
        position = match.end()
        codes = [int(code) if code else 0 for code in match.group(1).split(";")]
        while codes:
            code = codes.pop(0)
            if code in (38, 48):
                color = tuple(codes[1:4]) if codes[0] == 2 else ("ansi256", codes[1])
                del codes[:4 if codes[0] == 2 else 2]
                fg, bg = (color, bg) if code == 38 else (fg, color)
            elif code == 0:
                fg = bg = None
            elif code == 39:
                fg = None
            elif code == 49:
                bg = None
            elif 30 <= code <= 37 or 90 <= code <= 97:
                fg = ("ansi", code)
            elif 40 <= code <= 47 or 100 <= code <= 107:
                bg = ("ansi", code)


@unittest.skipUnless(shutil.which("tmux"), "需要 tmux")
class TuiTest(Case):
    WIDTH = 150

    def tmux(self, *args):
        # socket 放在临时目录中，测试结束后随目录删除。
        return subprocess.run(["tmux", "-S", str(HOME / "tmux.sock"), *args], capture_output=True,
                              text=True, check=True).stdout

    def pane(self, escapes=False):
        return self.tmux("capture-pane", *(["-e"] if escapes else []), "-p", "-t", "demo").splitlines()

    def row(self, *parts):
        # 同时含有各部分文字的那一行（状态栏）的行号，没有时为 None。
        return next((i for i, line in enumerate(self.pane()) if all(part in line for part in parts)), None)

    def footer(self, *parts):
        row = self.row(*parts)
        return None if row is None else self.pane()[row].strip()

    def style(self, row, text):
        # 状态栏中一段文字的 (前景色, 背景色)，整段颜色必须一致。
        line = cells(self.pane(escapes=True)[row])
        start = "".join(char for char, _, _ in line).index(text)
        styles = {(fg, bg) for _, fg, bg in line[start:start + len(text)]}
        self.assertEqual(len(styles), 1, (text, styles))
        return styles.pop()

    def test_status_line(self):
        path = tui_settings()
        path.unlink(missing_ok=True)
        # 这里要验证实际 ANSI 颜色，避免继承调用方的 NO_COLOR。
        self.tmux("new-session", "-d", "-s", "demo", "-x", str(self.WIDTH), "-y", "30", "-c", str(WORK),
                  "-e", f"CODEX_HOME={HOME}", "-e", f"HOME={USER}", "env -u NO_COLOR codex")
        self.addCleanup(self.tmux, "kill-server")
        # 没有配置文件：内置的 Codex 默认行。会话还没有用量，工作目录不是 git 仓库，只有模型、推理级别和运行状态。
        default = "gpt-5.4 default · ready"
        until(lambda: self.footer("gpt-5.4") == default, timeout=20)
        # 命名颜色：标准色用 Codex 的颜色名，跟随终端调色板（cyan 为第 6 色）；亮色 Codex 没有颜色名，按 xterm 调色板以 RGB 显示。
        row = self.row(default)
        self.assertEqual(self.style(row, "gpt-5.4"), (("ansi256", 6), None))
        self.assertEqual(self.style(row, "ready"), ((0, 255, 255), None))

        # codex.lines：标记文字与 output-speed，配置变化后下一次刷新即生效。
        mark = {"id": "mark", "type": "custom-text", "customText": MARK}
        write_settings(path, {"version": 3, "codex": {"lines": [[mark, *SPEED_LINES[0]]]}})
        until(lambda: self.footer(MARK), timeout=10)
        self.tmux("send-keys", "-t", "demo", "test rate")
        until(lambda: "test rate" in "\n".join(self.pane()))
        # TUI 把紧跟在连续快速输入后的 Enter 当作粘贴内容里的换行，这个时间窗口没有可观察的状态，过了窗口再提交。
        time.sleep(.3)
        # Codex 另起一个会话为第一条消息生成标题，同样请求模型并发出 agent-turn-complete；两次请求都用 long。
        Model.modes.extend(["long", "long"])
        before = len(notifications())
        self.tmux("send-keys", "-t", "demo", "Enter")

        def turn_done():
            return any(n["input-messages"] == ["test rate"] for n in notifications()[before:])

        lines = []
        limit = time.monotonic() + 20
        while time.monotonic() < limit and not turn_done():
            time.sleep(.5)
            lines.append(self.footer(MARK) or "")
        self.assertTrue([line for line in lines if LIVE.search(line)], lines)
        # 轮次结束后显示本轮平均值。平均值来自隔离 CODEX_HOME 的会话记录，说明 Codex 已把 CODEX_HOME 转发给状态栏进程。
        until(lambda: AVERAGE.search(self.footer(MARK) or ""), timeout=10)

        # powerline：起止端帽与分隔符的前景色取相邻段的背景色，每段的背景色由嵌套 row 显示。
        a, b = (0x10, 0x10, 0x10), (0x33, 0x66, 0xCC)
        c, d = (0xF0, 0xF0, 0xF0), (0x99, 0x33, 0x99)
        powerline = [[{"id": "a", "type": "custom-text", "customText": "PL-A", "color": "hex:101010",
                       "backgroundColor": "hex:3366CC"},
                      {"id": "b", "type": "custom-text", "customText": "PL-B", "color": "hex:F0F0F0",
                       "backgroundColor": "hex:993399"}]]
        write_settings(path, {"version": 3, "colorLevel": 3, "codex": {"lines": powerline},
                              "powerline": {"enabled": True, "startCaps": [""], "endCaps": [""]}})
        until(lambda: self.footer("PL-A", "PL-B"), timeout=10)
        self.assertEqual(self.footer("PL-A"), "PL-APL-B")
        row = self.row("PL-A")
        self.assertEqual([self.style(row, text) for text in ["", "PL-A", "", "PL-B", ""]],
                         [(b, None), (a, b), (b, d), (c, d), (d, None)])

        # flex-separator 换成 spacer：右侧内容推到状态栏右端；第二行照常显示。
        flex = [[{"id": "l", "type": "custom-text", "customText": "LEFT"}, {"id": "f", "type": "flex-separator"},
                 {"id": "r", "type": "custom-text", "customText": "RIGHT"}],
                [{"id": "s", "type": "custom-text", "customText": "SECOND"}]]
        write_settings(path, {"version": 3, "codex": {"lines": flex}})
        until(lambda: self.row("LEFT") is not None, timeout=10)
        row = self.row("LEFT")
        line = self.pane()[row]
        self.assertEqual((line.index("LEFT"), len(line), line.rstrip().endswith("RIGHT")), (2, self.WIDTH, True))
        self.assertEqual(self.pane()[row + 1].strip(), "SECOND")

        # 配置无效：默认行之前有红色徽标（终端调色板第 1 色）。
        write_settings(path, "{broken")
        until(lambda: self.footer("⚠ invalid config | gpt-5.4 default · "), timeout=10)
        self.assertEqual(self.style(self.row("⚠ invalid config"), "⚠ invalid config"), (("ansi256", 1), None))


if __name__ == "__main__":
    unittest.main()
