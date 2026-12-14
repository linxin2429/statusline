use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use tungstenite::protocol::Role;

use super::super::{Live, Observer, TIMING, Timing};
use super::fake_daemon::{Script, Seen, daemon};
use super::*;
use crate::testing::TempDir;

const FAST: Timing = Timing { resume_retry: 0.01, ..TIMING };

fn status(thread: &str, kind: &str) -> Value {
    json!({"method": "thread/status/changed", "params": {"threadId": thread, "status": {"type": kind}}})
}

fn notice(method: &str, params: Value) -> Value {
    let mut params = params;
    params["threadId"] = "a".into();
    json!({"method": method, "params": params})
}

fn delta(turn: &str, item: &str, text: &str) -> Value {
    notice("item/agentMessage/delta", json!({"turnId": turn, "itemId": item, "delta": text}))
}

fn started(turn: &str, item: &str) -> Value {
    notice("item/started", json!({"turnId": turn, "item": {"id": item, "type": "agentMessage"}}))
}

fn thread_result(kind: &str, thread: &str) -> Value {
    json!({"result": {"thread": {"id": thread, "status": {"type": kind}}}})
}

fn failure(code: i64) -> Value {
    json!({"error": {"code": code, "message": "no"}})
}

struct Listened {
    seen: Seen,
    result: Result<End, Error>,
    joined: bool,
    shared: Arc<Shared>,
}

fn listen(script: Script, working: bool, version: &str, timing: Timing, lease: f64) -> Listened {
    let observer = Observer::with_timing("a".into(), timing);
    let shared = observer.shared.clone();
    shared.deadline.set(now() + lease);
    let (client, server) = UnixStream::pair().unwrap();
    let daemon_shared = shared.clone();
    let handle = thread::spawn(move || daemon(daemon_shared, server, script));
    let ws = handshake(client, timing.write_timeout).unwrap();
    let mut session = Session::new(&shared, ws, working);
    let result = session.listen(&json!(version));
    let joined = session.joined;
    session.close();
    drop(session);
    let seen = handle.join().unwrap();
    Listened { seen, result, joined, shared }
}

fn quick(script: Script, working: bool) -> Listened {
    listen(script, working, "9.9.9", FAST, 5.0)
}

// 不经网络直接驱动 consume 的会话。
fn offline(shared: &Shared, f: impl FnOnce(&mut Session)) {
    let (client, _server) = UnixStream::pair().unwrap();
    let ws = WebSocket::from_raw_socket(client, Role::Client, None);
    let mut session = Session::new(shared, ws, false);
    session.joined = true;
    f(&mut session);
}

fn consume(session: &mut Session, method: &str, params: Value) {
    let text = params.to_string();
    let params: Params = serde_json::from_str(&text).unwrap();
    session.consume(Some(method), &params).unwrap();
}

#[test]
fn missing_daemon_keeps_state_label() {
    let temp = TempDir::new("refused");
    // 连接不是 socket 的路径时返回 ECONNREFUSED。关闭的监听 socket 可能被并行测试 fork 的子进程短暂持有。
    let refused = temp.join("refused.sock");
    std::fs::write(&refused, "").unwrap();
    for socket in [temp.join("missing.sock"), refused] {
        let mut observer = Observer::new("a".into());
        for _ in 0..2 {
            run(&observer.shared, &socket, true, &json!("1"));
        }
        assert!(!observer.shared.error.load(Ordering::Relaxed));
        assert!(observer.shared.retry_at.get() > now());
        assert_eq!(observer.shared.notes(), ["未连接共享 App Server"]);
        assert_eq!(observer.sample(&socket, true, &json!("1"), now()), Live::Idle);
    }
}

#[test]
fn connect_failure() {
    let observer = Observer::new("a".into());
    for _ in 0..2 {
        run(&observer.shared, Path::new("/etc/passwd/x"), true, &json!("1"));
    }
    assert!(observer.shared.error.load(Ordering::Relaxed));
    assert_eq!(observer.shared.notes(), ["连接中断 IO NotADirectory"]);
}

#[test]
fn session_failure_releases_state() {
    let temp = TempDir::new("session");
    let socket = temp.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let observer = Observer::new("a".into());
    observer.shared.deadline.set(now() + 5.0);
    observer.shared.window().add(now(), "text");
    let shared = observer.shared.clone();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        daemon(shared, stream, Script::new(vec![], vec![("initialize", vec![failure(-1)])]))
    });
    run(&observer.shared, &socket, true, &json!("1"));
    handle.join().unwrap();
    assert!(observer.shared.error.load(Ordering::Relaxed));
    assert!(observer.shared.window().text().is_empty());
    assert_eq!(observer.shared.notes(), ["连接中断 initialize 失败，错误码 -1"]);
}

