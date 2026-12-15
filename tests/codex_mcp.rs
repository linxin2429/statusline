// Codex 模式（`statusline codex`）：MCP 协议、CODEX_HOME、状态树渲染、平均速率与没有 Daemon 时的表现。
// 依赖真实 codex 与共享 Daemon 的实时速率由 integration_test.py 覆盖。
mod common;

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::*;
use rusqlite::Connection;

const URI: &str = "ui://token-rate/status";
const STATE_KEY: &str = "com.openai/codex-statusline-state";
const INVALID: &str = "状态栏参数无效 ";
// 观察端连不上 Daemon 时在后台线程记录，进程可能在写出前或写到一半时因 EOF 退出，比较 stderr 时先去掉
const NO_DAEMON: &str = "状态栏实时速率 未连接共享 App Server";
const SOCKET: &str = "app-server-control/app-server-control.sock";
const THREAD: &str = "t1";

// ---------- 进程与请求 ----------

/// CODEX_HOME 指向 root/codex 的沙箱
fn sandbox() -> (Sandbox, PathBuf) {
    let mut sb = Sandbox::new();
    let home = sb.root.join("codex");
    fs::create_dir(&home).unwrap();
    sb.env("CODEX_HOME", home.display().to_string());
    (sb, home)
}

/// 每个请求一行
fn input(requests: &[Value]) -> Vec<u8> {
    requests.iter().flat_map(|r| format!("{r}\n").into_bytes()).collect()
}

/// 一次性写入全部输入并关闭 stdin，返回逐行解析的响应
fn serve(sb: &Sandbox, input: &[u8]) -> (Vec<Value>, Output) {
    let out = sb.run_raw(&["codex"], input);
    let responses = out.stdout.lines().map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line:?}"))).collect();
    (responses, out)
}

/// 去掉 NO_DAEMON（含写到一半的）后的 stderr 行
fn log(stderr: &str) -> Vec<&str> {
    stderr.lines().filter(|line| line.is_empty() || !NO_DAEMON.starts_with(line)).collect()
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn read_params(snapshot: &Value) -> Value {
    json!({"uri": URI, "_meta": {STATE_KEY: snapshot}})
}

fn read_request(id: i64, snapshot: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "resources/read", "params": read_params(snapshot)})
}

/// resources/read 响应中的状态树
fn tree(response: &Value) -> Value {
    let contents = response["result"]["contents"].as_array().unwrap_or_else(|| panic!("不是状态树响应: {response}"));
    assert_eq!(contents.len(), 1, "{response}");
    assert_eq!((&contents[0]["uri"], &contents[0]["mimeType"]), (&json!(URI), &json!("application/json")), "{response}");
    serde_json::from_str(contents[0]["text"].as_str().unwrap()).unwrap()
}

/// 状态树各项的文字，同时检查项之间用 " · " 分隔
fn texts(tree: &Value) -> Vec<String> {
    assert_eq!(tree["type"], "text");
    assert_eq!(tree["props"], json!({"preserveWhitespace": true}));
    let children = tree["children"].as_array().unwrap();
    children
        .iter()
        .enumerate()
        .filter_map(|(i, child)| {
            if i % 2 == 1 {
                assert_eq!(child, " · ", "{tree}");
                return None;
            }
            assert_eq!(child["type"], "text", "{tree}");
            Some(child["children"][0].as_str().unwrap_or_else(|| panic!("{tree}")).to_owned())
        })
        .collect()
}

/// 交互式运行：逐个请求等待响应，可在请求之间改动文件
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    stderr: Option<thread::JoinHandle<String>>,
    next: i64,
}

impl Server {
    fn start(sb: &Sandbox) -> Server {
        let mut cmd = sb.command(&["codex"]).cmd;
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut pipe = child.stderr.take().unwrap();
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            pipe.read_to_string(&mut text).unwrap();
            text
        });
        Server { stdin: child.stdin.take(), child, lines, stderr: Some(stderr), next: 0 }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        let line = self.lines.recv_timeout(RUN_TIMEOUT).unwrap_or_else(|e| panic!("{method} 无响应: {e}"));
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.next, "{line}");
        response
    }

    fn render(&mut self, snapshot: &Value) -> Vec<String> {
        texts(&tree(&self.call("resources/read", read_params(snapshot))))
    }

    /// 关闭 stdin，断言退出码 0，返回 stderr
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        wait_until("状态栏退出", RUN_TIMEOUT, || self.child.try_wait().unwrap().is_some());
        assert_eq!(self.child.try_wait().unwrap().and_then(|s| s.code()), Some(0));
        self.stderr.take().unwrap().join().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 进程的线程数。线程退出后立即从 /proc 中消失
fn task_count(pid: u32) -> usize {
    fs::read_dir(format!("/proc/{pid}/task")).unwrap().count()
}

/// 等待观察端线程结束（这些用例里只有主线程和观察端线程）。新线程启动后才设置名称，不能按名称判断
fn wait_observer_exit(pid: u32) {
    wait_until("观察端线程退出", Duration::from_secs(5), || task_count(pid) == 1);
}

/// 进程各线程的名称。线程可能在列目录后退出，读不到的按已退出处理
fn thread_names(pid: u32) -> Vec<String> {
    fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .filter_map(|task| fs::read_to_string(task.unwrap().path().join("comm")).ok())
        .map(|name| name.trim_end().to_owned())
        .collect()
}

