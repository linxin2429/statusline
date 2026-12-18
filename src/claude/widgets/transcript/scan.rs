// transcript 统计的增量计算。transcript 只追加，每个文件的聚合状态连同已处理到的偏移保存在
// <cache_root>/<dir>/<路径哈希>.json（`cache::Incremental`），下次只解析新增的完整行。文件被替换、截短或改写
// （inode、大小、偏移前 64 字节的指纹对不上）时从头扫描。末尾没有换行的行只计入本次结果，不写入缓存。

use super::entry::{Entry, Kind, Stop};
use super::jsonl;
use super::{CompactionStats, SpeedMetrics, SpeedMetricsCollection, TailState, TokenMetrics, cache_activity};
use crate::claude::cache::Incremental;
use crate::claude::paths;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::Path;

/// 缓存格式版本，结构变化时递增
const VERSION: u32 = 3;
/// 速度窗口上限（毫秒）：早于最新时间戳这么久的请求不会落进任何窗口
const MAX_WINDOW_MS: i64 = 120_000;
/// Invalid Date 在缓存中的编码（有效日期的范围是 ±8.64e15）
const INVALID_DATE: i64 = i64::MIN;

/// 一类文件的聚合状态
pub trait Sink: Default + Clone + Serialize + DeserializeOwned {
    /// 缓存子目录
    const DIR: &'static str;
    /// 是否收集 agentId
    const AGENTS: bool;
    fn start(_fields: jsonl::Fields) -> Self {
        Self::default()
    }
    fn feed(&mut self, line: jsonl::Line);
    /// 写缓存前丢弃不再需要的数据
    fn compact(&mut self) {}
}

/// 增量扫描 path，缓存放在 cache_root 下。文件不存在、不是普通文件或读取出错时为 None
/// （原版捕获异常后按无数据处理）。文件按原路径交给操作系统解析（`..` 跟在符号链接后时与字面规范化结果不同）；
/// 字面规范化的路径只用作缓存键，缓存另外校验 inode 与内容指纹
pub fn scan<S: Sink>(path: &Path, cache_root: &Path) -> Option<S> {
    scan_with(path, cache_root, jsonl::Fields { entries: true, agents: S::AGENTS, ..Default::default() }).ok().flatten()
}

/// 标题组件需要区分文件尚未创建和其他读取失败。
pub fn scan_with<S: Sink>(path: &Path, cache_root: &Path, fields: jsonl::Fields) -> io::Result<Option<S>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(format!("{} 不是普通文件", path.display())));
    }
    let abs = paths::absolute(path)?;
    // 高位区分参与扫描的字段，启用新组件时不能沿用缺少该字段的前缀。
    let version = VERSION
        | (u32::from(fields.title) << 16)
        | (u32::from(fields.effort) << 17)
        | (u32::from(!fields.entries) << 18)
        | (u32::from(fields.agents != S::AGENTS) << 19);
    let inc = Incremental::new(cache_root, S::DIR, &abs, &file, &meta, version);
    let (start, mut state) = inc.resume::<S>().unwrap_or_else(|| (0, S::start(fields)));
    if start == meta.len() {
        return Ok(Some(state));
    }
    let mut committed = start;
    // 末尾不完整的行计入前的状态，即写入缓存的状态
    let mut before_partial: Option<S> = None;
    jsonl::for_each_line(&file, start, fields, |line| {
        if line.complete {
            committed = line.next;
        } else {
            before_partial = Some(state.clone());
        }
        state.feed(line);
    })?;
    state.compact();
    let mut saved = before_partial;
    if let Some(s) = saved.as_mut() {
        s.compact();
    }
    inc.commit(start, committed, saved.as_ref().unwrap_or(&state))?;
    Ok(Some(state))
}

fn enc_date(d: Option<i64>) -> i64 {
    d.unwrap_or(INVALID_DATE)
}

fn dec_date(v: i64) -> Option<i64> {
    (v != INVALID_DATE).then_some(v)
}

/// 计入 token 统计的一条带 usage 的记录
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TokenEntry {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_creation: f64,
    /// 参与 contextLength 选取时的日期（编码见 INVALID_DATE）；主链之外、API 错误或时间戳为假时为 None
    date: Option<i64>,
}