#[test]
fn message_and_turn_isolation() {
    let observer = Observer::new("a".into());
    offline(&observer.shared, |session| {
        consume(session, "item/started", json!({"turnId": "t", "item": {"id": "m", "type": "agentMessage"}}));
        for (key, value) in [("turnId", "other"), ("itemId", "other"), ("turnId", "t")] {
            let mut chunk = json!({"turnId": "t", "itemId": "m", "delta": " text"});
            chunk[key] = value.into();
            consume(session, "item/agentMessage/delta", chunk);
        }
        assert_eq!(session.shared.window().text(), " text");
        consume(session, "item/completed", json!({"turnId": "t", "item": {"id": "other"}}));
        assert_eq!(session.shared.window().text(), " text");
        consume(session, "item/completed", json!({"turnId": "t", "item": {"id": "m"}}));
        assert!(session.shared.window().text().is_empty());
        assert!(session.item.is_none());
    });
}

#[test]
fn joining_mid_message_starts_at_first_delta() {
    let observer = Observer::new("a".into());
    offline(&observer.shared, |session| {
        consume(session, "item/agentMessage/delta", json!({"turnId": "t", "itemId": "m", "delta": "x"}));
        assert_eq!(session.item, Some(("t".into(), "m".into())));
        consume(session, "item/started", json!({"turnId": "t", "item": {"id": "c", "type": "commandExecution"}}));
        assert_eq!(session.shared.window().text(), "x");
    });
}

#[test]
fn identity_matches_tui() {
    let outcome = listen(Script::new(vec![], vec![]), false, "0.177.4", FAST, 5.0);
    assert!(outcome.result.is_ok());
    let initialize = &outcome.seen.sent[0];
    assert_eq!(initialize["params"]["clientInfo"], json!({"name": "codex-tui", "version": "0.177.4"}));
    let opt_out = initialize["params"]["capabilities"]["optOutNotificationMethods"].as_array().unwrap();
    assert!(opt_out.contains(&json!("item/reasoning/textDelta")));
    assert_eq!(outcome.seen.methods(), ["initialize", "initialized"]);
    assert_eq!(outcome.seen.sent[1], json!({"method": "initialized", "params": {}}));
}

#[test]
fn live_turns_without_status_change() {
    let script = Script::new(
        vec![
            status("other", "active"),
            status("a", "active"),
            status("a", "active"),
            started("t1", "m1"),
            delta("t1", "m1", " one"),
            delta("t1", "m1", " two"),
            notice("turn/completed", json!({})),
            // 排队的下一轮直接开始，状态保持 active。
            delta("t2", "m2", " three"),
            notice("item/completed", json!({"turnId": "t2", "item": {"id": "m2"}})),
            status("a", "idle"),
        ],
        vec![
            ("thread/resume", vec![thread_result("active", "a")]),
            ("thread/unsubscribe", vec![json!({"result": {"status": "unsubscribed"}})]),
        ],
    );
    let outcome = quick(script, false);
    assert!(outcome.result.is_ok());
    let seen = &outcome.seen;
    assert_eq!(seen.methods(), ["initialize", "initialized", "thread/resume", "thread/unsubscribe"]);
    assert_eq!(seen.sent[2]["params"], json!({"threadId": "a", "excludeTurns": true}));
    assert!(seen.windows.contains(&" one two".into()));
    assert!(seen.windows.contains(&" three".into()));
    assert!(!seen.windows.contains(&" one two three".into()));
    assert!(!outcome.joined);
    assert!(outcome.shared.window().text().is_empty());
}

#[test]
fn server_requests_never_answered() {
    let script = Script::new(
        vec![
            status("a", "active"),
            json!({"method": "item/commandExecution/requestApproval", "id": 2, "params": {"threadId": "a"}}),
            json!({"method": "item/tool/call", "id": 8, "params": {"threadId": "a"}}),
            json!({"method": "unknown", "id": 14, "params": {}}),
            json!({"method": "unknown", "params": null}),
            json!({"method": "unknown"}),
        ],
        vec![("thread/resume", vec![thread_result("active", "a")])],
    );
    let outcome = quick(script, false);
    assert!(outcome.result.is_ok());
    let seen = &outcome.seen;
    assert_eq!(seen.methods(), ["initialize", "initialized", "thread/resume", "thread/unsubscribe"]);
    assert!(seen.sent.iter().all(|m| m.get("id").is_some() || m["method"] == "initialized"));
}

