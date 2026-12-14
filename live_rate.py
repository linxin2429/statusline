import ctypes
import gc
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
import tiktoken.registry
from websockets.exceptions import WebSocketException
from websockets.sync.client import unix_connect


WINDOW = 5.0
PAUSE = 2.0
MIN_SAMPLE = 1.0
LEASE = 6.0
RECONNECT = 5.0
RPC_TIMEOUT = 3.0
RESUME_RETRY = 0.25
RESUME_ATTEMPTS = 4
# 与 TUI 初始化连接时的 clientInfo.name 相同。版本取自状态栏快照的 app.cli_version。
CLIENT = "codex-tui"
VOCABULARY = "fb374d419588a4632f3f557e76b4b70aebbca790"
VOCABULARY_SHA256 = "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d"
UNUSED_NOTIFICATIONS = [
    "thread/started", "turn/diff/updated", "turn/plan/updated",
    "item/commandExecution/outputDelta", "item/fileChange/outputDelta",
    "item/reasoning/textDelta", "item/reasoning/summaryTextDelta", "item/plan/delta",
]


@cache
def verified_vocabulary():
    # 检查随扩展安装的词表，避免运行时触发下载。校验结果只计算一次。
    folder = Path(__file__).resolve().parent / "encodings"
    digest = hashlib.sha256((folder / VOCABULARY).read_bytes()).hexdigest()
    return folder if digest == VOCABULARY_SHA256 else None


def tokenizer():
    folder = verified_vocabulary()
    if folder is None:
        raise ValueError("o200k_base 词表校验失败")
    return load_encoding(folder)


@cache
def load_encoding(folder):
    os.environ["TIKTOKEN_CACHE_DIR"] = str(folder)
    encoding = tiktoken.get_encoding("o200k_base")
    # 分词只用 Rust 侧的 CoreBPE。tiktoken 0.12 只在序列化未注册的编码时读取 Python 侧的
    # _mergeable_ranks，这份副本常驻约 27 MB，加载后释放。
    del encoding._mergeable_ranks
    return encoding


def release_tokenizer():
    # 释放分词器并把空闲堆内存交还系统，约 50 MB。下次需要时重新加载，约 0.3 秒。
    load_encoding.cache_clear()
    tiktoken.registry.ENCODINGS.pop("o200k_base", None)
    gc.collect()
    # malloc_trim 是 glibc 函数，其他 C 库上只释放对象。
    trim = getattr(ctypes.CDLL(None), "malloc_trim", None)
    if trim is not None:
        trim(0)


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
        self.last_note = None

    def label(self, socket_path, state, client_version):
        now = time.monotonic()
        self.deadline = now + LEASE
        working = state in ("working", "thinking", "waiting")
        if (self.worker is None or not self.worker.is_alive()) and now >= self.retry_at:
            self.worker = threading.Thread(target=self.run, args=(socket_path, working, client_version),
                                           daemon=True)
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

    def note(self, message):
        # 同一原因只记录一次，恢复正常后再出现时重新记录。不写入 RPC 正文或服务端返回的数据。
        if message != self.last_note:
            self.last_note = message
            print(f"状态栏实时速率 {message}", file=sys.stderr)

    def reset(self):
        self.item = None
        with self.lock:
            self.window = Window()

    def run(self, socket_path, working, client_version):
        try:
            ws = unix_connect(str(socket_path), proxy=None, compression=None, open_timeout=2,
                              close_timeout=0.5, max_size=16 * 1024 * 1024)
        except (FileNotFoundError, ConnectionRefusedError):
            # 内嵌模式或 Daemon 未运行时没有共享连接，实时速率不适用，保留状态文字。
            self.retry_at = time.monotonic() + RECONNECT
            self.error = False
            self.note("未连接共享 App Server")
            return
        except (OSError, WebSocketException) as exc:
            self.fail(exc)
            return
        try:
            with ws:
                self.listen(ws, working, client_version)
        except (OSError, WebSocketException, ValueError, KeyError, TypeError, RuntimeError) as exc:
            self.fail(exc)
        finally:
            self.joined = False
            self.reset()

    def fail(self, exc):
        self.retry_at = time.monotonic() + RECONNECT
        self.error = True
        self.note(f"连接中断 {type(exc).__name__} {exc}" if isinstance(exc, RuntimeError)
                  else f"连接中断 {type(exc).__name__}")

    def listen(self, ws, working, client_version):
        pending = {}
        sequence = 0
        active = False
        attempts = 0
        resume_at = None

        def send(method, **params):
            nonlocal sequence
            sequence += 1
            pending[sequence] = (method, time.monotonic() + RPC_TIMEOUT)
            ws.send(json.dumps(dict(id=sequence, method=method, params=params)))

        def attach():
            nonlocal resume_at
            resume_at = None
            if not self.joined:
                self.joined = True
                send("thread/resume", threadId=self.thread_id, excludeTurns=True)

        def leave():
            nonlocal resume_at
            resume_at = None
            if self.joined:
                self.reset()
                self.joined = False
                send("thread/unsubscribe", threadId=self.thread_id)

        send("initialize", clientInfo={"name": CLIENT, "version": client_version},
             capabilities={"optOutNotificationMethods": UNUSED_NOTIFICATIONS})
        while True:
            now = time.monotonic()
            if now >= self.deadline:
                leave()
                return
            if resume_at is not None and now >= resume_at:
                attach()
            waits = [self.deadline] + [until for _, until in pending.values()]
            if resume_at is not None:
                waits.append(resume_at)
            deadline = min(waits)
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
                    active = params["status"]["type"] == "active"
                    if active:
                        attempts = 0
                        attach()
                    else:
                        leave()
                elif self.joined:
                    if method == "turn/completed":
                        # 保持订阅：排队的下一轮可能在状态不变时直接开始。
                        self.reset()
                    else:
                        self.consume(method, params)
                continue

            method, _ = pending.pop(event["id"])
            if "error" in event:
                if method == "initialize":
                    raise RuntimeError(f"initialize 失败，错误码 {event['error']['code']}")
                self.note(f"{method} 失败，错误码 {event['error']['code']}")
                if method == "thread/resume":
                    # 新会话的首轮可能还没有写出记录，会话仍在运行时稍后重试。
                    self.joined = False
                    attempts += 1
                    if active and attempts < RESUME_ATTEMPTS:
                        resume_at = time.monotonic() + RESUME_RETRY
                continue
            if method == "initialize":
                ws.send(json.dumps({"method": "initialized", "params": {}}))
                self.error = False
                self.last_note = None
                # 中途打开或重连时先只读确认，不对空闲或已卸载的线程执行 resume。
                if working:
                    send("thread/read", threadId=self.thread_id, includeTurns=False)
            elif method in ("thread/read", "thread/resume"):
                thread = event["result"]["thread"]
                if thread["id"] != self.thread_id:
                    raise ValueError("会话不匹配")
                if method == "thread/resume":
                    self.last_note = None
                if method == "thread/read" and thread["status"]["type"] == "active":
                    active = True
                    attach()
                elif method == "thread/resume" and thread["status"]["type"] != "active":
                    active = False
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
