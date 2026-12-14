// 本轮平均速率：从 SQLite 找到会话记录，流式读取 rollout 中最后一轮的消息计时。
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use crate::progress::Progress;
use rusqlite::types::FromSql;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};

// 会话还没有记录时暂停查询 SQLite 的时长。状态变化时立即重新查询。
const LOOKUP_PAUSE: f64 = 10.0;
// 读取出错后暂停重试的时长，期间沿用这次的错误，不重复解析同一条坏记录。状态变化时立即重试。
pub(super) const ERROR_PAUSE: f64 = 10.0;
// 与实时速率的最短样本相同。
const MIN_MESSAGE_MS: i64 = (super::live::MIN_SAMPLE * 1000.0) as i64;
const READ_BUFFER: usize = 8 * 1024;

pub(super) enum Error {
    Io(io::Error),
    Sql(rusqlite::Error),
    Format(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "IO {error}"),
            Error::Sql(error) => write!(f, "SQLite {error}"),
            Error::Format(error) => write!(f, "记录格式错误 {error}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Error::Sql(error)
    }
}

// 只读打开，查询完即关闭。
fn lookup<T: FromSql>(home: &Path, database: &str, query: &str, thread: &str) -> rusqlite::Result<Option<T>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(home.join(database), flags)?;
    db.busy_timeout(Duration::from_millis(300))?;
    let row = db.query_row(query, [thread], |row| row.get(0)).optional()?;
    db.close().map_err(|(_, error)| error)?;
    Ok(row)
}

pub(super) struct TurnRate {
    thread: String,
    path: Option<String>,
    lookup_at: f64,
    progress: Option<Progress>,
    pub(super) offset: u64,
    pub(super) turn: Option<String>,
    // 按 item id 保持插入顺序。None 表示计时缺失。
    pub(super) messages: Vec<(String, Option<(i64, i64)>)>,
    pub(super) state: Option<String>,
    pub(super) paused_until: f64,
    // 最近一次读取的错误，暂停期间沿用。
    failure: Option<Error>,
    #[cfg(test)]
    pub(super) lookups: usize,
}

impl TurnRate {
    pub(super) fn new(thread: String) -> Self {
        TurnRate {
            thread,
            path: None,
            lookup_at: 0.0,
            progress: None,
            offset: 0,
            turn: None,
            messages: Vec::new(),
            state: None,
            paused_until: 0.0,
            failure: None,
            #[cfg(test)]
            lookups: 0,
        }
    }

    fn lookup<T: FromSql>(&mut self, home: &Path, database: &str, query: &str) -> rusqlite::Result<Option<T>> {
        #[cfg(test)]
        {
            self.lookups += 1;
        }
        lookup(home, database, query, &self.thread)
    }

    pub(super) fn consume(&mut self, event: &Event) -> Result<(), String> {
        if event.kind == Kind::TaskStarted {
            self.turn = event.turn_id.clone().ok_or("task_started 缺少 turn_id")?;
            self.messages.clear();
        }
        let Some(turn) = self.turn.as_deref().filter(|turn| !turn.is_empty()) else {
            return Ok(());
        };
        if event.turn_id.as_ref().and_then(Option::as_deref) != Some(turn) {
            return Ok(());
        }
        if event.kind != Kind::ItemCompleted || event.thread_id.as_deref() != Some(self.thread.as_str()) {
            return Ok(());
        }
        let item = event.item.as_ref().ok_or("item_completed 缺少 item")?;
        if item.kind.as_deref() != Some("AgentMessage") {
            return Ok(());
        }
        let id = || item.id.clone().ok_or("AgentMessage 缺少 id");
        let (tokens, start, end) = (event.tokens, event.start, event.end);
        let timing = match (tokens, start, end) {
            (Some(tokens), Some(start), Some(end)) if tokens != 0 && end >= start => {
                // 不足 1 秒的消息多为整段一次到达，时长不能反映生成速度，不计入平均值。
                if end - start < MIN_MESSAGE_MS {
                    return Ok(());
                }
                Some((tokens, end - start))
            }
            _ if tokens == Some(0) => return Ok(()),
            _ => None,
        };
        let id = id()?;
        match self.messages.iter_mut().find(|(key, _)| *key == id) {
            Some((_, value)) => *value = timing,
            None => self.messages.push((id, timing)),
        }
        Ok(())
    }

