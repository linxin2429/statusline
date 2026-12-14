// thinking-effort 的数据来源：stdin effort.level → transcript 中最后一条设置思考力度/模型的本地命令输出 →
// Claude 设置 effortLevel（原版 ThinkingEffort.ts、jsonl-metadata.ts）。
//
// transcript 只按需扫描，用 64 KiB 缓冲流式读取：只有含 `local-command-stdout>` 的行才回读并解析 JSON，
// 且只取出 `message.content` 字符串，内存与行长无关。
// 扫描进度和结果缓存在 effort/<路径哈希>.json，下次只读新增的完整行。

use crate::claude::ansi;
use crate::claude::cache::{self, fingerprint, fnv1a};
use crate::claude::paths;
use crate::claude::status::StatusJson;
use crate::claude::widgets::common::js_trim;
use crate::claude::widgets::transcript::jsonl;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

const KNOWN: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const EFFORT_PREFIX: &str = "<local-command-stdout>Set effort level to ";
const MODEL_PREFIX: &str = "<local-command-stdout>Set model to ";
const MODEL_SUFFIX: &str = " effort</local-command-stdout>";
/// 候选行的原始 JSON 文本必含的片段（JSON.stringify 不转义这些字符）
const MARKER: &[u8] = b"local-command-stdout>";
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Effort {
    pub value: String,
    pub known: bool,
}

/// `formatEffort`
pub fn format(effort: Option<&Effort>) -> String {
    match effort {
        None => "default".into(),
        Some(e) if e.known => e.value.clone(),
        Some(e) => format!("{}?", e.value),
    }
}

/// `normalizeThinkingEffort`：已知级别，或 2–20 个 `[a-z0-9-]`（至少一个字母或数字）的未知级别
pub fn normalize(value: &str) -> Option<Effort> {
    if value.is_empty() {
        return None;
    }
    let v = value.to_lowercase();
    if KNOWN.contains(&v.as_str()) {
        return Some(Effort { value: v, known: true });
    }
    let valid = (2..=20).contains(&v.len())
        && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && v.bytes().any(|b| b.is_ascii_alphanumeric());
    valid.then_some(Effort { value: v, known: false })
}

/// `resolveThinkingEffort`
pub fn resolve(data: &StatusJson) -> Option<Effort> {
    if let Some(Some(effort)) = &data.effort
        && let Some(level) = &effort.level
    {
        // level 为 null 时直接是 default，不再看 transcript 和设置
        let level = level.as_ref()?;
        if let Some(e) = normalize(level) {
            return Some(e);
        }
    }
    if let Some(path) = data.transcript_path()
        && let Some(e) = transcript_effort(Path::new(path), &cache_path(path)).and_then(|v| normalize(&v))
    {
        return Some(e);
    }
    settings_effort()
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_effort_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// `^<local-command-stdout>Set effort level to ([a-zA-Z0-9-]+)\b`（前缀已确认）
fn effort_level_match(rest: &str) -> Option<&str> {
    let b = rest.as_bytes();
    let run = b.iter().take_while(|c| is_effort_char(**c)).count();
    // 贪婪匹配后回溯，直到末尾是单词边界
    (1..=run).rev().find(|&n| is_word(b[n - 1]) != b.get(n).is_some_and(|c| is_word(*c))).map(|n| &rest[..n])
}

/// `^…Set model to[\s\S]*? with ([a-zA-Z0-9-]+) effort</local-command-stdout>$`（不区分大小写）。
/// rest 从 "Set model to" 之后开始。分组不含空格且前面必须是空格，所以它就是后缀前最后一个空格之后的部分
fn model_effort_match(rest: &str) -> Option<&str> {
    let lower_ends =
        |s: &str, suffix: &str| s.len() >= suffix.len() && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes());
    if !lower_ends(rest, MODEL_SUFFIX) {
        return None;
    }
    let body = &rest[..rest.len() - MODEL_SUFFIX.len()];
    let start = body.rfind(' ').map_or(0, |i| i + 1);
    let group = &body[start..];
    if group.is_empty() || !group.bytes().all(is_effort_char) || !lower_ends(&body[..start], " with ") {
        return None;
    }
    Some(group)
}

/// JSON 值为对象时，把键 `key` 的值（重复键取最后一个）交给 `inner`；其他类型及其余字段跳过，结果为 None
#[derive(Clone, Copy)]
struct Field<S> {
    key: &'static str,
    inner: S,
}

/// JSON 值为字符串时取出，其他类型跳过，结果为 None
#[derive(Clone, Copy)]
struct Str;

