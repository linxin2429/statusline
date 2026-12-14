import hashlib
import json
import os
import sys
import threading
import time
from collections import deque
from functools import cache
from pathlib import Path

import tiktoken
from websockets.exceptions import WebSocketException
from websockets.sync.client import unix_connect


WINDOW = 5.0
PAUSE = 2.0
MIN_SAMPLE = 1.0
LEASE = 6.0
UNUSED_NOTIFICATIONS = [
    "thread/started", "turn/diff/updated", "turn/plan/updated",
    "item/commandExecution/outputDelta", "item/fileChange/outputDelta",
    "item/reasoning/textDelta", "item/reasoning/summaryTextDelta", "item/plan/delta",
]


@cache
def tokenizer():
    # 检查随扩展安装的词表，避免运行时触发下载。
    folder = Path(__file__).resolve().parent / "encodings"
    data = folder / "fb374d419588a4632f3f557e76b4b70aebbca790"
    digest = hashlib.sha256(data.read_bytes()).hexdigest()
    if digest != "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d":
        raise ValueError("o200k_base 词表校验失败")
    os.environ["TIKTOKEN_CACHE_DIR"] = str(folder)
    return tiktoken.get_encoding("o200k_base")


class Window:
    def __init__(self):
        self.parts = deque()
        self.first = None

    def trim(self, now):
        if self.parts and now - self.parts[-1][0] >= PAUSE:
            self.parts.clear()
            self.first = None
        while self.parts and self.parts[0][0] <= now - WINDOW:
            self.parts.popleft()

    def add(self, now, delta):
        if not delta:
            return
        self.trim(now)
        if self.first is None:
            self.first = now
        self.parts.append((now, delta))

    def sample(self, now):
        self.trim(now)
        if self.first is None or now - self.first < MIN_SAMPLE:
            return None
        # 增量边界并非 token 边界。每次刷新只对窗口内的拼接文本分词一次。
        return "".join(text for _, text in self.parts), min(WINDOW, now - self.first)


class Observer:
    def __init__(self, thread_id):
        self.thread_id = thread_id
        self.lock = threading.Lock()
        self.deadline = 0
        self.retry_at = 0
        self.worker = None
        self.error = False
        self.window = Window()
        self.item = None
        self.joined = False

    def label(self, socket_path, state):
        now = time.monotonic()
        self.deadline = now + LEASE
        working = state in ("working", "thinking", "waiting")
        if (self.worker is None or not self.worker.is_alive()) and now >= self.retry_at:
            self.worker = threading.Thread(target=self.run, args=(socket_path, working), daemon=True)
            self.worker.start()
        if not working:
            return None
        if self.error:
            return "实时速率不可用"
        with self.lock:
            sample = self.window.sample(time.monotonic())
        if sample:
            text, duration = sample
            return f"~{len(tokenizer().encode_ordinary(text)) / duration:.1f} tok/s"
        return None

    def reset(self):
        self.item = None
        with self.lock:
            self.window = Window()

    def run(self, socket_path, working):
        try:
            with unix_connect(str(socket_path), proxy=None, compression=None, open_timeout=2,
                              close_timeout=0.5, max_size=16 * 1024 * 1024) as ws:
                self.listen(ws, working)
        except (OSError, WebSocketException, ValueError, KeyError, TypeError, RuntimeError) as exc:
            self.retry_at = time.monotonic() + 5
            self.error = True
            # 不把 RPC 正文或服务端返回的敏感数据写入日志。
            print(f"状态栏连接中断 {type(exc).__name__}", file=sys.stderr)
        finally:
            self.joined = False
            self.reset()

    def listen(self, ws, working):
        pending = {}
        sequence = 0

        def send(method, **params):
            nonlocal sequence
            sequence += 1
            pending[sequence] = (method, time.monotonic() + 3)
            ws.send(json.dumps(dict(id=sequence, method=method, params=params)))

        def attach():
            if not self.joined:
                self.joined = True
                send("thread/resume", threadId=self.thread_id, excludeTurns=True)

        def leave():
            if self.joined:
                self.reset()
                self.joined = False
                send("thread/unsubscribe", threadId=self.thread_id)

        send("initialize", clientInfo={"name": "codex_rate_meter", "version": "1.0"},
             capabilities={"optOutNotificationMethods": UNUSED_NOTIFICATIONS})
        while True:
            now = time.monotonic()
            if now >= self.deadline:
                leave()
                return
            deadline = min([self.deadline] + [until for _, until in pending.values()])
            if deadline <= now:
                raise TimeoutError("App Server RPC")
            try:
                event = json.loads(ws.recv(timeout=deadline - now))
            except TimeoutError:
                continue
            if "method" in event:
                # 此连接永远不处理任何服务端请求，包括返回 method not found。
                if "id" in event:
                    continue
                method, params = event["method"], event.get("params") or {}
                if params.get("threadId") != self.thread_id:
                    continue
                if method == "thread/status/changed":
                    if params["status"]["type"] == "active":
                        attach()
                    else:
                        leave()
                elif self.joined:
                    if method == "turn/completed":
                        leave()
                    else:
                        self.consume(method, params)
                continue

            method, _ = pending.pop(event["id"])
            if "error" in event:
                print(f"状态栏 {method} 失败，错误码 {event['error']['code']}", file=sys.stderr)
                raise RuntimeError(method)
            if method == "initialize":
                ws.send(json.dumps({"method": "initialized", "params": {}}))
                self.error = False
                # 中途打开或重连时先只读确认，不对空闲或已卸载的线程执行 resume。
                if working:
                    send("thread/read", threadId=self.thread_id, includeTurns=False)
            elif method in ("thread/read", "thread/resume"):
                thread = event["result"]["thread"]
                if thread["id"] != self.thread_id:
                    raise ValueError("会话不匹配")
                if method == "thread/read" and thread["status"]["type"] == "active":
                    attach()
                elif method == "thread/resume" and thread["status"]["type"] != "active":
                    leave()

    def consume(self, method, params):
        if method == "item/started" and params["item"]["type"] == "agentMessage":
            self.reset()
            self.item = (params["turnId"], params["item"]["id"])
        elif method == "item/agentMessage/delta":
            key = (params["turnId"], params["itemId"])
            if self.item is None:
                # 中途接入时以首个可见片段为起点，不推算遗漏的输出。
                self.item = key
            if key == self.item:
                with self.lock:
                    self.window.add(time.monotonic(), params["delta"])
        elif method == "item/completed" and self.item == (params["turnId"], params["item"]["id"]):
            self.reset()
