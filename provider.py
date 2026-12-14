import json
import os
import socket
import sqlite3
import subprocess
import sys
import time
import traceback
from contextlib import closing
from functools import lru_cache
from pathlib import Path

from codex_paths import HOME, RUN, SERVICE_LOG, SERVICE_SOCKET

# 每个工作目录都有一个状态栏进程，这里不导入分词器和 websockets。实时速率由共享的 rate_service.py 计算。
ROOT = Path(__file__).resolve().parent
URI = "ui://token-rate/status"
TOOL = {
    "name": "token_rate",
    "title": "Codex · Token 速率",
    "description": "本地 Codex 状态栏",
    "inputSchema": {"type": "object", "properties": {}},
    "_meta": {"openai/ui": {"entrypoints": [{"type": "statusline", "resourceUri": URI}]}},
}
# 会话还没有记录时暂停查询 SQLite 的时长。状态变化时立即重新查询。
LOOKUP_PAUSE = 10.0
# 与 live_rate.MIN_SAMPLE 相同。
MIN_MESSAGE_MS = 1000
SERVICE_TIMEOUT = 3.0
# 启动服务后等待它就绪的时长，以及启动失败后再次启动的间隔。
SERVICE_GRACE = 3.0
SERVICE_RETRY = 5.0
reported = {}


def report(kind, message):
    # 每类问题只在原因变化时记录一次，避免每秒刷新重复写日志。
    if reported.get(kind) != message:
        reported[kind] = message
        if message is not None:
            print(f"{kind} {message}", file=sys.stderr)


def lookup(database, query, thread):
    uri = (HOME / database).as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=0.3)) as db:
        return db.execute(query, (thread,)).fetchone()


class TurnRate:
    def __init__(self, thread):
        self.thread = thread
        self.path = None
        self.offset = 0
        self.turn = None
        self.messages = {}
        self.state = None
        self.paused_until = 0

    def consume(self, event):
        kind = event.get("type")
        if kind == "task_started":
            self.turn = event["turn_id"]
            self.messages.clear()
        if not self.turn or event.get("turn_id") != self.turn:
            return
        if kind != "item_completed" or event.get("thread_id") != self.thread:
            return
        item = event["item"]
        if item["type"] != "AgentMessage":
            return
        tokens = event.get("content_token_count")
        start, end = event.get("started_at_ms"), event.get("completed_at_ms")
        if tokens and start is not None and end is not None and end >= start:
            # 不足 1 秒的消息多为整段一次到达，时长不能反映生成速度，不计入平均值。
            if end - start >= MIN_MESSAGE_MS:
                self.messages[item["id"]] = (tokens, end - start)
        elif tokens != 0:
            self.messages[item["id"]] = None

    def update(self, state):
        if state != self.state:
            self.state = state
            self.paused_until = 0
        if state == "ready" and time.monotonic() >= self.paused_until:
            self.refresh()

    def pause(self):
        self.paused_until = time.monotonic() + LOOKUP_PAUSE

    def refresh(self):
        if self.path is None:
            row = lookup("state_5.sqlite", "SELECT rollout_path FROM threads WHERE id=?", self.thread)
            if not row:
                self.pause()
                return
            self.path = Path(row[0])
        size = self.path.stat().st_size
        if self.offset == size:
            return
        # 恢复长会话时直接定位到最后一轮。后续只读取新写入的完整记录。
        if not self.offset or self.offset > size:
            row = lookup("thread_history_1.sqlite",
                         "SELECT rollout_byte_offset FROM thread_turns WHERE thread_id=? "
                         "ORDER BY rollout_ordinal DESC LIMIT 1", self.thread)
            if not row or row[0] is None:
                self.pause()
                return
            self.offset = row[0]
            self.messages.clear()
            self.turn = None
        with self.path.open("rb") as stream:
            stream.seek(self.offset)
            while stream.tell() < size:
                line = stream.readline()
                if not line.endswith(b"\n"):
                    break
                if b'"event_msg"' in line and any(k in line for k in
                        (b'"task_started"', b'"AgentMessage"')):
                    record = json.loads(line)
                    if record["type"] == "event_msg":
                        self.consume(record["payload"])
                self.offset = stream.tell()

    def label(self, state):
        if state == "thinking":
            return "Thinking"
        if state == "waiting":
            return "Waiting"
        if state == "working":
            return "Working"
        if not self.messages:
            return ""
        if None in self.messages.values():
            return "计时不可用"
        tokens, durations = zip(*self.messages.values())
        return f"{1000 * sum(tokens) / sum(durations):.1f} tok/s avg"