/// 一行 transcript 中顶层 `message.content`（仅当它是字符串）
const CONTENT: Field<Field<Str>> = Field { key: "message", inner: Field { key: "content", inner: Str } };

/// 两个 visitor 共用：数组逐项跳过，标量都不是要找的值
macro_rules! skip_other_types {
    () => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    };
}

impl<'de, S: DeserializeSeed<'de, Value = Option<String>> + Copy> DeserializeSeed<'de> for Field<S> {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de, S: DeserializeSeed<'de, Value = Option<String>> + Copy> Visitor<'de> for Field<S> {
    type Value = Option<String>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == self.key {
                out = map.next_value_seed(self.inner)?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    skip_other_types!();
}

impl<'de> DeserializeSeed<'de> for Str {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Str {
    type Value = Option<String>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Some(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Some(v))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    skip_other_types!();
}

/// 解析整个输入并确认没有多余内容。I/O 错误向上报告，JSON 无效时为 None
fn parse_content<'de, R: serde_json::de::Read<'de>>(mut de: serde_json::Deserializer<R>) -> io::Result<Option<String>> {
    match CONTENT.deserialize(&mut de).and_then(|v| de.end().map(|()| v)) {
        Ok(v) => Ok(v),
        Err(e) if e.is_io() => Err(e.into()),
        Err(_) => Ok(None),
    }
}

/// 候选行 [start, end) 的 `message.content` 字符串。不超过一个块的行整行读入，与原版一样先 trim 再解析；
/// 更长的行流式解析（只跳过 JSON 空白），只保留 content 字符串。buf 至少 CHUNK 字节
fn line_content(file: &File, start: u64, end: u64, buf: &mut [u8]) -> io::Result<Option<String>> {
    let len = (end - start) as usize;
    if len <= CHUNK {
        file.read_exact_at(&mut buf[..len], start)?;
        let text = String::from_utf8_lossy(&buf[..len]);
        return parse_content(serde_json::Deserializer::from_str(js_trim(&text)));
    }
    parse_content(serde_json::Deserializer::from_reader(jsonl::range_reader(file, start, end, buf)?))
}

/// content 是否决定结果：Some(匹配到的力度，可能没有)；None 表示继续向前找
fn line_decision(content: &str) -> Option<Option<String>> {
    let visible = ansi::visible_text(content);
    let visible = js_trim(&visible);
    if let Some(rest) = visible.strip_prefix(EFFORT_PREFIX)
        && let Some(level) = effort_level_match(rest)
    {
        return Some(Some(level.to_string()));
    }
    if !visible.starts_with(MODEL_PREFIX) {
        return None;
    }
    // 从 "to" 后面的空格开始，`[\s\S]*?` 可以为空，" with " 可以紧跟在 "to" 之后
    Some(model_effort_match(&visible[MODEL_PREFIX.len() - 1..]).map(str::to_string))
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct ScanCache {
    path: String,
    dev: u64,
    ino: u64,
    /// 已处理到的位置（紧跟在某个换行符之后）
    offset: u64,
    /// [0, offset) 的内容指纹（`cache::fingerprint`），用于发现文件被改写；缓存不保存 transcript 原文
    fp: u64,
    /// 最后一条决定性行匹配到的力度（没有决定性行或它不含力度时为 None，两者对结果等价）
    found: Option<String>,
}

fn cache_path(transcript: &str) -> std::path::PathBuf {
    let abs = paths::absolute(Path::new(transcript));
    cache::path(&format!("effort/{:016x}.json", fnv1a(abs.as_os_str().as_encoded_bytes())))
}

/// 增量扫描 transcript，返回最后一条决定性行匹配到的力度。transcript 读取失败与原版一样视为没有结果
pub fn transcript_effort(path: &Path, cache_file: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let key = paths::absolute(path).to_string_lossy().into_owned();
    let resume = cache::load::<ScanCache>(cache_file).filter(|c| {
        c.path == key
            && c.dev == meta.dev()
            && c.ino == meta.ino()
            && c.offset <= meta.len()
            && fingerprint(&file, c.offset).ok() == Some(c.fp)
    });
    let (start, found) = resume.as_ref().map_or((0, None), |c| (c.offset, c.found.clone()));
    let scan = scan(&mut file, start, found).ok()?;
    let changed = resume.as_ref().is_none_or(|c| c.offset != scan.committed_offset || c.found != scan.committed);
    if changed && scan.committed_offset > 0 {
        let fp = fingerprint(&file, scan.committed_offset).ok()?;
        let entry = ScanCache { path: key, dev: meta.dev(), ino: meta.ino(), offset: scan.committed_offset, fp, found: scan.committed };
        cache::store(cache_file, &entry);
    }
    scan.result
}

struct Scan {
    /// 到最后一个完整行为止的进度与结果（写入缓存）
    committed_offset: u64,
    committed: Option<String>,
    /// 含末尾未换行的行在内的结果
    result: Option<String>,
}

/// KMP 失配表
fn failure_table() -> [usize; MARKER.len()] {
    let mut table = [0usize; MARKER.len()];
    let mut k = 0;
    for i in 1..MARKER.len() {
        while k > 0 && MARKER[i] != MARKER[k] {
            k = table[k - 1];
        }
        if MARKER[i] == MARKER[k] {
            k += 1;
        }
        table[i] = k;
    }
    table
}

fn scan(file: &mut File, start: u64, mut found: Option<String>) -> io::Result<Scan> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(start))?;
    let table = failure_table();
    let mut buf = vec![0u8; CHUNK];
    // 候选行的读缓冲，遇到第一条候选行时才分配
    let mut line_buf = Vec::new();
    let mut decide = |file: &File, start: u64, end: u64| -> io::Result<Option<Option<String>>> {
        line_buf.resize(CHUNK, 0);
        Ok(line_content(file, start, end, &mut line_buf)?.and_then(|c| line_decision(&c)))
    };
    let mut pos = start;
    let mut line_start = start;
    let mut hit = false;
    let mut k = 0usize;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for (i, &b) in buf[..n].iter().enumerate() {
            if b == b'\n' {
                let end = pos + i as u64;
                if hit && let Some(d) = decide(file, line_start, end)? {
                    found = d;
                }
                line_start = end + 1;
                hit = false;
                k = 0;
            } else if !hit {
                while k > 0 && b != MARKER[k] {
                    k = table[k - 1];
                }
                if b == MARKER[k] {
                    k += 1;
                    if k == MARKER.len() {
                        hit = true;
                    }
                }
            }
        }
        pos += n as u64;
    }
    let committed = found.clone();
    if hit && let Some(d) = decide(file, line_start, pos)? {
        found = d;
    }
    Ok(Scan { committed_offset: line_start, committed, result: found })
}

