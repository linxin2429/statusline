// 本轮平均速率：从 SQLite 找到会话记录，流式读取 rollout 中最后一轮的消息计时。
mod rollout;
#[cfg(test)]
pub(super) mod tests;

use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use rusqlite::types::FromSql;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::AgentState;
use crate::progress::Progress;
use rollout::{Event, Kind, Record};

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

// 本轮已完成消息的平均速率。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Average {
    // 本轮还没有计入的消息。
    Empty,
    // 有消息缺少计时。
    Untimed,
    // tok/s
    Rate(f64),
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
    offset: u64,
    turn: Option<String>,
    // 按 item id 保持插入顺序。None 表示计时缺失。
    messages: Vec<(String, Option<(i64, i64)>)>,
    // 进入生成状态后已读到新一轮的 task_started。快照不带轮次 id，读到之前 messages 可能仍是上一轮的。
    current: bool,
    state: Option<AgentState>,
    paused_until: f64,
    // 最近一次读取的错误，暂停期间沿用。
    failure: Option<Error>,
    #[cfg(test)]
    lookups: usize,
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
            current: false,
            state: None,
            paused_until: 0.0,
            failure: None,
            #[cfg(test)]
            lookups: 0,
        }
    }

    // 测试用：处于 state 且不再读取 rollout，本轮已有一条计时为 (tokens, 毫秒) 的消息。
    #[cfg(test)]
    pub(super) fn held(thread: &str, state: AgentState, timing: (i64, i64)) -> Self {
        let mut rate = TurnRate::new(thread.to_owned());
        rate.turn = Some("one".into());
        rate.messages.push(("final".into(), Some(timing)));
        rate.current = true;
        rate.state = Some(state);
        rate.paused_until = f64::INFINITY;
        rate
    }

    fn lookup<T: FromSql>(&mut self, home: &Path, database: &str, query: &str) -> rusqlite::Result<Option<T>> {
        #[cfg(test)]
        {
            self.lookups += 1;
        }
        lookup(home, database, query, &self.thread)
    }

    fn consume(&mut self, event: &Event) -> Result<(), String> {
        if event.kind == Kind::TaskStarted {
            self.turn = event.turn_id.clone().ok_or("task_started 缺少 turn_id")?;
            self.messages.clear();
            self.current = true;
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

    pub(super) fn update(&mut self, home: &Path, state: &AgentState, now: f64) -> Result<(), &Error> {
        if self.state.as_ref() != Some(state) {
            if state.busy() && !self.state.as_ref().is_some_and(AgentState::busy) {
                self.current = false;
            }
            self.state = Some(state.clone());
            self.paused_until = 0.0;
            self.lookup_at = 0.0;
            self.failure = None;
        }
        // 生成中也增量读取，工具执行和推理期间显示本轮已完成消息的平均值
        if (*state == AgentState::Ready || state.busy()) && now >= self.paused_until {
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
            // 只对上次读取成功且文件未变的记录走捷径。变化时以重新打开的文件为准，
            // 包括 stat 与 open 之间路径被替换的情况。stat 失败交给 open 处理缺失和错误。
            if let Some(progress) = &self.progress
                && progress.offset == self.offset
                && std::fs::metadata(path).is_ok_and(|meta| progress.unchanged(path, &meta))
            {
                return Ok(());
            }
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
            // 空文件同样是一次有效读取。首次有内容时仍由历史库确定本轮起点。
            self.progress = Some(Progress::new(path, &file, &meta, size)?);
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

    // 生成中还没读到新一轮的开始时为 Empty，不显示上一轮的平均值。
    pub(super) fn average(&self) -> Average {
        let busy = self.state.as_ref().is_some_and(AgentState::busy);
        if self.messages.is_empty() || (busy && !self.current) {
            return Average::Empty;
        }
        let (mut tokens, mut duration) = (0i64, 0i64);
        for (_, timing) in &self.messages {
            let Some((t, d)) = timing else {
                return Average::Untimed;
            };
            tokens += t;
            duration += d;
        }
        Average::Rate((1000 * tokens) as f64 / duration as f64)
    }
}