/// getTokenMetrics 对一组条目的累加
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TokenAcc {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_creation: f64,
    /// 最新主链条目的日期（编码见 INVALID_DATE）。Invalid Date 一旦占据就不会被替换（`t > NaN` 为假）
    most_recent: Option<i64>,
    context: f64,
}

impl TokenAcc {
    fn add(&mut self, t: &TokenEntry) {
        self.input += t.input;
        self.output += t.output;
        self.cache_read += t.cache_read;
        self.cache_creation += t.cache_creation;
        if let Some(date) = t.date {
            let newer = match self.most_recent.map(dec_date) {
                None => true,
                Some(None) => false,
                Some(Some(r)) => dec_date(date).is_some_and(|d| d > r),
            };
            if newer {
                self.most_recent = Some(date);
                self.context = t.input + t.cache_read + t.cache_creation;
            }
        }
    }

    fn metrics(&self) -> TokenMetrics {
        let cached = self.cache_read + self.cache_creation;
        TokenMetrics {
            input_tokens: self.input,
            output_tokens: self.output,
            cached_tokens: cached,
            cache_read_tokens: self.cache_read,
            cache_creation_tokens: self.cache_creation,
            total_tokens: self.input + self.output + cached,
            context_length: self.context,
        }
    }
}

/// getTokenMetrics 的流式版本：存在 stop_reason 字段时只计 stop_reason 为真值的条目，
/// 外加最后一条带 usage 的条目（若其 stop_reason 为 null）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TokenState {
    all: TokenAcc,
    truthy: TokenAcc,
    has_stop_field: bool,
    /// 最后一条带 usage 的条目，仅当其 stop_reason 为 null
    last_null: Option<TokenEntry>,
}

impl TokenState {
    fn feed(&mut self, e: &Entry) {
        let (Some(u), Some(m)) = (e.usage(), e.message.as_ref()) else { return };
        let t = TokenEntry {
            input: u.input.unwrap_or(0.0),
            output: u.output.unwrap_or(0.0),
            cache_read: u.cache_read.unwrap_or(0.0),
            cache_creation: u.cache_creation.unwrap_or(0.0),
            date: if !e.sidechain && !e.api_error { e.ts.date().map(enc_date) } else { None },
        };
        self.all.add(&t);
        self.has_stop_field |= m.stop != Stop::Missing;
        if m.stop == Stop::Truthy {
            self.truthy.add(&t);
        }
        self.last_null = (m.stop == Stop::Null).then_some(t);
    }

    fn metrics(&self) -> TokenMetrics {
        if !self.has_stop_field {
            return self.all.metrics();
        }
        match &self.last_null {
            Some(t) => {
                let mut acc = self.truthy.clone();
                acc.add(t);
                acc.metrics()
            }
            None => self.truthy.metrics(),
        }
    }
}

/// 一次请求：assistant 行的 token 与对应的 user→assistant 区间
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Request(i64, f64, f64, Option<(i64, i64)>);

/// 一个文件的速度统计（collectSpeedMetricsFromLines）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SpeedState {
    latest: Option<i64>,
    last_user: Option<i64>,
    input: f64,
    output: f64,
    count: u64,
    /// 全部请求区间的并集（按起点排序、互不相交）
    #[serde(with = "delta_intervals")]
    intervals: Vec<(i64, i64)>,
    /// 时间戳不早于 latest - 120 秒的请求（窗口统计只会用到这些）
    recent: Vec<Request>,
}

/// 有序区间表在缓存中写成扁平数组 `[起点−上一终点, 长度, …]`，数字短、无嵌套，长会话的缓存小且解析快
mod delta_intervals {
    use serde::de::{self, SeqAccess, Visitor};
    use serde::ser::SerializeSeq;
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(list: &[(i64, i64)], s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(list.len() * 2))?;
        let mut prev = 0;
        for &(start, end) in list {
            seq.serialize_element(&(start - prev))?;
            seq.serialize_element(&(end - start))?;
            prev = end;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(i64, i64)>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<(i64, i64)>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("区间表")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0) / 2);
                let mut prev = 0i64;
                while let Some(gap) = seq.next_element::<i64>()? {
                    let len = seq.next_element::<i64>()?.ok_or_else(|| de::Error::custom("区间表长度为奇数"))?;
                    let start = prev + gap;
                    out.push((start, start + len));
                    prev = start + len;
                }
                Ok(out)
            }
        }
        d.deserialize_seq(V)
    }
}

