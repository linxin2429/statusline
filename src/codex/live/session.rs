// 观察端线程：连接共享 App Server，在一条连接上订阅会话、处理事件，到期、出错或需要换连接时关闭。
#[cfg(test)]
mod fake_daemon;
#[cfg(test)]
mod tests;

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
use super::protocol::{Envelope, Error, Item, Params, RpcError, ThreadInfo, ThreadResult, parse, required, status_type, text};
use crate::codex::now;
use crate::codex::py::display;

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

// 观察端发出的请求。
#[derive(Clone, Copy)]
enum Rpc {
    Initialize,
    Read,
    Resume,
    Unsubscribe,
}

impl Rpc {
    fn method(self) -> &'static str {
        match self {
            Rpc::Initialize => "initialize",
            Rpc::Read => "thread/read",
            Rpc::Resume => "thread/resume",
            Rpc::Unsubscribe => "thread/unsubscribe",
        }
    }
}

// 等待响应的请求。
struct Pending {
    id: u64,
    rpc: Rpc,
    until: f64,
}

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
            Outcome::Recycle { joined } if now() < shared.deadline.get() => working = joined,
            Outcome::Recycle { .. } => return shared.reset(),
            Outcome::Done => return,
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

// 一次连接的监听结束方式。
#[derive(Debug, PartialEq)]
enum End {
    // 租约到期，已退订。
    Expired,
    // 刚处理完一条大消息，需要换新连接继续观察。
    Recycle,
}

// 一条连接的结果。
#[derive(Debug, PartialEq)]
enum Outcome {
    // 需要换新连接继续观察，窗口保留。joined 为是否已订阅会话。
    Recycle { joined: bool },
    // 租约到期或出错，窗口已释放。
    Done,
}

// 一条连接上的完整会话：监听到租约到期、出错或需要换连接，然后关闭连接。
fn observe(shared: &Shared, ws: WebSocket<UnixStream>, working: bool, version: &Value) -> Outcome {
    let mut session = Session::new(shared, ws, working);
    let result = session.listen(version);
    session.close();
    match result {
        Ok(End::Recycle) => return Outcome::Recycle { joined: session.joined },
        Ok(End::Expired) => shared.reset(),
        Err(error) => shared.fail(&error),
    }
    Outcome::Done
}

struct Session<'s> {
    shared: &'s Shared,
    ws: WebSocket<UnixStream>,
    // 连接建立时会话已在运行：先只读确认，再决定是否订阅。
    working: bool,
    pending: Vec<Pending>,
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

    fn send(&mut self, rpc: Rpc, params: Value) -> Result<(), Error> {
        self.sequence += 1;
        self.pending.push(Pending { id: self.sequence, rpc, until: now() + self.shared.timing.rpc_timeout });
        let message = json!({"id": self.sequence, "method": rpc.method(), "params": params});
        sent(self.ws.send(Message::text(message.to_string())))
    }

    fn attach(&mut self) -> Result<(), Error> {
        self.resume_at = None;
        if !self.joined {
            self.joined = true;
            self.send(Rpc::Resume, json!({"threadId": self.shared.thread_id, "excludeTurns": true}))?;
        }
        Ok(())
    }

    fn leave(&mut self) -> Result<(), Error> {
        self.resume_at = None;
        if self.joined {
            self.reset();
            self.joined = false;
            self.send(Rpc::Unsubscribe, json!({"threadId": self.shared.thread_id}))?;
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
            Rpc::Initialize,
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
            let wait = self.pending.iter().map(|pending| pending.until).chain(self.resume_at).fold(deadline, f64::min);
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
        let index = self.pending.iter().position(|pending| pending.id == id).ok_or(Error::Format("未知响应 id"))?;
        let rpc = self.pending.remove(index).rpc;
        if let Some(error) = event.error {
            let error: RpcError = parse(error, "error")?;
            let code = error.code.ok_or(Error::Format("error.code"))?;
            let code = display(&serde_json::from_str(code.get()).map_err(|_| Error::Format("error.code"))?);
            match rpc {
                Rpc::Initialize => return Err(Error::Protocol(format!("initialize 失败，错误码 {code}"))),
                Rpc::Resume => {
                    self.shared.note(Some(format!("{} 失败，错误码 {code}", rpc.method())));
                    // 新会话的首轮可能还没有写出记录，会话仍在运行时稍后重试。
                    self.joined = false;
                    self.attempts += 1;
                    if self.active && self.attempts < RESUME_ATTEMPTS {
                        self.resume_at = Some(now() + self.shared.timing.resume_retry);
                    }
                }
                Rpc::Read | Rpc::Unsubscribe => self.shared.note(Some(format!("{} 失败，错误码 {code}", rpc.method()))),
            }
            return Ok(());
        }
        match rpc {
            Rpc::Initialize => {
                sent(self.ws.send(Message::text(r#"{"method":"initialized","params":{}}"#)))?;
                self.shared.error.store(false, Ordering::Relaxed);
                self.shared.note(None);
                // 中途打开或重连时先只读确认，不对空闲或已卸载的线程执行 resume。
                if self.working {
                    self.send(Rpc::Read, json!({"threadId": self.shared.thread_id, "includeTurns": false}))?;
                }
            }
            Rpc::Read => {
                let thread = self.thread(event.result)?;
                if status_type(thread.status, "thread.status.type")? {
                    self.active = true;
                    self.attach()?;
                }
            }
            Rpc::Resume => {
                let thread = self.thread(event.result)?;
                self.shared.note(None);
                if !status_type(thread.status, "thread.status.type")? {
                    self.active = false;
                    self.leave()?;
                }
            }
            Rpc::Unsubscribe => {}
        }
        Ok(())
    }

    // thread/read 与 thread/resume 结果中的会话，须是观察的会话。
    fn thread<'a>(&self, result: Option<&'a RawValue>) -> Result<ThreadInfo<'a>, Error> {
        let result: ThreadResult = parse(result.ok_or(Error::Format("响应缺少 result"))?, "result")?;
        let thread = result.thread.ok_or(Error::Format("result.thread"))?;
        if text(thread.id).as_deref() != Some(self.shared.thread_id.as_str()) {
            return Err(Error::Format("会话不匹配"));
        }
        Ok(thread)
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
