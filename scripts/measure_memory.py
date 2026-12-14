# 测量 Rust 状态栏与原实现的内存，输出 Markdown 表格。不连接用户会话、付费模型或网络服务。
#
#   .venv/bin/python -EsB scripts/measure_memory.py [codex|claude|all] [--runs N] [--binary PATH]
#
# codex：沿用 integration_test.py 的隔离环境（临时 CODEX_HOME、独立 Daemon、回环地址上的模拟模型）。
#   三个工作目录各起一个状态栏进程，三个会话同时生成，每 0.5 秒按 TUI 的方式读取一次状态栏。
#   读取 /proc/<pid>/smaps_rollup 的 Rss、Pss 和 Private_Clean + Private_Dirty。
#   对照的 Python 版取自提交 494f826（provider.py、rate_service.py 及其依赖的 live_rate.py、codex_paths.py、词表），
#   导出到 /tmp 下运行，统计中包含它的共享服务进程。
# claude：两个程序在同一份隔离 HOME 布局中运行（只传 PATH、HOME、COLUMNS、CCSTATUSLINE_WIDTH），
#   用 /usr/bin/time -f %M 记录峰值 RSS，墙钟耗时包含 /usr/bin/time 自身约 1 ms。
#   冷缓存：每次运行前删除 $HOME/.cache；热缓存：保留冷缓存运行留下的缓存，每次运行前向 transcript 追加一轮对话，
#   模拟会话进行中的后续渲染。
#   配置为用户当前的 ~/.config/ccstatusline/settings.json 和一份包含全部 widget 类型的配置。
import argparse
import json
import os
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = ROOT / "target/x86_64-unknown-linux-gnu/release/statusline"
ORIGINAL = Path.home() / ".bun/install/global/node_modules/ccstatusline-zh/dist/ccstatusline.js"
USER_SETTINGS = Path.home() / ".config/ccstatusline/settings.json"
PYTHON_COMMIT = "494f826"
PYTHON_FILES = ["provider.py", "rate_service.py", "live_rate.py", "codex_paths.py",
                "encodings/fb374d419588a4632f3f557e76b4b70aebbca790"]
# Python 版空闲 120 秒后释放分词器，第二次“生成后”采样放在其后。
LATE_SAMPLE = 130
GIT_ENV = {"GIT_AUTHOR_NAME": "mem-test", "GIT_AUTHOR_EMAIL": "mem-test@example.invalid",
           "GIT_COMMITTER_NAME": "mem-test", "GIT_COMMITTER_EMAIL": "mem-test@example.invalid",
           "GIT_CONFIG_NOSYSTEM": "1"}


def mb(kb):
    return f"{kb / 1024:.1f}"


def git(cwd, *args, home):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True,
                   env={"PATH": os.environ["PATH"], "HOME": str(home), **GIT_ENV})


# ---------------------------------------------------------------- Codex

def smaps(pid):
    fields = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]:
        key, value = line.split(":", 1)
        fields[key] = int(value.split()[0])
    return fields["Rss"], fields["Pss"], fields["Private_Clean"] + fields["Private_Dirty"]


class Statusline:
    # 以 Codex 的方式启动状态栏进程：stdio MCP，只带少量环境变量。后台线程像 TUI 一样每 0.5 秒读取一次。
    def __init__(self, command, cwd, home, thread, version):
        self.process = subprocess.Popen(command, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE, text=True,
                                        env={"PATH": os.environ["PATH"], "HOME": os.environ["HOME"],
                                             "CODEX_HOME": str(home)})
        self.cwd, self.thread, self.version = cwd, thread, version
        self.sequence = 0
        self.state = "ready"
        self.labels = []
        self.stopped = threading.Event()
        self.request("initialize", protocolVersion="2025-06-18")
        self.worker = threading.Thread(target=self.loop, daemon=True)
        self.worker.start()

    def request(self, method, **params):
        self.sequence += 1
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.sequence, "method": method,
                                            "params": params}) + "\n")
        self.process.stdin.flush()
        response = json.loads(self.process.stdout.readline())
        if "result" not in response:
            raise RuntimeError(f"状态栏返回错误 {response}")
        return response["result"]

    def read(self):
        snapshot = {"app": {"cli_version": self.version}, "config": {"statusline_items": ["used-tokens"]},
                    "thread": {"id": self.thread, "agent": {"state": self.state},
                               "workspace": {"cwd": str(self.cwd)}, "model": {"display_name": "gpt-5.4"},
                               "usage": {"context": {}}}}
        result = self.request("resources/read", uri="ui://token-rate/status",
                              _meta={"com.openai/codex-statusline-state": snapshot})
        tree = json.loads(result["contents"][0]["text"])
        return "".join(c["children"][0] for c in tree["children"] if isinstance(c, dict))

    def loop(self):
        while not self.stopped.is_set():
            self.labels.append((self.state, self.read()))
            self.stopped.wait(.5)

    def stop(self):
        self.stopped.set()
        self.worker.join(5)
        self.process.stdin.close()
        self.process.wait(10)
        stderr = self.process.stderr.read()
        self.process.stdout.close()
        self.process.stderr.close()
        return stderr


