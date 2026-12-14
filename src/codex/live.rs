// 实时速率，对应 live_rate.py 的 Window 与 Observer：以 TUI 的身份连接共享 App Server，
// 只读订阅当前会话，按最近 5 秒的消息增量估算生成速度。
use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use super::now;
use super::status::display;

pub(super) const WINDOW: f64 = 5.0;
pub(super) const PAUSE: f64 = 2.0;
pub(super) const MIN_SAMPLE: f64 = 1.0;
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
const READ_BUFFER: usize = 8 * 1024;
const STACK: usize = 256 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Timing {
    lease: f64,
    reconnect: f64,
    rpc_timeout: f64,
    resume_retry: f64,
}

const TIMING: Timing = Timing {
    lease: 6.0,
    reconnect: 5.0,
    rpc_timeout: 3.0,
    resume_retry: 0.25,
};

#[derive(Default)]
pub(super) struct Window {
    parts: VecDeque<(f64, String)>,
    first: Option<f64>,
}

impl Window {
    fn trim(&mut self, now: f64) {
        if self.parts.back().is_some_and(|(at, _)| now - at >= PAUSE) {
            self.parts.clear();
            self.first = None;
        }
        while self
            .parts
            .front()
            .is_some_and(|(at, _)| *at <= now - WINDOW)
        {
            self.parts.pop_front();
        }
    }

    pub(super) fn add(&mut self, now: f64, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.trim(now);
        self.first.get_or_insert(now);
        self.parts.push_back((now, delta.to_owned()));
    }

    // 增量边界并非 token 边界。每次刷新只对窗口内的拼接文本分词一次。
    pub(super) fn sample(&mut self, now: f64) -> Option<(String, f64)> {
        self.trim(now);
        let first = self.first.filter(|first| now - first >= MIN_SAMPLE)?;
        Some((
            self.parts.iter().map(|(_, text)| text.as_str()).collect(),
            WINDOW.min(now - first),
        ))
    }

    #[cfg(test)]
    fn text(&self) -> String {
        self.parts.iter().map(|(_, text)| text.as_str()).collect()
    }
}

// f64 按位存入原子变量，供状态栏线程和观察端线程共享。
struct Clock(AtomicU64);

impl Clock {
    fn new(value: f64) -> Self {
        Clock(AtomicU64::new(value.to_bits()))
    }

    fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

// 状态栏线程与观察端线程共享的状态。
struct Shared {
    thread_id: String,
    timing: Timing,
    deadline: Clock,
    retry_at: Clock,
    error: AtomicBool,
    window: Mutex<Window>,
}

impl Shared {
    fn window(&self) -> std::sync::MutexGuard<'_, Window> {
        self.window.lock().expect("观察端窗口锁")
    }

    fn reset(&self) {
        *self.window() = Window::default();
    }

    fn fail(&self, error: &Error, notes: &mut Notes) {
        self.retry_at.set(now() + self.timing.reconnect);
        self.error.store(true, Ordering::Relaxed);
        notes.note(format!("连接中断 {error}"));
    }
}

// 同一原因只记录一次，恢复正常后再出现时重新记录。不写入 RPC 正文或服务端返回的数据。
#[derive(Default)]
struct Notes {
    last: Option<String>,
    #[cfg(test)]
    log: Vec<String>,
}

impl Notes {
    fn note(&mut self, message: String) {
        if self.last.as_ref() != Some(&message) {
            eprintln!("状态栏实时速率 {message}");
            #[cfg(test)]
            self.log.push(message.clone());
            self.last = Some(message);
        }
    }
}

pub(super) struct Observer {
    shared: Arc<Shared>,
    // 观察端线程结束时交回 Notes，下次连接沿用去重状态。
    worker: Option<JoinHandle<Notes>>,
    notes: Notes,
}

impl Observer {
    pub(super) fn new(thread_id: String) -> Self {
        Self::with_timing(thread_id, TIMING)
    }

    // 测试用：不启动观察端线程，可选地放入一段增量。
    #[cfg(test)]
    pub(super) fn hold(&self, delta: Option<(f64, &str)>) {
        self.shared.retry_at.set(f64::INFINITY);
        if let Some((at, text)) = delta {
            self.shared.window().add(at, text);
        }
    }

    fn with_timing(thread_id: String, timing: Timing) -> Self {
        Observer {
            shared: Arc::new(Shared {
                thread_id,
                timing,
                deadline: Clock::new(0.0),
                retry_at: Clock::new(0.0),
                error: AtomicBool::new(false),
                window: Mutex::default(),
            }),
            worker: None,
            notes: Notes::default(),
        }
    }

