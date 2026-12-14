// App Server 消息：先按原文（RawValue）取出字段，用到时再解析，不为整条消息建立 Value。
use std::borrow::Cow;
use std::fmt;
use std::io;

use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

// 连接中断的原因。日志只写错误类别，不写服务端数据。
#[derive(Debug)]
pub(super) enum Error {
    Io(io::Error),
    WebSocket(tungstenite::Error),
    // 等待 App Server 响应超时。
    Timeout,
    // App Server 停止读取，写入超过期限。
    WriteTimeout,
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
            Error::WriteTimeout => f.write_str("App Server 写入超时"),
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

// 保留字段是否出现：null 也算出现。
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
pub(super) struct Envelope<'a> {
    #[serde(default, borrow, deserialize_with = "present")]
    pub(super) id: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    pub(super) method: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    pub(super) params: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    pub(super) result: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    pub(super) error: Option<&'a RawValue>,
}

// 通知参数中用到的字段，先按原文保留，用到时再解析。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Params<'a> {
    #[serde(borrow)]
    pub(super) thread_id: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) status: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) turn_id: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) item_id: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) delta: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) item: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Typed<'a> {
    #[serde(rename = "type", borrow, default, deserialize_with = "present")]
    kind: Option<&'a RawValue>,
}

#[derive(Deserialize)]
pub(super) struct Item<'a> {
    #[serde(borrow, default, deserialize_with = "present")]
    pub(super) id: Option<&'a RawValue>,
    #[serde(rename = "type", borrow, default, deserialize_with = "present")]
    pub(super) kind: Option<&'a RawValue>,
}

#[derive(Deserialize)]
pub(super) struct ThreadResult<'a> {
    #[serde(borrow)]
    pub(super) thread: Option<ThreadInfo<'a>>,
}

#[derive(Deserialize)]
pub(super) struct ThreadInfo<'a> {
    #[serde(borrow, default, deserialize_with = "present")]
    pub(super) id: Option<&'a RawValue>,
    #[serde(borrow, default, deserialize_with = "present")]
    pub(super) status: Option<&'a RawValue>,
}

#[derive(Deserialize)]
pub(super) struct RpcError<'a> {
    #[serde(borrow)]
    pub(super) code: Option<&'a RawValue>,
}

pub(super) fn parse<'a, T: Deserialize<'a>>(raw: &'a RawValue, what: &'static str) -> Result<T, Error> {
    serde_json::from_str(raw.get()).map_err(|_| Error::Format(what))
}

// 字符串取原文，其他类型视为不等于任何字符串。
pub(super) fn text<'a>(raw: Option<&'a RawValue>) -> Option<Cow<'a, str>> {
    raw.and_then(|raw| serde_json::from_str::<Cow<'a, str>>(raw.get()).ok())
}

pub(super) fn required<'a>(raw: Option<&'a RawValue>, what: &'static str) -> Result<Cow<'a, str>, Error> {
    text(raw).ok_or(Error::Format(what))
}

// status.type 是否为 active。
pub(super) fn status_type(raw: Option<&RawValue>, what: &'static str) -> Result<bool, Error> {
    let typed: Typed = parse(raw.ok_or(Error::Format(what))?, what)?;
    Ok(text(Some(typed.kind.ok_or(Error::Format(what))?)).as_deref() == Some("active"))
}