@lru_cache(maxsize=12)
def rate_for(thread):
    return TurnRate(thread)


class RateService:
    def __init__(self):
        self.process = None
        self.started_at = None

    def label(self, thread, state, version):
        try:
            response = self.request({"thread": thread, "state": state, "version": version})
        except (FileNotFoundError, ConnectionRefusedError, ConnectionResetError):
            return self.start()
        except (OSError, ValueError) as error:
            report("实时速率服务请求失败", f"{type(error).__name__} {error}")
            return "实时速率不可用"
        self.started_at = None
        report("实时速率服务请求失败", None)
        report("实时速率服务不可用", None)
        if "error" in response:
            report("实时速率服务返回错误", response["error"])
            return "实时速率不可用"
        report("实时速率服务返回错误", None)
        return response["label"]

    def request(self, payload):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.settimeout(SERVICE_TIMEOUT)
            conn.connect(str(SERVICE_SOCKET))
            conn.sendall(json.dumps(payload).encode() + b"\n")
            with conn.makefile("rb") as stream:
                reply = stream.readline()
        if not reply:
            # 服务正在空闲退出。
            raise ConnectionResetError("服务已关闭连接")
        return json.loads(reply)

    def start(self):
        now = time.monotonic()
        if self.process is not None and self.process.poll() is not None:
            self.process = None
        if self.started_at is not None and now - self.started_at < SERVICE_RETRY:
            if now - self.started_at < SERVICE_GRACE:
                return None
            report("实时速率服务不可用", f"启动后仍无法连接，见 {SERVICE_LOG}")
            return "实时速率不可用"
        failing = self.started_at is not None
        try:
            RUN.mkdir(mode=0o700, exist_ok=True)
            with open(SERVICE_LOG, "ab") as log:
                # 新会话组：服务被所有状态栏进程共用，不随当前进程退出。
                self.process = subprocess.Popen([sys.executable, "-EsB", str(ROOT / "rate_service.py")],
                                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log,
                                                cwd="/", start_new_session=True)
        except OSError as error:
            report("实时速率服务不可用", f"无法启动 {error}")
            self.started_at = now
            return "实时速率不可用"
        self.started_at = now
        return "实时速率不可用" if failing else None


service = RateService()


@lru_cache(maxsize=16)
def repository(cwd, minute):
    # 按分钟缓存，包括失败结果，避免每秒运行 git。
    try:
        result = subprocess.run(["/usr/bin/git", "rev-parse", "--show-toplevel", "--absolute-git-dir"],
                                cwd=cwd, capture_output=True, text=True, timeout=1,
                                env={**os.environ, "LC_ALL": "C"})
    except (OSError, subprocess.TimeoutExpired) as error:
        report("状态栏仓库信息查询失败", str(error))
        return None
    if result.returncode:
        if "not a git repository" in result.stderr:
            report("状态栏仓库信息查询失败", None)
            return Path(cwd).name, None
        report("状态栏仓库信息查询失败", result.stderr.strip())
        return None
    lines = result.stdout.splitlines()
    if len(lines) != 2:
        report("状态栏仓库信息查询失败", f"git 输出 {len(lines)} 行")
        return None
    report("状态栏仓库信息查询失败", None)
    root, git_dir = lines
    return Path(root).name, Path(git_dir) / "HEAD"


@lru_cache(maxsize=16)
def pull_request(cwd, branch, minute):
    # 把查询失败也缓存起来，避免离线时每秒访问 GitHub。
    try:
        result = subprocess.run(["/usr/bin/gh", "pr", "view", "--json", "number,url,state"],
                                cwd=cwd, capture_output=True, text=True, timeout=2,
                                env={**os.environ, "GH_PROMPT_DISABLED": "1"})
    except (OSError, subprocess.TimeoutExpired) as error:
        report("PR 查询失败", str(error))
        return "PR 不可用"
    if result.returncode:
        if "no pull requests found" in result.stderr or "no git remotes" in result.stderr:
            return None
        report("PR 查询失败", result.stderr.strip())
        return "PR 不可用"
    try:
        pr = json.loads(result.stdout)
    except ValueError as error:
        report("PR 查询失败", f"输出无法解析 {error}")
        return "PR 不可用"
    if pr["state"] == "OPEN":
        return {"type": "link", "props": {"href": pr["url"]}, "children": [f"PR #{pr['number']}"]}


