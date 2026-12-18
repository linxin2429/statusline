// Codex 模式（`statusline codex`）：MCP 协议、参数与 CODEX_HOME、快照校验、按 ccstatusline 配置渲染的 UI 树、
// 平均速率与没有 Daemon 时的表现。依赖真实 codex 与共享 Daemon 的实时速率由 integration_test.py 覆盖。
// 各 widget 的显示格式由 claude_*.rs 覆盖，这里只看 UI 树中每行的可见文字。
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
const USAGE: &str = "用法: statusline codex [--config <配置文件路径>]";
const BADGE: &str = "⚠ invalid config | ";

// ---------- 进程与请求 ----------

/// CODEX_HOME 指向 root/codex 的沙箱，带空的 Codex 状态库：会话未登记，查询会话记录不报错
fn sandbox() -> (Sandbox, PathBuf) {
    let mut sb = Sandbox::new();
    let home = sb.root.join("codex");
    fs::create_dir(&home).unwrap();
    sb.env("CODEX_HOME", home.display().to_string());
    databases(&home);
    (sb, home)
}

/// 每个请求一行
fn input(requests: &[Value]) -> Vec<u8> {
    requests.iter().flat_map(|r| format!("{r}\n").into_bytes()).collect()
}

/// 一次性写入全部输入并关闭 stdin，返回逐行解析的响应
fn serve_with(sb: &Sandbox, args: &[&str], input: &[u8]) -> (Vec<Value>, Output) {
    let args: Vec<&str> = ["codex"].iter().chain(args).copied().collect();
    let out = sb.run_raw(&args, input);
    let responses = out.stdout.lines().map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line:?}"))).collect();
    (responses, out)
}

