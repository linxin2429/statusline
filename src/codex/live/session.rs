// 观察端线程：连接共享 App Server，在一条连接上订阅会话、处理事件，到期、出错或需要换连接时关闭。
use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::value::RawValue;
use serde_json::{Value, json};
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use super::Shared;
use super::protocol::{Envelope, Error, Item, Params, RpcError, ThreadResult, parse, required, status_type, text};
use crate::codex::now;
use crate::codex::status::display;

const RESUME_ATTEMPTS: u32 = 4;
// 与 TUI 初始化连接时的 clientInfo.name 相同。版本取自状态栏快照的 app.cli_version。
const CLIENT: &str = "codex-tui";
const UNUSED_NOTIFICATIONS: [&str; 8] = [
    "thread/started",
    "turn/diff/updated",
    "turn/plan/updated",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "item/reasoning/textDelta",
    "item/reasoning/summaryTextDelta",
    "item/plan/delta",
];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSE_TIMEOUT: f64 = 0.5;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
// tungstenite 的读缓冲按最大一帧扩容且不会缩小，连接存续期间一直占用。
// 处理完超过此大小的消息后关闭连接、立即重连，常驻内存不超过这个量级。
const RECYCLE_AFTER: usize = 256 * 1024;
const READ_BUFFER: usize = 8 * 1024;

pub(super) fn run(shared: &Shared, socket: &Path, mut working: bool, version: &Value) {
    loop {
        let stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
                // 内嵌模式或 Daemon 未运行时没有共享连接，实时速率不适用，保留状态文字。
                shared.retry_at.set(now() + shared.timing.reconnect);
                shared.error.store(false, Ordering::Relaxed);
                shared.note(Some("未连接共享 App Server".into()));
                shared.reset();
                return;
            }
            Err(error) => return shared.fail(&error.into()),
        };
        let ws = match handshake(stream, shared.timing.write_timeout) {
            Ok(ws) => ws,
            Err(error) => return shared.fail(&error),
        };
        match observe(shared, ws, working, version) {
            // 换新连接后，原先已订阅的会话先只读确认再恢复订阅。
            Some(joined) if now() < shared.deadline.get() => working = joined,
            Some(_) => return shared.reset(),
            None => return,
        }
    }
}

fn handshake(stream: UnixStream, write_timeout: f64) -> Result<WebSocket<UnixStream>, Error> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let config =
        WebSocketConfig::default().read_buffer_size(READ_BUFFER).max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tungstenite::client::client_with_config("ws://localhost/", stream, Some(config)).map_err(|error| match error {
        HandshakeError::Interrupted(_) => Error::Timeout,
        HandshakeError::Failure(error) => Error::WebSocket(error),
    })?;
    ws.get_ref().set_write_timeout(Some(Duration::from_secs_f64(write_timeout)))?;
    Ok(ws)
}

// 写入期限到期时 send 返回 WouldBlock（Linux 的 SO_SNDTIMEO 返回 EAGAIN），tungstenite 把未写出的数据留在缓冲中等下次重试。
// 对端已停止读取，不再重试，按连接失败处理，由观察端稍后重建连接。读取时自动回复 pong 的写入超时由 tungstenite
// 留待下次重试，读取照常进行，最多多等一个写入期限；之后的任一次发送会报告写入超时。
fn sent(result: tungstenite::Result<()>) -> Result<(), Error> {
    match result {
        Err(tungstenite::Error::Io(error)) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            Err(Error::WriteTimeout)
        }
        result => Ok(result?),
    }
}

// 一次连接的会话结束方式。
#[derive(Debug, PartialEq)]
enum End {
    // 租约到期，已退订。
    Expired,
    // 刚处理完一条大消息，需要换新连接继续观察。
    Recycle,
}

// 一条连接上的完整会话：监听到租约到期、出错或需要换连接，然后关闭连接。
// 需要换连接时返回是否已订阅会话，窗口保留；其他情况释放窗口并返回 None。
fn observe(shared: &Shared, ws: WebSocket<UnixStream>, working: bool, version: &Value) -> Option<bool> {
    let mut session = Session::new(shared, ws, working);
    let result = session.listen(version);
    session.close();
    match result {
        Ok(End::Recycle) => return Some(session.joined),
        Ok(End::Expired) => shared.reset(),
        Err(error) => shared.fail(&error),
    }
    None
}