/// Claude 设置中的 effortLevel：只取这一个键（重复时以最后一个为准），读取或解析失败与原版一样视为没有
fn settings_effort() -> Option<Effort> {
    let bytes = std::fs::read(paths::claude_settings_path()).ok()?;
    let level = serde_json::from_slice::<EffortLevelOnly>(&bytes).ok()?.0?;
    normalize(level.as_str()?)
}

struct EffortLevelOnly(Option<Value>);

impl<'de> Deserialize<'de> for EffortLevelOnly {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EffortLevelOnly;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut level = None;
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    if key == "effortLevel" {
                        level = Some(map.next_value::<Value>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(EffortLevelOnly(level))
            }
        }
        d.deserialize_map(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn decide(content: &str) -> Option<Option<String>> {
        line_decision(&content_of(&serde_json::json!({"message": {"content": content}}).to_string())?)
    }

    fn content_of(line: &str) -> Option<String> {
        parse_content(serde_json::Deserializer::from_str(line)).unwrap()
    }

    #[test]
    fn normalizes() {
        assert_eq!(normalize("HIGH"), Some(Effort { value: "high".into(), known: true }));
        assert_eq!(normalize("super-max"), Some(Effort { value: "super-max".into(), known: false }));
        assert_eq!(normalize("x"), None);
        assert_eq!(normalize("--"), None);
        assert_eq!(normalize("has space"), None);
        assert_eq!(normalize(&"a".repeat(21)), None);
        assert_eq!(format(normalize("super-max").as_ref()), "super-max?");
        assert_eq!(format(None), "default");
    }

    #[test]
    fn transcript_lines() {
        let s = |v: &str| Some(Some(v.to_string()));
        assert_eq!(decide("<local-command-stdout>Set effort level to MAX (this session)</local-command-stdout>"), s("MAX"));
        assert_eq!(decide("<local-command-stdout>Set effort level to high-</local-command-stdout>"), s("high"));
        assert_eq!(decide("<local-command-stdout>Set effort level to a-b_c</local-command-stdout>"), s("a-"));
        assert_eq!(decide("<local-command-stdout>Set effort level to ?</local-command-stdout>"), None);
        assert_eq!(decide("\x1b[1m <local-command-stdout>Set effort level to \x1b[32mlow\x1b[0m</local-command-stdout>"), s("low"));
        assert_eq!(decide("<local-command-stdout>Set model to Opus (1M) with HIGH effort</local-command-stdout>"), s("HIGH"));
        assert_eq!(decide("<local-command-stdout>Set model to with max EFFORT</LOCAL-command-stdout>"), s("max"));
        assert_eq!(decide("<local-command-stdout>Set model to Opus</local-command-stdout>"), Some(None));
        assert_eq!(decide("<local-command-stdout>Set model to Opus with  max effort</local-command-stdout>"), Some(None));
        assert_eq!(decide("<local-command-stdout>set model to Opus with max effort</local-command-stdout>"), None);
        assert_eq!(content_of(r#"{"message":{"content":[{"type":"text"}]}}"#), None);
        assert_eq!(content_of(r#"[{"content":"<local-command-stdout>Set model to x</local-command-stdout>"}]"#), None);
        assert_eq!(content_of(r#"{"message":{"content":"a"},"message":{"content":"b","x":[1,{"y":null}]}}"#).as_deref(), Some("b"));
        assert_eq!(content_of(r#"{"message":{"content":"a"},"message":"s"}"#), None);
        assert_eq!(content_of(r#"{"message":{"content":"a"}} x"#), None);
        assert_eq!(content_of(r#""str""#), None);
    }

    #[test]
    fn incremental_scan() {
        let dir = std::env::temp_dir().join(format!("statusline-effort-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.jsonl");
        let c = dir.join("cache/e.json");
        let line = |content: &str| format!("{}\n", serde_json::json!({"message": {"content": content}}));
        let big = format!("{{\"message\":{{\"content\":\"{}\"}}}}\n", "x".repeat(200_000));
        let mut f = File::create(&t).unwrap();
        write!(f, "{}{}{}", line("<local-command-stdout>Set effort level to low</local-command-stdout>"), big, line("hi")).unwrap();
        let s = |v: &str| Some(v.to_string());
        assert_eq!(transcript_effort(&t, &c), s("low"));
        let saved: ScanCache = cache::load(&c).unwrap();
        assert_eq!(saved.offset, std::fs::metadata(&t).unwrap().len());
        assert_eq!(saved.found, s("low"));
        // 末尾未换行的行参与结果但不写入缓存
        write!(f, "{}", line("<local-command-stdout>Set model to Opus</local-command-stdout>").trim_end()).unwrap();
        assert_eq!(transcript_effort(&t, &c), None);
        assert_eq!(cache::load::<ScanCache>(&c).unwrap(), saved);
        writeln!(f).unwrap();
        write!(f, "{}", line("<local-command-stdout>Set effort level to xhigh</local-command-stdout>")).unwrap();
        assert_eq!(transcript_effort(&t, &c), s("xhigh"));
        // 文件被改写（变短）时从头扫描
        drop(f);
        std::fs::write(&t, line("<local-command-stdout>Set effort level to medium</local-command-stdout>")).unwrap();
        assert_eq!(transcript_effort(&t, &c), s("medium"));
        // 同样长度但内容不同：指纹不一致，从头扫描
        std::fs::write(&t, line("<local-command-stdout>Set effort level to maxxxx</local-command-stdout>")).unwrap();
        assert_eq!(transcript_effort(&t, &c), s("maxxxx"));
        assert_eq!(transcript_effort(&dir.join("missing"), &c), None);
        assert_eq!(transcript_effort(&dir, &c), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn long_candidate_lines_are_streamed() {
        let dir = std::env::temp_dir().join(format!("statusline-effort-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.jsonl");
        let c = dir.join("cache/e.json");
        let pad = "y".repeat(3 * CHUNK);
        // 超长行：content 是字符串且是决定性行；工具结果数组中带标记的超长行不是决定性行
        let decisive = serde_json::json!({"pad": pad, "message": {"content": "<local-command-stdout>Set effort level to high</local-command-stdout>"}});
        let tool = serde_json::json!({"message": {"content": [{"type": "tool_result", "content": format!("{pad}<local-command-stdout>Set effort level to low</local-command-stdout>")}]}});
        std::fs::write(&t, format!("\u{feff}{decisive}\n{tool}\n")).unwrap();
        assert_eq!(transcript_effort(&t, &c).as_deref(), Some("high"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unwritable_cache_still_resolves() {
        let dir = std::env::temp_dir().join(format!("statusline-effort-ro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.jsonl");
        std::fs::write(
            &t,
            format!(
                "{}\n",
                serde_json::json!({"message": {"content": "<local-command-stdout>Set effort level to high</local-command-stdout>"}})
            ),
        )
        .unwrap();
        // 缓存路径的上级是普通文件
        std::fs::write(dir.join("cache"), "").unwrap();
        assert_eq!(transcript_effort(&t, &dir.join("cache/e.json")).as_deref(), Some("high"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