    pub(super) fn update(&mut self, home: &Path, state: &str, now: f64) -> Result<(), &Error> {
        if self.state.as_deref() != Some(state) {
            self.state = Some(state.to_owned());
            self.paused_until = 0.0;
            self.lookup_at = 0.0;
            self.failure = None;
        }
        if state == "ready" && now >= self.paused_until {
            self.failure = self.refresh(home, now).err();
            if self.failure.is_some() {
                self.paused_until = now + ERROR_PAUSE;
                self.lookup_at = 0.0;
            }
        }
        self.failure.as_ref().map_or(Ok(()), Err)
    }

    fn reset_scan(&mut self) {
        self.progress = None;
        self.offset = 0;
        self.turn = None;
        self.messages.clear();
    }

    fn refresh(&mut self, home: &Path, now: f64) -> Result<(), Error> {
        // 旧文件仍存在时也定期复查。旧文件消失时立即向 SQLite 核实一次。
        let mut lookup = self.path.is_none() || now >= self.lookup_at;
        let (path, mut file) = loop {
            if lookup {
                let path = self.lookup::<String>(home, "state_5.sqlite", "SELECT rollout_path FROM threads WHERE id=?")?;
                if self.path != path {
                    self.reset_scan();
                    self.path = path;
                }
                self.lookup_at = now + LOOKUP_PAUSE;
            }
            let Some(path) = &self.path else {
                self.paused_until = self.lookup_at;
                return Ok(());
            };
            match File::open(path) {
                Ok(file) => break (path.clone(), file),
                Err(e) if !lookup && e.kind() == io::ErrorKind::NotFound => lookup = true,
                Err(e) => return Err(e.into()),
            }
        };
        let meta = file.metadata()?;
        let size = meta.len();
        if !self.progress.as_ref().is_some_and(|p| p.offset == self.offset && p.matches(&path, &file, &meta)) {
            self.reset_scan();
        }
        if self.offset == size {
            return Ok(());
        }
        // 恢复长会话时直接定位到最后一轮。后续只读取新写入的完整记录。
        if self.offset == 0 {
            let query = "SELECT rollout_byte_offset FROM thread_turns WHERE thread_id=? \
                         ORDER BY rollout_ordinal DESC LIMIT 1";
            let Some(Some(offset)) = self.lookup::<Option<i64>>(home, "thread_history_1.sqlite", query)? else {
                self.paused_until = now + LOOKUP_PAUSE;
                return Ok(());
            };
            self.offset = u64::try_from(offset).map_err(|_| Error::Format(format!("rollout 偏移为负数 {offset}")))?;
            if self.offset > size {
                return Err(Error::Format(format!("rollout 偏移 {offset} 超过文件长度 {size}")));
            }
        }
        file.seek(SeekFrom::Start(self.offset))?;
        self.read((&file).take(size - self.offset), size)?;
        self.progress = Some(Progress::new(path, &file, &meta, self.offset)?);
        Ok(())
    }

    // 逐条反序列化到 stat 得到的大小为止，不整行读入。末尾不完整的记录留到下次读取。
    fn read(&mut self, input: impl Read, size: u64) -> Result<(), Error> {
        let start = self.offset;
        let reader = BufReader::with_capacity(READ_BUFFER, input);
        let mut records = serde_json::Deserializer::from_reader(reader).into_iter::<Record>();
        loop {
            match records.next() {
                None => {
                    // 剩余内容只有空白。
                    self.offset = size;
                    return Ok(());
                }
                Some(Ok(record)) => {
                    if let Some(event) = &record.event {
                        self.consume(event).map_err(Error::Format)?;
                    }
                    self.offset = start + records.byte_offset() as u64;
                }
                Some(Err(error)) if error.is_eof() => return Ok(()),
                Some(Err(error)) if error.is_io() => return Err(Error::Io(error.into())),
                Some(Err(error)) => return Err(Error::Format(error.to_string())),
            }
        }
    }