fn serve(sb: &Sandbox, input: &[u8]) -> (Vec<Value>, Output) {
    serve_with(sb, &[], input)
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

/// resources/read 响应中的 UI 树
fn tree(response: &Value) -> Value {
    let contents = response["result"]["contents"].as_array().unwrap_or_else(|| panic!("不是状态栏响应: {response}"));
    assert_eq!(contents.len(), 1, "{response}");
    assert_eq!((&contents[0]["uri"], &contents[0]["mimeType"]), (&json!(URI), &json!("application/json")), "{response}");
    serde_json::from_str(contents[0]["text"].as_str().unwrap()).unwrap()
}

/// UI 树每行的可见文字：根为 col 时每个子节点一行，否则整棵树一行；null 树没有行
fn visible(tree: &Value) -> Vec<String> {
    fn collect(node: &Value, out: &mut String) {
        match node {
            Value::String(text) => out.push_str(text),
            Value::Object(element) => {
                for child in element.get("children").and_then(Value::as_array).into_iter().flatten() {
                    collect(child, out);
                }
            }
            _ => {}
        }
    }
    let line = |node: &Value| {
        let mut text = String::new();
        collect(node, &mut text);
        text
    };
    match tree {
        Value::Null => Vec::new(),
        _ if tree["type"] == "col" => tree["children"].as_array().unwrap().iter().map(line).collect(),
        _ => vec![line(tree)],
    }
}

fn lines(response: &Value) -> Vec<String> {
    visible(&tree(response))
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
        lines(&self.call("resources/read", read_params(snapshot)))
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

/// 进程打开的文件描述符指向的路径
fn open_files(pid: u32) -> Vec<PathBuf> {
    fs::read_dir(format!("/proc/{pid}/fd")).unwrap().filter_map(|fd| fs::read_link(fd.unwrap().path()).ok()).collect()
}

// ---------- 状态快照与配置 ----------

/// 符合 statusline.d.ts 的快照：带部分可选字段。沙箱中会话未登记，只看渲染的用例没有速率，也不记录错误
fn snapshot(cwd: &Path, state: &str) -> Value {
    json!({
        "account": {"rate_limits": [{"limit_id": "codex", "limit_name": null,
                                     "primary_limit": {"used_percent": 12.5, "window_minutes": 300, "resets_at": null},
                                     "secondary_limit": null}]},
        "app": {"cli_version": "0.177.4", "display_mode": "standard"},
        "config": {"statusline_items": ["model-with-reasoning"]},
        "thread": {
            "id": THREAD,
            "name": null,
            "agent": {"state": state},
            "model": {"display_name": "GPT-5.4", "id": "gpt-5.4", "provider": "openai", "reasoning_level": "high"},
            "workspace": {"cwd": cwd},
            "usage": {
                "context": {"context_window_size": 258_400, "used_tokens": 64_600, "used_percentage": 25},
                "total": {"total_input_tokens": 1200, "cache_read_input_tokens": 200, "cache_write_input_tokens": 0,
                          "other_input_tokens": 0, "output_tokens": 34},
            },
        },
    })
}

/// 只有必需字段的快照
fn minimal_snapshot(cwd: &Path) -> Value {
    json!({
        "account": {"rate_limits": []},
        "app": {"cli_version": "0.177.4"},
        "thread": {"id": THREAD, "agent": {"state": "starting"}, "model": {"display_name": "GPT-5.4"},
                   "workspace": {"cwd": cwd}, "usage": {"context": {}}},
    })
}

/// 按 JSON pointer 设置字段：已有的字段（含数组元素）原地替换，否则加到父对象中
fn with(mut value: Value, pointer: &str, new: Value) -> Value {
    match value.pointer_mut(pointer) {
        Some(slot) => *slot = new,
        None => {
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap_or_else(|| panic!("{pointer}")).insert(key.into(), new);
        }
    }
    value
}

fn without(mut value: Value, pointer: &str) -> Value {
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap_or_else(|| panic!("{pointer}")).remove(key).unwrap();
    value
}

/// 只有 `codex.lines` 的配置，不输出颜色
fn codex_settings(lines: Value) -> Value {
    json!({"version": 3, "colorLevel": 0, "codex": {"lines": lines}})
}

fn text(id: &str, text: &str) -> Value {
    json!({"id": id, "type": "custom-text", "customText": text})
}

// ---------- 会话记录（SQLite 与 rollout） ----------

/// Codex 的两个状态库，只建程序查询到的列；已存在时不变
fn databases(home: &Path) {
    Connection::open(home.join("state_5.sqlite"))
        .unwrap()
        .execute("CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)", [])
        .unwrap();
    Connection::open(home.join("thread_history_1.sqlite"))
        .unwrap()
        .execute(
            "CREATE TABLE IF NOT EXISTS thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, \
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

/// 只显示 output-speed 的配置
fn speed_settings(sb: &Sandbox) {
    sb.settings(&codex_settings(json!([[{"id": "s", "type": "output-speed", "rawValue": true}]])));
}

/// 速率行：没有速率时没有行。这些用例没有 daemon，速率都是本轮平均值，格式为 `20.6 t/s`（实时速率才带 `~`），
/// 返回其中的数字；不可用时返回说明文字（如 `计时不可用`）
fn speed(lines: Vec<String>) -> Option<String> {
    assert!(lines.len() <= 1, "{lines:?}");
    let line = lines.into_iter().next()?;
    Some(match line.strip_suffix(" t/s") {
        Some(number) => {
            let (int, frac) = number.split_once('.').unwrap_or_else(|| panic!("{line}"));
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            assert!(digits(int) && frac.len() == 1 && digits(frac), "{line}");
            number.to_owned()
        }
        None => line,
    })
}

fn rate_snapshot(sb: &Sandbox, thread: &str, state: &str) -> Value {
    with(snapshot(&sb.work, state), "/thread/id", json!(thread))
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
        (read(18, json!({"uri": URI, "_meta": {STATE_KEY: {}}})), invalid(json!(18), "缺少 account")),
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

// ---------- 参数、CODEX_HOME 与主目录 ----------

#[test]
fn arguments() {
    let (sb, _) = sandbox();
    let ping = b"{\"id\":1,\"method\":\"ping\"}\n";
    let missing = format!("--config 需要配置文件路径\n{USAGE}\n");
    let usage = format!("{USAGE}\n");
    let cases: [(&[&str], &str); 5] = [
        (&["--config"], &missing),
        (&["--config", "a.json", "b"], &usage),
        (&["--verbose"], &usage),
        (&["a.json"], &usage),
        (&["--version"], &usage),
    ];
    for (args, stderr) in cases {
        let (responses, out) = serve_with(&sb, args, ping);
        assert_eq!((out.code(), responses.len(), out.stderr.as_str()), (1, 0, stderr), "{args:?}");
    }
    // 配置文件不存在不影响启动
    let (responses, out) = serve_with(&sb, &["--config", "missing.json"], ping);
    assert_eq!((out.code(), out.stderr.as_str(), responses), (0, "", vec![result(json!(1), json!({}))]));
}

#[test]
fn codex_home_and_home_must_be_absolute() {
    let cases: [(Option<&str>, Option<&str>, &str); 7] = [
        (Some(""), None, "CODEX_HOME 为空\n"),
        (Some("codex"), None, "CODEX_HOME 不是绝对路径: codex\n"),
        (Some("./codex"), None, "CODEX_HOME 不是绝对路径: ./codex\n"),
        (None, Some(""), "HOME 为空\n"),
        (None, Some("home"), "HOME 不是绝对路径: home\n"),
        // 配置与 widget 缓存在主目录下，设置了 CODEX_HOME 时同样校验 HOME
        (Some("/codex"), Some(""), "HOME 为空\n"),
        (Some("/codex"), Some("home"), "HOME 不是绝对路径: home\n"),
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
    // 没有 HOME 时取 /etc/passwd 中的家目录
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
    speed_settings(&sb);
    let (responses, out) = serve(&sb, &input(&[read_request(1, &rate_snapshot(&sb, THREAD, "ready"))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(speed(lines(&responses[0])).as_deref(), Some("20.0"));
}

// ---------- 快照校验 ----------

#[test]
fn invalid_snapshot_fields() {
    let (sb, _) = sandbox();
    let base = snapshot(&sb.work, "working");
    let set = |pointer: &str, value: Value| with(base.clone(), pointer, value);
    let drop = |pointer: &str| without(base.clone(), pointer);
    let cases = [
        (json!([]), "state 类型错误"),
        (drop("/account"), "缺少 account"),
        (set("/account/rate_limits", json!({})), "account.rate_limits 类型错误"),
        (drop("/account/rate_limits/0/limit_id"), "缺少 account.rate_limits[0].limit_id"),
        (
            set("/account/rate_limits/0/primary_limit/used_percent", json!("12")),
            "account.rate_limits[0].primary_limit.used_percent 类型错误",
        ),
        (drop("/app"), "缺少 app"),
        (drop("/app/cli_version"), "缺少 app.cli_version"),
        (drop("/thread"), "缺少 thread"),
        (set("/thread/id", json!(1)), "thread.id 类型错误"),
        (set("/thread/name", json!(1)), "thread.name 类型错误"),
        (drop("/thread/agent"), "缺少 thread.agent"),
        (set("/thread/agent", json!({})), "缺少 thread.agent.state"),
        (set("/thread/agent/state", json!(5)), "thread.agent.state 类型错误"),
        (set("/thread/model/display_name", Value::Null), "thread.model.display_name 类型错误"),
        // 带 ? 的字段可以缺省，但不能为 null
        (set("/thread/model/reasoning_level", Value::Null), "thread.model.reasoning_level 类型错误"),
        (set("/thread/workspace", json!({})), "缺少 thread.workspace.cwd"),
        (drop("/thread/usage/context"), "缺少 thread.usage.context"),
        (set("/thread/usage/context/used_percentage", json!("50")), "thread.usage.context.used_percentage 类型错误"),
        (drop("/thread/usage/total/cache_write_input_tokens"), "缺少 thread.usage.total.cache_write_input_tokens"),
        (set("/thread/usage/total/output_tokens", json!(true)), "thread.usage.total.output_tokens 类型错误"),
        (set("/thread/permissions", Value::Null), "thread.permissions 类型错误"),
        (set("/thread/permissions", json!({"type": "disabled"})), "缺少 thread.permissions.display_name"),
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
fn optional_snapshot_fields() {
    let (sb, _) = sandbox();
    sb.settings(&codex_settings(json!([[text("a", "ok")]])));
    let full = snapshot(&sb.work, "working");
    let snapshots = [
        minimal_snapshot(&sb.work),
        // 可为 null 的字段取 null
        with(full.clone(), "/account/rate_limits/0/primary_limit", Value::Null),
        // 未知字段与新的字面量取值
        with(with(full.clone(), "/thread/agent/state", json!("compacting")), "/thread/future", json!({"x": 1})),
        // 不读取的字段缺失或类型不符都不影响显示
        without(without(without(full.clone(), "/config"), "/app/display_mode"), "/thread/model/provider"),
        with(with(full.clone(), "/account/workspace", json!(5)), "/account/rate_limits/0/limit_name", json!([])),
        with(with(full.clone(), "/thread/approval", json!("x")), "/app/display_mode", json!(1)),
        with(full, "/thread/permissions", json!({"display_name": "Full access", "type": "external"})),
    ];
    let requests: Vec<Value> = snapshots.iter().enumerate().map(|(i, s)| read_request(i as i64, s)).collect();
    let (responses, out) = serve(&sb, &input(&requests));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    for (snapshot, response) in snapshots.iter().zip(&responses) {
        assert_eq!(lines(response), ["ok"], "{snapshot}");
    }
}

// ---------- 配置与渲染 ----------

#[test]
fn default_lines_without_settings() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let (responses, out) = serve(&sb, &input(&[read_request(1, &snapshot(&sb.work, "working"))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    // 内置的 Codex 默认行。生成中但还没有实时样本：output-speed 为空，连同它的分隔符一起省略
    assert_eq!(lines(&responses[0]), ["GPT-5.4 high · work · 剩余: 75.0% · 合计: 1.0k · working · ⎇ main"]);
    // 不在 git 仓库中、快照只有必需字段
    let plain = sb.root.join("plain");
    fs::create_dir(&plain).unwrap();
    let (responses, out) = serve(&sb, &input(&[read_request(1, &minimal_snapshot(&plain))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    // 没有推理级别时为 default；上下文、token 与 git 组为空
    assert_eq!(lines(&responses[0]), ["GPT-5.4 default · starting"]);
}

#[test]
fn codex_lines_replace_claude_lines() {
    let (sb, _) = sandbox();
    let settings = json!({"version": 3, "colorLevel": 0, "lines": [[text("c", "claude")]],
                          "codex": {"lines": [[text("a", "first")], [], [text("b", "second")]]}});
    sb.settings(&settings);
    let (responses, out) = serve(&sb, &input(&[read_request(1, &snapshot(&sb.work, "working"))]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(lines(&responses[0]), ["first", "second"]);
    // 只有 lines 时用内置的 Codex 默认行，不用 Claude 的行
    sb.settings(&json!({"version": 3, "colorLevel": 0, "lines": [[text("c", "claude")]]}));
    let (responses, _) = serve(&sb, &input(&[read_request(1, &snapshot(&sb.work, "working"))]));
    assert_eq!(lines(&responses[0]), ["GPT-5.4 high · 剩余: 75.0% · 合计: 1.0k · working"]);
}

#[test]
fn config_option() {
    let (sb, _) = sandbox();
    sb.settings(&codex_settings(json!([[text("a", "default path")]])));
    sb.write("work/conf/codex.json", codex_settings(json!([[text("a", "from option")]])).to_string());
    // 相对路径以启动时的工作目录为基准
    let request = input(&[read_request(1, &snapshot(&sb.work, "working"))]);
    let (responses, out) = serve_with(&sb, &["--config", "conf/./codex.json"], &request);
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(lines(&responses[0]), ["from option"]);
    let absolute = sb.work.join("conf/codex.json");
    let (responses, _) = serve_with(&sb, &["--config", absolute.to_str().unwrap()], &request);
    assert_eq!(lines(&responses[0]), ["from option"]);
}

#[test]
fn speed_collection_follows_config() {
    let (sb, home) = sandbox();
    let ready = snapshot(&sb.work, "ready");
    let hidden = codex_settings(json!([[widget("run-state", json!({"rawValue": true}))]]));
    sb.settings(&hidden);
    fs::remove_file(home.join("state_5.sqlite")).unwrap();
    let mut server = Server::start(&sb);
    assert_eq!(server.render(&ready), ["ready"]);
    assert_eq!(server.render(&snapshot(&sb.work, "working")), ["working"]);
    assert_eq!(server.finish(), "");

    databases(&home);
    let rollout = sb.write("turn.jsonl", started("one") + &message("m", 30, 0, 1500));
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    let mut server = Server::start(&sb);
    assert_eq!(server.render(&ready), ["ready"]);
    speed_settings(&sb);
    assert_eq!(speed(server.render(&ready)).as_deref(), Some("20.0"));
    sb.settings(&hidden);
    append(&rollout, "bad record\n");
    assert_eq!(server.render(&ready), ["ready"]);
    fs::write(&rollout, started("one") + &message("m", 60, 0, 1500)).unwrap();
    speed_settings(&sb);
    assert_eq!(speed(server.render(&ready)).as_deref(), Some("40.0"));
    assert!(log(&server.finish()).is_empty());
}

#[test]
fn settings_reloaded_when_changed() {
    let (sb, _) = sandbox();
    let working = snapshot(&sb.work, "working");
    let path = sb.settings(&codex_settings(json!([[text("a", "AAA")]])));
    let mut server = Server::start(&sb);
    assert_eq!(server.render(&working), ["AAA"]);
    assert_eq!(server.render(&working), ["AAA"]);
    // 大小不变的改写同样生效
    sb.settings(&codex_settings(json!([[text("a", "BBB")]])));
    File::options().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(5)).unwrap();
    assert_eq!(server.render(&working), ["BBB"]);
    // 配置无效：默认行之前加徽标，错误只在文件变化时报告一次
    fs::write(&path, "{broken").unwrap();
    let default = "GPT-5.4 high · 剩余: 75.0% · 合计: 1.0k · working";
    for _ in 0..2 {
        assert_eq!(server.render(&working), [format!("{BADGE}{default}")]);
    }
    // 删除配置：默认行，没有徽标
    fs::remove_file(&path).unwrap();
    assert_eq!(server.render(&working), [default]);
    sb.settings(&codex_settings(json!([[text("a", "CCC")]])));
    assert_eq!(server.render(&working), ["CCC"]);
    let stderr = server.finish();
    let log = log(&stderr);
    assert!(log.len() == 1 && log[0].starts_with(&format!("statusline: {}: ", path.display())), "{log:?}");
}

#[test]
fn invalid_codex_lines_show_badge() {
    let (sb, _) = sandbox();
    let path = sb.settings(&codex_settings(json!([[text("a", "x"), {"id": "b", "type": "custom-text", "color": 5}]])));
    let (responses, out) = serve(&sb, &input(&[read_request(1, &snapshot(&sb.work, "working"))]));
    assert_eq!(out.code(), 0);
    // 整个配置无效：用默认设置与内置的 Codex 默认行，第一行前加徽标
    assert_eq!(lines(&responses[0]), [format!("{BADGE}GPT-5.4 high · 剩余: 75.0% · 合计: 1.0k · working")]);
    assert_eq!(log(&out.stderr), [format!("statusline: {}: codex.lines[0][1].color: expected string，使用默认配置", path.display())]);
}

#[test]
fn review_cache_tracks_replacements_and_reports_errors_once() {
    let (sb, _) = sandbox();
    sb.git_repo();
    sb.sh("git remote add origin https://gitlab.com/acme/demo.git");
    let review = widget("git-review", json!({"metadata": {"hideNoGit": "true"}}));
    sb.settings(&codex_settings(json!([[review]])));
    let hash = hash16(&[sb.work.as_os_str().as_encoded_bytes(), b"\0branch:main"]);
    let file = sb.home.join(format!(".cache/ccstatusline/git-review/git-review-{hash}.json"));
    let store = |v: Value| {
        let tmp = sb.write(file.with_extension("tmp"), v.to_string());
        if let Ok(m) = file.metadata() {
            File::options().write(true).open(&tmp).unwrap().set_modified(m.modified().unwrap()).unwrap();
        }
        fs::rename(tmp, &file).unwrap();
    };
    let mut server = Server::start(&sb);
    let ready = snapshot(&sb.work, "ready");
    let failure = json!({"version":2, "error":"offline"});
    store(failure.clone());
    for _ in 0..3 {
        assert_eq!(server.render(&ready), ["(MR 不可用)"]);
    }
    for number in [1, 2] {
        store(json!({"version":1, "checksQueried":true, "data":{"number":number, "provider":"glab", "url":"https://example.org/mr"}}));
        assert_eq!(server.render(&ready), [format!("MR #{number}")]);
    }
    store(failure);
    assert_eq!(server.render(&ready), ["(MR 不可用)"]);
    let stderr = server.finish();
    assert_eq!(log(&stderr), ["statusline: PR 查询失败: offline"; 2]);
}

#[test]
fn visible_remote_follows_common_config_in_linked_worktrees() {
    let (sb, _) = sandbox();
    sb.git_repo();
    sb.sh("git remote add origin https://example.org/acme/one.git && git worktree add -q -b other ../other");
    sb.script(
        "git",
        r#"if [ "$*" = "remote -v" ]; then echo query >> "$HOME/remote.log"; fi
exec /usr/bin/git "$@""#,
    );
    sb.settings(&codex_settings(json!([[widget("git-origin-owner-repo", json!({}))]])));
    let main = snapshot(&sb.work, "ready");
    let other = snapshot(&sb.root.join("other"), "ready");
    let mut server = Server::start(&sb);
    for input in [&main, &other, &main, &other] {
        assert_eq!(server.render(input), ["acme/one"]);
    }
    assert_eq!(sb.read(sb.home.join("remote.log")).lines().count(), 2);
    sb.sh("git remote set-url origin https://example.org/acme/two.git");
    for input in [&main, &other] {
        assert_eq!(server.render(input), ["acme/two"]);
    }
    assert_eq!(sb.read(sb.home.join("remote.log")).lines().count(), 4);
    assert_eq!(server.finish(), "");
}

#[test]
fn git_cache_follows_external_writes_and_workspace_changes() {
    let (sb, _) = sandbox();
    sb.git_repo();
    let other = sb.root.join("other");
    sb.git_repo_in(&other);
    sb.sh_in(&other, "git checkout -qb other");
    let settings = codex_settings(json!([[widget("git-branch", json!({"rawValue": true}))]]));
    sb.settings(&settings);
    let mut server = Server::start(&sb);
    let ready = snapshot(&sb.work, "ready");
    assert_eq!(server.render(&ready), ["main"]);
    let hash = hash16(&[sb.work.as_os_str().as_encoded_bytes()]);
    let file = sb.home.join(format!(".cache/statusline/git/{hash}.json"));
    let mut data: Value = serde_json::from_str(&sb.read(&file)).unwrap();
    data["entries"]["branch"]["v"] = json!("mark");
    let new = sb.write(file.with_extension("new"), data.to_string());
    File::options().write(true).open(&new).unwrap().set_modified(file.metadata().unwrap().modified().unwrap()).unwrap();
    fs::rename(new, &file).unwrap();
    assert_eq!(server.render(&ready), ["mark"]);
    assert_eq!(server.render(&snapshot(&other, "ready")), ["other"]);
    assert_eq!(server.render(&ready), ["mark"]);
    sb.sh("git checkout -qb feature");
    assert_eq!(server.render(&ready), ["feature"]);
    assert!(log(&server.finish()).is_empty());
}

#[test]
fn render_error_shows_message() {
    let (sb, _) = sandbox();
    sb.git_repo();
    // 失败结果不缓存，成功结果保留 1 毫秒（0 表示永不过期）。
    let mut settings = codex_settings(json!([[{"id": "b", "type": "git-branch"}]]));
    settings["gitCacheTtlSeconds"] = json!(0.001);
    sb.settings(&settings);
    let working = snapshot(&sb.work, "working");
    let fake = sb.script("git", "echo 'fatal: something broke' >&2\nexit 128");
    let mut server = Server::start(&sb);
    for _ in 0..2 {
        let lines = server.render(&working);
        assert!(lines.len() == 1 && lines[0].contains("git rev-parse") && !lines[0].contains("something broke"), "{lines:?}");
    }
    // 恢复后正常显示，再出错时重新记录
    fs::remove_file(&fake).unwrap();
    let lines = server.render(&working);
    assert!(lines.len() == 1 && lines[0].contains("main"), "{lines:?}");
    let rendered = now_ms();
    sb.script("git", "exit 128");
    wait_until("上一次成功的 Git 查询过期", RUN_TIMEOUT, || now_ms() > rendered + 1);
    assert!(server.render(&working)[0].contains("git rev-parse"));
    let stderr = server.finish();
    let log = log(&stderr);
    assert!(log.len() == 2 && log.iter().all(|line| line.starts_with("状态栏渲染失败 git rev-parse")), "{log:?}");
}

#[test]
fn custom_command_uses_workspace_instead_of_plugin_directory() {
    let (sb, _) = sandbox();
    let project = sb.root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("label"), "workspace").unwrap();
    sb.settings(&codex_settings(json!([[{"id": "c", "type": "custom-command", "commandPath": "cat label"}]])));
    let (responses, _) = serve(&sb, &input(&[read_request(1, &minimal_snapshot(&project))]));
    assert_eq!(lines(&responses[0]), ["workspace"]);
}

#[test]
fn custom_command_receives_status_json() {
    let (sb, _) = sandbox();
    let capture = sb.root.join("stdin.json");
    let command = format!("cat > '{}'; printf ok", capture.display());
    sb.settings(&codex_settings(json!([[{"id": "c", "type": "custom-command", "commandPath": command}]])));
    let snapshot = with(snapshot(&sb.work, "working"), "/thread/usage/cost", json!({"total_cost_usd": 0.5}));
    let (responses, out) = serve(&sb, &input(&[read_request(1, &snapshot)]));
    assert_eq!((out.code(), log(&out.stderr)), (0, vec![]));
    assert_eq!(lines(&responses[0]), ["ok"]);
    let received: Value = serde_json::from_str(&fs::read_to_string(&capture).unwrap()).unwrap();
    let work = sb.work.to_str().unwrap();
    let expected = json!({
        "session_id": THREAD,
        "cwd": work,
        "model": {"id": "gpt-5.4", "display_name": "GPT-5.4"},
        "workspace": {"current_dir": work},
        "version": "0.177.4",
        "effort": {"level": "high"},
        "cost": {"total_cost_usd": 0.5},
        "context_window": {"context_window_size": 258_400, "total_input_tokens": 1200, "total_output_tokens": 34,
                           "current_usage": 64_600, "used_percentage": 25, "remaining_percentage": 75},
        "codex": snapshot,
    });
    assert_eq!(received, expected);
}

// ---------- 平均速率 ----------

#[test]
fn average_rate_follows_rollout() {
    let (sb, home) = sandbox();
    databases(&home);
    speed_settings(&sb);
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
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("20.6"));
    assert_eq!(rate("t2", "ready").as_deref(), Some("40.0"));
    // 同一 id 的消息以最后一次为准
    append(&rollout, &message("a", 60, 1000, 2500));
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("29.1"));
    // 写到一半的记录等写完再计入
    let line = message("c", 35, 20000, 21000);
    let (head, tail) = line.split_at(line.len() / 2);
    append(&rollout, head);
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("29.1"));
    append(&rollout, tail);
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("30.4"));
    // 进入生成后新一轮还没写入：不显示上一轮的平均值
    assert_eq!(rate(THREAD, "working"), None);
    // 生成中没有实时样本时显示本轮已完成消息的平均值，回到 ready 后不变
    append(&rollout, &started("two"));
    assert_eq!(rate(THREAD, "working"), None);
    append(&rollout, &completed(THREAD, "two", "AgentMessage", "d", "10", "0", "2000"));
    for state in ["thinking", "waiting", "working", "ready"] {
        assert_eq!(rate(THREAD, state).as_deref(), Some("5.0"), "{state}");
    }
    // 计时缺失的消息让平均值不可用，但不是读取错误
    append(&rollout, &completed(THREAD, "two", "AgentMessage", "e", "null", "0", "2000"));
    assert_eq!(rate(THREAD, "ready").as_deref(), Some("计时不可用"));
    assert_eq!(rate("t2", "ready").as_deref(), Some("40.0"));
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
        case("正常", valid.clone(), Some("20.0"), Quiet),
        case("末尾只有空白", valid.clone() + "\n \n\t\n", Some("20.0"), Quiet),
        case("末尾记录不完整", valid.clone() + &message("n", 90, 0, 1000)[..60], Some("20.0"), Quiet),
        case("恰好 1 秒计入", head.clone() + &message("m", 10, 0, 1000), Some("10.0"), Quiet),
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
            Some("20.0"),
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
        speed_settings(&sb);
        let rollout = home.join("rollout.jsonl");
        if let Some(text) = &case.rollout {
            fs::write(&rollout, text).unwrap();
        }
        match case.registered {
            None => {
                fs::remove_file(home.join("state_5.sqlite")).unwrap();
                fs::remove_file(home.join("thread_history_1.sqlite")).unwrap();
            }
            Some(true) => {
                let turns: Vec<(&str, Option<i64>)> = case.offset.iter().map(|offset| ("one", *offset)).collect();
                register(&home, THREAD, &rollout, &turns);
            }
            Some(false) => {}
        }
        let (responses, out) = serve(&sb, &input(&[read_request(1, &rate_snapshot(&sb, THREAD, "ready"))]));
        assert_eq!(out.code(), 0, "{}", case.name);
        assert_eq!(speed(lines(&responses[0])).as_deref(), case.speed, "{}", case.name);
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
    speed_settings(&sb);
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
    assert_eq!(rate("working").as_deref(), Some("20.0"));
    assert_eq!(rate("ready").as_deref(), Some("20.0"));
    let stderr = server.finish();
    let log = log(&stderr);
    assert!(log.len() == 1 && log[0].starts_with("读取 Codex 计时失败 记录格式错误 "), "{log:?}");
}

#[test]
fn unregistered_thread_lookup_pauses_until_state_changes() {
    let (sb, home) = sandbox();
    databases(&home);
    speed_settings(&sb);
    let rollout = home.join("rollout.jsonl");
    let mut server = Server::start(&sb);
    let mut rate = |state: &str| speed(server.render(&rate_snapshot(&sb, THREAD, state)));
    assert_eq!(rate("ready"), None);
    fs::write(&rollout, started("one") + &message("m", 30, 0, 1500)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    // 没有记录时暂停查询 SQLite，状态变化时立即重新查询
    assert_eq!(rate("ready"), None);
    assert_eq!(rate("working").as_deref(), Some("20.0"));
    assert_eq!(rate("ready").as_deref(), Some("20.0"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

#[test]
fn average_rate_follows_rewrites_and_moves() {
    let (sb, home) = sandbox();
    databases(&home);
    speed_settings(&sb);
    let rollout = home.join("rollout.jsonl");
    let data = |turn: &str, tokens: i64| started(turn) + &completed(THREAD, turn, "AgentMessage", "m", &tokens.to_string(), "0", "1500");
    fs::write(&rollout, data("one", 30)).unwrap();
    register(&home, THREAD, &rollout, &[("one", Some(0))]);
    let mut server = Server::start(&sb);
    let mut rate = || speed(server.render(&rate_snapshot(&sb, THREAD, "ready")));
    assert_eq!(rate().as_deref(), Some("20.0"));
    // 文件被改写时从头重新定位到最后一轮
    fs::write(&rollout, data("two", 600)).unwrap();
    register(&home, THREAD, &rollout, &[("two", Some(0))]);
    assert_eq!(rate().as_deref(), Some("400.0"));
    // 等长改写：改动位于已读区间的末尾，由首尾指纹发现
    fs::write(&rollout, data("two", 750)).unwrap();
    assert_eq!(rate().as_deref(), Some("500.0"));
    // 旧文件消失时立即重新查询路径
    fs::remove_file(&rollout).unwrap();
    let moved = home.join("archived/rollout.jsonl");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::write(&moved, data("three", 90)).unwrap();
    register(&home, THREAD, &moved, &[("three", Some(0))]);
    assert_eq!(rate().as_deref(), Some("60.0"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

#[test]
fn locked_database_times_out() {
    let (sb, home) = sandbox();
    databases(&home);
    speed_settings(&sb);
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
    assert_eq!(speed(server.render(&rate_snapshot(&sb, THREAD, "working"))).as_deref(), Some("20.0"));
    assert_eq!(speed(server.render(&rate_snapshot(&sb, THREAD, "ready"))).as_deref(), Some("20.0"));
    assert_eq!(log(&server.finish()), ["读取 Codex 计时失败 SQLite database is locked"]);
}

#[test]
fn sessions_beyond_twelve_are_evicted() {
    // 会话未登记时暂停查询 10 秒；被淘汰后重建的条目会立即重新查询，以此观察是否被淘汰
    let (sb, home) = sandbox();
    databases(&home);
    speed_settings(&sb);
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
    assert_eq!(rate(THREAD).as_deref(), Some("20.0"));
    assert_eq!(log(&server.finish()), Vec::<&str>::new());
}

// ---------- 没有 Daemon ----------

#[test]
fn refused_daemon_socket_shows_no_rate() {
    let (sb, home) = sandbox();
    speed_settings(&sb);
    let socket = home.join(SOCKET);
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    // socket 文件存在但没有进程监听：连接被拒绝，不算错误
    drop(UnixListener::bind(&socket).unwrap());
    let mut server = Server::start(&sb);
    let pid = server.pid();
    let working = snapshot(&sb.work, "working");
    assert_eq!(speed(server.render(&working)), None);
    wait_observer_exit(pid);
    for state in ["working", "thinking", "waiting"] {
        assert_eq!(speed(server.render(&with(working.clone(), "/thread/agent/state", json!(state)))), None, "{state}");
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
        speed_settings(&sb);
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
        let base = snapshot(&sb.work, "working");
        let first = speed(server.render(&base));
        assert!(first.is_none() || first.as_deref() == Some("实时速率不可用"), "{name}: {first:?}");
        wait_observer_exit(pid);
        for state in ["working", "thinking", "waiting"] {
            let rate = speed(server.render(&with(base.clone(), "/thread/agent/state", json!(state))));
            assert_eq!(rate.as_deref(), Some("实时速率不可用"), "{name} {state}");
        }
        // ready 时不用实时速率，改用平均值（会话未登记：没有速率）
        assert_eq!(speed(server.render(&with(base.clone(), "/thread/agent/state", json!("ready")))), None, "{name}");
        let stderr = server.finish();
        let log = log(&stderr);
        assert!(log.len() == 1 && log[0].starts_with(expected), "{name}: {log:?}");
        drop(listener);
    }
}