    pub(super) fn label(
        &mut self,
        socket: &Path,
        state: &str,
        version: &Value,
        now: f64,
    ) -> Option<String> {
        let shared = &self.shared;
        shared.deadline.set(now + shared.timing.lease);
        let working = matches!(state, "working" | "thinking" | "waiting");
        let alive = self
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        if !alive && now >= shared.retry_at.get() {
            if let Some(worker) = self.worker.take() {
                // 线程 panic 时信息已由默认 hook 写入 stderr，去重状态重新开始。
                self.notes = worker.join().unwrap_or_default();
            }
            let (shared, socket, version) = (shared.clone(), socket.to_owned(), version.clone());
            let mut notes = std::mem::take(&mut self.notes);
            let worker = thread::Builder::new()
                .name("observer".into())
                .stack_size(STACK)
                .spawn(move || {
                    run(&shared, &socket, working, &version, &mut notes);
                    notes
                })
                .expect("无法创建观察端线程");
            self.worker = Some(worker);
        }
        if !working {
            return None;
        }
        if self.shared.error.load(Ordering::Relaxed) {
            return Some("实时速率不可用".into());
        }
        let (text, duration) = self.shared.window().sample(now)?;
        Some(format!(
            "~{:.1} tok/s",
            crate::tokenizer::count(&text) as f64 / duration
        ))
    }
}

#[derive(Debug)]
enum Error {
    Io(io::Error),
    WebSocket(tungstenite::Error),
    // 等待 App Server 响应超时。
    Timeout,
    // 协议不符，只写固定说明，不写服务端数据。
    Format(&'static str),
    // initialize 失败等需要写出原因的错误。
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "IO {:?}", error.kind()),
            Error::WebSocket(error) => write!(f, "WebSocket {error}"),
            Error::Timeout => f.write_str("App Server RPC 超时"),
            Error::Format(what) => write!(f, "格式错误 {what}"),
            Error::Protocol(message) => f.write_str(message),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

impl From<tungstenite::Error> for Error {
    fn from(error: tungstenite::Error) -> Self {
        Error::WebSocket(error)
    }
}

fn run(shared: &Shared, socket: &Path, working: bool, version: &Value, notes: &mut Notes) {
    let stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            // 内嵌模式或 Daemon 未运行时没有共享连接，实时速率不适用，保留状态文字。
            shared.retry_at.set(now() + shared.timing.reconnect);
            shared.error.store(false, Ordering::Relaxed);
            notes.note("未连接共享 App Server".into());
            return;
        }
        Err(error) => return shared.fail(&error.into(), notes),
    };
    match handshake(stream) {
        Ok(ws) => observe(shared, ws, working, version, notes),
        Err(error) => shared.fail(&error, notes),
    }
}

fn handshake(stream: UnixStream) -> Result<WebSocket<UnixStream>, Error> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let config = WebSocketConfig::default()
        .read_buffer_size(READ_BUFFER)
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tungstenite::client::client_with_config("ws://localhost/", stream, Some(config))
        .map_err(|error| match error {
            HandshakeError::Interrupted(_) => Error::Timeout,
            HandshakeError::Failure(error) => Error::WebSocket(error),
        })?;
    ws.get_ref().set_write_timeout(None)?;
    Ok(ws)
}

// 连接建立后的完整会话：监听到租约到期或出错，然后关闭连接并释放窗口。
fn observe(
    shared: &Shared,
    ws: WebSocket<UnixStream>,
    working: bool,
    version: &Value,
    notes: &mut Notes,
) {
    let mut session = Session::new(shared, ws, notes);
    let result = session.listen(working, version);
    session.close();
    if let Err(error) = result {
        shared.fail(&error, &mut *session.notes);
    }
    shared.reset();
}

// 保留字段是否出现：null 也算出现。
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(default, borrow, deserialize_with = "present")]
    id: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    method: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    params: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    result: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    error: Option<&'a RawValue>,
}

// 通知参数中用到的字段，先按原文保留，用到时再解析。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Params<'a> {
    #[serde(borrow)]
    thread_id: Option<&'a RawValue>,
    #[serde(borrow)]
    status: Option<&'a RawValue>,
    #[serde(borrow)]
    turn_id: Option<&'a RawValue>,
    #[serde(borrow)]
    item_id: Option<&'a RawValue>,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Typed<'a> {
    #[serde(rename = "type", borrow, default, deserialize_with = "present")]
    kind: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(borrow, default, deserialize_with = "present")]
    id: Option<&'a RawValue>,
    #[serde(rename = "type", borrow, default, deserialize_with = "present")]
    kind: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ThreadResult<'a> {
    #[serde(borrow)]
    thread: Option<ThreadInfo<'a>>,
}