struct Session<'s> {
    shared: &'s Shared,
    ws: WebSocket<UnixStream>,
    // 连接建立时会话已在运行：先只读确认，再决定是否订阅。
    working: bool,
    pending: Vec<(u64, &'static str, f64)>,
    sequence: u64,
    // 已发送 thread/resume 且尚未退订。
    joined: bool,
    // 会话最近一次报告的状态是否为 active。
    active: bool,
    // 本次 active 期间 thread/resume 失败的次数。
    attempts: u32,
    // 正在计入窗口的消息（turn id、item id）。
    item: Option<(String, String)>,
    resume_at: Option<f64>,
}

impl<'s> Session<'s> {
    fn new(shared: &'s Shared, ws: WebSocket<UnixStream>, working: bool) -> Self {
        Session {
            shared,
            ws,
            working,
            pending: Vec::new(),
            sequence: 0,
            joined: false,
            active: false,
            attempts: 0,
            item: None,
            resume_at: None,
        }
    }

    fn send(&mut self, method: &'static str, params: Value) -> Result<(), Error> {
        self.sequence += 1;
        self.pending.push((self.sequence, method, now() + self.shared.timing.rpc_timeout));
        let message = json!({"id": self.sequence, "method": method, "params": params});
        sent(self.ws.send(Message::text(message.to_string())))
    }

    fn attach(&mut self) -> Result<(), Error> {
        self.resume_at = None;
        if !self.joined {
            self.joined = true;
            let thread = self.shared.thread_id.clone();
            self.send("thread/resume", json!({"threadId": thread, "excludeTurns": true}))?;
        }
        Ok(())
    }