#[test]
fn resume_error_retries_while_active() {
    let script = Script::new(
        vec![status("a", "active")],
        vec![("thread/resume", vec![json!({"error": {"code": -32600, "message": "no rollout found"}}), thread_result("active", "a")])],
    )
    .stop(|sent, _| sent.iter().filter(|m| m["method"] == "thread/resume").count() == 2);
    let outcome = quick(script, false);
    assert!(outcome.result.is_ok());
    let methods = outcome.seen.methods();
    assert_eq!(methods.iter().filter(|m| **m == "thread/resume").count(), 2);
    assert_eq!(methods.last(), Some(&"thread/unsubscribe"));
    assert!(!outcome.shared.error.load(Ordering::Relaxed));
    assert_eq!(outcome.shared.notes(), ["thread/resume 失败，错误码 -32600"]);
}

#[test]
fn resume_retries_are_bounded() {
    let script = Script::new(vec![status("a", "active")], vec![("thread/resume", vec![failure(-32600); 9])])
        .stop(|_, begun| begun.elapsed() > Duration::from_millis(300));
    let outcome = quick(script, false);
    let methods = outcome.seen.methods();
    assert_eq!(methods.iter().filter(|m| **m == "thread/resume").count(), RESUME_ATTEMPTS as usize);
    assert!(!methods.contains(&"thread/unsubscribe"));
    assert_eq!(outcome.shared.notes(), ["thread/resume 失败，错误码 -32600"]);
}

#[test]
fn resume_retry_cancelled_when_idle() {
    // 失败响应插在队首，随后状态变为空闲，取消重试。
    let script = Script::new(vec![status("a", "active"), status("a", "idle")], vec![("thread/resume", vec![failure(-1)])]);
    let timing = Timing { resume_retry: 0.2, ..FAST };
    let outcome = listen(script, false, "1", timing, 5.0);
    assert_eq!(outcome.seen.methods().iter().filter(|m| **m == "thread/resume").count(), 1);
}

#[test]
fn read_when_opened_mid_turn() {
    for (kind, expected) in [("active", vec!["thread/read", "thread/resume"]), ("idle", vec!["thread/read"])] {
        let script = Script::new(
            vec![],
            vec![("thread/read", vec![thread_result(kind, "a")]), ("thread/resume", vec![thread_result("active", "a")])],
        );
        let outcome = quick(script, true);
        assert!(outcome.result.is_ok());
        let threads: Vec<&str> = outcome.seen.methods().into_iter().filter(|m| m.starts_with("thread/")).take(2).collect();
        assert_eq!(threads, expected);
        assert_eq!(outcome.seen.sent[2]["params"], json!({"threadId": "a", "includeTurns": false}));
    }
}

#[test]
fn resume_on_finished_turn_leaves() {
    let script = Script::new(
        vec![status("a", "active")],
        vec![("thread/resume", vec![thread_result("idle", "a")]), ("thread/unsubscribe", vec![failure(-1)])],
    );
    let outcome = quick(script, false);
    let methods = outcome.seen.methods();
    assert_eq!(&methods[methods.len() - 2..], ["thread/resume", "thread/unsubscribe"]);
    assert_eq!(outcome.shared.notes(), ["thread/unsubscribe 失败，错误码 -1"]);
    assert!(!outcome.joined);
}

#[test]
fn read_error_is_not_fatal() {
    let script = Script::new(vec![], vec![("thread/read", vec![failure(-32600)])]);
    let outcome = quick(script, true);
    assert!(outcome.result.is_ok());
    assert_eq!(outcome.shared.notes(), ["thread/read 失败，错误码 -32600"]);
    assert!(!outcome.seen.methods().contains(&"thread/resume"));
}

#[test]
fn protocol_violations_raise() {
    let outcome = quick(Script::new(vec![], vec![("initialize", vec![failure(-32600)])]), false);
    assert!(matches!(outcome.result, Err(Error::Protocol(ref m)) if m == "initialize 失败，错误码 -32600"));
    let outcome = quick(Script::new(vec![], vec![("thread/read", vec![thread_result("active", "b")])]), true);
    assert!(matches!(outcome.result, Err(Error::Format("会话不匹配"))));
    let bad = Script::new(vec![json!({"id": 99, "result": {}})], vec![]);
    assert!(matches!(quick(bad, false).result, Err(Error::Format("未知响应 id"))));
    let bad = Script::new(vec![notice("thread/status/changed", json!({"status": {}}))], vec![]);
    assert!(matches!(quick(bad, false).result, Err(Error::Format("status.type"))));
}