#[derive(Deserialize)]
struct ThreadInfo<'a> {
    #[serde(borrow, default, deserialize_with = "present")]
    id: Option<&'a RawValue>,
    #[serde(borrow, default, deserialize_with = "present")]
    status: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RpcError<'a> {
    #[serde(borrow)]
    code: Option<&'a RawValue>,
}

fn parse<'a, T: Deserialize<'a>>(raw: &'a RawValue, what: &'static str) -> Result<T, Error> {
    serde_json::from_str(raw.get()).map_err(|_| Error::Format(what))
}

// 字符串取原文，其他类型视为不等于任何字符串。
fn text<'a>(raw: Option<&'a RawValue>) -> Option<Cow<'a, str>> {
    raw.and_then(|raw| serde_json::from_str::<Cow<'a, str>>(raw.get()).ok())
}

fn required<'a>(raw: Option<&'a RawValue>, what: &'static str) -> Result<Cow<'a, str>, Error> {
    text(raw).ok_or(Error::Format(what))
}

fn status_type(raw: Option<&RawValue>, what: &'static str) -> Result<bool, Error> {
    let typed: Typed = parse(raw.ok_or(Error::Format(what))?, what)?;
    Ok(text(Some(typed.kind.ok_or(Error::Format(what))?)).as_deref() == Some("active"))
}

struct Session<'s> {
    shared: &'s Shared,
    ws: WebSocket<UnixStream>,
    notes: &'s mut Notes,
    pending: Vec<(u64, &'static str, f64)>,
    sequence: u64,
    joined: bool,
    item: Option<(String, String)>,
    resume_at: Option<f64>,
}

impl<'s> Session<'s> {
    fn new(shared: &'s Shared, ws: WebSocket<UnixStream>, notes: &'s mut Notes) -> Self {
        Session {
            shared,
            ws,
            notes,
            pending: Vec::new(),
            sequence: 0,
            joined: false,
            item: None,
            resume_at: None,
        }
    }

    fn send(&mut self, method: &'static str, params: Value) -> Result<(), Error> {
        self.sequence += 1;
        self.pending.push((
            self.sequence,
            method,
            now() + self.shared.timing.rpc_timeout,
        ));
        let message = json!({"id": self.sequence, "method": method, "params": params});
        Ok(self.ws.send(Message::text(message.to_string()))?)
    }