    fn leave(&mut self) -> Result<(), Error> {
        self.resume_at = None;
        if self.joined {
            self.reset();
            self.joined = false;
            let thread = self.shared.thread_id.clone();
            self.send("thread/unsubscribe", json!({"threadId": thread}))?;
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.item = None;
        self.shared.reset();
    }

    // 读取一条消息，超时返回 None。tungstenite 会保留读到一半的帧。
    fn recv(&mut self, timeout: f64) -> Result<Option<Message>, Error> {
        let timeout = Duration::from_secs_f64(timeout).max(Duration::from_millis(1));
        self.ws.get_ref().set_read_timeout(Some(timeout))?;
        match self.ws.read() {
            Ok(Message::Close(_)) => Err(Error::WebSocket(tungstenite::Error::ConnectionClosed)),
            Ok(message @ (Message::Text(_) | Message::Binary(_))) => Ok(Some(message)),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(error)) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn listen(&mut self, version: &Value) -> Result<End, Error> {
        self.send(
            "initialize",
            json!({"clientInfo": {"name": CLIENT, "version": version},
                   "capabilities": {"optOutNotificationMethods": UNUSED_NOTIFICATIONS}}),
        )?;
        loop {
            let now = now();
            let deadline = self.shared.deadline.get();
            if now >= deadline {
                self.leave()?;
                return Ok(End::Expired);
            }
            if self.resume_at.is_some_and(|at| now >= at) {
                self.attach()?;
            }
            let wait = self.pending.iter().map(|(_, _, until)| *until).chain(self.resume_at).fold(deadline, f64::min);
            if wait <= now {
                return Err(Error::Timeout);
            }
            let Some(message) = self.recv(wait - now)? else {
                continue;
            };
            let large = message.len() > RECYCLE_AFTER;
            self.handle(&message)?;
            if large {
                return Ok(End::Recycle);
            }
        }
    }

    fn handle(&mut self, message: &Message) -> Result<(), Error> {
        let body: &[u8] = match message {
            Message::Text(text) => text.as_bytes(),
            Message::Binary(bytes) => &bytes[..],
            _ => unreachable!("recv 只返回文本或二进制消息"),
        };
        let event: Envelope = serde_json::from_slice(body).map_err(|_| Error::Format("消息不是 JSON 对象"))?;

        if let Some(method) = event.method {
            // 此连接永远不处理任何服务端请求，包括返回 method not found。
            if event.id.is_some() {
                return Ok(());
            }
            return self.notification(text(Some(method)).as_deref(), event.params);
        }

        let id = event.id.ok_or(Error::Format("响应缺少 id"))?;
        let id: u64 = parse(id, "响应 id")?;
        let index = self.pending.iter().position(|(key, _, _)| *key == id).ok_or(Error::Format("未知响应 id"))?;
        let (_, method, _) = self.pending.remove(index);
        if let Some(error) = event.error {
            let error: RpcError = parse(error, "error")?;
            let code = error.code.ok_or(Error::Format("error.code"))?;
            let code = display(&serde_json::from_str(code.get()).map_err(|_| Error::Format("error.code"))?);
            if method == "initialize" {
                return Err(Error::Protocol(format!("initialize 失败，错误码 {code}")));
            }
            self.shared.note(Some(format!("{method} 失败，错误码 {code}")));
            if method == "thread/resume" {
                // 新会话的首轮可能还没有写出记录，会话仍在运行时稍后重试。
                self.joined = false;
                self.attempts += 1;
                if self.active && self.attempts < RESUME_ATTEMPTS {
                    self.resume_at = Some(now() + self.shared.timing.resume_retry);
                }
            }
            return Ok(());
        }
        match method {
            "initialize" => {
                sent(self.ws.send(Message::text(r#"{"method":"initialized","params":{}}"#)))?;
                self.shared.error.store(false, Ordering::Relaxed);
                self.shared.note(None);
                // 中途打开或重连时先只读确认，不对空闲或已卸载的线程执行 resume。
                if self.working {
                    let thread = self.shared.thread_id.clone();
                    self.send("thread/read", json!({"threadId": thread, "includeTurns": false}))?;
                }
            }
            "thread/read" | "thread/resume" => {
                let result: ThreadResult = parse(event.result.ok_or(Error::Format("响应缺少 result"))?, "result")?;
                let thread = result.thread.ok_or(Error::Format("result.thread"))?;
                if text(thread.id).as_deref() != Some(self.shared.thread_id.as_str()) {
                    return Err(Error::Format("会话不匹配"));
                }
                if method == "thread/resume" {
                    self.shared.note(None);
                }
                let running = status_type(thread.status, "thread.status.type")?;
                if method == "thread/read" && running {
                    self.active = true;
                    self.attach()?;
                } else if method == "thread/resume" && !running {
                    self.active = false;
                    self.leave()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn notification(&mut self, method: Option<&str>, params: Option<&RawValue>) -> Result<(), Error> {
        // 缺失、null 或空值（空对象、空数组、0、false、空串）都视为没有 threadId。
        let params: Params = match params {
            Some(raw) if !matches!(raw.get(), "null" | "{}" | "[]" | "0" | "false" | "\"\"") => parse(raw, "params")?,
            _ => return Ok(()),
        };
        if text(params.thread_id).as_deref() != Some(self.shared.thread_id.as_str()) {
            return Ok(());
        }
        if method == Some("thread/status/changed") {
            self.active = status_type(params.status, "status.type")?;
            if self.active {
                self.attempts = 0;
                self.attach()?;
            } else {
                self.leave()?;
            }
        } else if self.joined {
            if method == Some("turn/completed") {
                // 保持订阅：排队的下一轮可能在状态不变时直接开始。
                self.reset();
            } else {
                self.consume(method, &params)?;
            }
        }
        Ok(())
    }

    fn consume(&mut self, method: Option<&str>, params: &Params) -> Result<(), Error> {
        match method {
            Some("item/started") => {
                let item: Item = parse(params.item.ok_or(Error::Format("item"))?, "item")?;
                if text(Some(item.kind.ok_or(Error::Format("item.type"))?)).as_deref() == Some("agentMessage") {
                    self.reset();
                    let turn = required(params.turn_id, "turnId")?.into_owned();
                    self.item = Some((turn, required(item.id, "item.id")?.into_owned()));
                }
            }
            Some("item/agentMessage/delta") => {
                let key = (required(params.turn_id, "turnId")?, required(params.item_id, "itemId")?);
                let current = self.item.get_or_insert_with(|| {
                    // 中途接入时以首个可见片段为起点，不推算遗漏的输出。
                    (key.0.clone().into_owned(), key.1.clone().into_owned())
                });
                if (current.0.as_str(), current.1.as_str()) == (&*key.0, &*key.1) {
                    let delta = required(params.delta, "delta")?;
                    self.shared.window().add(now(), &delta);
                }
            }
            Some("item/completed") => {
                let turn = required(params.turn_id, "turnId")?;
                let item: Item = parse(params.item.ok_or(Error::Format("item"))?, "item")?;
                let id = required(item.id, "item.id")?;
                if self.item.as_ref().is_some_and(|(t, i)| (t.as_str(), i.as_str()) == (&*turn, &*id)) {
                    self.reset();
                }
            }
            _ => {}
        }
        Ok(())
    }

    // 发送 close 并最多等待 0.5 秒对端确认。与 websockets 的 close 一样，关闭阶段的错误不再报告。
    fn close(&mut self) {
        if self.ws.close(None).is_err() {
            return;
        }
        let limit = now() + CLOSE_TIMEOUT;
        loop {
            let left = limit - now();
            if left <= 0.0 {
                return;
            }
            if self.recv(left).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    use tungstenite::protocol::Role;

    use super::super::{Observer, TIMING, Timing};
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

    type Stop = Box<dyn Fn(&[Value], &Instant) -> bool + Send>;

    // 按请求方法回放响应的假 App Server。服务端请求的响应插到待发队列最前面。
    struct Script {
        inbox: VecDeque<Value>,
        replies: HashMap<&'static str, VecDeque<Value>>,
        stop: Stop,
    }

    impl Script {
        fn new(inbox: Vec<Value>, replies: Vec<(&'static str, Vec<Value>)>) -> Self {
            let mut map: HashMap<_, VecDeque<Value>> = HashMap::from([("initialize", VecDeque::from([json!({"result": {}})]))]);
            for (method, values) in replies {
                map.insert(method, values.into());
            }
            Script { inbox: inbox.into(), replies: map, stop: Box::new(|_, _| true) }
        }

        fn stop(mut self, stop: impl Fn(&[Value], &Instant) -> bool + Send + 'static) -> Self {
            self.stop = Box::new(stop);
            self
        }
    }

    #[derive(Default)]
    struct Seen {
        sent: Vec<Value>,
        // 每条事件被客户端处理后的窗口文本。
        windows: Vec<String>,
    }

    impl Seen {
        fn methods(&self) -> Vec<&str> {
            self.sent.iter().map(|m| m["method"].as_str().unwrap()).collect()
        }
    }

    enum Read {
        Text(String),
        Pong,
        Idle,
        Closed,
    }

    fn read(ws: &mut WebSocket<UnixStream>) -> Read {
        match ws.read() {
            Ok(Message::Text(text)) => Read::Text(text.as_str().to_owned()),
            Ok(Message::Pong(_)) => Read::Pong,
            Ok(_) => Read::Idle,
            Err(tungstenite::Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => Read::Idle,
            Err(_) => Read::Closed,
        }
    }

    // 服务端线程。发送每条事件后用 ping/pong 等客户端处理完，再记录窗口。
    fn daemon(shared: Arc<Shared>, stream: UnixStream, mut script: Script) -> Seen {
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(5))).unwrap();
        let mut seen = Seen::default();
        let begun = Instant::now();
        let mut stopping = false;
        let mut take = |text: String, seen: &mut Seen, inbox: &mut VecDeque<Value>| {
            let message: Value = serde_json::from_str(&text).unwrap();
            if let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str())
                && let Some(mut reply) = script.replies.get_mut(method).and_then(VecDeque::pop_front)
            {
                reply["id"] = id.clone();
                inbox.push_front(reply);
            }
            seen.sent.push(message);
        };
        // 先等到 initialize，避免客户端发送前就判定为可以停止。
        loop {
            match read(&mut ws) {
                Read::Text(text) => break take(text, &mut seen, &mut script.inbox),
                Read::Closed => return seen,
                Read::Pong | Read::Idle => {}
            }
        }
        loop {
            match read(&mut ws) {
                Read::Text(text) => {
                    take(text, &mut seen, &mut script.inbox);
                    continue;
                }
                Read::Closed => return seen,
                Read::Pong | Read::Idle => {}
            }
            if stopping {
                continue;
            }
            if let Some(event) = script.inbox.pop_front() {
                if ws.send(Message::text(event.to_string())).is_err() || ws.send(Message::Ping(Default::default())).is_err() {
                    return seen;
                }
                loop {
                    match read(&mut ws) {
                        Read::Text(text) => take(text, &mut seen, &mut script.inbox),
                        Read::Pong => break,
                        Read::Idle => {}
                        Read::Closed => return seen,
                    }
                }
                seen.windows.push(shared.window().text());
            } else if (script.stop)(&seen.sent, &begun) {
                stopping = true;
                shared.deadline.set(0.0);
                // 唤醒正在等待消息的客户端。
                let _ = ws.send(Message::Ping(Default::default()));
            }
        }
    }

    struct Outcome {
        seen: Seen,
        result: Result<End, Error>,
        joined: bool,
        shared: Arc<Shared>,
    }

    fn listen(script: Script, working: bool, version: &str, timing: Timing, lease: f64) -> Outcome {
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
        Outcome { seen, result, joined, shared }
    }

    fn quick(script: Script, working: bool) -> Outcome {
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
            assert_eq!(observer.label(&socket, "working", &json!("1"), now()), None);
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
        assert_eq!(observe(&shared, ws, false, &json!("1")), None);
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
        let script =
            Script::new(vec![status("a", "active")], vec![("thread/resume", vec![thread_result("active", "a")])]).stop(|_, _| false);
        let outcome = listen(script, false, "1", FAST, 0.5);
        assert!(outcome.result.is_ok());
        assert_eq!(outcome.seen.methods().last(), Some(&"thread/unsubscribe"));
        assert!(!outcome.joined);
    }
}