/// 把区间并入有序不相交区间表（端点相接也合并）
fn insert_interval(list: &mut Vec<(i64, i64)>, (s, e): (i64, i64)) {
    let i = list.partition_point(|iv| iv.1 < s);
    let (mut ns, mut ne, mut j) = (s, e, i);
    while j < list.len() && list[j].0 <= ne {
        ns = ns.min(list[j].0);
        ne = ne.max(list[j].1);
        j += 1;
    }
    list.splice(i..j, [(ns, ne)]);
}

fn union_duration(mut intervals: Vec<(i64, i64)>) -> f64 {
    intervals.sort_unstable();
    let mut total = 0i64;
    let mut cur: Option<(i64, i64)> = None;
    for (s, e) in intervals {
        match cur {
            Some((cs, ce)) if s <= ce => cur = Some((cs, ce.max(e))),
            _ => {
                if let Some((cs, ce)) = cur {
                    total += ce - cs;
                }
                cur = Some((s, e));
            }
        }
    }
    if let Some((cs, ce)) = cur {
        total += ce - cs;
    }
    total as f64
}

impl SpeedState {
    fn feed(&mut self, e: &Entry, ignore_sidechain: bool) {
        if e.api_error || (ignore_sidechain && e.sidechain) {
            return;
        }
        let ts = e.ts.valid();
        if let Some(t) = ts {
            self.latest = Some(self.latest.map_or(t, |l| l.max(t)));
        }
        if e.kind == Kind::User && ts.is_some() {
            self.last_user = ts;
            return;
        }
        if e.kind != Kind::Assistant {
            return;
        }
        let Some(u) = e.usage() else { return };
        let (input, output) = (u.input.unwrap_or(0.0), u.output.unwrap_or(0.0));
        let interval = match (ts, self.last_user) {
            (Some(end), Some(start)) if end > start => Some((start, end)),
            _ => None,
        };
        self.input += input;
        self.output += output;
        self.count += 1;
        if let Some(iv) = interval {
            insert_interval(&mut self.intervals, iv);
        }
        if let Some(t) = ts {
            self.recent.push(Request(t, input, output, interval));
            if self.recent.len() > 256 {
                self.prune();
            }
        }
    }

    fn prune(&mut self) {
        if let Some(latest) = self.latest {
            self.recent.retain(|r| r.0 >= latest - MAX_WINDOW_MS);
        }
    }
}

/// 合并主文件与子代理文件的速度统计（buildSpeedMetrics）
pub fn speed_collection(parts: &[&SpeedState], windows: &[u32]) -> SpeedMetricsCollection {
    let session_average = SpeedMetrics {
        total_duration_ms: union_duration(parts.iter().flat_map(|p| p.intervals.iter().copied()).collect()),
        input_tokens: parts.iter().map(|p| p.input).sum(),
        output_tokens: parts.iter().map(|p| p.output).sum(),
        total_tokens: parts.iter().map(|p| p.input + p.output).sum(),
        request_count: parts.iter().map(|p| p.count).sum(),
    };
    let latest = parts.iter().filter_map(|p| p.latest).max();
    let windowed = windows.iter().map(|&w| (w, latest.map(|l| window_metrics(parts, l, w)).unwrap_or_default())).collect();
    SpeedMetricsCollection { session_average, windowed }
}

fn window_metrics(parts: &[&SpeedState], end: i64, seconds: u32) -> SpeedMetrics {
    let start = end - seconds as i64 * 1000;
    let mut m = SpeedMetrics::default();
    let mut intervals = Vec::new();
    for r in parts.iter().flat_map(|p| &p.recent).filter(|r| r.0 >= start && r.0 <= end) {
        m.input_tokens += r.1;
        m.output_tokens += r.2;
        m.request_count += 1;
        if let Some((s, e)) = r.3 {
            let (s, e) = (s.max(start), e.min(end));
            if e > s {
                intervals.push((s, e));
            }
        }
    }
    m.total_tokens = m.input_tokens + m.output_tokens;
    m.total_duration_ms = union_duration(intervals);
    m
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Compaction {
    count: u64,
    auto: u64,
    manual: u64,
    unknown: u64,
    reclaimed: f64,
}

impl Compaction {
    fn feed(&mut self, e: &Entry) {
        if e.kind != Kind::System || !e.compact_boundary || e.sidechain {
            return;
        }
        self.count += 1;
        let meta = e.compact.as_ref();
        match meta.and_then(|m| m.trigger) {
            Some("auto") => self.auto += 1,
            Some("manual") => self.manual += 1,
            _ => self.unknown += 1,
        }
        if let Some((pre, post)) = meta.and_then(|m| Some((m.pre_tokens?, m.post_tokens?))) {
            let reclaimed = pre - post;
            if reclaimed.is_finite() {
                self.reclaimed += reclaimed.max(0.0);
            }
        }
    }
}

/// 标题、力度与计时器可独立于统计聚合。工作中仍保留前一轮缓存活动，下一条回复可能没有缓存用量。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    working: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_activity: Option<i64>,
}

