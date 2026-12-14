// rollout 的记录格式：只有 event_msg 的 task_started 与 item_completed 读取字段，其余值跳过，不分配大字符串。
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    TaskStarted,
    ItemCompleted,
    Other,
}

#[derive(Deserialize, Debug)]
pub(super) struct Item {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) id: Option<String>,
}

// event_msg 的 payload。只有 task_started 与 item_completed 读取字段，其余跳过。
#[derive(Debug)]
pub(super) struct Event {
    pub(super) kind: Kind,
    // 外层 None 表示没有该键，内层 None 表示 null。
    pub(super) turn_id: Option<Option<String>>,
    pub(super) thread_id: Option<String>,
    pub(super) item: Option<Item>,
    pub(super) tokens: Option<i64>,
    pub(super) start: Option<i64>,
    pub(super) end: Option<i64>,
}

// rollout 的一条记录。只有 event_msg 携带 Event。
pub(super) struct Record {
    pub(super) event: Option<Event>,
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum RecordKey {
    Type,
    Payload,
    #[serde(other)]
    Other,
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(RecordVisitor)
    }
}

struct RecordVisitor;

impl<'de> Visitor<'de> for RecordVisitor {
    type Value = Record;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("rollout 记录对象")
    }

    // Codex 按 timestamp、ordinal、type、payload 的顺序序列化，读到 payload 时已知类型。
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Record, A::Error> {
        let mut event_msg = None;
        let mut event = None;
        while let Some(key) = map.next_key::<RecordKey>()? {
            match key {
                RecordKey::Type => event_msg = Some(map.next_value::<String>()? == "event_msg"),
                RecordKey::Payload => match event_msg {
                    None => return Err(de::Error::custom("payload 出现在 type 之前")),
                    Some(true) => event = Some(map.next_value::<Event>()?),
                    Some(false) => {
                        map.next_value::<IgnoredAny>()?;
                    }
                },
                RecordKey::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Record { event })
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum EventKey {
    Type,
    TurnId,
    ThreadId,
    Item,
    ContentTokenCount,
    StartedAtMs,
    CompletedAtMs,
    #[serde(other)]
    Other,
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(EventVisitor)
    }
}

struct EventVisitor;

impl<'de> Visitor<'de> for EventVisitor {
    type Value = Event;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("event_msg payload 对象")
    }

    // payload 是按 type 标记的枚举，type 在首位。
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Event, A::Error> {
        let mut event = Event { kind: Kind::Other, turn_id: None, thread_id: None, item: None, tokens: None, start: None, end: None };
        match map.next_key::<EventKey>()? {
            None => return Ok(event),
            Some(EventKey::Type) => {}
            Some(_) => return Err(de::Error::custom("payload 的 type 不在首位")),
        }
        event.kind = match map.next_value::<String>()?.as_str() {
            "task_started" => Kind::TaskStarted,
            "item_completed" => Kind::ItemCompleted,
            _ => Kind::Other,
        };
        while let Some(key) = map.next_key::<EventKey>()? {
            match key {
                _ if event.kind == Kind::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
                EventKey::TurnId => event.turn_id = Some(map.next_value()?),
                EventKey::ThreadId => event.thread_id = map.next_value()?,
                EventKey::Item => event.item = Some(map.next_value()?),
                EventKey::ContentTokenCount => event.tokens = map.next_value()?,
                EventKey::StartedAtMs => event.start = map.next_value()?,
                EventKey::CompletedAtMs => event.end = map.next_value()?,
                EventKey::Type | EventKey::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(event)
    }
}
