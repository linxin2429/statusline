// transcript 统计的增量计算。transcript 只追加，每个文件的聚合状态连同已处理到的偏移保存在
// $HOME/.cache/statusline/<dir>/<路径哈希>.json，下次只解析新增的完整行。文件被替换、截短或改写
// （inode、大小、偏移前 64 字节的指纹对不上）时从头扫描。末尾没有换行的行只计入本次结果，不写入缓存。

use super::entry::{Entry, Kind, Stop};
use super::jsonl;
use crate::claude::context::{CompactionStats, SpeedMetrics, SpeedMetricsCollection, TokenMetrics};
use crate::claude::{cache, paths};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 缓存格式版本，结构变化时递增
const VERSION: u32 = 1;
const FINGERPRINT_LEN: usize = 64;
/// 长期未更新的缓存文件在新建缓存时清理
const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);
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
    fn feed(&mut self, entry: &Entry, agents: Vec<String>);
    /// 写缓存前丢弃不再需要的数据
    fn compact(&mut self) {}
}

#[derive(Deserialize)]
struct CacheFile<S> {
    v: u32,
    path: String,
    dev: u64,
    ino: u64,
    offset: u64,
    fp: u64,
    state: S,
}

#[derive(Serialize)]
struct CacheFileRef<'a, S> {
    v: u32,
    path: &'a str,
    dev: u64,
    ino: u64,
    offset: u64,
    fp: u64,
    state: &'a S,
}

/// FNV-1a 64 位哈希，用作缓存文件名
pub(super) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// [0, offset) 的开头与结尾各最多 64 字节的哈希，用来确认缓存对应的前缀没有被改写
fn fingerprint(file: &File, offset: u64) -> io::Result<u64> {
    let len = (offset as usize).min(FINGERPRINT_LEN);
    let mut buf = [0u8; 2 * FINGERPRINT_LEN];
    file.read_exact_at(&mut buf[..len], 0)?;
    file.read_exact_at(&mut buf[len..2 * len], offset - len as u64)?;
    Ok(fnv1a(&buf[..2 * len]))
}

/// 缓存文件位置：`<cache_root>/<DIR>/<路径哈希>.json`
fn cache_file<S: Sink>(cache_root: &Path, abs: &Path) -> PathBuf {
    cache_root.join(S::DIR).join(format!("{:016x}.json", fnv1a(abs.as_os_str().as_bytes())))
}

/// 增量扫描 path，缓存放在 cache_root 下。文件不存在、不是普通文件或读取出错时为 None
/// （原版捕获异常后按无数据处理）
pub fn scan<S: Sink>(path: &Path, cache_root: &Path) -> Option<S> {
    let abs = paths::absolute(path);
    let file = File::open(&abs).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let path_str = abs.to_string_lossy();
    let cache_path = cache_file::<S>(cache_root, &abs);
    let cached = cache::read_json::<CacheFile<S>>(&cache_path).unwrap_or_else(|e| {
        eprintln!("statusline: 读取 transcript 缓存 {} 失败: {e}", cache_path.display());
        None
    });
    let resume = cached.filter(|c| {
        c.v == VERSION
            && c.path == path_str
            && c.dev == meta.dev()
            && c.ino == meta.ino()
            && c.offset <= meta.len()
            && fingerprint(&file, c.offset).ok() == Some(c.fp)
    });
    let (mut state, start) = resume.map_or_else(|| (S::default(), 0), |c| (c.state, c.offset));
    let mut committed = start;
    // 末尾不完整的行计入前的状态，即写入缓存的状态
    let mut before_partial: Option<S> = None;
    let read = jsonl::for_each_line(&file, start, S::AGENTS, |line| {
        if line.complete {
            committed = line.next;
        } else {
            before_partial = Some(state.clone());
        }
        if let Some(e) = &line.entry {
            state.feed(e, line.agents);
        }
    });
    read.ok()?;
    state.compact();
    if committed != start {
        let mut saved = before_partial;
        if let Some(s) = saved.as_mut() {
            s.compact();
        }
        let record = CacheFileRef {
            v: VERSION,
            path: &path_str,
            dev: meta.dev(),
            ino: meta.ino(),
            offset: committed,
            fp: fingerprint(&file, committed).ok()?,
            state: saved.as_ref().unwrap_or(&state),
        };
        let fresh = start == 0 && !cache_path.exists();
        if let Err(e) = cache::write_json(&cache_path, &record) {
            eprintln!("statusline: 写入 transcript 缓存 {} 失败: {e}", cache_path.display());
        } else if fresh && let Some(dir) = cache_path.parent() {
            prune_stale(dir, &cache_path);
        }
    }
    Some(state)
}