impl Details {
    pub fn tail(&self) -> TailState {
        if self.working { TailState::Working } else { TailState::Idle(self.last_activity) }
    }
}

impl Sink for Details {
    const DIR: &'static str = "transcript-details";
    const AGENTS: bool = false;

    fn feed(&mut self, line: jsonl::Line) {
        if line.title.is_some() {
            self.title = line.title;
        }
        if let Some(effort) = line.effort {
            self.effort = effort;
        }
        let Some(e) = line.entry.filter(|e| !e.sidechain) else { return };
        match e.kind {
            Kind::User => self.working = true,
            Kind::Assistant => {
                self.working = false;
                if let Some(ts) = cache_activity(&e) {
                    self.last_activity = Some(ts);
                }
            }
            _ => {}
        }
    }
}

/// 主 transcript 的全部聚合
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MainState {
    pub details: Details,
    tokens: TokenState,
    /// 第一个和最后一个为真值的 timestamp（编码见 INVALID_DATE）
    first: Option<i64>,
    last: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<SpeedState>,
    compaction: Compaction,
    /// 被引用的子代理 id
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub agents: BTreeSet<String>,
}

impl Sink for MainState {
    const DIR: &'static str = "transcript";
    const AGENTS: bool = true;

    fn start(fields: jsonl::Fields) -> Self {
        // 主文件的请求区间、滑动窗口与子代理引用只服务于速度组件。
        Self { speed: fields.agents.then(SpeedState::default), ..Self::default() }
    }

    fn feed(&mut self, mut line: jsonl::Line) {
        if let Some(e) = &line.entry {
            self.agents.extend(line.agents.drain(..));
            self.feed_entry(e);
        }
        self.details.feed(line);
    }

    fn compact(&mut self) {
        if let Some(speed) = &mut self.speed {
            speed.prune();
        }
    }
}

impl MainState {
    fn feed_entry(&mut self, e: &Entry) {
        self.tokens.feed(e);
        if let Some(d) = e.ts.date() {
            self.first.get_or_insert(enc_date(d));
            self.last = Some(enc_date(d));
        }
        if let Some(speed) = &mut self.speed {
            speed.feed(e, true);
        }
        self.compaction.feed(e);
    }

    pub fn token_metrics(&self) -> TokenMetrics {
        self.tokens.metrics()
    }

    /// 末次与首次时间戳之差；没有带时间戳的行或日期无效时为 None
    pub fn duration_ms(&self) -> Option<i64> {
        Some(dec_date(self.last?)? - dec_date(self.first?)?)
    }

    pub fn compaction(&self) -> CompactionStats {
        let c = &self.compaction;
        CompactionStats { count: c.count, auto: c.auto, manual: c.manual, unknown: c.unknown, tokens_reclaimed: c.reclaimed }
    }
}

/// 子代理 transcript：只统计速度，不跳过 sidechain 行
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SubagentState(pub SpeedState);

impl Sink for SubagentState {
    const DIR: &'static str = "subagent";
    const AGENTS: bool = false;

    fn feed(&mut self, line: jsonl::Line) {
        if let Some(e) = &line.entry {
            self.0.feed(e, false);
        }
    }