    pub(super) fn label(&self, state: &str) -> String {
        match state {
            "thinking" => return "Thinking".into(),
            "waiting" => return "Waiting".into(),
            "working" => return "Working".into(),
            _ => {}
        }
        if self.messages.is_empty() {
            return String::new();
        }
        let (mut tokens, mut duration) = (0i64, 0i64);
        for (_, timing) in &self.messages {
            let Some((t, d)) = timing else {
                return "计时不可用".into();
            };
            tokens += t;
            duration += d;
        }
        format!("{:.1} tok/s avg", (1000 * tokens) as f64 / duration as f64)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    TaskStarted,
    ItemCompleted,
    Other,
}

#[derive(Deserialize, Debug)]
pub(super) struct Item {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
}

// event_msg 的 payload。只有 task_started 与 item_completed 读取字段，其余跳过。
#[derive(Debug)]
pub(super) struct Event {
    kind: Kind,
    // 外层 None 表示没有该键，内层 None 表示 null。
    turn_id: Option<Option<String>>,
    thread_id: Option<String>,
    item: Option<Item>,
    tokens: Option<i64>,
    start: Option<i64>,
    end: Option<i64>,
}

// rollout 的一条记录。只有 event_msg 携带 Event。
struct Record {
    event: Option<Event>,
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

#[cfg(test)]
pub(super) mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;

    use super::*;
    use crate::codex::tests::{TempDir, temp_dir};

    fn opt(value: Option<i64>) -> String {
        value.map_or("null".into(), |v| v.to_string())
    }

    pub(crate) fn message(key: &str, tokens: Option<i64>, start: Option<i64>, end: Option<i64>) -> String {
        format!(
            r#"{{"type":"item_completed","thread_id":"a","turn_id":"one","item":{{"type":"AgentMessage","id":"{key}","content":[{{"type":"Text","text":"hi"}}]}},"content_token_count":{},"started_at_ms":{},"completed_at_ms":{}}}"#,
            opt(tokens),
            opt(start),
            opt(end)
        )
    }

