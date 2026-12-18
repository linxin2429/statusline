use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use super::*;
use crate::testing::TempDir;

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

fn started_rate() -> TurnRate {
    let mut rate = TurnRate::new("a".into());
    rate.consume(&event(&task_started("one"))).unwrap();
    rate
}

fn feed(rate: &mut TurnRate, payload: String) {
    rate.consume(&event(&payload)).unwrap();
}

// 平均值按状态栏的文字比较。
fn label(rate: &TurnRate) -> String {
    match rate.average() {
        Average::Empty => String::new(),
        Average::Untimed => "计时不可用".into(),
        Average::Rate(rate) => format!("{rate:.1} tok/s avg"),
    }
}

#[test]
fn weighted_average() {
    let mut rate = started_rate();
    feed(&mut rate, message("first", Some(18), Some(2000), Some(3000)));
    feed(&mut rate, message("first", Some(18), Some(2000), Some(3000)));
    feed(&mut rate, message("other", Some(100), Some(3500), Some(5000)).replace(r#""thread_id":"a""#, r#""thread_id":"b""#));
    feed(&mut rate, message("tool", Some(100), Some(3500), Some(5000)).replace("AgentMessage", "CommandExecution"));
    feed(&mut rate, message("final", Some(42), Some(50000), Some(53000)));
    feed(&mut rate, r#"{"type":"task_complete","turn_id":"one"}"#.into());
    assert_eq!(label(&rate), "15.0 tok/s avg");
    feed(&mut rate, task_started("two"));
    feed(&mut rate, message("late", Some(20), Some(0), Some(1000)));
    assert_eq!(label(&rate), "");
}

#[test]
fn burst_messages_excluded() {
    let mut rate = started_rate();
    // 本机真实记录：6 个 token 在 1 ms 内整段到达。
    feed(&mut rate, message("burst", Some(6), Some(1000), Some(1001)));
    assert_eq!(label(&rate), "");
    feed(&mut rate, message("short", Some(29), Some(2000), Some(2004)));
    feed(&mut rate, message("final", Some(911), Some(3000), Some(21261)));
    assert_eq!(label(&rate), "49.9 tok/s avg");
    feed(&mut rate, message("edge", Some(10), Some(30000), Some(31000)));
    assert_eq!(label(&rate), "47.8 tok/s avg");
}

#[test]
fn incomplete_measurement() {
    let mut rate = started_rate();
    for (tokens, start, end) in [(Some(20), Some(0), Some(0)), (Some(0), Some(0), Some(2000))] {
        feed(&mut rate, message("ignored", tokens, start, end));
        assert_eq!(label(&rate), "");
    }
    for (tokens, start, end) in
        [(None, Some(0), Some(2500)), (Some(20), Some(0), None), (Some(20), None, Some(3000)), (Some(20), Some(3000), Some(2000))]
    {
        rate.messages.clear();
        feed(&mut rate, message("bad", tokens, start, end));
        assert_eq!(label(&rate), "计时不可用");
    }
    // 缺少 content_token_count 键与 null 相同。
    rate.messages.clear();
    feed(&mut rate, message("bad", None, Some(0), Some(2500)).replace(r#""content_token_count":null,"#, ""));
    assert_eq!(label(&rate), "计时不可用");
}

#[test]
fn events_before_turn_ignored() {
    let mut rate = TurnRate::new("a".into());
    feed(&mut rate, message("early", Some(30), Some(0), Some(2000)));
    assert_eq!(label(&rate), "");
    // turn_id 为 null 的轮次不计入。
    feed(&mut rate, r#"{"type":"task_started","turn_id":null}"#.into());
    feed(&mut rate, message("early", Some(30), Some(0), Some(2000)).replace(r#""turn_id":"one""#, r#""turn_id":null"#));
    assert_eq!(label(&rate), "");
    assert!(rate.consume(&event(r#"{"type":"task_started"}"#)).is_err());
}

pub(crate) struct Rollout {
    pub(crate) home: TempDir,
    pub(crate) path: PathBuf,
}

impl Rollout {
    pub(crate) fn new() -> Self {
        let home = TempDir::new("rollout");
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

const READY: AgentState = AgentState::Ready;
const WORKING: AgentState = AgentState::Working;

fn update(rate: &mut TurnRate, rollout: &Rollout, state: AgentState) {
    if let Err(error) = rate.update(&rollout.home, &state, 0.0) {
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
    update(&mut rate, &rollout, READY);
    assert_eq!(rate.turn.as_deref(), Some("one"));
    assert_eq!(label(&rate), "");
    // 写到一半的记录留到下次读取。
    let line = record(&message("m", Some(30), Some(100), Some(1600)));
    rollout.append(&line[..15]);
    let offset = rate.offset;
    update(&mut rate, &rollout, READY);
    assert_eq!((rate.offset, label(&rate).as_str()), (offset, ""));
    rollout.append(&line[15..]);
    let lookups = rate.lookups;
    update(&mut rate, &rollout, READY);
    update(&mut rate, &rollout, READY);
    assert_eq!(rate.lookups, lookups);
    assert_eq!(label(&rate), "20.0 tok/s avg");
    assert_eq!(rate.offset, fs::metadata(&rollout.path).unwrap().len());
}

#[test]
fn busy_reads_current_turn_only() {
    let rollout = Rollout::new();
    let mut rate = TurnRate::new("a".into());
    rollout.write(&[record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat());
    rollout.register(&[("one", Some(0))]);
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "20.0 tok/s avg");
    // 进入生成后新一轮还没写入：不显示上一轮的平均值
    update(&mut rate, &rollout, WORKING);
    assert_eq!(label(&rate), "");
    rollout.append(&record(&task_started("two")));
    update(&mut rate, &rollout, WORKING);
    assert_eq!((rate.turn.as_deref(), label(&rate).as_str()), (Some("two"), ""));
    // 生成中完成的消息立即计入；生成状态之间切换不丢弃本轮
    rollout.append(&record(&message("n", Some(10), Some(0), Some(2000)).replace(r#""turn_id":"one""#, r#""turn_id":"two""#)));
    update(&mut rate, &rollout, WORKING);
    assert_eq!(label(&rate), "5.0 tok/s avg");
    for state in [AgentState::Thinking, AgentState::Waiting, WORKING, READY] {
        update(&mut rate, &rollout, state);
        assert_eq!(label(&rate), "5.0 tok/s avg");
    }
    // 生成中启动：定位到最后一轮的开始，直接显示本轮
    let mut fresh = TurnRate::new("a".into());
    let first = [record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat();
    rollout.register(&[("one", Some(0)), ("two", Some(first.len() as i64))]);
    update(&mut fresh, &rollout, WORKING);
    assert_eq!((fresh.turn.as_deref(), label(&fresh).as_str()), (Some("two"), "5.0 tok/s avg"));
}

#[test]
fn rollout_rewrite_and_path_changes() {
    let mut rollout = Rollout::new();
    let mut rate = TurnRate::new("a".into());
    let data = |n| [record(&task_started("one")), record(&message("m", Some(n), Some(0), Some(1500)))].concat();
    rollout.write(&data(30));
    rollout.register(&[("one", Some(0))]);
    update(&mut rate, &rollout, READY);
    rollout.write(&data(60));
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "40.0 tok/s avg");
    fs::remove_file(&rollout.path).unwrap();
    rollout.path = rollout.home.join("moved.jsonl");
    rollout.write(&data(75));
    rollout.register(&[("one", Some(0))]);
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "50.0 tok/s avg");
    rollout.path = rollout.home.join("new.jsonl");
    rollout.write(&data(90));
    rollout.register(&[("one", Some(0))]);
    assert!(rate.update(&rollout.home, &READY, LOOKUP_PAUSE).is_ok());
    assert_eq!(label(&rate), "60.0 tok/s avg");
}

#[test]
fn truncated_rollout_reseeks() {
    let rollout = Rollout::new();
    let mut rate = TurnRate::new("a".into());
    rollout.write(&[record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat());
    rollout.register(&[("one", Some(0))]);
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "20.0 tok/s avg");
    rollout.write(&record(&task_started("two")));
    rollout.register(&[("two", Some(0))]);
    update(&mut rate, &rollout, READY);
    assert_eq!((rate.turn.as_deref(), label(&rate).as_str()), (Some("two"), ""));
}

#[test]
fn missing_records_pause_lookups() {
    let rollout = Rollout::new();
    let mut rate = TurnRate::new("a".into());
    for _ in 0..3 {
        update(&mut rate, &rollout, READY);
    }
    assert_eq!(rate.lookups, 1);
    // 状态变化时立即重新查询，生成中同样读取
    update(&mut rate, &rollout, WORKING);
    update(&mut rate, &rollout, WORKING);
    update(&mut rate, &rollout, READY);
    assert_eq!(rate.lookups, 3);
    rollout.write(b"");
    rollout.register(&[]);
    update(&mut rate, &rollout, WORKING);
    update(&mut rate, &rollout, READY);
    rollout.write(&record(&task_started("one")));
    for _ in 0..3 {
        update(&mut rate, &rollout, READY);
    }
    assert_eq!(rate.lookups, 6);
    // 暂停到期后重新查询。
    rate.paused_until = 0.0;
    update(&mut rate, &rollout, READY);
    assert_eq!(rate.lookups, 7);
}

#[test]
fn null_offset_pauses() {
    let rollout = Rollout::new();
    let mut rate = TurnRate::new("a".into());
    rollout.write(&record(&task_started("one")));
    rollout.register(&[("one", None)]);
    update(&mut rate, &rollout, READY);
    update(&mut rate, &rollout, READY);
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
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "20.0 tok/s avg");
    assert_eq!(rate.offset, bytes.len() as u64);
}

#[test]
fn unchanged_incomplete_first_record_waits_for_new_bytes() {
    let rollout = Rollout::new();
    rollout.register(&[("one", Some(0))]);
    let mut rate = TurnRate::new("a".into());
    let head = record(&task_started("one"));
    rollout.write(&head[..head.len() - 3]);
    for _ in 0..3 {
        update(&mut rate, &rollout, READY);
        assert_eq!(rate.offset, 0);
    }
    // 首条尚未写完，offset 仍为零，文件不变时也不重新查起点。
    assert_eq!(rate.lookups, 2);
    rollout.append(&head[head.len() - 3..]);
    rollout.append(&record(&message("m", Some(20), Some(0), Some(1000))));
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "20.0 tok/s avg");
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
        update(&mut rate_cut, &rollout, READY);
        assert_eq!((rate_cut.offset, label(&rate_cut).as_str()), (head.len() as u64 - 1, ""), "{cut}");
        rollout.append(&answer[cut..]);
        update(&mut rate_cut, &rollout, READY);
        assert_eq!(label(&rate_cut), "20.0 tok/s avg");
    }
    rollout.write(&[head.clone(), answer].concat());
    update(&mut rate, &rollout, READY);
    assert_eq!(label(&rate), "20.0 tok/s avg");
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
        let result = rate.update(&rollout.home, &READY, 0.0);
        assert!(matches!(result, Err(Error::Format(_))), "{}", String::from_utf8_lossy(case));
        // 出错的记录之前的内容已经读取，offset 停在出错记录之前。
        assert_eq!(rate.turn.as_deref(), Some("one"));
        assert_eq!(rate.offset, head.len() as u64 - 1);
    }
}

#[test]
fn missing_database_is_an_error() {
    let home = TempDir::new("nodb");
    let mut rate = TurnRate::new("a".into());
    assert!(matches!(rate.update(&home, &READY, 0.0), Err(Error::Sql(_))));
    // 暂停期间不再查询，沿用同一个错误。
    assert!(matches!(rate.update(&home, &READY, 1.0), Err(Error::Sql(_))));
    assert_eq!(rate.lookups, 1);
}

#[test]
fn errors_pause_retries() {
    let rollout = Rollout::new();
    let head = record(&task_started("one"));
    rollout.write(&[head.clone(), b"noise\n".to_vec()].concat());
    rollout.register(&[("one", Some(0))]);
    let mut rate = TurnRate::new("a".into());
    assert!(matches!(rate.update(&rollout.home, &READY, 0.0), Err(Error::Format(_))));
    // 暂停期间不重新读取文件：文件已删除，仍是原来的格式错误。
    fs::remove_file(&rollout.path).unwrap();
    assert!(matches!(rate.update(&rollout.home, &READY, ERROR_PAUSE - 1.0), Err(Error::Format(_))));
    // 暂停到期后重试。
    assert!(matches!(rate.update(&rollout.home, &READY, ERROR_PAUSE), Err(Error::Io(_))));
    // 状态变化时清除错误并立即重试。
    rollout.write(&[head, record(&message("m", Some(30), Some(0), Some(1500)))].concat());
    assert!(rate.update(&rollout.home, &WORKING, ERROR_PAUSE + 1.0).is_ok());
    assert!(rate.update(&rollout.home, &READY, ERROR_PAUSE + 1.0).is_ok());
    assert_eq!(label(&rate), "20.0 tok/s avg");
}