    fn compact(&mut self) {
        self.0.prune();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::fs;

    fn feed_all<S: Sink>(lines: &str) -> S {
        let mut s = S::start(jsonl::Fields { entries: true, agents: S::AGENTS, ..Default::default() });
        for l in lines.lines() {
            if let Ok(e) = serde_json::from_str::<Entry>(l) {
                s.feed(jsonl::Line { entry: Some(e), agents: Vec::new(), title: None, effort: None, next: 0, complete: true });
            }
        }
        s
    }

    #[test]
    fn intervals_merge() {
        let mut v = Vec::new();
        for iv in [(10, 20), (30, 40), (15, 31), (50, 60), (60, 70), (0, 1)] {
            insert_interval(&mut v, iv);
        }
        assert_eq!(v, vec![(0, 1), (10, 40), (50, 70)]);
        assert_eq!(union_duration(vec![(0, 10), (5, 20), (30, 31)]), 21.0);
    }

    #[test]
    fn token_metrics_stop_reason_rules() {
        // 05-transcript-tokens-02：只计 stop_reason 为真值的条目和最后一条 null
        let s: MainState = feed_all(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"input_tokens":1000,"output_tokens":10,"cache_read_input_tokens":1},"stop_reason":null}}
{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"usage":{"input_tokens":2000,"output_tokens":20,"cache_read_input_tokens":2},"stop_reason":"tool_use"}}
{"type":"assistant","timestamp":"2026-01-01T00:00:03.000Z","message":{"usage":{"input_tokens":4000,"output_tokens":40,"cache_read_input_tokens":4}}}
{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"usage":{"input_tokens":8000,"output_tokens":80,"cache_read_input_tokens":8},"stop_reason":null}}"#,
        );
        let m = s.token_metrics();
        assert_eq!((m.input_tokens, m.output_tokens, m.cached_tokens, m.context_length), (10000.0, 100.0, 10.0, 8008.0));
        // 没有 stop_reason 字段：全部计入；sidechain 与 API 错误不参与 contextLength；时间相同保留先出现的
        let s: MainState = feed_all(
            r#"{"timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200}}}
{"timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"input_tokens":1,"output_tokens":50}}}
{"timestamp":"2026-01-01T00:00:05.000Z","isSidechain":true,"message":{"usage":{"input_tokens":7}}}
{"timestamp":"2026-01-01T00:00:06.000Z","isApiErrorMessage":true,"message":{"usage":{"input_tokens":9}}}"#,
        );
        let m = s.token_metrics();
        assert_eq!((m.input_tokens, m.total_tokens, m.context_length), (117.0, 1417.0, 1300.0));
        // 第一个候选条目日期无效时一直占据 mostRecent
        let s: MainState = feed_all(
            r#"{"timestamp":"bad","message":{"usage":{"input_tokens":3}}}
{"timestamp":"2026-01-01T00:00:05.000Z","message":{"usage":{"input_tokens":7}}}"#,
        );
        assert_eq!(s.token_metrics().context_length, 3.0);
    }

    #[test]
    fn duration_and_compaction() {
        let s: MainState = feed_all(
            r#"{"type":"summary"}
{"timestamp":"2026-01-01T00:00:30.000Z"}
{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"auto","preTokens":150000,"postTokens":20000}}
{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":90000,"postTokens":100000}}
{"type":"system","subtype":"compact_boundary","isSidechain":true}
{"type":"system","subtype":"compact_boundary","compactMetadata":[]}
{"timestamp":"2026-01-01T02:05:59.000Z"}"#,
        );
        assert_eq!(s.duration_ms(), Some(7_529_000));
        assert_eq!(s.compaction(), CompactionStats { count: 3, auto: 1, manual: 1, unknown: 1, tokens_reclaimed: 130000.0 });
        let s: MainState = feed_all(r#"{"timestamp":"bad"}"#);
        assert_eq!(s.duration_ms(), None);
        assert_eq!(MainState::default().duration_ms(), None);
    }

    #[test]
    fn speed_windows() {
        // 05-transcript-speed-07：窗口终点是所有未跳过行的最大时间戳
        let s: MainState = feed_all(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:00:20.000Z","message":{"usage":{"input_tokens":0,"output_tokens":1000}}}
{"type":"user","timestamp":"2026-01-01T00:00:30.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:00:50.000Z","message":{"usage":{"input_tokens":0,"output_tokens":300}}}
{"type":"system","timestamp":"2026-01-01T00:00:55.000Z"}"#,
        );
        let c = speed_collection(&[s.speed.as_ref().unwrap()], &[30, 10]);
        assert_eq!((c.session_average.total_duration_ms, c.session_average.output_tokens), (40000.0, 1300.0));
        assert_eq!((c.windowed[0].1.total_duration_ms, c.windowed[0].1.output_tokens), (20000.0, 300.0));
        assert_eq!((c.windowed[1].1.total_duration_ms, c.windowed[1].1.output_tokens), (5000.0, 300.0));
        let empty = speed_collection(&[&SpeedState::default()], &[5]);
        assert_eq!(empty.windowed, vec![(5, SpeedMetrics::default())]);
    }

    #[test]
    fn incremental_scan_matches_full_scan() {
        let home = TempDir::new("scan");
        let root = home.join("cache");
        let path = home.join("t.jsonl");
        let lines = [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolUseResult":{"agentId":"a1"}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:10.000Z","message":{"usage":{"input_tokens":5,"output_tokens":7},"stop_reason":"end_turn"}}"#,
            r#"{"type":"system","subtype":"compact_boundary"}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:01:00.000Z"}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:01:30.000Z","message":{"usage":{"input_tokens":1,"output_tokens":2},"stop_reason":null}}"#,
        ];
        let full = format!("{}\n", lines.join("\n"));
        let mut written = String::new();
        let mut last = None;
        // 逐段追加（含半行），每次扫描结果都应与整文件扫描一致
        for cut in [0, 40, full.find('\n').unwrap() + 1, 300, full.len() - 5, full.len()] {
            written = full[..cut].to_string();
            fs::write(&path, &written).unwrap();
            let inc: MainState = scan(&path, &root).unwrap();
            let whole: MainState = feed_all(&written);
            assert_eq!(
                serde_json::to_string(&inc).unwrap(),
                serde_json::to_string(&{
                    let mut w = whole;
                    w.agents = inc.agents.clone();
                    w.compact();
                    w
                })
                .unwrap()
            );
            last = Some(inc);
        }
        let last = last.unwrap();
        assert_eq!(last.agents.iter().collect::<Vec<_>>(), ["a1"]);
        assert_eq!(last.compaction().count, 1);
        let file = File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        let resumed = Incremental::new(&root, MainState::DIR, &path, &file, &meta, VERSION).resume::<MainState>();
        assert_eq!(resumed.map(|r| r.0), Some(written.len() as u64));
        let duration = |s: &MainState| speed_collection(&[s.speed.as_ref().unwrap()], &[]).session_average.total_duration_ms;
        assert_eq!(duration(&last), 40000.0);
        // 同样长度但改写了内容（结尾附近）、以及截短后都从头扫描
        fs::write(&path, written.replace(r#""output_tokens":2}"#, r#""output_tokens":9}"#)).unwrap();
        let s: MainState = scan(&path, &root).unwrap();
        assert_eq!(speed_collection(&[s.speed.as_ref().unwrap()], &[]).session_average.output_tokens, 16.0);
        fs::write(&path, &written[..full.find('\n').unwrap() + 1]).unwrap();
        assert_eq!(duration(&scan(&path, &root).unwrap()), 0.0);
        assert!(scan::<MainState>(&home.join("missing.jsonl"), &root).is_none());
        assert!(scan::<MainState>(&home, &root).is_none());
    }

    #[test]
    fn path_resolved_by_os() {
        // link/../t.jsonl：操作系统解析到 real/t.jsonl，字面规范化会得到另一个 t.jsonl
        let home = TempDir::new("scan-link");
        let root = home.join("cache");
        fs::create_dir_all(home.join("real/sub")).unwrap();
        std::os::unix::fs::symlink(home.join("real/sub"), home.join("link")).unwrap();
        let usage = |n: u32| format!("{{\"type\":\"assistant\",\"message\":{{\"usage\":{{\"input_tokens\":{n},\"output_tokens\":0}}}}}}\n");
        fs::write(home.join("real/t.jsonl"), usage(1000)).unwrap();
        fs::write(home.join("t.jsonl"), usage(5)).unwrap();
        for _ in 0..2 {
            let s: MainState = scan(&home.join("link/../t.jsonl"), &root).unwrap();
            assert_eq!(s.token_metrics().input_tokens, 1000.0);
            // 字面路径相同的另一个文件共用缓存键，inode 不同时从头扫描
            let s: MainState = scan(&home.join("t.jsonl"), &root).unwrap();
            assert_eq!(s.token_metrics().input_tokens, 5.0);
        }
    }
}