    pub(crate) fn task_started(turn: &str) -> String {
        format!(r#"{{"type":"task_started","turn_id":"{turn}","model_context_window":1}}"#)
    }

    pub(crate) fn record(payload: &str) -> Vec<u8> {
        format!("{{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{payload}}}\n").into_bytes()
    }

    fn event(payload: &str) -> Event {
        serde_json::from_str(payload).unwrap()
    }

    pub(crate) fn started_rate() -> TurnRate {
        let mut rate = TurnRate::new("a".into());
        rate.consume(&event(&task_started("one"))).unwrap();
        rate
    }

    fn feed(rate: &mut TurnRate, payload: String) {
        rate.consume(&event(&payload)).unwrap();
    }

    #[test]
    fn weighted_average() {
        let mut rate = started_rate();
        feed(&mut rate, message("first", Some(18), Some(2000), Some(3000)));
        assert_eq!(rate.label("working"), "Working");
        feed(&mut rate, message("first", Some(18), Some(2000), Some(3000)));
        feed(&mut rate, message("other", Some(100), Some(3500), Some(5000)).replace(r#""thread_id":"a""#, r#""thread_id":"b""#));
        feed(&mut rate, message("tool", Some(100), Some(3500), Some(5000)).replace("AgentMessage", "CommandExecution"));
        feed(&mut rate, message("final", Some(42), Some(50000), Some(53000)));
        feed(&mut rate, r#"{"type":"task_complete","turn_id":"one"}"#.into());
        assert_eq!(rate.label("ready"), "15.0 tok/s avg");
        assert_eq!(rate.label("waiting"), "Waiting");
        assert_eq!(rate.label("thinking"), "Thinking");
        feed(&mut rate, task_started("two"));
        feed(&mut rate, message("late", Some(20), Some(0), Some(1000)));
        assert_eq!(rate.label("ready"), "");
    }

    #[test]
    fn burst_messages_excluded() {
        let mut rate = started_rate();
        // 本机真实记录：6 个 token 在 1 ms 内整段到达。
        feed(&mut rate, message("burst", Some(6), Some(1000), Some(1001)));
        assert_eq!(rate.label("ready"), "");
        feed(&mut rate, message("short", Some(29), Some(2000), Some(2004)));
        feed(&mut rate, message("final", Some(911), Some(3000), Some(21261)));
        assert_eq!(rate.label("ready"), "49.9 tok/s avg");
        feed(&mut rate, message("edge", Some(10), Some(30000), Some(31000)));
        assert_eq!(rate.label("ready"), "47.8 tok/s avg");
    }

    #[test]
    fn incomplete_measurement() {
        let mut rate = started_rate();
        for (tokens, start, end) in [(Some(20), Some(0), Some(0)), (Some(0), Some(0), Some(2000))] {
            feed(&mut rate, message("ignored", tokens, start, end));
            assert_eq!(rate.label("ready"), "");
        }
        for (tokens, start, end) in
            [(None, Some(0), Some(2500)), (Some(20), Some(0), None), (Some(20), None, Some(3000)), (Some(20), Some(3000), Some(2000))]
        {
            rate.messages.clear();
            feed(&mut rate, message("bad", tokens, start, end));
            assert_eq!(rate.label("ready"), "计时不可用");
        }
        // 缺少 content_token_count 键与 null 相同。
        rate.messages.clear();
        feed(&mut rate, message("bad", None, Some(0), Some(2500)).replace(r#""content_token_count":null,"#, ""));
        assert_eq!(rate.label("ready"), "计时不可用");
    }

    #[test]
    fn events_before_turn_ignored() {
        let mut rate = TurnRate::new("a".into());
        feed(&mut rate, message("early", Some(30), Some(0), Some(2000)));
        assert_eq!(rate.label("ready"), "");
        // turn_id 为 null 的轮次不计入。
        feed(&mut rate, r#"{"type":"task_started","turn_id":null}"#.into());
        feed(&mut rate, message("early", Some(30), Some(0), Some(2000)).replace(r#""turn_id":"one""#, r#""turn_id":null"#));
        assert_eq!(rate.label("ready"), "");
        assert!(rate.consume(&event(r#"{"type":"task_started"}"#)).is_err());
    }

    pub(crate) struct Rollout {
        pub(crate) home: TempDir,
        pub(crate) path: PathBuf,
    }

    impl Rollout {
        pub(crate) fn new() -> Self {
            let home = temp_dir("rollout");
            let path = home.join("rollout.jsonl");
            Connection::open(home.join("state_5.sqlite"))
                .unwrap()
                .execute("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)", [])
                .unwrap();
            Connection::open(home.join("thread_history_1.sqlite"))
                .unwrap()
                .execute(
                    "CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, \
                     rollout_byte_offset INTEGER)",
                    [],
                )
                .unwrap();
            Rollout { home, path }
        }

        pub(crate) fn register(&self, turns: &[(&str, Option<i64>)]) {
            let db = Connection::open(self.home.join("state_5.sqlite")).unwrap();
            db.execute("INSERT OR REPLACE INTO threads VALUES ('a', ?)", [self.path.to_str().unwrap()]).unwrap();
            let db = Connection::open(self.home.join("thread_history_1.sqlite")).unwrap();
            db.execute("DELETE FROM thread_turns", []).unwrap();
            for (ordinal, (turn, offset)) in turns.iter().enumerate() {
                db.execute("INSERT INTO thread_turns VALUES ('a', ?, ?, ?)", rusqlite::params![turn, ordinal as i64, offset]).unwrap();
            }
        }

        fn write(&self, bytes: &[u8]) {
            fs::write(&self.path, bytes).unwrap();
        }

        fn append(&self, bytes: &[u8]) {
            OpenOptions::new().append(true).open(&self.path).unwrap().write_all(bytes).unwrap();
        }
    }

    fn update(rate: &mut TurnRate, rollout: &Rollout, state: &str) {
        if let Err(error) = rate.update(&rollout.home, state, 0.0) {
            panic!("{error}");
        }
    }

    #[test]
    fn seek_to_last_turn_and_follow() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        let mut first = record(&task_started("zero"));
        first.extend(record(&message("old", Some(99), Some(0), Some(1000)).replace(r#""turn_id":"one""#, r#""turn_id":"zero""#)));
        let mut latest = br#"{"timestamp":"t","type":"response_item","payload":{"type":"message","content":[]}}"#.to_vec();
        latest.extend(b"\n");
        latest.extend(record(&task_started("one")));
        rollout.write(&[first.clone(), latest].concat());
        rollout.register(&[("zero", Some(0)), ("one", Some(first.len() as i64))]);
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.turn.as_deref(), Some("one"));
        assert_eq!(rate.label("ready"), "");
        // 写到一半的记录留到下次读取。
        let line = record(&message("m", Some(30), Some(100), Some(1600)));
        rollout.append(&line[..15]);
        let offset = rate.offset;
        update(&mut rate, &rollout, "ready");
        assert_eq!((rate.offset, rate.label("ready").as_str()), (offset, ""));
        rollout.append(&line[15..]);
        let lookups = rate.lookups;
        update(&mut rate, &rollout, "ready");
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.lookups, lookups);
        assert_eq!(rate.label("ready"), "20.0 tok/s avg");
        assert_eq!(rate.offset, fs::metadata(&rollout.path).unwrap().len());
    }

    #[test]
    fn rollout_rewrite_and_path_changes() {
        let mut rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        let data = |n| [record(&task_started("one")), record(&message("m", Some(n), Some(0), Some(1500)))].concat();
        rollout.write(&data(30));
        rollout.register(&[("one", Some(0))]);
        update(&mut rate, &rollout, "ready");
        rollout.write(&data(60));
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.label("ready"), "40.0 tok/s avg");
        fs::remove_file(&rollout.path).unwrap();
        rollout.path = rollout.home.join("moved.jsonl");
        rollout.write(&data(75));
        rollout.register(&[("one", Some(0))]);
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.label("ready"), "50.0 tok/s avg");
        rollout.path = rollout.home.join("new.jsonl");
        rollout.write(&data(90));
        rollout.register(&[("one", Some(0))]);
        assert!(rate.update(&rollout.home, "ready", LOOKUP_PAUSE).is_ok());
        assert_eq!(rate.label("ready"), "60.0 tok/s avg");
    }

    #[test]
    fn truncated_rollout_reseeks() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        rollout.write(&[record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat());
        rollout.register(&[("one", Some(0))]);
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.label("ready"), "20.0 tok/s avg");
        rollout.write(&record(&task_started("two")));
        rollout.register(&[("two", Some(0))]);
        update(&mut rate, &rollout, "ready");
        assert_eq!((rate.turn.as_deref(), rate.label("ready").as_str()), (Some("two"), ""));
    }

    #[test]
    fn missing_records_pause_lookups() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        for _ in 0..3 {
            update(&mut rate, &rollout, "ready");
        }
        assert_eq!(rate.lookups, 1);
        update(&mut rate, &rollout, "working");
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.lookups, 2);
        rollout.write(b"");
        rollout.register(&[]);
        update(&mut rate, &rollout, "working");
        update(&mut rate, &rollout, "ready");
        rollout.write(&record(&task_started("one")));
        for _ in 0..3 {
            update(&mut rate, &rollout, "ready");
        }
        assert_eq!(rate.lookups, 4);
        // 暂停到期后重新查询。
        rate.paused_until = 0.0;
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.lookups, 5);
    }

    #[test]
    fn null_offset_pauses() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        rollout.write(&record(&task_started("one")));
        rollout.register(&[("one", None)]);
        update(&mut rate, &rollout, "ready");
        update(&mut rate, &rollout, "ready");
        assert_eq!((rate.lookups, rate.offset), (2, 0));
    }

    #[test]
    fn large_records_are_skipped_without_parsing_text() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        let big = "x".repeat(4 << 20);
        let escaped = "\\n\\u00e9\\\"".repeat(1 << 18);
        let tool = format!(r#"{{"timestamp":"t","type":"response_item","payload":{{"type":"function_call_output","output":"{big}"}}}}"#);
        let reasoning = record(&format!(r#"{{"type":"agent_reasoning","text":"{escaped}","turn_id":"one"}}"#));
        let answer = message("m", Some(30), Some(0), Some(1500)).replace(r#""text":"hi""#, &format!(r#""text":"{big}""#));
        let bytes = [record(&task_started("one")), tool.into_bytes(), b"\n".to_vec(), reasoning, record(&answer)].concat();
        rollout.write(&bytes);
        rollout.register(&[("one", Some(0))]);
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.label("ready"), "20.0 tok/s avg");
        assert_eq!(rate.offset, bytes.len() as u64);
    }

    #[test]
    fn half_written_large_record_waits() {
        let rollout = Rollout::new();
        let mut rate = TurnRate::new("a".into());
        let head = record(&task_started("one"));
        let answer =
            record(&message("m", Some(30), Some(0), Some(1500)).replace(r#""text":"hi""#, &format!(r#""text":"{}""#, "y".repeat(1 << 20))));
        // 在大字符串中间、转义之前和数字中间截断。
        for cut in [answer.len() / 2, 70, answer.len() - 3, answer.len() - 2] {
            rollout.write(&[head.clone(), answer[..cut].to_vec()].concat());
            rollout.register(&[("one", Some(0))]);
            let mut rate_cut = TurnRate::new("a".into());
            update(&mut rate_cut, &rollout, "ready");
            assert_eq!((rate_cut.offset, rate_cut.label("ready").as_str()), (head.len() as u64 - 1, ""), "{cut}");
            rollout.append(&answer[cut..]);
            update(&mut rate_cut, &rollout, "ready");
            assert_eq!(rate_cut.label("ready"), "20.0 tok/s avg");
        }
        rollout.write(&[head.clone(), answer].concat());
        update(&mut rate, &rollout, "ready");
        assert_eq!(rate.label("ready"), "20.0 tok/s avg");
    }

    #[test]
    fn malformed_records_are_errors() {
        let cases: [&[u8]; 5] = [
            b"noise\n",
            br#"{"payload":{"type":"task_started","turn_id":"x"},"type":"event_msg"}"#,
            br#"{"type":"event_msg","payload":{"turn_id":"x","type":"task_started"}}"#,
            br#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":5}}"#,
            b"[1]\n",
        ];
        for case in cases {
            let rollout = Rollout::new();
            let head = record(&task_started("one"));
            rollout.write(&[head.clone(), case.to_vec(), b"\n".to_vec()].concat());
            rollout.register(&[("one", Some(0))]);
            let mut rate = TurnRate::new("a".into());
            let result = rate.update(&rollout.home, "ready", 0.0);
            assert!(matches!(result, Err(Error::Format(_))), "{}", String::from_utf8_lossy(case));
            // 出错的记录之前的内容已经读取，offset 停在出错记录之前。
            assert_eq!(rate.turn.as_deref(), Some("one"));
            assert_eq!(rate.offset, head.len() as u64 - 1);
        }
    }

    #[test]
    fn missing_database_is_an_error() {
        let home = temp_dir("nodb");
        let mut rate = TurnRate::new("a".into());
        assert!(matches!(rate.update(&home, "ready", 0.0), Err(Error::Sql(_))));
        // 暂停期间不再查询，沿用同一个错误。
        assert!(matches!(rate.update(&home, "ready", 1.0), Err(Error::Sql(_))));
        assert_eq!(rate.lookups, 1);
    }

    #[test]
    fn errors_pause_retries() {
        let rollout = Rollout::new();
        let head = record(&task_started("one"));
        rollout.write(&[head.clone(), b"noise\n".to_vec()].concat());
        rollout.register(&[("one", Some(0))]);
        let mut rate = TurnRate::new("a".into());
        assert!(matches!(rate.update(&rollout.home, "ready", 0.0), Err(Error::Format(_))));
        // 暂停期间不重新读取文件：文件已删除，仍是原来的格式错误。
        fs::remove_file(&rollout.path).unwrap();
        assert!(matches!(rate.update(&rollout.home, "ready", ERROR_PAUSE - 1.0), Err(Error::Format(_))));
        // 暂停到期后重试。
        assert!(matches!(rate.update(&rollout.home, "ready", ERROR_PAUSE), Err(Error::Io(_))));
        // 状态变化时清除错误并立即重试。
        rollout.write(&[head, record(&message("m", Some(30), Some(0), Some(1500)))].concat());
        assert!(rate.update(&rollout.home, "working", ERROR_PAUSE + 1.0).is_ok());
        assert!(rate.update(&rollout.home, "ready", ERROR_PAUSE + 1.0).is_ok());
        assert_eq!(rate.label("ready"), "20.0 tok/s avg");
    }
}
