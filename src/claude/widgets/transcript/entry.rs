// transcript 一行 JSON 中本组关心的字段，按 JS 语义解析：重复键以最后一个为准，其余字段用 IgnoredAny 跳过
// （不分配、容忍孤立代理项转义）。另有不依赖 serde 的 agentId 扫描器，用于在任意深度收集子代理 id。

use crate::claude::time;
use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// 一个 JSON 值的概要：标量原样保留，对象和数组只记为 Compound
#[derive(Clone, Debug, Default, PartialEq)]
enum Scalar {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Compound,
}

impl Scalar {
    /// JS 真值：与 `fmt::js_truthy` 同一规则，作用于概要值
    fn truthy(&self) -> bool {
        match self {
            Scalar::Null => false,
            Scalar::Bool(b) => *b,
            Scalar::Num(n) => *n != 0.0 && !n.is_nan(),
            Scalar::Str(s) => !s.is_empty(),
            Scalar::Compound => true,
        }
    }

    fn num(&self) -> Option<f64> {
        match self {
            Scalar::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn is_str(&self, s: &str) -> bool {
        matches!(self, Scalar::Str(v) if v == s)
    }
}

struct ScalarVisitor;

impl<'de> Visitor<'de> for ScalarVisitor {
    type Value = Scalar;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON 值")
    }
    fn visit_unit<E>(self) -> Result<Scalar, E> {
        Ok(Scalar::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Scalar, E> {
        Ok(Scalar::Bool(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Scalar, E> {
        Ok(Scalar::Num(v as f64))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Scalar, E> {
        Ok(Scalar::Num(v as f64))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Scalar, E> {
        Ok(Scalar::Num(v))
    }
    fn visit_str<E>(self, v: &str) -> Result<Scalar, E> {
        Ok(Scalar::Str(v.to_owned()))
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Scalar, A::Error> {
        skip_map(map)?;
        Ok(Scalar::Compound)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Scalar, A::Error> {
        skip_seq(seq)?;
        Ok(Scalar::Compound)
    }
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ScalarVisitor)
    }
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

/// 非对象值统一得到 `T::default()`（JS 中访问其字段都是 undefined）
macro_rules! non_object_default {
    ($t:ty) => {
        fn visit_unit<E>(self) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_bool<E>(self, _: bool) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_u64<E>(self, _: u64) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_i64<E>(self, _: i64) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_f64<E>(self, _: f64) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_str<E>(self, _: &str) -> Result<$t, E> {
            Ok(<$t>::default())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<$t, A::Error> {
            skip_seq(seq)?;
            Ok(<$t>::default())
        }
    };
}

/// 按名字匹配键，未知键为 None
struct KeyName<const N: usize>(&'static [&'static str; N]);

impl<'de, const N: usize> de::DeserializeSeed<'de> for KeyName<N> {
    type Value = Option<usize>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Option<usize>, D::Error> {
        d.deserialize_identifier(self)
    }
}

impl<'de, const N: usize> Visitor<'de> for KeyName<N> {
    type Value = Option<usize>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("键名")
    }
    fn visit_str<E>(self, v: &str) -> Result<Option<usize>, E> {
        Ok(self.0.iter().position(|k| *k == v))
    }
}

/// `new Date(value)` 的结果：Falsy 表示值为假（各处的 `if (timestamp)` 不成立），否则为毫秒值（None 即 Invalid Date）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Ts {
    #[default]
    Falsy,
    /// 字符串
    Str(Option<i64>),
    /// 数字、true、对象或数组
    Other(Option<i64>),
}

impl Ts {
    fn from_scalar(s: &Scalar) -> Ts {
        match s {
            Scalar::Null | Scalar::Bool(false) => Ts::Falsy,
            Scalar::Bool(true) => Ts::Other(Some(1)),
            Scalar::Num(n) if *n == 0.0 => Ts::Falsy,
            // TimeClip：超出 ±8.64e15 无效，否则向零取整
            Scalar::Num(n) => Ts::Other((n.abs() <= 8.64e15).then(|| n.trunc() as i64)),
            Scalar::Str(v) if v.is_empty() => Ts::Falsy,
            Scalar::Str(v) => Ts::Str(time::parse_iso(v)),
            Scalar::Compound => Ts::Other(None),
        }
    }

    /// 值为真时的日期（内层 None 表示 Invalid Date）
    pub fn date(self) -> Option<Option<i64>> {
        match self {
            Ts::Falsy => None,
            Ts::Str(d) | Ts::Other(d) => Some(d),
        }
    }

    /// 值为真且日期有效（`parseTimestamp`）
    pub fn valid(self) -> Option<i64> {
        self.date().flatten()
    }
}

/// `message.stop_reason` 的状态
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stop {
    #[default]
    Missing,
    Null,
    Truthy,
    Falsy,
}

/// `message.usage` 中的 token 字段，只有 JSON 数字才是 Some
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_creation: Option<f64>,
}

/// `message.usage` 的值
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UsageField {
    #[default]
    Falsy,
    /// 真值但不是对象：字段都是 undefined
    Truthy,
    Object(Usage),
}

impl UsageField {
    /// 真值时的字段（非对象时全为 None）
    pub fn get(&self) -> Option<Usage> {
        match self {
            UsageField::Falsy => None,
            UsageField::Truthy => Some(Usage::default()),
            UsageField::Object(u) => Some(u.clone()),
        }
    }
}

impl<'de> Deserialize<'de> for UsageField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UsageField;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("usage")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<UsageField, A::Error> {
                const KEYS: [&str; 4] = ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];
                let mut u = Usage::default();
                while let Some(k) = map.next_key_seed(KeyName(&KEYS))? {
                    let Some(k) = k else {
                        map.next_value::<IgnoredAny>()?;
                        continue;
                    };
                    let v = map.next_value::<Scalar>()?.num();
                    match k {
                        0 => u.input = v,
                        1 => u.output = v,
                        2 => u.cache_read = v,
                        _ => u.cache_creation = v,
                    }
                }
                Ok(UsageField::Object(u))
            }
            fn visit_unit<E>(self) -> Result<UsageField, E> {
                Ok(UsageField::Falsy)
            }
            fn visit_bool<E>(self, v: bool) -> Result<UsageField, E> {
                Ok(if v { UsageField::Truthy } else { UsageField::Falsy })
            }
            fn visit_u64<E>(self, v: u64) -> Result<UsageField, E> {
                Ok(if v != 0 { UsageField::Truthy } else { UsageField::Falsy })
            }
            fn visit_i64<E>(self, v: i64) -> Result<UsageField, E> {
                Ok(if v != 0 { UsageField::Truthy } else { UsageField::Falsy })
            }
            fn visit_f64<E>(self, v: f64) -> Result<UsageField, E> {
                Ok(if v != 0.0 { UsageField::Truthy } else { UsageField::Falsy })
            }
            fn visit_str<E>(self, v: &str) -> Result<UsageField, E> {
                Ok(if v.is_empty() { UsageField::Falsy } else { UsageField::Truthy })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<UsageField, A::Error> {
                skip_seq(seq)?;
                Ok(UsageField::Truthy)
            }
        }
        d.deserialize_any(V)
    }
}

/// `message` 为对象时的字段
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub usage: UsageField,
    pub stop: Stop,
}

/// `message` 字段：只有对象才是 Some
#[derive(Default)]
struct MessageField(Option<Message>);

impl<'de> Deserialize<'de> for MessageField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = MessageField;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("message")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<MessageField, A::Error> {
                const KEYS: [&str; 2] = ["usage", "stop_reason"];
                let mut m = Message::default();
                while let Some(k) = map.next_key_seed(KeyName(&KEYS))? {
                    match k {
                        Some(0) => m.usage = map.next_value()?,
                        Some(_) => {
                            m.stop = match map.next_value::<Scalar>()? {
                                Scalar::Null => Stop::Null,
                                s if s.truthy() => Stop::Truthy,
                                _ => Stop::Falsy,
                            }
                        }
                        None => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(MessageField(Some(m)))
            }
            non_object_default!(MessageField);
        }
        d.deserialize_any(V)
    }
}

/// `compactMetadata` 为对象时的字段
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompactMeta {
    /// `trigger` 为 "auto" / "manual" 时的值
    pub trigger: Option<&'static str>,
    pub pre_tokens: Option<f64>,
    pub post_tokens: Option<f64>,
}

#[derive(Default)]
struct CompactField(Option<CompactMeta>);

impl<'de> Deserialize<'de> for CompactField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CompactField;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("compactMetadata")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CompactField, A::Error> {
                const KEYS: [&str; 3] = ["trigger", "preTokens", "postTokens"];
                let mut m = CompactMeta::default();
                while let Some(k) = map.next_key_seed(KeyName(&KEYS))? {
                    match k {
                        Some(0) => {
                            let s = map.next_value::<Scalar>()?;
                            m.trigger = ["auto", "manual"].into_iter().find(|t| s.is_str(t));
                        }
                        Some(1) => m.pre_tokens = map.next_value::<Scalar>()?.num(),
                        Some(_) => m.post_tokens = map.next_value::<Scalar>()?.num(),
                        None => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(CompactField(Some(m)))
            }
            non_object_default!(CompactField);
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Other,
    User,
    Assistant,
    System,
}

/// transcript 的一行（非对象的合法 JSON 得到全默认值）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    /// `subtype === "compact_boundary"`
    pub compact_boundary: bool,
    /// `isSidechain === true`
    pub sidechain: bool,
    /// `isApiErrorMessage` 为真值
    pub api_error: bool,
    /// `isApiErrorMessage === true`
    pub api_error_true: bool,
    pub ts: Ts,
    pub message: Option<Message>,
    pub compact: Option<CompactMeta>,
}

impl Entry {
    /// `data.message.usage` 为真值时的 token 字段
    pub fn usage(&self) -> Option<Usage> {
        self.message.as_ref()?.usage.get()
    }
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Entry;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("transcript 记录")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entry, A::Error> {
                const KEYS: [&str; 7] = ["type", "subtype", "isSidechain", "isApiErrorMessage", "timestamp", "message", "compactMetadata"];
                let mut e = Entry::default();
                while let Some(k) = map.next_key_seed(KeyName(&KEYS))? {
                    match k {
                        Some(0) => {
                            e.kind = match map.next_value::<Scalar>()? {
                                Scalar::Str(s) if s == "user" => Kind::User,
                                Scalar::Str(s) if s == "assistant" => Kind::Assistant,
                                Scalar::Str(s) if s == "system" => Kind::System,
                                _ => Kind::Other,
                            }
                        }
                        Some(1) => e.compact_boundary = map.next_value::<Scalar>()?.is_str("compact_boundary"),
                        Some(2) => e.sidechain = map.next_value::<Scalar>()? == Scalar::Bool(true),
                        Some(3) => {
                            let s = map.next_value::<Scalar>()?;
                            e.api_error = s.truthy();
                            e.api_error_true = s == Scalar::Bool(true);
                        }
                        Some(4) => e.ts = Ts::from_scalar(&map.next_value::<Scalar>()?),
                        Some(5) => e.message = map.next_value::<MessageField>()?.0,
                        Some(_) => e.compact = map.next_value::<CompactField>()?.0,
                        None => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(e)
            }
            non_object_default!(Entry);
        }
        d.deserialize_any(V)
    }
}

/// 在一行 JSON 的字节流中收集键名为 `agentId`、值为非空白字符串的值（任意深度，含数组内）。
/// 只跟踪字符串边界与容器层级，不校验语法；调用方在整行 JSON 解析成功后才采用结果。
#[derive(Default)]
pub struct AgentScan {
    /// 容器栈，true 为对象
    stack: Vec<bool>,
    expect_key: bool,
    in_str: bool,
    escape: bool,
    role: Role,
    /// 当前键与 "agentId" 已匹配的字节数；None 表示不匹配
    key_match: Option<usize>,
    /// 刚读完 `"agentId"` 键，等待它的值
    pending: bool,
    /// 正在捕获的 agentId 值（转义前的原始字节）
    raw: Vec<u8>,
    pub found: Vec<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Role {
    #[default]
    Other,
    Key,
    AgentValue,
}

const AGENT_KEY: &[u8] = b"agentId";
/// agentId 值的长度上限，超出的值不采用（真实 id 只有十几个字符）
const AGENT_VALUE_LIMIT: usize = 4096;

impl AgentScan {
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if self.in_str && self.role == Role::Other && !self.escape {
                // 普通字符串直接跳到下一个引号或反斜杠
                match memchr::memchr2(b'"', b'\\', &bytes[i..]) {
                    Some(k) => i += k,
                    None => return,
                }
            }
            let b = bytes[i];
            i += 1;
            if self.in_str {
                self.string_byte(b);
                continue;
            }
            match b {
                b'"' => {
                    self.in_str = true;
                    self.role = if self.expect_key && self.stack.last() == Some(&true) {
                        self.key_match = Some(0);
                        Role::Key
                    } else if self.pending {
                        self.raw.clear();
                        Role::AgentValue
                    } else {
                        Role::Other
                    };
                    self.pending = false;
                }
                b'{' | b'[' => {
                    self.stack.push(b == b'{');
                    self.expect_key = b == b'{';
                    self.pending = false;
                }
                b'}' | b']' => {
                    self.stack.pop();
                    self.expect_key = false;
                }
                b',' => {
                    self.expect_key = self.stack.last() == Some(&true);
                    self.pending = false;
                }
                b':' => self.expect_key = false,
                b' ' | b'\t' | b'\n' | b'\r' => {}
                _ => self.pending = false,
            }
        }
    }