def export_python_version():
    folder = Path(tempfile.mkdtemp(prefix=f"statusline-py-{PYTHON_COMMIT}-"))
    for name in PYTHON_FILES:
        target = folder / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(subprocess.run(["git", "show", f"{PYTHON_COMMIT}:{name}"], cwd=ROOT, check=True,
                                          capture_output=True).stdout)
    return folder


def service_pid(home):
    lock = home / "statusline-rate/service.lock"
    return int(lock.read_text().split()[0]) if lock.exists() and lock.read_text().strip() else None


def stop_service(home):
    pid = service_pid(home)
    if pid is None or not Path(f"/proc/{pid}").exists():
        return
    os.kill(pid, 15)
    limit = time.monotonic() + 10
    while Path(f"/proc/{pid}").exists():
        if time.monotonic() > limit:
            raise RuntimeError(f"共享服务 {pid} 未退出")
        time.sleep(.1)


def run_codex(it, name, command):
    # 每个实现使用全新的隔离 CODEX_HOME 与 Daemon。
    it.setUpModule()
    home = it.HOME
    owner = it.Client("codex-tui")
    lines = []
    try:
        dirs = [it.WORK, it.WORK.parent / "project2", it.WORK.parent / "project3"]
        for folder in dirs:
            folder.mkdir(exist_ok=True)
            git(folder, "init", "-q", home=home)
        threads = [owner.make() for _ in dirs]
        bars = [Statusline(command, folder, home, thread, it.VERSION) for folder, thread in zip(dirs, threads)]
        try:
            def processes():
                named = [(f"状态栏 {i + 1}", bar.process.pid) for i, bar in enumerate(bars)]
                pid = service_pid(home)
                return named + ([("共享服务", pid)] if pid else [])

            # 初次读取建立观察连接（Python 版先启动共享服务），稳定后采样。
            time.sleep(5)
            phases = [("空闲", {n: smaps(p) for n, p in processes()})]

            # 三个会话同时生成，每个约 10 秒。记录各进程峰值和同一时刻合计的峰值。
            it.DELTAS = 100
            it.Model.modes.extend(["plain"] * len(threads))
            for bar in bars:
                bar.state = "working"
            for thread in threads:
                owner.start(thread)
            peak, total_peak, done = {}, (0, 0, 0), 0
            while done < len(threads):
                sample = {n: smaps(p) for n, p in processes()}
                for key, value in sample.items():
                    peak[key] = tuple(map(max, peak.get(key, (0, 0, 0)), value))
                total_peak = tuple(map(max, total_peak, map(sum, zip(*sample.values()))))
                try:
                    if owner.recv(timeout=.2).get("method") == it.DONE:
                        done += 1
                except TimeoutError:
                    pass
            phases.append(("生成中（峰值）", peak, total_peak))
            finished = time.monotonic()
            for bar in bars:
                bar.state = "ready"
            time.sleep(5)
            phases.append(("生成后 5 秒", {n: smaps(p) for n, p in processes()}))
            time.sleep(max(0.0, LATE_SAMPLE - (time.monotonic() - finished)))
            phases.append((f"生成后 {LATE_SAMPLE} 秒", {n: smaps(p) for n, p in processes()}))
        finally:
            errors = [bar.stop() for bar in bars]
            stop_service(home)
        for bar, stderr in zip(bars, errors):
            live = [label for state, label in bar.labels if state == "working" and label.startswith("~")]
            average = [label for state, label in bar.labels if label.endswith("tok/s avg")]
            if not live or not average:
                raise RuntimeError(f"{name} {bar.cwd.name} 没有显示实时速率或平均值：{bar.labels[-8:]} {stderr}")
            lines.append(f"{name} {bar.cwd.name}：实时速率 {len(live)} 次，如 {live[len(live) // 2]}；"
                         f"之后 {average[-1]}")
    finally:
        owner.close()
        it.tearDownModule()
    return phases, lines


