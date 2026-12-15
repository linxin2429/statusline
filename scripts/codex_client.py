# Codex 状态栏的 stdio MCP 客户端：以 Codex 的方式启动状态栏进程（只带少量环境变量），每个请求按期限等待响应，
# 进程卡住时报错而不是挂起。integration_test.py 与 measure_memory.py 共用。
import json
import os
import queue
import subprocess
import threading

# 单次请求的响应期限。
REPLY_TIMEOUT = 10
URI = "ui://token-rate/status"
STATE_KEY = "com.openai/codex-statusline-state"


class StatuslineClient:
    # home 为 CODEX_HOME；user_home 为进程的 HOME，ccstatusline 配置与 widget 缓存在其下，调用方传隔离目录。
    def __init__(self, command, cwd, home, user_home):
        self.process = subprocess.Popen(command, cwd=cwd,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                        env={"PATH": os.environ["PATH"], "HOME": str(user_home),
                                             "CODEX_HOME": str(home)}, text=True)
        self.cwd = cwd
        self.sequence = 0
        self.stderr = None
        self.lock = threading.Lock()
        # 后台线程逐行读取 stdout，请求按期限等待。
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self.pump, daemon=True)
        self.reader.start()
        try:
            self.request("initialize", protocolVersion="2025-06-18")
        except BaseException:
            # 构造失败时调用方拿不到对象，这里结束进程。
            self.process.kill()
            self.process.wait()
            raise

    def pump(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def request(self, method, **params):
        with self.lock:
            self.sequence += 1
            self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.sequence, "method": method,
                                                "params": params}) + "\n")
            self.process.stdin.flush()
            try:
                line = self.lines.get(timeout=REPLY_TIMEOUT)
            except queue.Empty:
                raise AssertionError(f"状态栏 {REPLY_TIMEOUT} 秒未响应 {method}") from None
            if line is None:
                raise AssertionError(f"状态栏进程在响应 {method} 前退出，退出码 {self.process.wait(5)}")
            response = json.loads(line)
            assert response["id"] == self.sequence, response
            return response

    # 读取状态栏，返回每行的可见文字。快照只有 statusline.d.ts 的必需字段。
    def read(self, thread, state, version):
        snapshot = {"account": {"rate_limits": []},
                    "app": {"cli_version": version, "display_mode": "standard"},
                    "config": {"statusline_items": []},
                    "thread": {"id": thread, "agent": {"state": state}, "workspace": {"cwd": str(self.cwd)},
                               "model": {"display_name": "gpt-5.4", "provider": "openai"}, "usage": {"context": {}}}}
        response = self.request("resources/read", uri=URI, _meta={STATE_KEY: snapshot})
        if "result" not in response:
            raise AssertionError(f"状态栏返回错误 {response}")
        return visible(json.loads(response["result"]["contents"][0]["text"]))

    # 关闭 stdin 并等待进程退出，返回 stderr。重复调用返回同一结果。
    def stop(self):
        if self.process.stdin.closed:
            return self.stderr
        self.process.stdin.close()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise AssertionError("状态栏进程在 stdin 关闭后 10 秒未退出")
        finally:
            self.reader.join(5)
            self.stderr = self.process.stderr.read()
            self.process.stderr.close()
            self.process.stdout.close()
        return self.stderr


# UI 树每行的可见文字：根为 col 时每个子节点一行，否则整棵树一行，null 树没有行。
def visible(tree):
    def text(node):
        if isinstance(node, str):
            return node
        if isinstance(node, dict):
            return "".join(text(child) for child in node.get("children") or [])
        return ""

    if tree is None:
        return []
    if isinstance(tree, dict) and tree.get("type") == "col":
        return [text(child) for child in tree["children"]]
    return [text(tree)]
