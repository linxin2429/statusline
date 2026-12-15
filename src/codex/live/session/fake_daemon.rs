// 测试用的假 App Server：按请求方法回放响应，发送每条事件后用 ping/pong 等客户端处理完，再记录窗口。
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use super::super::Shared;

type Stop = Box<dyn Fn(&[Value], &Instant) -> bool + Send>;

// 待发事件与按方法排队的响应。服务端请求的响应插到待发队列最前面。
pub(super) struct Script {
    inbox: VecDeque<Value>,
    replies: HashMap<&'static str, VecDeque<Value>>,
    stop: Stop,
}

impl Script {
    pub(super) fn new(inbox: Vec<Value>, replies: Vec<(&'static str, Vec<Value>)>) -> Self {
        let mut map: HashMap<_, VecDeque<Value>> = HashMap::from([("initialize", VecDeque::from([json!({"result": {}})]))]);
        for (method, values) in replies {
            map.insert(method, values.into());
        }
        Script { inbox: inbox.into(), replies: map, stop: Box::new(|_, _| true) }
    }

    // 待发事件发完后何时让租约到期。默认立即到期。
    pub(super) fn stop(mut self, stop: impl Fn(&[Value], &Instant) -> bool + Send + 'static) -> Self {
        self.stop = Box::new(stop);
        self
    }
}

#[derive(Default)]
pub(super) struct Seen {
    pub(super) sent: Vec<Value>,
    // 每条事件被客户端处理后的窗口文本。
    pub(super) windows: Vec<String>,
}

impl Seen {
    pub(super) fn methods(&self) -> Vec<&str> {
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

// 服务端线程，返回客户端发出的全部消息和每条事件后的窗口。
pub(super) fn daemon(shared: Arc<Shared>, stream: UnixStream, mut script: Script) -> Seen {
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