def statusline(snapshot):
    thread = snapshot["thread"]
    items = snapshot["config"]["statusline_items"]
    model, usage = thread["model"], thread["usage"]
    tier = model.get("service_tier_display_name")
    name = " ".join(filter(None, (model["display_name"], model.get("reasoning_level"), tier)))
    parts = {"model-with-reasoning": (name, "cyan")}
    pct = usage["context"].get("used_percentage")
    if pct is not None:
        parts["context-remaining"] = (f"Context {round(100 - pct)}% left", "green")
    if total := usage.get("total"):
        used = total["total_input_tokens"] - total["cache_read_input_tokens"] + total["output_tokens"]
        if used:
            parts["used-tokens"] = (f"{used/1000:.1f}K used" if used >= 1000 else f"{used} used", "yellow")
    rate = rate_for(thread["id"])
    try:
        state = thread["agent"]["state"]
        live = service.label(thread["id"], state, snapshot["app"]["cli_version"])
        rate.update(state)
        speed = live or rate.label(state)
        report("读取 Codex 计时失败", None)
    except (OSError, sqlite3.Error, ValueError, KeyError) as error:
        report("读取 Codex 计时失败", f"{type(error).__name__} {error}")
        speed = "计时不可用"
    cwd = thread["workspace"]["cwd"]
    repo = repository(cwd, int(time.monotonic() // 60))
    if repo:
        project, head = repo
        parts["project-name"] = (project, "blue")
        try:
            ref = head.read_text().strip() if head else None
        except OSError as error:
            report("状态栏分支读取失败", str(error))
            ref = None
        if ref:
            report("状态栏分支读取失败", None)
            branch = ref.removeprefix("ref: refs/heads/") if ref.startswith("ref: ") else ref[:8]
            parts["git-branch"] = (branch, "magenta")
            perms = thread.get("permissions", {})
            if ("pull-request-number" in items and ref.startswith("ref: ") and
                    (perms.get("type") == "disabled" or perms.get("network") == "enabled")):
                pr = pull_request(cwd, branch, int(time.monotonic() // 300))
                if pr:
                    parts["pull-request-number"] = (pr, "green")
    order = list(items)
    order.insert(order.index("used-tokens")+1 if "used-tokens" in order else 0, "speed")
    if speed:
        parts["speed"] = (speed, "accent")
    children = []
    for key in order:
        if key not in parts:
            continue
        if children:
            children.append(" · ")
        value, color = parts[key]
        children.append({"type": "text", "props": {"color": color}, "children": [value]})
    return {"type": "text", "props": {"preserveWhitespace": True}, "children": children}


class MethodNotFound(Exception):
    pass


def dispatch(method, params):
    if method == "initialize":
        return {"protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "token-rate", "version": "1.0.0"}}
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [TOOL]}
    if method == "tools/call":
        if params["name"] != TOOL["name"]:
            raise ValueError("未知工具")
        return {"content": [{"type": "text", "text": f"状态栏资源为 {URI}"}]}
    if method == "resources/list":
        return {"resources": [{"uri": URI, "name": "Token 速率", "mimeType": "application/json"}]}
    if method == "resources/templates/list":
        return {"resourceTemplates": []}
    if method == "resources/read":
        if params["uri"] != URI:
            raise ValueError("未知资源")
        tree = statusline(params["_meta"]["com.openai/codex-statusline-state"])
        return {"contents": [{"uri": URI, "mimeType": "application/json", "text": json.dumps(tree)}]}
    raise MethodNotFound(method)


def handle(line):
    response = {"jsonrpc": "2.0", "id": None}
    try:
        request = json.loads(line)
    except ValueError:
        response["error"] = {"code": -32700, "message": "Parse error"}
        return response
    if not isinstance(request, dict) or not isinstance(request.get("method"), str):
        response["error"] = {"code": -32600, "message": "Invalid request"}
        return response
    if "id" not in request:
        return None
    response["id"] = request["id"]
    try:
        params = request.get("params", {})
        if not isinstance(params, dict):
            raise TypeError("params 必须是对象")
        response["result"] = dispatch(request["method"], params)
    except MethodNotFound:
        response["error"] = {"code": -32601, "message": "Method not found"}
    except (KeyError, TypeError, ValueError, AttributeError) as error:
        response["error"] = {"code": -32602, "message": f"状态栏参数无效 {type(error).__name__} {error}"}
    except Exception:
        # 单个请求的意外错误按 JSON-RPC 内部错误返回，保留调用栈，进程继续服务后续刷新。
        traceback.print_exc(file=sys.stderr)
        response["error"] = {"code": -32603, "message": "Internal error"}
    return response


def serve():
    for line in sys.stdin.buffer:
        response = handle(line)
        if response is not None:
            print(json.dumps(response), flush=True)


if __name__ == "__main__":
    serve()