/// 删除目录中长期未更新的缓存（新建缓存文件时顺带执行）
fn prune_stale(dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).unwrap_or_default() > STALE_AFTER);
        if stale
            && path != keep
            && let Err(e) = fs::remove_file(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("statusline: 清理过期缓存 {} 失败: {e}", path.display());
        }
    }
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

/// 主 transcript 的全部聚合
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MainState {
    tokens: TokenState,
    /// 第一个和最后一个为真值的 timestamp（编码见 INVALID_DATE）
    first: Option<i64>,
    last: Option<i64>,
    pub speed: SpeedState,
    compaction: Compaction,
    /// 被引用的子代理 id
    pub agents: BTreeSet<String>,
}

impl Sink for MainState {
    const DIR: &'static str = "transcript";
    const AGENTS: bool = true;

    fn feed(&mut self, e: &Entry, agents: Vec<String>) {
        self.agents.extend(agents);
        self.tokens.feed(e);
        if let Some(d) = e.ts.date() {
            self.first.get_or_insert(enc_date(d));
            self.last = Some(enc_date(d));
        }
        self.speed.feed(e, true);
        self.compaction.feed(e);
    }

    fn compact(&mut self) {
        self.speed.prune();
    }
}

impl MainState {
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

    fn feed(&mut self, e: &Entry, _agents: Vec<String>) {
        self.0.feed(e, false);
    }

    fn compact(&mut self) {
        self.0.prune();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all<S: Sink>(lines: &str) -> S {
        let mut s = S::default();
        for l in lines.lines() {
            if let Ok(e) = serde_json::from_str::<Entry>(l) {
                s.feed(&e, Vec::new());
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
        let c = speed_collection(&[&s.speed], &[30, 10]);
        assert_eq!((c.session_average.total_duration_ms, c.session_average.output_tokens), (40000.0, 1300.0));
        assert_eq!((c.windowed[0].1.total_duration_ms, c.windowed[0].1.output_tokens), (20000.0, 300.0));
        assert_eq!((c.windowed[1].1.total_duration_ms, c.windowed[1].1.output_tokens), (5000.0, 300.0));
        let empty = speed_collection(&[&SpeedState::default()], &[5]);
        assert_eq!(empty.windowed, vec![(5, SpeedMetrics::default())]);
    }

    #[test]
    fn incremental_scan_matches_full_scan() {
        let home = std::env::temp_dir().join(format!("statusline-scan-{}", std::process::id()));
        let root = home.join("cache");
        let path = home.join("t.jsonl");
        fs::create_dir_all(&home).unwrap();
        let lines = [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolUseResult":{"agentId":"a1"}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:10.000Z","message":{"usage":{"input_tokens":5,"output_tokens":7},"stop_reason":"end_turn"}}"#,
            r#"{"type":"system","subtype":"compact_boundary"}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:01:00.000Z"}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:01:30.000Z","message":{"usage":{"input_tokens":1,"output_tokens":2},"stop_reason":null}}"#,
        ];
        let cache_path = cache_file::<MainState>(&root, &path);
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
        let cached: CacheFile<MainState> = cache::read_json(&cache_path).unwrap().unwrap();
        assert_eq!(cached.offset, written.len() as u64);
        let duration = |s: &MainState| speed_collection(&[&s.speed], &[]).session_average.total_duration_ms;
        assert_eq!(duration(&last), 40000.0);
        // 同样长度但改写了内容（结尾附近）、以及截短后都从头扫描
        fs::write(&path, written.replace(r#""output_tokens":2}"#, r#""output_tokens":9}"#)).unwrap();
        let s: MainState = scan(&path, &root).unwrap();
        assert_eq!(speed_collection(&[&s.speed], &[]).session_average.output_tokens, 16.0);
        fs::write(&path, &written[..full.find('\n').unwrap() + 1]).unwrap();
        assert_eq!(duration(&scan(&path, &root).unwrap()), 0.0);
        assert!(scan::<MainState>(&home.join("missing.jsonl"), &root).is_none());
        assert!(scan::<MainState>(&home, &root).is_none());
        fs::remove_dir_all(&home).unwrap();
    }
}