    fn attach(&mut self) -> Result<(), Error> {
        self.resume_at = None;
        if !self.joined {
            self.joined = true;
            let thread = self.shared.thread_id.clone();
            self.send(
                "thread/resume",
                json!({"threadId": thread, "excludeTurns": true}),
            )?;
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
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn listen(&mut self, working: bool, version: &Value) -> Result<(), Error> {
        let mut active = false;
        let mut attempts = 0;
        self.send(
            "initialize",
            json!({"clientInfo": {"name": CLIENT, "version": version},
                   "capabilities": {"optOutNotificationMethods": UNUSED_NOTIFICATIONS}}),
        )?;
        loop {
            let now = now();
            let deadline = self.shared.deadline.get();
            if now >= deadline {
                return self.leave();
            }
            if self.resume_at.is_some_and(|at| now >= at) {
                self.attach()?;
            }
            let wait = self
                .pending
                .iter()
                .map(|(_, _, until)| *until)
                .chain(self.resume_at)
                .fold(deadline, f64::min);
            if wait <= now {
                return Err(Error::Timeout);
            }
            let Some(message) = self.recv(wait - now)? else {
                continue;
            };
            let body: &[u8] = match &message {
                Message::Text(text) => text.as_bytes(),
                Message::Binary(bytes) => &bytes[..],
                _ => unreachable!("recv 只返回文本或二进制消息"),
            };
            let event: Envelope =
                serde_json::from_slice(body).map_err(|_| Error::Format("消息不是 JSON 对象"))?;

            if let Some(method) = event.method {
                // 此连接永远不处理任何服务端请求，包括返回 method not found。
                if event.id.is_some() {
                    continue;
                }
                self.notification(
                    text(Some(method)).as_deref(),
                    event.params,
                    &mut active,
                    &mut attempts,
                )?;
                continue;
            }

            let id = event.id.ok_or(Error::Format("响应缺少 id"))?;
            let id: u64 = parse(id, "响应 id")?;
            let index = self
                .pending
                .iter()
                .position(|(key, _, _)| *key == id)
                .ok_or(Error::Format("未知响应 id"))?;
            let (_, method, _) = self.pending.remove(index);
            if let Some(error) = event.error {
                let error: RpcError = parse(error, "error")?;
                let code = error.code.ok_or(Error::Format("error.code"))?;
                let code = display(
                    &serde_json::from_str(code.get()).map_err(|_| Error::Format("error.code"))?,
                );
                if method == "initialize" {
                    return Err(Error::Protocol(format!("initialize 失败，错误码 {code}")));
                }
                self.notes.note(format!("{method} 失败，错误码 {code}"));
                if method == "thread/resume" {
                    // 新会话的首轮可能还没有写出记录，会话仍在运行时稍后重试。
                    self.joined = false;
                    attempts += 1;
                    if active && attempts < RESUME_ATTEMPTS {
                        self.resume_at = Some(super::now() + self.shared.timing.resume_retry);
                    }
                }
                continue;
            }
            match method {
                "initialize" => {
                    self.ws
                        .send(Message::text(r#"{"method":"initialized","params":{}}"#))?;
                    self.shared.error.store(false, Ordering::Relaxed);
                    self.notes.last = None;
                    // 中途打开或重连时先只读确认，不对空闲或已卸载的线程执行 resume。
                    if working {
                        let thread = self.shared.thread_id.clone();
                        self.send(
                            "thread/read",
                            json!({"threadId": thread, "includeTurns": false}),
                        )?;
                    }
                }
                "thread/read" | "thread/resume" => {
                    let result: ThreadResult = parse(
                        event.result.ok_or(Error::Format("响应缺少 result"))?,
                        "result",
                    )?;
                    let thread = result.thread.ok_or(Error::Format("result.thread"))?;
                    if text(thread.id).as_deref() != Some(self.shared.thread_id.as_str()) {
                        return Err(Error::Format("会话不匹配"));
                    }
                    if method == "thread/resume" {
                        self.notes.last = None;
                    }
                    let running = status_type(thread.status, "thread.status.type")?;
                    if method == "thread/read" && running {
                        active = true;
                        self.attach()?;
                    } else if method == "thread/resume" && !running {
                        active = false;
                        self.leave()?;
                    }
                }
                _ => {}
            }
        }
    }

    fn notification(
        &mut self,
        method: Option<&str>,
        params: Option<&RawValue>,
        active: &mut bool,
        attempts: &mut u32,
    ) -> Result<(), Error> {
        // 与 Python 的 `params or {}` 相同：缺失、null 或空值都没有 threadId。
        let params: Params = match params {
            Some(raw) if !matches!(raw.get(), "null" | "{}" | "[]" | "0" | "false" | "\"\"") => {
                parse(raw, "params")?
            }
            _ => return Ok(()),
        };
        if text(params.thread_id).as_deref() != Some(self.shared.thread_id.as_str()) {
            return Ok(());
        }
        if method == Some("thread/status/changed") {
            *active = status_type(params.status, "status.type")?;
            if *active {
                *attempts = 0;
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
                if text(Some(item.kind.ok_or(Error::Format("item.type"))?)).as_deref()
                    == Some("agentMessage")
                {
                    self.reset();
                    let turn = required(params.turn_id, "turnId")?.into_owned();
                    self.item = Some((turn, required(item.id, "item.id")?.into_owned()));
                }
            }
            Some("item/agentMessage/delta") => {
                let key = (
                    required(params.turn_id, "turnId")?,
                    required(params.item_id, "itemId")?,
                );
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
                if self
                    .item
                    .as_ref()
                    .is_some_and(|(t, i)| (t.as_str(), i.as_str()) == (&*turn, &*id))
                {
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
    use std::time::Instant;

    use tungstenite::protocol::Role;

    use super::*;
    use crate::codex::tests::temp_dir;

    const FAST: Timing = Timing {
        lease: 6.0,
        reconnect: 5.0,
        rpc_timeout: 3.0,
        resume_retry: 0.01,
    };

    fn status(thread: &str, kind: &str) -> Value {
        json!({"method": "thread/status/changed", "params": {"threadId": thread, "status": {"type": kind}}})
    }

    fn notice(method: &str, params: Value) -> Value {
        let mut params = params;
        params["threadId"] = "a".into();
        json!({"method": method, "params": params})
    }

    fn delta(turn: &str, item: &str, text: &str) -> Value {
        notice(
            "item/agentMessage/delta",
            json!({"turnId": turn, "itemId": item, "delta": text}),
        )
    }

    fn started(turn: &str, item: &str) -> Value {
        notice(
            "item/started",
            json!({"turnId": turn, "item": {"id": item, "type": "agentMessage"}}),
        )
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
            let mut map: HashMap<_, VecDeque<Value>> =
                HashMap::from([("initialize", VecDeque::from([json!({"result": {}})]))]);
            for (method, values) in replies {
                map.insert(method, values.into());
            }
            Script {
                inbox: inbox.into(),
                replies: map,
                stop: Box::new(|_, _| true),
            }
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
            self.sent
                .iter()
                .map(|m| m["method"].as_str().unwrap())
                .collect()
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
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let mut seen = Seen::default();
        let begun = Instant::now();
        let mut stopping = false;
        let mut take = |text: String, seen: &mut Seen, inbox: &mut VecDeque<Value>| {
            let message: Value = serde_json::from_str(&text).unwrap();
            if let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str())
                && let Some(mut reply) =
                    script.replies.get_mut(method).and_then(VecDeque::pop_front)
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
                if ws.send(Message::text(event.to_string())).is_err()
                    || ws.send(Message::Ping(Default::default())).is_err()
                {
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
        result: Result<(), Error>,
        joined: bool,
        notes: Notes,
        shared: Arc<Shared>,
    }

    fn listen(script: Script, working: bool, version: &str, timing: Timing, lease: f64) -> Outcome {
        let observer = Observer::with_timing("a".into(), timing);
        let shared = observer.shared.clone();
        shared.deadline.set(now() + lease);
        let (client, server) = UnixStream::pair().unwrap();
        let daemon_shared = shared.clone();
        let handle = thread::spawn(move || daemon(daemon_shared, server, script));
        let ws = handshake(client).unwrap();
        let mut notes = Notes::default();
        let mut session = Session::new(&shared, ws, &mut notes);
        let result = session.listen(working, &json!(version));
        let joined = session.joined;
        session.close();
        drop(session);
        let seen = handle.join().unwrap();
        Outcome {
            seen,
            result,
            joined,
            notes,
            shared,
        }
    }

    fn quick(script: Script, working: bool) -> Outcome {
        listen(script, working, "9.9.9", FAST, 5.0)
    }

    // 不经网络直接驱动 consume 的会话。
    fn offline(shared: &Shared, notes: &mut Notes, f: impl FnOnce(&mut Session)) {
        let (client, _server) = UnixStream::pair().unwrap();
        let ws = WebSocket::from_raw_socket(client, Role::Client, None);
        let mut session = Session::new(shared, ws, notes);
        session.joined = true;
        f(&mut session);
    }

    fn consume(session: &mut Session, method: &str, params: Value) {
        let text = params.to_string();
        let params: Params = serde_json::from_str(&text).unwrap();
        session.consume(Some(method), &params).unwrap();
    }

    fn idle(observer: &Observer) {
        observer.shared.retry_at.set(f64::INFINITY);
    }

    #[test]
    fn window_five_seconds() {
        let mut window = Window::default();
        window.add(0.0, &" fast".repeat(50));
        assert!(window.sample(0.99).is_none());
        assert_eq!(window.sample(1.0).unwrap().1, 1.0);
        for second in 1..6 {
            window.add(second as f64, &" test".repeat(10));
        }
        let (text, duration) = window.sample(5.0).unwrap();
        assert_eq!((text, duration), (" test".repeat(50), 5.0));
        assert!(window.sample(7.0).is_none());
    }

    #[test]
    fn window_pause_starts_new_sample() {
        let mut window = Window::default();
        window.add(0.0, "old");
        window.add(2.01, "new");
        assert!(window.sample(2.3).is_none());
        assert_eq!(window.sample(3.1).unwrap().0, "new");
    }

    #[test]
    fn window_ignores_empty_delta() {
        let mut window = Window::default();
        window.add(0.0, "");
        assert!(window.first.is_none());
    }

    #[test]
    fn tokenize_across_delta_boundaries() {
        assert_eq!(crate::tokenizer::count(" test test test"), 3);
        let mut observer = Observer::new("a".into());
        idle(&observer);
        observer.shared.window().add(100.0, " hel");
        observer.shared.window().add(101.4, "lo");
        let version = json!("1");
        assert_eq!(
            observer
                .label(Path::new("/none"), "working", &version, 101.5)
                .as_deref(),
            Some("~0.7 tok/s")
        );
        assert_eq!(
            observer.label(Path::new("/none"), "ready", &version, 101.5),
            None
        );
    }

    #[test]
    fn label_states() {
        let mut observer = Observer::new("a".into());
        idle(&observer);
        let version = json!("1");
        assert_eq!(
            observer.label(Path::new("/none"), "working", &version, now()),
            None
        );
        observer.shared.error.store(true, Ordering::Relaxed);
        assert_eq!(
            observer
                .label(Path::new("/none"), "thinking", &version, now())
                .as_deref(),
            Some("实时速率不可用")
        );
        assert_eq!(
            observer.label(Path::new("/none"), "ready", &version, now()),
            None
        );
        assert!(observer.worker.is_none());
    }

    #[test]
    fn worker_started_after_retry_delay() {
        let mut observer = Observer::new("a".into());
        let version = json!("1.2");
        observer.shared.retry_at.set(now() + 60.0);
        observer.label(Path::new("/not-present"), "working", &version, now());
        assert!(observer.worker.is_none());
        observer.shared.retry_at.set(0.0);
        let start = now();
        observer.label(Path::new("/not-present"), "working", &version, start);
        assert!((observer.shared.deadline.get() - start - TIMING.lease).abs() < 1e-9);
        let notes = observer.worker.take().unwrap().join().unwrap();
        assert_eq!(notes.log, ["未连接共享 App Server"]);
        assert!(observer.shared.retry_at.get() > start);
    }

    #[test]
    fn missing_daemon_keeps_state_label() {
        let temp = temp_dir("refused");
        // 连接不是 socket 的路径时返回 ECONNREFUSED。关闭的监听 socket 可能被并行测试 fork 的子进程短暂持有。
        let refused = temp.join("refused.sock");
        std::fs::write(&refused, "").unwrap();
        for socket in [temp.join("missing.sock"), refused] {
            let mut observer = Observer::new("a".into());
            let mut notes = Notes::default();
            for _ in 0..2 {
                run(&observer.shared, &socket, true, &json!("1"), &mut notes);
            }
            assert!(!observer.shared.error.load(Ordering::Relaxed));
            assert!(observer.shared.retry_at.get() > now());
            assert_eq!(notes.log, ["未连接共享 App Server"]);
            assert_eq!(observer.label(&socket, "working", &json!("1"), now()), None);
        }
    }

    #[test]
    fn connect_failure() {
        let observer = Observer::new("a".into());
        let mut notes = Notes::default();
        for _ in 0..2 {
            run(
                &observer.shared,
                Path::new("/etc/passwd/x"),
                true,
                &json!("1"),
                &mut notes,
            );
        }
        assert!(observer.shared.error.load(Ordering::Relaxed));
        assert_eq!(notes.log, ["连接中断 IO NotADirectory"]);
    }

    #[test]
    fn session_failure_releases_state() {
        let temp = temp_dir("session");
        let socket = temp.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let observer = Observer::new("a".into());
        observer.shared.deadline.set(now() + 5.0);
        observer.shared.window().add(now(), "text");
        let shared = observer.shared.clone();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            daemon(
                shared,
                stream,
                Script::new(vec![], vec![("initialize", vec![failure(-1)])]),
            )
        });
        let mut notes = Notes::default();
        run(&observer.shared, &socket, true, &json!("1"), &mut notes);
        handle.join().unwrap();
        assert!(observer.shared.error.load(Ordering::Relaxed));
        assert!(observer.shared.window().parts.is_empty());
        assert_eq!(notes.log, ["连接中断 initialize 失败，错误码 -1"]);
    }

    #[test]
    fn message_and_turn_isolation() {
        let observer = Observer::new("a".into());
        let mut notes = Notes::default();
        offline(&observer.shared, &mut notes, |session| {
            consume(
                session,
                "item/started",
                json!({"turnId": "t", "item": {"id": "m", "type": "agentMessage"}}),
            );
            for (key, value) in [("turnId", "other"), ("itemId", "other"), ("turnId", "t")] {
                let mut chunk = json!({"turnId": "t", "itemId": "m", "delta": " text"});
                chunk[key] = value.into();
                consume(session, "item/agentMessage/delta", chunk);
            }
            assert_eq!(session.shared.window().parts.len(), 1);
            consume(
                session,
                "item/completed",
                json!({"turnId": "t", "item": {"id": "other"}}),
            );
            assert_eq!(session.shared.window().parts.len(), 1);
            consume(
                session,
                "item/completed",
                json!({"turnId": "t", "item": {"id": "m"}}),
            );
            assert!(session.shared.window().parts.is_empty());
            assert!(session.item.is_none());
        });
    }

    #[test]
    fn joining_mid_message_starts_at_first_delta() {
        let observer = Observer::new("a".into());
        let mut notes = Notes::default();
        offline(&observer.shared, &mut notes, |session| {
            consume(
                session,
                "item/agentMessage/delta",
                json!({"turnId": "t", "itemId": "m", "delta": "x"}),
            );
            assert_eq!(session.item, Some(("t".into(), "m".into())));
            consume(
                session,
                "item/started",
                json!({"turnId": "t", "item": {"id": "c", "type": "commandExecution"}}),
            );
            assert_eq!(session.shared.window().parts.len(), 1);
        });
    }

    #[test]
    fn identity_matches_tui() {
        let outcome = listen(Script::new(vec![], vec![]), false, "0.177.4", FAST, 5.0);
        assert!(outcome.result.is_ok());
        let initialize = &outcome.seen.sent[0];
        assert_eq!(
            initialize["params"]["clientInfo"],
            json!({"name": "codex-tui", "version": "0.177.4"})
        );
        let opt_out = initialize["params"]["capabilities"]["optOutNotificationMethods"]
            .as_array()
            .unwrap();
        assert!(opt_out.contains(&json!("item/reasoning/textDelta")));
        assert_eq!(outcome.seen.methods(), ["initialize", "initialized"]);
        assert_eq!(
            outcome.seen.sent[1],
            json!({"method": "initialized", "params": {}})
        );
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
                notice(
                    "item/completed",
                    json!({"turnId": "t2", "item": {"id": "m2"}}),
                ),
                status("a", "idle"),
            ],
            vec![
                ("thread/resume", vec![thread_result("active", "a")]),
                (
                    "thread/unsubscribe",
                    vec![json!({"result": {"status": "unsubscribed"}})],
                ),
            ],
        );
        let outcome = quick(script, false);
        assert!(outcome.result.is_ok());
        let seen = &outcome.seen;
        assert_eq!(
            seen.methods(),
            [
                "initialize",
                "initialized",
                "thread/resume",
                "thread/unsubscribe"
            ]
        );
        assert_eq!(
            seen.sent[2]["params"],
            json!({"threadId": "a", "excludeTurns": true})
        );
        assert!(seen.windows.contains(&" one two".into()));
        assert!(seen.windows.contains(&" three".into()));
        assert!(!seen.windows.contains(&" one two three".into()));
        assert!(!outcome.joined);
        assert!(outcome.shared.window().parts.is_empty());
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
        assert_eq!(
            seen.methods(),
            [
                "initialize",
                "initialized",
                "thread/resume",
                "thread/unsubscribe"
            ]
        );
        assert!(
            seen.sent
                .iter()
                .all(|m| m.get("id").is_some() || m["method"] == "initialized")
        );
    }

    #[test]
    fn resume_error_retries_while_active() {
        let script = Script::new(
            vec![status("a", "active")],
            vec![(
                "thread/resume",
                vec![
                    json!({"error": {"code": -32600, "message": "no rollout found"}}),
                    thread_result("active", "a"),
                ],
            )],
        )
        .stop(|sent, _| {
            sent.iter()
                .filter(|m| m["method"] == "thread/resume")
                .count()
                == 2
        });
        let outcome = quick(script, false);
        assert!(outcome.result.is_ok());
        let methods = outcome.seen.methods();
        assert_eq!(methods.iter().filter(|m| **m == "thread/resume").count(), 2);
        assert_eq!(methods.last(), Some(&"thread/unsubscribe"));
        assert!(!outcome.shared.error.load(Ordering::Relaxed));
        assert_eq!(outcome.notes.log, ["thread/resume 失败，错误码 -32600"]);
    }

    #[test]
    fn resume_retries_are_bounded() {
        let script = Script::new(
            vec![status("a", "active")],
            vec![("thread/resume", vec![failure(-32600); 9])],
        )
        .stop(|_, begun| begun.elapsed() > Duration::from_millis(300));
        let outcome = quick(script, false);
        let methods = outcome.seen.methods();
        assert_eq!(
            methods.iter().filter(|m| **m == "thread/resume").count(),
            RESUME_ATTEMPTS as usize
        );
        assert!(!methods.contains(&"thread/unsubscribe"));
        assert_eq!(outcome.notes.log, ["thread/resume 失败，错误码 -32600"]);
    }

    #[test]
    fn resume_retry_cancelled_when_idle() {
        // 失败响应插在队首，随后状态变为空闲，取消重试。
        let script = Script::new(
            vec![status("a", "active"), status("a", "idle")],
            vec![("thread/resume", vec![failure(-1)])],
        );
        let timing = Timing {
            resume_retry: 0.2,
            ..FAST
        };
        let outcome = listen(script, false, "1", timing, 5.0);
        assert_eq!(
            outcome
                .seen
                .methods()
                .iter()
                .filter(|m| **m == "thread/resume")
                .count(),
            1
        );
    }

    #[test]
    fn read_when_opened_mid_turn() {
        for (kind, expected) in [
            ("active", vec!["thread/read", "thread/resume"]),
            ("idle", vec!["thread/read"]),
        ] {
            let script = Script::new(
                vec![],
                vec![
                    ("thread/read", vec![thread_result(kind, "a")]),
                    ("thread/resume", vec![thread_result("active", "a")]),
                ],
            );
            let outcome = quick(script, true);
            assert!(outcome.result.is_ok());
            let threads: Vec<&str> = outcome
                .seen
                .methods()
                .into_iter()
                .filter(|m| m.starts_with("thread/"))
                .take(2)
                .collect();
            assert_eq!(threads, expected);
            assert_eq!(
                outcome.seen.sent[2]["params"],
                json!({"threadId": "a", "includeTurns": false})
            );
        }
    }

    #[test]
    fn resume_on_finished_turn_leaves() {
        let script = Script::new(
            vec![status("a", "active")],
            vec![
                ("thread/resume", vec![thread_result("idle", "a")]),
                ("thread/unsubscribe", vec![failure(-1)]),
            ],
        );
        let outcome = quick(script, false);
        let methods = outcome.seen.methods();
        assert_eq!(
            &methods[methods.len() - 2..],
            ["thread/resume", "thread/unsubscribe"]
        );
        assert_eq!(outcome.notes.log, ["thread/unsubscribe 失败，错误码 -1"]);
        assert!(!outcome.joined);
    }

    #[test]
    fn read_error_is_not_fatal() {
        let script = Script::new(vec![], vec![("thread/read", vec![failure(-32600)])]);
        let outcome = quick(script, true);
        assert!(outcome.result.is_ok());
        assert_eq!(outcome.notes.log, ["thread/read 失败，错误码 -32600"]);
        assert!(!outcome.seen.methods().contains(&"thread/resume"));
    }

    #[test]
    fn protocol_violations_raise() {
        let outcome = quick(
            Script::new(vec![], vec![("initialize", vec![failure(-32600)])]),
            false,
        );
        assert!(
            matches!(outcome.result, Err(Error::Protocol(ref m)) if m == "initialize 失败，错误码 -32600")
        );
        let outcome = quick(
            Script::new(
                vec![],
                vec![("thread/read", vec![thread_result("active", "b")])],
            ),
            true,
        );
        assert!(matches!(outcome.result, Err(Error::Format("会话不匹配"))));
        let bad = Script::new(vec![json!({"id": 99, "result": {}})], vec![]);
        assert!(matches!(
            quick(bad, false).result,
            Err(Error::Format("未知响应 id"))
        ));
        let bad = Script::new(
            vec![notice("thread/status/changed", json!({"status": {}}))],
            vec![],
        );
        assert!(matches!(
            quick(bad, false).result,
            Err(Error::Format("status.type"))
        ));
    }

    #[test]
    fn unanswered_request_times_out() {
        let script = Script::new(vec![], vec![("initialize", vec![])]).stop(|_, _| false);
        let timing = Timing {
            rpc_timeout: 0.02,
            ..FAST
        };
        let outcome = listen(script, false, "1", timing, 5.0);
        assert!(matches!(outcome.result, Err(Error::Timeout)));
    }

    #[test]
    fn lease_expiry_leaves() {
        let script = Script::new(
            vec![status("a", "active")],
            vec![("thread/resume", vec![thread_result("active", "a")])],
        )
        .stop(|_, _| false);
        let outcome = listen(script, false, "1", FAST, 0.5);
        assert!(outcome.result.is_ok());
        assert_eq!(outcome.seen.methods().last(), Some(&"thread/unsubscribe"));
        assert!(!outcome.joined);
    }
}