#[test]
fn unanswered_request_times_out() {
    let script = Script::new(vec![], vec![("initialize", vec![])]).stop(|_, _| false);
    let timing = Timing { rpc_timeout: 0.02, ..FAST };
    let outcome = listen(script, false, "1", timing, 5.0);
    assert!(matches!(outcome.result, Err(Error::Timeout)));
}

#[test]
fn stalled_daemon_fails_by_write_timeout() {
    let observer = Observer::with_timing("a".into(), Timing { write_timeout: 0.05, ..FAST });
    let shared = observer.shared.clone();
    shared.deadline.set(now() + 5.0);
    let (client, server) = UnixStream::pair().unwrap();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    // 假 Daemon 完成握手后既不读取也不断开。
    let handle = thread::spawn(move || {
        let ws = tungstenite::accept(server).unwrap();
        wait.recv().unwrap();
        drop(ws);
    });
    let ws = handshake(client, shared.timing.write_timeout).unwrap();
    // 填满发送缓冲，此后的写入都会阻塞。
    ws.get_ref().set_nonblocking(true).unwrap();
    while io::Write::write(&mut ws.get_ref(), &[0; 65536]).is_ok() {}
    ws.get_ref().set_nonblocking(false).unwrap();
    let started = Instant::now();
    assert_eq!(observe(&shared, ws, false, &json!("1")), Outcome::Done);
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(shared.error.load(Ordering::Relaxed));
    assert!(shared.retry_at.get() > now());
    assert_eq!(shared.notes(), ["连接中断 App Server 写入超时"]);
    done.send(()).unwrap();
    handle.join().unwrap();
}

fn large(thread: &str) -> Value {
    let output = "y".repeat(RECYCLE_AFTER + 1);
    json!({"method": "item/completed", "params": {"threadId": thread, "turnId": "x",
           "item": {"id": "c", "type": "commandExecution", "aggregatedOutput": output}}})
}

#[test]
fn large_message_ends_connection() {
    // 任何会话的大消息都会让读缓冲扩容，处理完即结束这条连接，之后的消息留给新连接。
    let script = Script::new(
        vec![status("a", "active"), started("t", "m"), delta("t", "m", " one"), large("other"), delta("t", "m", " two")],
        vec![("thread/resume", vec![thread_result("active", "a")])],
    )
    .stop(|_, _| false);
    let outcome = quick(script, false);
    assert_eq!(outcome.result.unwrap(), End::Recycle);
    assert!(outcome.joined);
    assert!(!outcome.seen.methods().contains(&"thread/unsubscribe"));
    assert_eq!(outcome.shared.window().text(), " one");
}

#[test]
fn recycled_connection_resumes_subscription() {
    let temp = TempDir::new("recycle");
    let socket = temp.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let observer = Observer::with_timing("a".into(), FAST);
    observer.shared.deadline.set(now() + 5.0);
    let shared = observer.shared.clone();
    let handle = thread::spawn(move || {
        let (first, _) = listener.accept().unwrap();
        let script = Script::new(vec![status("a", "active"), large("a")], vec![("thread/resume", vec![thread_result("active", "a")])])
            .stop(|_, _| false);
        let before = daemon(shared.clone(), first, script);
        let (second, _) = listener.accept().unwrap();
        let script = Script::new(
            vec![],
            vec![("thread/read", vec![thread_result("active", "a")]), ("thread/resume", vec![thread_result("active", "a")])],
        )
        .stop(|sent, _| sent.iter().any(|m| m["method"] == "thread/resume"));
        (before, daemon(shared, second, script))
    });
    run(&observer.shared, &socket, false, &json!("1"));
    let (before, after) = handle.join().unwrap();
    assert_eq!(before.methods(), ["initialize", "initialized", "thread/resume"]);
    assert_eq!(&after.methods()[..4], ["initialize", "initialized", "thread/read", "thread/resume"]);
    assert!(!observer.shared.error.load(Ordering::Relaxed));
    assert!(observer.shared.notes().is_empty());
}

#[test]
fn lease_expiry_leaves() {
    let script = Script::new(vec![status("a", "active")], vec![("thread/resume", vec![thread_result("active", "a")])]).stop(|_, _| false);
    let outcome = listen(script, false, "1", FAST, 0.5);
    assert!(outcome.result.is_ok());
    assert_eq!(outcome.seen.methods().last(), Some(&"thread/unsubscribe"));
    assert!(!outcome.joined);
}
