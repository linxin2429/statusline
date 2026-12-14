import json
import os
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from functools import lru_cache
from pathlib import Path

from live_rate import Observer

HOME = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex"))
SOCKET = HOME / "app-server-control/app-server-control.sock"
URI = "ui://token-rate/status"
TOOL = {
    "name": "token_rate",
    "title": "Codex · Token 速率",
    "description": "本地 Codex 状态栏",
    "inputSchema": {"type": "object", "properties": {}},
    "_meta": {"openai/ui": {"entrypoints": [{"type": "statusline", "resourceUri": URI}]}},
}


def lookup(database, query, thread):
    uri = (HOME / database).as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=0.3)) as db:
        return db.execute(query, (thread,)).fetchone()


class TurnRate:
    def __init__(self, thread):
        self.thread = thread
        self.observer = Observer(thread)
        self.path = None
        self.offset = 0
        self.turn = None
        self.messages = {}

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
        if tokens and start is not None and end is not None and end > start:
            self.messages[item["id"]] = (tokens, end - start)
        elif tokens != 0:
            self.messages[item["id"]] = None

    def refresh(self):
        if self.path is None:
            row = lookup("state_5.sqlite", "SELECT rollout_path FROM threads WHERE id=?", self.thread)
            if not row:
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


@lru_cache(maxsize=16)
def repository(cwd):
    result = subprocess.run(["/usr/bin/git", "rev-parse", "--show-toplevel", "--absolute-git-dir"],
                            cwd=cwd, capture_output=True, text=True, timeout=1,
                            env={**os.environ, "LC_ALL": "C"})
    if result.returncode:
        if "not a git repository" in result.stderr:
            return Path(cwd).name, None
        raise RuntimeError(result.stderr.strip())
    root, git_dir = result.stdout.splitlines()
    return Path(root).name, Path(git_dir) / "HEAD"


@lru_cache(maxsize=16)
def pull_request(cwd, branch, minute):
    # 把查询失败也缓存起来，避免离线时每秒访问 GitHub。
    try:
        result = subprocess.run(["/usr/bin/gh", "pr", "view", "--json", "number,url,state"],
                                cwd=cwd, capture_output=True, text=True, timeout=2,
                                env={**os.environ, "GH_PROMPT_DISABLED": "1"})
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"PR 查询失败 {error}", file=sys.stderr)
        return "PR 不可用"
    if result.returncode:
        if "no pull requests found" in result.stderr or "no git remotes" in result.stderr:
            return None
        print(f"PR 查询失败 {result.stderr.strip()}", file=sys.stderr)
        return "PR 不可用"
    pr = json.loads(result.stdout)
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
        parts["context-remaining"] = (f"Context {100-pct}% left", "green")
    if total := usage.get("total"):
        used = total["total_input_tokens"] - total["cache_read_input_tokens"] + total["output_tokens"]
        if used:
            parts["used-tokens"] = (f"{used/1000:.1f}K used" if used >= 1000 else f"{used} used", "yellow")
    rate = rate_for(thread["id"])
    try:
        state = thread["agent"]["state"]
        live = rate.observer.label(SOCKET, state)
        if state == "ready":
            rate.refresh()
        speed = live or rate.label(state)
    except (OSError, sqlite3.Error, ValueError, KeyError) as error:
        print(f"读取 Codex 计时失败 {error}", file=sys.stderr)
        speed = "计时不可用"
    cwd = thread["workspace"]["cwd"]
    try:
        project, head = repository(cwd)
        parts["project-name"] = (project, "blue")
        if head:
            ref = head.read_text().strip()
            branch = ref.removeprefix("ref: refs/heads/") if ref.startswith("ref: ") else ref[:8]
            parts["git-branch"] = (branch, "magenta")
            perms = thread.get("permissions", {})
            if ("pull-request-number" in items and ref.startswith("ref: ") and
                    (perms.get("type") == "disabled" or perms.get("network") == "enabled")):
                pr = pull_request(cwd, branch, int(time.monotonic() // 300))
                if pr:
                    parts["pull-request-number"] = (pr, "green")
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"状态栏仓库信息查询失败 {error}", file=sys.stderr)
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


def dispatch(method, params):
    if method == "initialize":
        return {"protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "token-rate", "version": "1.0.0"}}
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [TOOL]}
    if method == "resources/list":
        return {"resources": [{"uri": URI, "name": "Token 速率", "mimeType": "application/json"}]}
    if method == "resources/templates/list":
        return {"resourceTemplates": []}
    if method == "resources/read" and params["uri"] == URI:
        tree = statusline(params["_meta"]["com.openai/codex-statusline-state"])
        return {"contents": [{"uri": URI, "mimeType": "application/json", "text": json.dumps(tree)}]}
    return None


def serve():
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        response = {"jsonrpc": "2.0", "id": request["id"]}
        try:
            result = dispatch(request["method"], request.get("params", {}))
            if result is None:
                response["error"] = {"code": -32601, "message": "Method not found"}
            else:
                response["result"] = result
        except (KeyError, TypeError, ValueError) as error:
            response["error"] = {"code": -32602, "message": f"状态栏参数无效 {error}"}
        print(json.dumps(response), flush=True)


if __name__ == "__main__":
    serve()
