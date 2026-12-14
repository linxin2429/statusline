import fcntl
import json
import os
import socketserver
import sys
import threading
import time

import live_rate
from codex_paths import DAEMON_SOCKET, RUN, SERVICE_LOCK, SERVICE_SOCKET

# 所有状态栏进程都停止读取后，服务在这段时间后退出。
IDLE_EXIT = 30.0
# 这段时间没有实时样本时释放分词器。
RELEASE_AFTER = 120.0
# 观察端连接已结束且这段时间没有读取时，删除该会话的观察端。
FORGET_AFTER = 60.0
LOCK_WAIT = 5.0
REQUEST_TIMEOUT = 2.0


class Service:
    def __init__(self):
        self.lock = threading.Lock()
        self.observers = {}
        self.last_request = time.monotonic()
        self.last_live = None

    def label(self, thread, state, version):
        with self.lock:
            now = time.monotonic()
            self.last_request = now
            entry = self.observers.get(thread)
            if entry is None:
                entry = self.observers[thread] = [live_rate.Observer(thread), now]
            entry[1] = now
            label = entry[0].label(DAEMON_SOCKET, state, version)
            if label and label.startswith("~"):
                self.last_live = now
            return label

    def tidy(self):
        # 返回 False 表示服务应当退出。
        with self.lock:
            now = time.monotonic()
            for thread, (observer, seen) in list(self.observers.items()):
                if now - seen > FORGET_AFTER and not (observer.worker and observer.worker.is_alive()):
                    del self.observers[thread]
            if self.last_live is not None and now - self.last_live > RELEASE_AFTER:
                live_rate.release_tokenizer()
                self.last_live = None
            return now - self.last_request <= IDLE_EXIT

    def watch(self, server, interval=1.0):
        while self.tidy():
            time.sleep(interval)
        server.shutdown()


def handler(service):
    class Handler(socketserver.StreamRequestHandler):
        # 请求在同一线程中依次处理。tiktoken 按线程号为每个线程建立独立的正则缓存，
        # 每次换线程分词最多可累积约 110 MB。单个请求不到 1 ms，卡住的连接超时后断开。
        timeout = REQUEST_TIMEOUT

        def handle(self):
            try:
                request = json.loads(self.rfile.readline())
                response = {"label": service.label(request["thread"], request["state"], request["version"])}
            except (OSError, ValueError, KeyError, TypeError) as error:
                response = {"error": f"{type(error).__name__} {error}"}
            self.wfile.write(json.dumps(response).encode() + b"\n")

    return Handler


def acquire(lock):
    # 上一个实例可能正在退出，短暂等待它释放锁。
    limit = time.monotonic() + LOCK_WAIT
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            if time.monotonic() > limit:
                return False
            time.sleep(.1)


def main():
    RUN.mkdir(mode=0o700, exist_ok=True)
    with open(SERVICE_LOCK, "a+") as lock:
        if not acquire(lock):
            print("实时速率服务已在运行", file=sys.stderr)
            return
        lock.truncate(0)
        # 记录进程号，便于排查和测试清理。
        lock.write(f"{os.getpid()}\n")
        lock.flush()
        SERVICE_SOCKET.unlink(missing_ok=True)
        service = Service()
        server = socketserver.UnixStreamServer(str(SERVICE_SOCKET), handler(service))
        threading.Thread(target=service.watch, args=(server,), daemon=True).start()
        try:
            server.serve_forever()
        finally:
            server.server_close()
            SERVICE_SOCKET.unlink(missing_ok=True)


if __name__ == "__main__":
    main()