    fn string_byte(&mut self, b: u8) {
        if !self.escape && b == b'"' {
            self.in_str = false;
            match self.role {
                Role::Key => self.pending = self.key_match == Some(AGENT_KEY.len()),
                Role::AgentValue if self.raw.len() <= AGENT_VALUE_LIMIT => {
                    let mut quoted = Vec::with_capacity(self.raw.len() + 2);
                    quoted.push(b'"');
                    quoted.extend_from_slice(&self.raw);
                    quoted.push(b'"');
                    if let Ok(s) = serde_json::from_slice::<String>(&quoted)
                        && !s.trim().is_empty()
                    {
                        self.found.push(s);
                    }
                }
                _ => {}
            }
            return;
        }
        let was_escape = self.escape;
        self.escape = !was_escape && b == b'\\';
        match self.role {
            Role::Key => {
                self.key_match = match self.key_match {
                    Some(n) if !was_escape && b != b'\\' && AGENT_KEY.get(n) == Some(&b) => Some(n + 1),
                    _ => None,
                }
            }
            Role::AgentValue if self.raw.len() <= AGENT_VALUE_LIMIT => self.raw.push(b),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(s: &str) -> Entry {
        serde_json::from_str(s).unwrap()
    }

    fn agents(s: &str) -> Vec<String> {
        let mut scan = AgentScan::default();
        // 分段喂入，验证跨块状态
        for chunk in s.as_bytes().chunks(3) {
            scan.feed(chunk);
        }
        scan.found
    }

    #[test]
    fn parses_fields_with_js_semantics() {
        let e = entry(
            r#"{"type":"assistant","type":"user","isSidechain":true,"isApiErrorMessage":1,"timestamp":"2026-01-01T00:00:00Z","message":{"usage":{"input_tokens":5,"output_tokens":"x"},"stop_reason":null,"content":"\ud800"},"x":[1e300]}"#,
        );
        assert_eq!(e.kind, Kind::User);
        assert!(e.sidechain && e.api_error && !e.api_error_true);
        assert_eq!(e.ts, Ts::Str(Some(1_767_225_600_000)));
        let m = e.message.unwrap();
        assert_eq!(m.stop, Stop::Null);
        assert_eq!(m.usage, UsageField::Object(Usage { input: Some(5.0), ..Default::default() }));
        assert_eq!(entry("[1,2]"), Entry::default());
        assert_eq!(entry("null"), Entry::default());
        assert_eq!(entry(r#"{"message":"s"}"#).message, None);
        assert_eq!(entry(r#"{"message":{"usage":0}}"#).usage(), None);
        assert_eq!(entry(r#"{"message":{"usage":"u"}}"#).usage(), Some(Usage::default()));
        assert_eq!(entry(r#"{"message":{"stop_reason":""}}"#).message.unwrap().stop, Stop::Falsy);
        assert_eq!(entry(r#"{"timestamp":"bad"}"#).ts, Ts::Str(None));
        assert_eq!(entry(r#"{"timestamp":0}"#).ts, Ts::Falsy);
        assert_eq!(entry(r#"{"timestamp":1000.7}"#).ts, Ts::Other(Some(1000)));
        assert_eq!(entry(r#"{"timestamp":true}"#).ts.valid(), Some(1));
        assert_eq!(entry(r#"{"timestamp":{}}"#).ts.date(), Some(None));
        let c =
            entry(r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"AUTO","preTokens":5,"postTokens":"1"}}"#);
        assert!(c.compact_boundary && c.kind == Kind::System);
        assert_eq!(c.compact, Some(CompactMeta { trigger: None, pre_tokens: Some(5.0), post_tokens: None }));
        assert!(serde_json::from_str::<Entry>(r#"{"type":"user""#).is_err());
    }

    #[test]
    fn collects_agent_ids_at_any_depth() {
        assert_eq!(agents(r#"{"toolUseResult":{"status":"x","agentId":"aaa"}}"#), ["aaa"]);
        assert_eq!(agents(r#"{"data":{"nested":[{"agentId":"bbb"}]},"agentId":"   "}"#), ["bbb"]);
        // 值不是字符串时继续深入；字符串内容和数组元素里的 "agentId" 不是键
        assert_eq!(agents(r#"{"agentId":{"agentId":"c"},"t":"\"agentId\":\"z\"","a":["agentId","q"]}"#), ["c"]);
        assert_eq!(agents(r#"{"agentId":5,"k":{"agentIdX":"n","x\"agentId":"m"}}"#), Vec::<String>::new());
    }
}