def codex_table(results):
    out = ["| 实现 | 阶段 | 进程 | RSS | PSS | 私有 |", "| --- | --- | --- | --- | --- | --- |"]
    for name, phases in results:
        for phase in phases:
            label, sample = phase[0], phase[1]
            total = phase[2] if len(phase) > 2 else tuple(map(sum, zip(*sample.values())))
            for process, (rss, pss, private) in sample.items():
                out.append(f"| {name} | {label} | {process} | {mb(rss)} | {mb(pss)} | {mb(private)} |")
            out.append(f"| {name} | {label} | **合计** | **{mb(total[0])}** | **{mb(total[1])}** | **{mb(total[2])}** |")
    return "\n".join(out)


def measure_codex(binary):
    sys.path.insert(0, str(ROOT))
    os.environ["STATUSLINE"] = str(binary)
    import integration_test as it

    python = export_python_version()
    try:
        rust, rust_lines = run_codex(it, "Rust", [str(binary), "codex"])
        old, old_lines = run_codex(it, "Python", [sys.executable, "-EsB", str(python / "provider.py")])
    finally:
        shutil.rmtree(python)
    return codex_table([("Rust", rust), ("Python", old)]), rust_lines + old_lines


# ---------------------------------------------------------------- Claude Code

WORDS = ("the of and to in is that for it with as was on be at by this from or are which an not have but had "
         "function return const let value result error file path line config cache render widget token stream "
         "struct impl self match some none ok err string usize vec map json parse read write test build").split()