/// 进程各线程的子进程
fn child_pids(pid: u32) -> Vec<String> {
    fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .filter_map(|task| fs::read_to_string(task.unwrap().path().join("children")).ok())
        .flat_map(|text| text.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

/// 进程打开的文件描述符指向的路径
fn open_files(pid: u32) -> Vec<PathBuf> {
    fs::read_dir(format!("/proc/{pid}/fd")).unwrap().filter_map(|fd| fs::read_link(fd.unwrap().path()).ok()).collect()
}

// ---------- 状态快照 ----------

/// 默认快照：用量 1034（1.0K），上下文剩余 75%
fn snapshot(cwd: &Path, state: &str, items: Value) -> Value {
    json!({
        "app": {"cli_version": "0.177.4"},
        "config": {"statusline_items": items},
        "thread": {
            "id": THREAD,
            "agent": {"state": state},
            "workspace": {"cwd": cwd},
            "model": {"display_name": "GPT-5.4", "reasoning_level": "high"},
            "usage": {
                "context": {"used_percentage": 25},
                "total": {"total_input_tokens": 1200, "cache_read_input_tokens": 200, "output_tokens": 34},
            },
        },
    })
}

/// 按 JSON pointer 设置字段（父对象必须存在）
fn with(mut value: Value, pointer: &str, new: Value) -> Value {
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap_or_else(|| panic!("{pointer}")).insert(key.into(), new);
    value
}

fn without(mut value: Value, pointer: &str) -> Value {
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap_or_else(|| panic!("{pointer}")).remove(key).unwrap();
    value
}

// ---------- 会话记录（SQLite 与 rollout） ----------

/// Codex 的两个状态库，只建程序查询到的列
fn databases(home: &Path) {
    Connection::open(home.join("state_5.sqlite"))
        .unwrap()
        .execute("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)", [])
        .unwrap();
    Connection::open(home.join("thread_history_1.sqlite"))
        .unwrap()
        .execute(
            "CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, \
             rollout_ordinal INTEGER NOT NULL, rollout_byte_offset INTEGER)",
            [],
        )
        .unwrap();
}

/// 登记会话的 rollout 路径与各轮的起始偏移（按顺序编号）
fn register(home: &Path, thread: &str, rollout: &Path, turns: &[(&str, Option<i64>)]) {
    let db = Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute("INSERT OR REPLACE INTO threads VALUES (?, ?)", [thread, rollout.to_str().unwrap()]).unwrap();
    let db = Connection::open(home.join("thread_history_1.sqlite")).unwrap();
    db.execute("DELETE FROM thread_turns WHERE thread_id = ?", [thread]).unwrap();
    for (ordinal, (turn, offset)) in turns.iter().enumerate() {
        db.execute("INSERT INTO thread_turns VALUES (?, ?, ?, ?)", rusqlite::params![thread, turn, ordinal as i64, offset]).unwrap();
    }
}

/// rollout 的一条记录（Codex 的键顺序：timestamp、type、payload）
fn record(kind: &str, payload: &str) -> String {
    format!("{{\"timestamp\":\"2026-12-15T00:00:00.000Z\",\"type\":\"{kind}\",\"payload\":{payload}}}\n")
}

fn started(turn: &str) -> String {
    record("event_msg", &format!(r#"{{"type":"task_started","turn_id":"{turn}","model_context_window":258400}}"#))
}

/// item_completed 记录；tokens、start、end 是 JSON 原文，可写 null
fn completed(thread: &str, turn: &str, item: &str, id: &str, tokens: &str, start: &str, end: &str) -> String {
    let payload = format!(
        r#"{{"type":"item_completed","thread_id":"{thread}","turn_id":"{turn}","item":{{"type":"{item}","id":"{id}","content":[{{"type":"Text","text":"hi"}}]}},"content_token_count":{tokens},"started_at_ms":{start},"completed_at_ms":{end}}}"#
    );
    record("event_msg", &payload)
}

/// 会话 t1、轮次 one 中的 AgentMessage
fn message(id: &str, tokens: i64, start: i64, end: i64) -> String {
    completed(THREAD, "one", "AgentMessage", id, &tokens.to_string(), &start.to_string(), &end.to_string())
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

/// 只配置速率项时的速率文字
fn speed(texts: Vec<String>) -> Option<String> {
    assert!(texts.len() <= 1, "{texts:?}");
    texts.into_iter().next()
}

fn rate_snapshot(sb: &Sandbox, thread: &str, state: &str) -> Value {
    with(snapshot(&sb.work, state, json!([])), "/thread/id", json!(thread))
}

// ---------- MCP 协议 ----------

#[test]
fn initialize_lists_and_tool_call() {
    let (sb, _) = sandbox();
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "codex", "version": "0.177.4"}}}),
        json!({"jsonrpc": "2.0", "id": "two", "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "token_rate", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "resources/list"}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "resources/templates/list"}),
        json!({"jsonrpc": "2.0", "id": 1.5, "method": "ping"}),
    ];
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    let tool = json!({
        "name": "token_rate",
        "title": "Codex · Token 速率",
        "description": "本地 Codex 状态栏",
        "inputSchema": {"type": "object", "properties": {}},
        "_meta": {"openai/ui": {"entrypoints": [{"type": "statusline", "resourceUri": URI}]}},
    });
    let expected = [
        result(
            json!(1),
            json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}, "resources": {}},
                   "serverInfo": {"name": "token-rate", "version": "1.0.0"}}),
        ),
        result(json!("two"), json!({})),
        result(json!(3), json!({"tools": [tool]})),
        result(json!(4), json!({"content": [{"type": "text", "text": format!("状态栏资源为 {URI}")}]})),
        result(json!(5), json!({"resources": [{"uri": URI, "name": "Token 速率", "mimeType": "application/json"}]})),
        result(json!(6), json!({"resourceTemplates": []})),
        result(json!(1.5), json!({})),
    ];
    assert_eq!(responses, expected);
    // 每个响应是一行紧凑 JSON
    assert_eq!(out.stdout.lines().nth(1), Some(r#"{"id":"two","jsonrpc":"2.0","result":{}}"#));
}

#[test]
fn notifications_get_no_reply() {
    let (sb, _) = sandbox();
    let requests = [
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"method": "notifications/cancelled", "params": {"requestId": 1}}),
        json!({"method": "no/such/method"}),
        json!({"method": "initialize", "params": []}),
        json!({"method": "resources/read", "params": {"uri": "ui://other"}}),
        // id 为 null 仍是请求
        json!({"id": null, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
    ];
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(responses, [result(Value::Null, json!({})), result(json!(2), json!({}))]);
}

#[test]
fn error_responses_keep_serving() {
    let (sb, _) = sandbox();
    let read = |id: i64, params: Value| json!({"id": id, "method": "resources/read", "params": params}).to_string().into_bytes();
    let invalid = |id: Value, message: &str| error(id, -32602, &format!("{INVALID}{message}"));
    let parse = error(Value::Null, -32700, "Parse error");
    let request = error(Value::Null, -32600, "Invalid request");
    let cases: Vec<(Vec<u8>, Value)> = vec![
        (b"not json".to_vec(), parse.clone()),
        (br#"{"id":1,"method":"ping""#.to_vec(), parse.clone()),
        (b"".to_vec(), parse.clone()),
        (b"   ".to_vec(), parse.clone()),
        (b"\xff\xfe".to_vec(), parse.clone()),
        (br#"{"id":1,"method":"ping"} {"id":2,"method":"ping"}"#.to_vec(), parse.clone()),
        (br#"[{"id":1,"method":"ping"}]"#.to_vec(), request.clone()),
        (b"[]".to_vec(), request.clone()),
        (br#""ping""#.to_vec(), request.clone()),
        (b"42".to_vec(), request.clone()),
        (b"null".to_vec(), request.clone()),
        (b"{}".to_vec(), request.clone()),
        (br#"{"id":1}"#.to_vec(), request.clone()),
        (br#"{"id":1,"method":5}"#.to_vec(), request.clone()),
        (br#"{"id":1,"method":null}"#.to_vec(), request.clone()),
        (br#"{"id":2,"method":"missing"}"#.to_vec(), error(json!(2), -32601, "Method not found")),
        (br#"{"id":3,"method":"Ping"}"#.to_vec(), error(json!(3), -32601, "Method not found")),
        (br#"{"id":4,"method":"ping","params":[]}"#.to_vec(), invalid(json!(4), "params 必须是对象")),
        // params 先于方法名检查
        (br#"{"id":5,"method":"missing","params":"x"}"#.to_vec(), invalid(json!(5), "params 必须是对象")),
        (br#"{"id":6,"method":"tools/list","params":null}"#.to_vec(), invalid(json!(6), "params 必须是对象")),
        (br#"{"id":7,"method":"initialize","params":{}}"#.to_vec(), invalid(json!(7), "缺少 protocolVersion")),
        (br#"{"id":8,"method":"initialize"}"#.to_vec(), invalid(json!(8), "缺少 protocolVersion")),
        (br#"{"id":9,"method":"tools/call","params":{}}"#.to_vec(), invalid(json!(9), "缺少 name")),
        (br#"{"id":10,"method":"tools/call","params":{"name":"other"}}"#.to_vec(), invalid(json!(10), "未知工具")),
        (br#"{"id":11,"method":"tools/call","params":{"name":5}}"#.to_vec(), invalid(json!(11), "未知工具")),
        (read(12, json!({})), invalid(json!(12), "缺少 uri")),
        (read(13, json!({"uri": "ui://other", "_meta": {STATE_KEY: {}}})), invalid(json!(13), "未知资源")),
        (read(14, json!({"uri": URI})), invalid(json!(14), "缺少 _meta")),
        (read(15, json!({"uri": URI, "_meta": []})), invalid(json!(15), "_meta 类型错误")),
        (read(16, json!({"uri": URI, "_meta": {}})), invalid(json!(16), format!("缺少 _meta.{STATE_KEY}").as_str())),
        (read(17, json!({"uri": URI, "_meta": {STATE_KEY: "x"}})), invalid(json!(17), "state 类型错误")),
        (read(18, json!({"uri": URI, "_meta": {STATE_KEY: {}}})), invalid(json!(18), "缺少 thread")),
        // CRLF 结尾照常处理
        (b"{\"id\":19,\"method\":\"ping\"}\r".to_vec(), result(json!(19), json!({}))),
    ];
    let mut stdin = Vec::new();
    for (line, _) in &cases {
        stdin.extend(line);
        stdin.push(b'\n');
    }
    stdin.extend(br#"{"id":99,"method":"ping"}"#);
    stdin.push(b'\n');
    let (responses, out) = serve(&sb, &stdin);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(responses.len(), cases.len() + 1, "{}", out.stdout);
    for ((line, expected), response) in cases.iter().zip(&responses) {
        assert_eq!(response, expected, "{}", String::from_utf8_lossy(line));
    }
    assert_eq!(responses.last(), Some(&result(json!(99), json!({}))));
}

#[test]
fn eof_ends_the_process() {
    let (sb, _) = sandbox();
    let (responses, out) = serve(&sb, b"");
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
    assert!(responses.is_empty());
    // 最后一行没有换行符时照常处理
    let (responses, out) = serve(&sb, b"{\"id\":1,\"method\":\"ping\"}\n{\"id\":2,\"method\":\"ping\"}");
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(responses, [result(json!(1), json!({})), result(json!(2), json!({}))]);
    // stdin 保持打开时持续服务，关闭后以 0 退出
    let mut server = Server::start(&sb);
    for _ in 0..3 {
        assert_eq!(server.call("ping", json!({})), result(json!(server.next), json!({})));
    }
    assert_eq!(server.finish(), "");
}

#[test]
fn stdio_failures_exit_with_error() {
    let (sb, _) = sandbox();
    let ping = b"{\"id\":1,\"method\":\"ping\"}\n";
    let full = || File::options().write(true).open("/dev/full").unwrap();
    let out = sb.command(&["codex"]).stdout_to(full()).run(ping);
    assert_eq!((out.code(), out.stderr.as_str()), (1, "状态栏 stdio 失败 No space left on device (os error 28)\n"));
    // 没有需要写出的响应时不会失败
    let out = sb.command(&["codex"]).stdout_to(full()).run(b"{\"method\":\"notifications/initialized\"}\n");
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    // 读端已关闭的管道
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = sb.command(&["codex"]).stdout_to(writer).run(ping);
    assert_eq!((out.code(), out.stderr.as_str()), (1, "状态栏 stdio 失败 Broken pipe (os error 32)\n"));
    // stdin 读取失败（目录）
    let mut cmd = sb.command(&["codex"]).cmd;
    let out = cmd.stdin(File::open(&sb.work).unwrap()).output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), out.stdout.as_slice(), stderr.as_str()),
        (Some(1), &b""[..], "状态栏 stdio 失败 Is a directory (os error 21)\n")
    );
}

// ---------- CODEX_HOME ----------

#[test]
fn codex_home_and_home_must_be_absolute() {
    let cases: [(Option<&str>, Option<&str>, &str); 5] = [
        (Some(""), None, "CODEX_HOME 为空\n"),
        (Some("codex"), None, "CODEX_HOME 不是绝对路径: codex\n"),
        (Some("./codex"), None, "CODEX_HOME 不是绝对路径: ./codex\n"),
        (None, Some(""), "HOME 为空\n"),
        (None, Some("home"), "HOME 不是绝对路径: home\n"),
    ];
    for (codex_home, home, stderr) in cases {
        let mut sb = Sandbox::new();
        match codex_home {
            Some(value) => sb.env("CODEX_HOME", value),
            None => sb.unset("CODEX_HOME"),
        };
        if let Some(home) = home {
            sb.env("HOME", home);
        }
        let out = sb.run_raw(&["codex"], b"{\"id\":1,\"method\":\"ping\"}\n");
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (1, "", stderr), "{codex_home:?} {home:?}");
    }
    // 设置了 CODEX_HOME 时不需要 HOME
    let (mut sb, _) = sandbox();
    sb.unset("HOME");
    let (responses, out) = serve(&sb, b"{\"id\":1,\"method\":\"ping\"}\n");
    assert_eq!((out.code(), out.stderr.as_str(), responses), (0, "", vec![result(json!(1), json!({}))]));
}

#[test]
fn codex_home_defaults_to_dot_codex_in_home() {
    let mut sb = Sandbox::new();
    sb.unset("CODEX_HOME");
    let home = sb.home.join(".codex");
    fs::create_dir(&home).unwrap();
    databases(&home);
    let rollout = sb.write("codex-session.jsonl", started("one") + &message("m", 30, 0, 1500));
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    let (responses, out) = serve(&sb, &input(&[read_request(1, &rate_snapshot(&sb, THREAD, "ready"))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(texts(&tree(&responses[0])), ["20.0 tok/s avg"]);
}

// ---------- 状态树 ----------

#[test]
fn renders_every_item_with_colors() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let items = json!(["model-with-reasoning", "context-remaining", "used-tokens", "project-name", "git-branch"]);
    let (responses, out) = serve(&sb, &input(&[read_request(1, &snapshot(&sb.work, "working", items))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    let item = |color: &str, text: &str| json!({"type": "text", "props": {"color": color}, "children": [text]});
    let expected = json!({"type": "text", "props": {"preserveWhitespace": true}, "children": [
        item("cyan", "GPT-5.4 high"), " · ",
        item("green", "Context 75% left"), " · ",
        item("yellow", "1.0K used"), " · ",
        item("accent", "Working"), " · ",
        item("blue", "work"), " · ",
        item("magenta", "main"),
    ]});
    assert_eq!(tree(&responses[0]), expected);
    // text 是键按字母排序的紧凑 JSON，非 ASCII 字符不转义
    let text = responses[0]["result"]["contents"][0]["text"].as_str().unwrap();
    assert_eq!(text, expected.to_string());
    assert!(text.starts_with(r#"{"children":[{"children":["GPT-5.4 high"],"props":{"color":"cyan"},"type":"text"}," · ","#), "{text}");
}

#[test]
fn items_follow_configured_order_with_speed_after_used_tokens() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let base = snapshot(&sb.work, "working", json!([]));
    let no_usage =
        with(base.clone(), "/thread/usage/total", json!({"total_input_tokens": 5, "cache_read_input_tokens": 5, "output_tokens": 0}));
    let cases = [
        (base.clone(), json!([]), vec!["Working"]),
        (base.clone(), json!(["used-tokens"]), vec!["1.0K used", "Working"]),
        (base.clone(), json!(["git-branch", "model-with-reasoning"]), vec!["Working", "main", "GPT-5.4 high"]),
        (base.clone(), json!(["git-branch", "used-tokens", "project-name"]), vec!["main", "1.0K used", "Working", "work"]),
        (base.clone(), json!(["context-remaining", "model-with-reasoning"]), vec!["Working", "Context 75% left", "GPT-5.4 high"]),
        // 未知项和非字符串项忽略
        (base.clone(), json!(["unknown-item", 5, null, {"id": "x"}, "model-with-reasoning"]), vec!["Working", "GPT-5.4 high"]),
        // 用量为 0 时不显示，速率仍放在它的位置之后
        (no_usage, json!(["model-with-reasoning", "used-tokens", "project-name"]), vec!["GPT-5.4 high", "Working", "work"]),
        // 没有上下文百分比时跳过该项
        (with(base.clone(), "/thread/usage/context", json!({})), json!(["context-remaining", "project-name"]), vec!["Working", "work"]),
    ];
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (snapshot, items, _))| read_request(i as i64, &with(snapshot.clone(), "/config/statusline_items", items.clone())))
        .collect();
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    for ((_, items, expected), response) in cases.iter().zip(&responses) {
        assert_eq!(texts(&tree(response)), *expected, "{items}");
    }
}

/// 字段的一组取值（None 为删除该字段）各渲染一次，只配置一个项，返回该项文字（另有速率项 Working）
fn render_values(pointer: &str, item: &str, values: &[Option<Value>]) -> Vec<Option<String>> {
    let (sb, _) = sandbox();
    let base = snapshot(&sb.work, "working", json!([item]));
    let requests: Vec<Value> = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let snapshot = match value {
                Some(value) => with(base.clone(), pointer, value.clone()),
                None => without(base.clone(), pointer),
            };
            read_request(i as i64, &snapshot)
        })
        .collect();
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    responses
        .iter()
        .map(|response| {
            let mut texts = texts(&tree(response));
            // 速率排在 used-tokens 之后，其余情况排在最前
            let at = if item == "used-tokens" { texts.len() - 1 } else { 0 };
            assert_eq!(texts.remove(at), "Working");
            assert!(texts.len() <= 1, "{texts:?}");
            texts.pop()
        })
        .collect()
}

fn check_table(pointer: &str, item: &str, cases: &[(Value, Option<&str>)]) {
    let values: Vec<Option<Value>> = cases.iter().map(|(value, _)| Some(value.clone())).collect();
    let actual = render_values(pointer, item, &values);
    for ((value, expected), actual) in cases.iter().zip(actual) {
        assert_eq!(actual.as_deref(), *expected, "{pointer} = {value}");
    }
}

#[test]
fn model_name_joins_truthy_parts() {
    let cases = [
        (json!({"display_name": "GPT-5.4"}), Some("GPT-5.4")),
        (json!({"display_name": "GPT-5.4", "reasoning_level": "high", "service_tier_display_name": "Fast"}), Some("GPT-5.4 high Fast")),
        (json!({"display_name": "GPT-5.4", "reasoning_level": "", "service_tier_display_name": "Fast"}), Some("GPT-5.4 Fast")),
        (json!({"display_name": "GPT-5.4", "reasoning_level": null, "service_tier_display_name": false}), Some("GPT-5.4")),
        (json!({"display_name": "", "reasoning_level": "low"}), Some("low")),
        // 全部为假值时仍显示该项，文字为空
        (json!({"display_name": null}), Some("")),
        (json!({"display_name": 0, "reasoning_level": 0, "service_tier_display_name": []}), Some("")),
    ];
    check_table("/thread/model", "model-with-reasoning", &cases);
}

#[test]
fn context_remaining_rounds_half_to_even() {
    let cases = [
        (json!(25), Some("Context 75% left")),
        (json!(57.99), Some("Context 42% left")),
        (json!(57.5), Some("Context 42% left")),
        (json!(42.5), Some("Context 58% left")),
        (json!(0.5), Some("Context 100% left")),
        (json!(1.5), Some("Context 98% left")),
        (json!(2.5), Some("Context 98% left")),
        (json!(30.0), Some("Context 70% left")),
        (json!(-0.0), Some("Context 100% left")),
        // 负零显示为 0
        (json!(100.4), Some("Context 0% left")),
        (json!(100.6), Some("Context -1% left")),
        (json!(120), Some("Context -20% left")),
        (json!(1e20), Some("Context -100000000000000000000% left")),
        // bool 按 int 计算
        (json!(true), Some("Context 99% left")),
        (json!(false), Some("Context 100% left")),
        (Value::Null, None),
    ];
    check_table("/thread/usage/context/used_percentage", "context-remaining", &cases);
    assert_eq!(render_values("/thread/usage/context/used_percentage", "context-remaining", &[None]), [None]);
}

#[test]
fn used_tokens_formatting_follows_python() {
    let total = |input: Value, cache: Value, output: Value| json!({"total_input_tokens": input, "cache_read_input_tokens": cache, "output_tokens": output});
    let n = |value: Value| total(json!(0), json!(0), value);
    let cases = [
        (total(json!(200), json!(100), json!(50)), Some("150 used")),
        (n(json!(999)), Some("999 used")),
        (n(json!(1000)), Some("1.0K used")),
        (total(json!(1200), json!(200), json!(34)), Some("1.0K used")),
        (total(json!(5000), json!(1000), json!(100)), Some("4.1K used")),
        // {:.1f} 按二进制精确值舍入：1.05 略大于真值，1.25 恰为中点取偶
        (n(json!(1050)), Some("1.1K used")),
        (n(json!(1250)), Some("1.2K used")),
        (n(json!(1350)), Some("1.4K used")),
        (n(json!(2250)), Some("2.2K used")),
        (n(json!(999_950)), Some("1000.0K used")),
        (n(json!(0)), None),
        (total(json!(10), json!(10), json!(0)), None),
        (n(json!(-5)), Some("-5 used")),
        (n(json!(-5000)), Some("-5000 used")),
        // float 按 Python repr
        (n(json!(150.5)), Some("150.5 used")),
        (n(json!(100.0)), Some("100.0 used")),
        (n(json!(999.95)), Some("999.95 used")),
        (total(json!(0.5), json!(0.25), json!(0)), Some("0.25 used")),
        (n(json!(0.0001)), Some("0.0001 used")),
        (n(json!(0.00001)), Some("1e-05 used")),
        (n(json!(-2.5e-7)), Some("-2.5e-07 used")),
        (n(json!(-1e16)), Some("-1e+16 used")),
        (n(json!(1e15)), Some("1000000000000.0K used")),
        (n(json!(-0.0)), None),
        (total(json!(true), json!(false), json!(true)), Some("2 used")),
        // 整数运算不溢出
        (total(json!(u64::MAX), json!(0), json!(1)), Some("18446744073709552.0K used")),
        (total(json!(i64::MIN), json!(0), json!(-1)), Some("-9223372036854775809 used")),
        // total 为假值时不显示
        (Value::Null, None),
        (json!({}), None),
        (json!(0), None),
        (json!(false), None),
        (json!(""), None),
        (json!([]), None),
    ];
    check_table("/thread/usage/total", "used-tokens", &cases);
    assert_eq!(render_values("/thread/usage/total", "used-tokens", &[None]), [None]);
}

#[test]
fn invalid_snapshot_fields() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let base = snapshot(&sb.work, "working", json!(["git-branch", "pull-request-number"]));
    let set = |pointer: &str, value: Value| with(base.clone(), pointer, value);
    let drop = |pointer: &str| without(base.clone(), pointer);
    let cases = [
        (json!([]), "state 类型错误"),
        (drop("/thread"), "缺少 thread"),
        (set("/thread", json!("x")), "thread 类型错误"),
        (drop("/config"), "缺少 config"),
        (set("/config", json!([])), "config 类型错误"),
        (drop("/config/statusline_items"), "缺少 config.statusline_items"),
        (set("/config/statusline_items", json!("git-branch")), "config.statusline_items 类型错误"),
        (drop("/thread/model"), "缺少 thread.model"),
        (drop("/thread/usage"), "缺少 thread.usage"),
        (set("/thread/model", json!("GPT")), "thread.model 类型错误"),
        (set("/thread/model", json!({})), "缺少 thread.model.display_name"),
        (set("/thread/model/display_name", json!(5)), "thread.model.display_name 类型错误"),
        (set("/thread/model/reasoning_level", json!(1)), "thread.model.reasoning_level 类型错误"),
        (set("/thread/model/service_tier_display_name", json!(true)), "thread.model.service_tier_display_name 类型错误"),
        (set("/thread/usage", json!([])), "thread.usage 类型错误"),
        (set("/thread/usage", json!({})), "缺少 thread.usage.context"),
        (set("/thread/usage/context", json!(1)), "thread.usage.context 类型错误"),
        (set("/thread/usage/context/used_percentage", json!("50")), "thread.usage.context.used_percentage 类型错误"),
        (set("/thread/usage/total", json!([1])), "thread.usage.total 类型错误"),
        (set("/thread/usage/total", json!({"total_input_tokens": 1})), "缺少 thread.usage.total.cache_read_input_tokens"),
        (drop("/thread/usage/total/output_tokens"), "缺少 thread.usage.total.output_tokens"),
        (set("/thread/usage/total/total_input_tokens", json!("1")), "thread.usage.total.total_input_tokens 类型错误"),
        (drop("/thread/id"), "缺少 thread.id"),
        (set("/thread/id", json!(1)), "thread.id 类型错误"),
        (set("/thread/agent", json!([])), "thread.agent 类型错误"),
        (set("/app", json!("x")), "app 类型错误"),
        (drop("/thread/workspace"), "缺少 thread.workspace"),
        (set("/thread/workspace", json!("/")), "thread.workspace 类型错误"),
        (set("/thread/workspace", json!({})), "缺少 thread.workspace.cwd"),
        (set("/thread/workspace/cwd", json!(1)), "thread.workspace.cwd 类型错误"),
        // 只有显示 PR 时才检查权限
        (set("/thread/permissions", Value::Null), "thread.permissions 类型错误"),
    ];
    let mut requests: Vec<Value> = cases.iter().enumerate().map(|(i, (snapshot, _))| read_request(i as i64, snapshot)).collect();
    requests.push(json!({"id": 99, "method": "ping"}));
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(responses.len(), cases.len() + 1);
    for (i, ((_, message), response)) in cases.iter().zip(&responses).enumerate() {
        assert_eq!(*response, error(json!(i), -32602, &format!("{INVALID}{message}")));
    }
    assert_eq!(responses.last(), Some(&result(json!(99), json!({}))));
}

#[test]
fn missing_timing_fields_show_unavailable() {
    let (sb, _) = sandbox();
    let base = snapshot(&sb.work, "working", json!(["model-with-reasoning"]));
    let cases = [
        (without(base.clone(), "/thread/agent"), vec!["计时不可用", "GPT-5.4 high"]),
        // 原因相同不重复记录
        (without(base.clone(), "/thread/agent"), vec!["计时不可用", "GPT-5.4 high"]),
        (with(base.clone(), "/thread/agent", json!({})), vec!["计时不可用", "GPT-5.4 high"]),
        (without(base.clone(), "/app"), vec!["计时不可用", "GPT-5.4 high"]),
        (with(base.clone(), "/app", json!({})), vec!["计时不可用", "GPT-5.4 high"]),
        // 恢复后再出现时重新记录
        (base.clone(), vec!["Working", "GPT-5.4 high"]),
        (with(base.clone(), "/app", json!({})), vec!["计时不可用", "GPT-5.4 high"]),
        // 非字符串状态不等于任何状态名：没有速率文字
        (with(base.clone(), "/thread/agent/state", json!(5)), vec!["GPT-5.4 high"]),
    ];
    let requests: Vec<Value> = cases.iter().enumerate().map(|(i, (snapshot, _))| read_request(i as i64, snapshot)).collect();
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!(out.code(), 0);
    for ((snapshot, expected), response) in cases.iter().zip(&responses) {
        assert_eq!(texts(&tree(response)), *expected, "{snapshot}");
    }
    let failure = |what: &str| format!("读取 Codex 计时失败 缺少 {what}");
    assert_eq!(
        log(&out.stderr),
        [failure("thread.agent"), failure("thread.agent.state"), failure("app"), failure("app.cli_version"), failure("app.cli_version")]
    );
}

// ---------- git ----------

#[test]
fn project_and_branch_from_git() {
    let (sb, _) = sandbox();
    let dir = |name: &str| sb.work.join(name);
    sb.git_repo_in(&dir("repo"));
    fs::create_dir_all(dir("repo/sub/deeper")).unwrap();
    sb.sh_in(&dir("repo"), "git worktree add -q -b wt-branch ../wt");
    sb.git_repo_in(&dir("feature"));
    sb.sh_in(&dir("feature"), "git checkout -q -b feature/x");
    sb.git_repo_in(&dir("detached"));
    sb.sh_in(&dir("detached"), "git checkout -q --detach");
    let sha = sb.sh_in(&dir("detached"), "git rev-parse HEAD");
    fs::create_dir(dir("empty")).unwrap();
    sb.sh_in(&dir("empty"), "git init -q -b trunk");
    fs::create_dir(dir("bare.git")).unwrap();
    sb.sh_in(&dir("bare.git"), "git init -q --bare");
    fs::create_dir(dir("plain")).unwrap();
    let cases = [
        ("repo", vec!["repo", "main"]),
        ("repo/sub/deeper", vec!["repo", "main"]),
        ("wt", vec!["wt", "wt-branch"]),
        ("feature", vec!["feature", "feature/x"]),
        // 分离 HEAD 显示提交号前 8 位
        ("detached", vec!["detached", &sha[..8]]),
        ("empty", vec!["empty", "trunk"]),
        // 普通目录只显示目录名
        ("plain", vec!["plain"]),
        // git 失败时不显示仓库信息
        ("bare.git", vec![]),
        ("missing", vec![]),
    ];
    let requests: Vec<Value> = cases
        .iter()
        .enumerate()
        .map(|(i, (name, _))| read_request(i as i64, &snapshot(&dir(name), "working", json!(["project-name", "git-branch"]))))
        .collect();
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!(out.code(), 0);
    for ((name, expected), response) in cases.iter().zip(&responses) {
        let mut texts = texts(&tree(response));
        assert_eq!(texts.remove(0), "Working");
        assert_eq!(texts, *expected, "{name}");
    }
    let log = log(&out.stderr);
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log.iter().all(|line| line.starts_with("状态栏仓库信息查询失败 ")), "{log:?}");
}

#[test]
fn git_runs_only_for_repository_items() {
    // 工作目录不存在时运行 git 必然失败并记录日志，以此判断是否运行了 git
    let base = |sb: &Sandbox, items: Value| snapshot(&sb.root.join("missing"), "working", items);
    let (sb, _) = sandbox();
    let items = json!(["model-with-reasoning", "context-remaining", "used-tokens", "unknown"]);
    let (responses, out) = serve(&sb, &input(&[read_request(1, &base(&sb, items))]));
    assert_eq!(texts(&tree(&responses[0])), ["GPT-5.4 high", "Context 75% left", "1.0K used", "Working"]);
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    for item in ["project-name", "git-branch", "pull-request-number"] {
        let (sb, _) = sandbox();
        let (responses, out) = serve(&sb, &input(&[read_request(1, &base(&sb, json!([item])))]));
        assert_eq!(texts(&tree(&responses[0])), ["Working"]);
        let log = log(&out.stderr);
        assert!(log.len() == 1 && log[0].starts_with("状态栏仓库信息查询失败 "), "{item}: {log:?}");
    }
}

#[test]
fn head_is_read_per_request_and_repository_cached() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let plain = sb.root.join("plain");
    fs::create_dir(&plain).unwrap();
    let both = snapshot(&sb.work, "working", json!(["project-name", "git-branch"]));
    let project = snapshot(&sb.work, "working", json!(["project-name"]));
    let mut server = Server::start(&sb);
    assert_eq!(server.render(&both), ["Working", "work", "main"]);
    // 分支变化立即生效
    sb.sh("git checkout -q -b next");
    assert_eq!(server.render(&both), ["Working", "work", "next"]);
    sb.sh("git checkout -q --detach");
    let sha = sb.sh("git rev-parse HEAD");
    assert_eq!(server.render(&both), ["Working", "work", &sha[..8]]);
    // HEAD 读不到时只显示项目名；不显示分支时不读取 HEAD
    let head = sb.work.join(".git/HEAD");
    fs::remove_file(&head).unwrap();
    assert_eq!(server.render(&project), ["Working", "work"]);
    assert_eq!(server.render(&both), ["Working", "work"]);
    assert_eq!(server.render(&both), ["Working", "work"]);
    fs::write(&head, "ref: refs/heads/main\n").unwrap();
    assert_eq!(server.render(&both), ["Working", "work", "main"]);
    fs::remove_file(&head).unwrap();
    assert_eq!(server.render(&both), ["Working", "work"]);
    // 仓库信息按分钟缓存（含「不是仓库」的结果）：同一分钟内新建仓库不会显示分支
    let plain_snapshot = snapshot(&plain, "working", json!(["project-name", "git-branch"]));
    assert_eq!(server.render(&plain_snapshot), ["Working", "plain"]);
    sb.sh_in(&plain, "git init -q -b main");
    assert_eq!(server.render(&plain_snapshot), ["Working", "plain"]);
    let missing = "状态栏分支读取失败 No such file or directory (os error 2)";
    assert_eq!(log(&server.finish()), [missing, missing]);
}

#[test]
fn pull_request_not_queried_without_network() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let base = snapshot(&sb.work, "working", json!(["git-branch", "pull-request-number"]));
    let permissions = [
        None,
        Some(json!({})),
        Some(json!({"type": "read-only"})),
        Some(json!({"type": "workspace-write", "network": "restricted"})),
        Some(json!({"type": "sandbox", "network": "disabled"})),
    ];
    let mut server = Server::start(&sb);
    let pid = server.pid();
    // 查询 PR 时会出现名为 gh 的线程并启动 /usr/bin/gh 子进程；观察一段时间确认两者都没有出现
    let quiet = |what: &str| {
        let children = child_pids(pid);
        let names = thread_names(pid);
        assert!(children.is_empty() && !names.iter().any(|n| n == "gh"), "{what}: 子进程 {children:?} 线程 {names:?}");
    };
    for _ in 0..3 {
        for permission in &permissions {
            let snapshot = match permission {
                Some(value) => with(base.clone(), "/thread/permissions", value.clone()),
                None => base.clone(),
            };
            assert_eq!(server.render(&snapshot), ["Working", "main"], "{permission:?}");
            quiet(&format!("{permission:?}"));
        }
    }
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(10));
        quiet("请求之后");
    }
    let stderr = server.finish();
    assert!(!stderr.contains("PR"), "{stderr}");
}

// ---------- 平均速率 ----------

#[test]
fn average_rate_follows_rollout() {
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("sessions/2026/12/15/rollout-t1.jsonl");
    fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    // 上一轮的消息不读取：从最后一轮的偏移开始
    let previous = started("zero") + &completed(THREAD, "zero", "AgentMessage", "old", "99", "0", "1000");
    let current = [
        record("response_item", r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}"#),
        started("one"),
        message("a", 30, 1000, 2500),
        // 其他会话、非 AgentMessage、不足 1 秒、token 为 0、其他轮次的消息都不计入
        completed("t2", "one", "AgentMessage", "x", "500", "0", "1000"),
        completed(THREAD, "one", "Reasoning", "r", "500", "0", "1000"),
        message("burst", 6, 3000, 3001),
        message("empty", 0, 0, 5000),
        completed(THREAD, "zero", "AgentMessage", "late", "100", "0", "2000"),
        message("b", 42, 10000, 12000),
        record("event_msg", r#"{"type":"token_count","info":{"total_token_usage":{"input_tokens":1}},"rate_limits":null}"#),
        record("event_msg", r#"{}"#),
        record("event_msg", r#"{"type":"task_complete","turn_id":"one","last_agent_message":"hi"}"#),
    ]
    .concat();
    fs::write(&rollout, previous.clone() + &current).unwrap();
    register(&home, THREAD, &rollout, &[("zero", Some(0)), ("one", Some(previous.len() as i64))]);
    // 第二个会话独立计算
    let other = home.join("sessions/rollout-t2.jsonl");
    fs::write(&other, started("one") + &completed("t2", "one", "AgentMessage", "m", "60", "0", "1500")).unwrap();
    register(&home, "t2", &other, &[("one", Some(0))]);

    let mut server = Server::start(&sb);
    let mut rate = |thread: &str, state: &str| speed(server.render(&rate_snapshot(&sb, thread, state)));
    // (30 + 42) × 1000 / (1500 + 2000)
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("20.6 tok/s avg"));
    assert_eq!(rate("t2", "ready").as_deref(), Some("40.0 tok/s avg"));
    // 同一 id 的消息以最后一次为准
    append(&rollout, &message("a", 60, 1000, 2500));
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("29.1 tok/s avg"));
    // 写到一半的记录等写完再计入
    let line = message("c", 35, 20000, 21000);
    let (head, tail) = line.split_at(line.len() / 2);
    append(&rollout, head);
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("29.1 tok/s avg"));
    append(&rollout, tail);
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("30.4 tok/s avg"));
    // 进行中显示状态文字，回到 ready 后读取新的一轮
    append(&rollout, &(started("two") + &completed(THREAD, "two", "AgentMessage", "d", "10", "0", "2000")));
    for (state, label) in [("thinking", "Thinking"), ("waiting", "Waiting"), ("working", "Working")] {
        assert_eq!(rate(THREAD, state).as_deref(), Some(label));
    }
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("5.0 tok/s avg"));
    // 计时缺失的消息让平均值不可用，但不是读取错误
    append(&rollout, &completed(THREAD, "two", "AgentMessage", "e", "null", "0", "2000"));
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("计时不可用"));
    assert_eq!(rate("t2", "ready").as_deref(), Some("40.0 tok/s avg"));
    // 数据库查询完即关闭，rollout 读完即关闭
    let open = open_files(server.pid());
    assert!(!open.iter().any(|path| path.starts_with(&home)), "{open:?}");
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

enum Log {
    Quiet,
    Is(String),
    Starts(&'static str),
}

struct RateCase {
    name: &'static str,
    // None 表示不建数据库
    registered: Option<bool>,
    // 最后一轮的偏移：None 为没有轮次记录，Some(None) 为 NULL
    offset: Option<Option<i64>>,
    // None 表示 rollout 文件不存在
    rollout: Option<String>,
    speed: Option<&'static str>,
    log: Log,
}

#[test]
fn average_rate_edge_cases() {
    use Log::*;
    let head = started("one");
    let valid = head.clone() + &message("m", 30, 0, 1500);
    let format = "读取 Codex 计时失败 记录格式错误 ";
    let case = |name, rollout: String, speed, log| RateCase {
        name,
        registered: Some(true),
        offset: Some(Some(0)),
        rollout: Some(rollout),
        speed,
        log,
    };
    let big = "x".repeat(1 << 20);
    let cases = [
        RateCase {
            name: "没有数据库",
            registered: None,
            offset: None,
            rollout: None,
            speed: Some("计时不可用"),
            log: Starts("读取 Codex 计时失败 SQLite "),
        },
        RateCase { name: "会话未登记", registered: Some(false), offset: None, rollout: Some(valid.clone()), speed: None, log: Quiet },
        RateCase {
            name: "没有轮次记录", registered: Some(true), offset: None, rollout: Some(valid.clone()), speed: None, log: Quiet
        },
        RateCase {
            name: "偏移为 NULL", registered: Some(true), offset: Some(None), rollout: Some(valid.clone()), speed: None, log: Quiet
        },
        RateCase {
            name: "rollout 不存在",
            registered: Some(true),
            offset: Some(Some(0)),
            rollout: None,
            speed: Some("计时不可用"),
            log: Is("读取 Codex 计时失败 IO No such file or directory (os error 2)".into()),
        },
        RateCase {
            name: "偏移为负数",
            registered: Some(true),
            offset: Some(Some(-1)),
            rollout: Some(valid.clone()),
            speed: Some("计时不可用"),
            log: Is(format!("{format}rollout 偏移为负数 -1")),
        },
        RateCase {
            name: "偏移超过文件长度",
            registered: Some(true),
            offset: Some(Some(10_000)),
            rollout: Some(valid.clone()),
            speed: Some("计时不可用"),
            log: Is(format!("{format}rollout 偏移 10000 超过文件长度 {}", valid.len())),
        },
        case("只有轮次开始", head.clone(), None, Quiet),
        case("正常", valid.clone(), Some("20.0 tok/s avg"), Quiet),
        // {:.1f} 按二进制精确值舍入：0.25 取偶，0.35 实际略小于中点
        case("0.25 取偶", head.clone() + &message("m", 1, 0, 4000), Some("0.2 tok/s avg"), Quiet),
        case("0.35 向下", head.clone() + &message("m", 7, 0, 20000), Some("0.3 tok/s avg"), Quiet),
        case("末尾只有空白", valid.clone() + "\n \n\t\n", Some("20.0 tok/s avg"), Quiet),
        case("末尾记录不完整", valid.clone() + &message("n", 90, 0, 1000)[..60], Some("20.0 tok/s avg"), Quiet),
        case("恰好 1 秒计入", head.clone() + &message("m", 10, 0, 1000), Some("10.0 tok/s avg"), Quiet),
        case("不足 1 秒不计入", head.clone() + &message("m", 10, 0, 999), None, Quiet),
        case("计时缺失", head.clone() + &completed(THREAD, "one", "AgentMessage", "m", "null", "0", "2000"), Some("计时不可用"), Quiet),
        case(
            "缺少 content_token_count 键",
            head.clone()
                + &completed(THREAD, "one", "AgentMessage", "m", "null", "0", "2000").replace(r#""content_token_count":null,"#, ""),
            Some("计时不可用"),
            Quiet,
        ),
        case("结束早于开始", head.clone() + &message("m", 20, 3000, 2000), Some("计时不可用"), Quiet),
        case(
            "轮次 id 为 null",
            record("event_msg", r#"{"type":"task_started","turn_id":null}"#)
                + &completed(THREAD, "one", "AgentMessage", "m", "30", "0", "1500").replace(r#""turn_id":"one""#, r#""turn_id":null"#),
            None,
            Quiet,
        ),
        case(
            "跳过大段文字",
            head.clone()
                + &record("response_item", &format!(r#"{{"type":"function_call_output","output":"{big}"}}"#))
                + &message("m", 30, 0, 1500).replace(r#""text":"hi""#, &format!(r#""text":"{big}\né\"""#)),
            Some("20.0 tok/s avg"),
            Quiet,
        ),
        case("非 JSON 行", head.clone() + "noise\n", Some("计时不可用"), Starts(format)),
        case("记录是数组", head.clone() + "[1]\n", Some("计时不可用"), Starts(format)),
        case("记录 type 不是字符串", head.clone() + "{\"type\":5,\"payload\":{}}\n", Some("计时不可用"), Starts(format)),
        case(
            "payload 在 type 之前",
            head.clone() + "{\"payload\":{\"type\":\"task_started\",\"turn_id\":\"x\"},\"type\":\"event_msg\"}\n",
            Some("计时不可用"),
            Starts(format),
        ),
        case(
            "payload 的 type 不在首位",
            head.clone() + &record("event_msg", r#"{"turn_id":"x","type":"task_started"}"#),
            Some("计时不可用"),
            Starts(format),
        ),
        case(
            "turn_id 不是字符串",
            head.clone() + &record("event_msg", r#"{"type":"item_completed","turn_id":5}"#),
            Some("计时不可用"),
            Starts(format),
        ),
        case(
            "item 为 null",
            head.clone() + &record("event_msg", r#"{"type":"item_completed","thread_id":"t1","turn_id":"one","item":null}"#),
            Some("计时不可用"),
            Starts(format),
        ),
        case(
            "task_started 缺少 turn_id",
            record("event_msg", r#"{"type":"task_started"}"#),
            Some("计时不可用"),
            Is(format!("{format}task_started 缺少 turn_id")),
        ),
        case(
            "AgentMessage 缺少 id",
            head.clone() + &message("m", 30, 0, 1500).replace(r#""id":"m","#, ""),
            Some("计时不可用"),
            Is(format!("{format}AgentMessage 缺少 id")),
        ),
    ];
    for case in cases {
        let (sb, home) = sandbox();
        let rollout = home.join("rollout.jsonl");
        if let Some(text) = &case.rollout {
            fs::write(&rollout, text).unwrap();
        }
        if let Some(registered) = case.registered {
            databases(&home);
            if registered {
                let turns: Vec<(&str, Option<i64>)> = case.offset.iter().map(|offset| ("one", *offset)).collect();
                register(&home, THREAD, &rollout, &turns);
            }
        }
        let (responses, out) = serve(&sb, &input(&[read_request(1, &rate_snapshot(&sb, THREAD, "ready"))]));
        assert_eq!(out.code(), 0, "{}", case.name);
        assert_eq!(speed(texts(&tree(&responses[0]))).as_deref(), case.speed, "{}", case.name);
        // 只读打开，不会创建数据库文件
        assert_eq!(home.join("state_5.sqlite").exists(), case.registered.is_some(), "{}", case.name);
        let log = log(&out.stderr);
        match &case.log {
            Quiet => assert!(log.is_empty(), "{}: {log:?}", case.name),
            Is(line) => assert_eq!(log, [line.as_str()], "{}", case.name),
            Starts(prefix) => assert!(log.len() == 1 && log[0].starts_with(prefix), "{}: {log:?}", case.name),
        }
    }
}

#[test]
fn average_read_errors_pause_until_state_changes() {
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("rollout.jsonl");
    fs::write(&rollout, started("one") + "noise\n").unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    let mut server = Server::start(&sb);
    let mut rate = |state: &str| speed(server.render(&rate_snapshot(&sb, THREAD, state)));
    assert_eq!(rate("ready").as_deref(), Some("计时不可用"));
    // 出错后暂停重试，修好文件也沿用原来的错误，不重复记录
    fs::write(&rollout, started("one") + &message("m", 30, 0, 1500)).unwrap();
    assert_eq!(rate("ready").as_deref(), Some("计时不可用"));
    // 状态变化时清除错误并立即重试
    assert_eq!(rate("working").as_deref(), Some("Working"));
    assert_eq!(rate("ready").as_deref(), Some("20.0 tok/s avg"));
    let stderr = server.finish();
    let log = log(&stderr);
    assert!(log.len() == 1 && log[0].starts_with("读取 Codex 计时失败 记录格式错误 "), "{log:?}");
}

#[test]
fn unregistered_thread_lookup_pauses_until_state_changes() {
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("rollout.jsonl");
    let mut server = Server::start(&sb);
    let mut rate = |state: &str| speed(server.render(&rate_snapshot(&sb, THREAD, state)));
    assert_eq!(rate("ready"), None);
    fs::write(&rollout, started("one") + &message("m", 30, 0, 1500)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    // 没有记录时暂停查询 SQLite
    assert_eq!(rate("ready"), None);
    assert_eq!(rate("working").as_deref(), Some("Working"));
    assert_eq!(rate("ready").as_deref(), Some("20.0 tok/s avg"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

#[test]
fn average_rate_follows_rewrites_and_moves() {
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("rollout.jsonl");
    let data = |turn: &str, tokens: i64| started(turn) + &completed(THREAD, turn, "AgentMessage", "m", &tokens.to_string(), "0", "1500");
    fs::write(&rollout, data("one", 30)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    let mut server = Server::start(&sb);
    let mut rate = || speed(server.render(&rate_snapshot(&sb, THREAD, "ready")));
    assert_eq!(rate().as_deref(), Some("20.0 tok/s avg"));
    // 文件被改写时从头重新定位到最后一轮
    fs::write(&rollout, data("two", 600)).unwrap();
    register(&home, THREAD, &rollout, &[("two", Some(0))]);
    assert_eq!(rate().as_deref(), Some("400.0 tok/s avg"));
    // 等长改写：改动位于已读区间的末尾，由首尾指纹发现
    fs::write(&rollout, data("two", 750)).unwrap();
    assert_eq!(rate().as_deref(), Some("500.0 tok/s avg"));
    // 旧文件消失时立即重新查询路径
    fs::remove_file(&rollout).unwrap();
    let moved = home.join("archived/rollout.jsonl");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::write(&moved, data("three", 90)).unwrap();
    register(&home, THREAD, &moved, &[("three", Some(0))]);
    assert_eq!(rate().as_deref(), Some("60.0 tok/s avg"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

#[test]
fn locked_database_times_out() {
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("rollout.jsonl");
    fs::write(&rollout, started("one") + &message("m", 30, 0, 1500)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    // 持有排他锁：读取方等待 busy timeout（300 ms）后报错，不会一直阻塞
    let lock = Connection::open(home.join("state_5.sqlite")).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut server = Server::start(&sb);
    let started_at = std::time::Instant::now();
    assert_eq!(speed(server.render(&rate_snapshot(&sb, THREAD, "ready"))).as_deref(), Some("计时不可用"));
    let elapsed = started_at.elapsed();
    assert!(elapsed >= Duration::from_millis(250) && elapsed < Duration::from_secs(3), "{elapsed:?}");
    // 解锁后状态变化即重试
    lock.execute_batch("COMMIT").unwrap();
    assert_eq!(speed(server.render(&rate_snapshot(&sb, THREAD, "working"))).as_deref(), Some("Working"));
    assert_eq!(speed(server.render(&rate_snapshot(&sb, THREAD, "ready"))).as_deref(), Some("20.0 tok/s avg"));
    assert_eq!(log(&server.finish()), ["读取 Codex 计时失败 SQLite database is locked"]);
}

#[test]
fn sessions_beyond_twelve_are_evicted() {
    // 会话未登记时暂停查询 10 秒；被淘汰后重建的条目会立即重新查询，以此观察是否被淘汰
    let (sb, home) = sandbox();
    databases(&home);
    let rollout = home.join("rollout.jsonl");
    let mut server = Server::start(&sb);
    let mut rate = |thread: &str| speed(server.render(&rate_snapshot(&sb, thread, "ready")));
    assert_eq!(rate(THREAD), None);
    fs::write(&rollout, started("one") + &message("m", 30, 0, 1500)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    for i in 1..=11 {
        assert_eq!(rate(&format!("other-{i}")), None);
    }
    // 另有 11 个会话时仍在缓存中，查询仍在暂停
    assert_eq!(rate(THREAD), None);
    for i in 1..=12 {
        assert_eq!(rate(&format!("other-{i}")), None);
    }
    assert_eq!(rate(THREAD).as_deref(), Some("20.0 tok/s avg"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

// ---------- 没有 Daemon ----------

#[test]
fn refused_daemon_socket_keeps_state_text() {
    let (sb, home) = sandbox();
    let socket = home.join(SOCKET);
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    // socket 文件存在但没有进程监听：连接被拒绝
    drop(UnixListener::bind(&socket).unwrap());
    let mut server = Server::start(&sb);
    let pid = server.pid();
    let working = snapshot(&sb.work, "working", json!(["model-with-reasoning"]));
    assert_eq!(server.render(&working), ["Working", "GPT-5.4 high"]);
    wait_observer_exit(pid);
    for (state, label) in [("working", "Working"), ("thinking", "Thinking"), ("waiting", "Waiting")] {
        assert_eq!(server.render(&with(working.clone(), "/thread/agent/state", json!(state))), [label, "GPT-5.4 high"]);
    }
    let stderr = server.finish();
    assert_eq!(stderr, format!("{NO_DAEMON}\n"));
}

#[test]
fn daemon_connection_errors_show_live_rate_unavailable() {
    // 权限不足（EACCES）与握手前断开
    for (name, expected) in
        [("permission", "状态栏实时速率 连接中断 IO PermissionDenied"), ("closed", "状态栏实时速率 连接中断 WebSocket ")]
    {
        let (sb, home) = sandbox();
        databases(&home);
        let socket = home.join(SOCKET);
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        if name == "permission" {
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o000)).unwrap();
        } else {
            let listener = listener.try_clone().unwrap();
            thread::spawn(move || drop(listener.accept()));
        }
        let mut server = Server::start(&sb);
        let pid = server.pid();
        let base = snapshot(&sb.work, "working", json!(["model-with-reasoning"]));
        let first = server.render(&base);
        assert!(first[0] == "Working" || first[0] == "实时速率不可用", "{name}: {first:?}");
        wait_observer_exit(pid);
        for state in ["working", "thinking", "waiting"] {
            let texts = server.render(&with(base.clone(), "/thread/agent/state", json!(state)));
            assert_eq!(texts, ["实时速率不可用", "GPT-5.4 high"], "{name} {state}");
        }
        // ready 时不显示实时速率，改用平均值（会话未登记：不显示）
        assert_eq!(server.render(&with(base.clone(), "/thread/agent/state", json!("ready"))), ["GPT-5.4 high"], "{name}");
        let stderr = server.finish();
        let log = log(&stderr);
        assert!(log.len() == 1 && log[0].starts_with(expected), "{name}: {log:?}");
        drop(listener);
    }
}