def corpus(rng, size):
    return " ".join(rng.choice(WORDS) for _ in range(size // 5))


class Transcript:
    # 按 Claude Code transcript 的结构生成：用户提示、带 thinking/tool_use 的助手消息、工具结果、
    # 偶尔的 /effort 本地命令输出和压缩边界。时间戳在最近 4 小时内递增，处于当前 5 小时计费块。
    def __init__(self, session, cwd, seed):
        self.session, self.cwd = session, cwd
        self.rng = random.Random(seed)
        self.text = corpus(self.rng, 1 << 20)
        self.parent = None
        self.turn = 0

    def snippet(self, low, high):
        size = self.rng.randint(low, high)
        start = self.rng.randrange(0, len(self.text) - size)
        return self.text[start:start + size]

    def entry(self, kind, when, **fields):
        uid = str(uuid.UUID(int=self.rng.getrandbits(128)))
        line = {"parentUuid": self.parent, "isSidechain": False, "userType": "external", "cwd": self.cwd,
                "sessionId": self.session, "version": "2.1.346", "gitBranch": "main", "type": kind,
                "uuid": uid, "timestamp": when.isoformat(timespec="milliseconds").replace("+00:00", "Z"),
                **fields}
        self.parent = uid
        return json.dumps(line, ensure_ascii=False) + "\n"

    def assistant(self, when, message_id, request, content, output):
        usage = {"input_tokens": self.rng.randint(1, 20), "cache_creation_input_tokens": self.rng.randint(0, 4000),
                 "cache_read_input_tokens": self.rng.randint(20000, 180000), "output_tokens": output,
                 "service_tier": "standard"}
        return self.entry("assistant", when, requestId=request, message={
            "id": message_id, "type": "message", "role": "assistant", "model": "claude-opus-5-5",
            "content": content, "stop_reason": None, "usage": usage})

    def round(self, when):
        # 一轮：用户提示 → 若干次工具调用 → 文字回答，约 30 KB。
        self.turn += 1
        lines = []
        if self.turn % 40 == 0:
            lines.append(self.entry("user", when, message={"role": "user", "content":
                         "<local-command-stdout>Set effort level to high (this session)</local-command-stdout>"}))
        if self.turn % 150 == 0:
            lines.append(self.entry("system", when, subtype="compact_boundary", content="Conversation compacted",
                                    compactMetadata={"trigger": "auto", "preTokens": 160000}))
        lines.append(self.entry("user", when, message={"role": "user", "content": self.snippet(40, 400)}))
        for step in range(self.rng.randint(2, 6)):
            when += timedelta(seconds=self.rng.uniform(2, 20))
            message_id = f"msg_{self.rng.getrandbits(80):020x}"
            request = f"req_{self.rng.getrandbits(80):020x}"
            call = f"toolu_{self.rng.getrandbits(80):020x}"
            output = self.rng.randint(50, 1500)
            lines.append(self.assistant(when, message_id, request, [
                {"type": "thinking", "thinking": self.snippet(100, 1500), "signature": self.snippet(200, 400)}],
                output))
            lines.append(self.assistant(when, message_id, request, [
                {"type": "tool_use", "id": call, "name": "Read",
                 "input": {"file_path": f"{self.cwd}/src/file{step}.rs"}}], output))
            when += timedelta(seconds=self.rng.uniform(.1, 2))
            result = self.snippet(500, 12000)
            lines.append(self.entry("user", when, message={"role": "user", "content": [
                {"tool_use_id": call, "type": "tool_result", "content": result}]},
                toolUseResult={"type": "text", "file": {"filePath": f"{self.cwd}/src/file{step}.rs",
                                                        "content": result}}))
        when += timedelta(seconds=self.rng.uniform(2, 20))
        lines.append(self.assistant(when, f"msg_{self.rng.getrandbits(80):020x}",
                                    f"req_{self.rng.getrandbits(80):020x}",
                                    [{"type": "text", "text": self.snippet(100, 2000)}], self.rng.randint(50, 800)))
        return "".join(lines), when

    def write(self, path, target):
        # 先按目标大小生成，再把时间戳均匀放进最近 4 小时。
        rounds, size = [], 0
        while size < target:
            text, _ = self.round(datetime(2000, 1, 1, tzinfo=timezone.utc))
            rounds.append(text)
            size += len(text.encode())
        end = datetime.now(timezone.utc) - timedelta(minutes=1)
        start = end - timedelta(hours=4)
        step = (end - start) / max(1, len(rounds))
        with open(path, "w", encoding="utf-8") as stream:
            for index, text in enumerate(rounds):
                offset = start + step * index - datetime(2000, 1, 1, tzinfo=timezone.utc)
                stream.write(shift(text, offset))
        return path.stat().st_size


def shift(text, offset):
    lines = []
    for line in text.splitlines():
        record = json.loads(line)
        if "timestamp" in record:
            when = datetime.fromisoformat(record["timestamp"].replace("Z", "+00:00")) + offset
            record["timestamp"] = when.isoformat(timespec="milliseconds").replace("+00:00", "Z")
        lines.append(json.dumps(record, ensure_ascii=False) + "\n")
    return "".join(lines)


ALL_WIDGETS = """model output-style git-branch git-changes git-insertions git-deletions git-staged-files
git-unstaged-files git-untracked-files git-clean-status git-root-dir git-review git-ci-status git-worktree git-status
git-staged git-unstaged git-untracked git-ahead-behind git-conflicts git-sha git-origin-owner git-origin-repo
git-origin-owner-repo git-upstream-owner git-upstream-repo git-upstream-owner-repo git-is-fork worktree-mode
worktree-name worktree-branch worktree-original-branch jj-bookmarks jj-workspace jj-root-dir jj-changes
jj-insertions jj-deletions jj-description jj-revision current-working-dir tokens-input tokens-output tokens-cached
tokens-total cache-hit-rate cache-read cache-write input-speed output-speed total-speed context-length
context-window context-percentage context-percentage-usable session-clock session-cost block-timer terminal-width
version custom-text custom-symbol custom-command link claude-session-id claude-account-email sandbox-status
session-name free-memory session-usage weekly-usage extra-usage-utilization extra-usage-remaining extra-usage-used
weekly-sonnet-usage weekly-opus-usage reset-timer weekly-reset-timer context-bar skills thinking-effort vim-mode
voice-status remote-control-status compaction-counter cache-timer""".split()
EXTRA = {"custom-text": {"customText": "text"}, "custom-symbol": {"customSymbol": "*"},
         "custom-command": {"commandPath": "echo command"},
         "link": {"metadata": {"url": "https://example.invalid", "text": "link"}}}


def all_widgets_settings(base):
    # 全部 widget 类型，每行 12 个，用分隔符连接；其余选项沿用用户配置。
    lines = []
    for start in range(0, len(ALL_WIDGETS), 12):
        line = []
        for kind in ALL_WIDGETS[start:start + 12]:
            if line:
                line.append({"id": f"s{len(lines)}-{len(line)}", "type": "separator"})
            line.append({"id": kind, "type": kind, **EXTRA.get(kind, {})})
        lines.append(line)
    return {**base, "lines": lines}


def make_repo(work, home):
    # 有提交历史、已暂存/未暂存/未跟踪改动和 GitHub 远程地址的仓库。gh 在隔离 HOME 中未登录，不访问网络。
    work.mkdir()
    git(work, "init", "-q", "-b", "main", home=home)
    rng = random.Random(1)
    for i in range(200):
        path = work / f"src/mod{i // 20}/file{i}.rs"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(corpus(rng, 4000))
    git(work, "add", "-A", home=home)
    git(work, "commit", "-qm", "init", home=home)
    git(work, "remote", "add", "origin", "https://github.com/example/demo.git", home=home)
    for i in range(3):
        (work / f"src/mod0/file{i}.rs").write_text(corpus(rng, 5000))
    git(work, "add", "src/mod0/file0.rs", home=home)
    (work / "notes.txt").write_text("untracked\n")


def status_json(session, transcript, work):
    return {"session_id": session, "transcript_path": str(transcript), "cwd": str(work),
            "model": {"id": "claude-opus-5-5", "display_name": "Opus 5.5"},
            "workspace": {"current_dir": str(work), "project_dir": str(work), "added_dirs": []},
            "version": "2.1.346", "output_style": {"name": "default"}, "effort": {"level": "high"},
            "cost": {"total_cost_usd": 12.34, "total_duration_ms": 5400000, "total_api_duration_ms": 1800000,
                     "total_lines_added": 420, "total_lines_removed": 96},
            "context_window": {"total_input_tokens": 1200000, "total_output_tokens": 98000,
                               "context_window_size": 1000000,
                               "current_usage": {"input_tokens": 12, "output_tokens": 640,
                                                 "cache_creation_input_tokens": 2400,
                                                 "cache_read_input_tokens": 140000},
                               "used_percentage": 14, "remaining_percentage": 86},
            "exceeds_200k_tokens": False, "fast_mode": False, "thinking": {"enabled": True}}


def render(argv, home, work, stdin, scratch):
    env = {"PATH": os.environ["PATH"], "HOME": str(home), "COLUMNS": "200", "CCSTATUSLINE_WIDTH": "200"}
    report = scratch / "time.txt"
    begin = time.perf_counter()
    proc = subprocess.run(["/usr/bin/time", "-f", "%M", "-o", str(report), *argv], cwd=work, env=env,
                          input=stdin, capture_output=True, timeout=300, start_new_session=True)
    elapsed = time.perf_counter() - begin
    if proc.returncode or not proc.stdout.strip():
        raise RuntimeError(f"{argv[0]} 退出码 {proc.returncode}：{proc.stderr.decode(errors='replace')[-2000:]}")
    return int(report.read_text().split()[-1]), elapsed, proc.stdout.decode(errors="replace")


def measure_claude(binary, runs):
    node = shutil.which("node")
    if node is None or not ORIGINAL.exists():
        raise RuntimeError("需要 node 和全局安装的 ccstatusline-zh")
    programs = [("statusline", [str(binary)]), ("ccstatusline-zh", [node, str(ORIGINAL)])]
    scratch = Path(tempfile.mkdtemp(prefix="statusline-mem-"))
    try:
        user = json.loads(USER_SETTINGS.read_text())
        configs = [("用户配置", user), (f"全部 {len(ALL_WIDGETS)} 种 widget", all_widgets_settings(user))]
        work = scratch / "work"
        make_repo(work, scratch)
        session = "8f0c2a4e-6d1b-4c55-9a3e-2b7d5e1f9c00"
        masters = {}
        for label, target in [("小", 30_000), ("典型", 2_000_000), ("大", 70_000_000)]:
            path = scratch / f"master-{target}.jsonl"
            size = Transcript(session, str(work), target).write(path, target)
            masters[label] = (path, size)
        rows, samples = [], []
        for config_label, settings in configs:
            for size_label, (master, size) in masters.items():
                for program, argv in programs:
                    home = scratch / "home"
                    shutil.rmtree(home, ignore_errors=True)
                    (home / ".config/ccstatusline").mkdir(parents=True)
                    (home / ".config/ccstatusline/settings.json").write_text(json.dumps(settings, indent=2))
                    transcript = home / ".claude/projects" / ("-" + str(work).strip("/").replace("/", "-")) / \
                        f"{session}.jsonl"
                    transcript.parent.mkdir(parents=True)
                    shutil.copyfile(master, transcript)
                    stdin = (json.dumps(status_json(session, transcript, work)) + "\n").encode()
                    appender = Transcript(session, str(work), 99)
                    cold = []
                    for _ in range(runs):
                        shutil.rmtree(home / ".cache", ignore_errors=True)
                        cold.append(render(argv, home, work, stdin, scratch))
                    warm = []
                    for _ in range(runs):
                        text, _ = appender.round(datetime.now(timezone.utc))
                        with open(transcript, "a", encoding="utf-8") as stream:
                            stream.write(text)
                        warm.append(render(argv, home, work, stdin, scratch))
                    rows.append((config_label, f"{size_label}（{size / 1e6:.2f} MB）", program,
                                 statistics.median(r[0] for r in cold), statistics.median(r[1] for r in cold),
                                 statistics.median(r[0] for r in warm), statistics.median(r[1] for r in warm)))
                    if size_label == "典型":
                        samples.append((config_label, program, warm[-1][2]))
        out = ["| 配置 | transcript | 程序 | 冷缓存峰值 RSS | 冷缓存耗时 | 热缓存峰值 RSS | 热缓存耗时 |",
               "| --- | --- | --- | --- | --- | --- | --- |"]
        for config_label, size_label, program, cold_rss, cold_time, warm_rss, warm_time in rows:
            out.append(f"| {config_label} | {size_label} | {program} | {mb(cold_rss)} MB | {cold_time * 1000:.0f} ms "
                       f"| {mb(warm_rss)} MB | {warm_time * 1000:.0f} ms |")
        return "\n".join(out), samples
    finally:
        shutil.rmtree(scratch)


def main():
    parser = argparse.ArgumentParser(description="测量 Rust 状态栏与原实现的内存")
    parser.add_argument("part", nargs="?", choices=["codex", "claude", "all"], default="all")
    parser.add_argument("--runs", type=int, default=5, help="Claude Code 每种场景的运行次数，取中位数")
    parser.add_argument("--binary", type=Path, default=BINARY)
    args = parser.parse_args()
    if not os.access(args.binary, os.X_OK):
        parser.error(f"找不到可执行文件 {args.binary}，先运行 cargo build --release")
    if args.part in ("codex", "all"):
        table, lines = measure_codex(args.binary.resolve())
        print("## Codex 状态栏（MB）\n")
        print(table)
        print()
        for line in lines:
            print(f"- {line}")
        print()
    if args.part in ("claude", "all"):
        table, samples = measure_claude(args.binary.resolve(), args.runs)
        print(f"## Claude Code 单次渲染（{args.runs} 次中位数）\n")
        print(table)
        print("\n典型 transcript 热缓存最后一次的输出：\n")
        for config_label, program, output in samples:
            print(f"[{config_label} · {program}]")
            print(output.rstrip("\n"))
            print()


if __name__ == "__main__":
    main()
