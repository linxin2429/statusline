// session-name 的数据：transcript 中最后一条 `type: "custom-title"` 且 customTitle 为真值的记录。
// 校验已扫描的完整行前缀后增量读取，文件被改写时重新扫描；
// 只有含 `custom-title` 字样的行才回读并解析，且只取出 `type` 与 `customTitle` 两个字段，内存与行长无关。

use super::{files, js_to_string, js_trim, js_truthy};
use crate::claude::cache::{self, Progress, fnv1a};
use crate::claude::widgets::transcript::jsonl;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

const NEEDLE: &[u8] = b"custom-title";
const CHUNK: usize = 64 * 1024;
const KEYS: [&str; 2] = ["type", "customTitle"];

#[derive(Serialize, Deserialize)]
struct ScanCache {
    progress: Progress,
    /// offset 之前最后一个有效标题（已转为显示文本）
    title: Option<String>,
}

fn cache_name(path: &str) -> String {
    format!("session-name/{:016x}.json", fnv1a(path.as_bytes()))
}

/// 一行的标题：JSON 对象、`type === "custom-title"`、customTitle 为真值。
/// 不超过一个块的行整行读入，与原版一样先 trim 再解析；更长的行流式解析（只跳过 JSON 空白）
fn line_title(file: &File, start: u64, end: u64, buf: &mut Vec<u8>) -> io::Result<Option<String>> {
    let len = (end - start) as usize;
    let fields = if len <= CHUNK {
        buf.resize(len, 0);
        file.read_exact_at(buf, start)?;
        files::pick(js_trim(&String::from_utf8_lossy(buf)), &KEYS)
    } else {
        buf.resize(CHUNK, 0);
        files::pick_reader(jsonl::range_reader(file, start, end, buf)?, &KEYS)
    };
    let Some(fields) = fields else {
        return Ok(None);
    };
    match (&fields[0], &fields[1]) {
        (Some(Value::String(t)), Some(title)) if t == "custom-title" && js_truthy(title) => Ok(Some(js_to_string(title))),
        _ => Ok(None),
    }
}

/// KMP 失配表
fn failure_table() -> [usize; NEEDLE.len()] {
    let mut table = [0usize; NEEDLE.len()];
    let mut k = 0;
    for i in 1..NEEDLE.len() {
        while k > 0 && NEEDLE[i] != NEEDLE[k] {
            k = table[k - 1];
        }
        if NEEDLE[i] == NEEDLE[k] {
            k += 1;
        }
        table[i] = k;
    }
    table
}

struct ScanResult {
    /// 完整行扫描到的偏移
    offset: u64,
    /// 完整行中最后一个标题
    title: Option<String>,
    /// 末尾没有换行的残行中的标题（只用于本次显示，不缓存）
    trailing: Option<String>,
}

/// 从 `start` 扫描到文件末尾
fn scan(file: &File, start: u64, mut title: Option<String>) -> io::Result<ScanResult> {
    let table = failure_table();
    let mut buf = vec![0u8; CHUNK];
    let mut line_buf = Vec::new();
    let (mut pos, mut line_start) = (start, start);
    let (mut state, mut matched) = (0usize, false);
    loop {
        let n = file.read_at(&mut buf, pos)?;
        if n == 0 {
            break;
        }
        for (i, &b) in buf[..n].iter().enumerate() {
            if b == b'\n' {
                let end = pos + i as u64;
                if matched && let Some(t) = line_title(file, line_start, end, &mut line_buf)? {
                    title = Some(t);
                }
                line_start = end + 1;
                state = 0;
                matched = false;
            } else if !matched {
                while state > 0 && b != NEEDLE[state] {
                    state = table[state - 1];
                }
                if b == NEEDLE[state] {
                    state += 1;
                    if state == NEEDLE.len() {
                        matched = true;
                    }
                }
            }
        }
        pos += n as u64;
    }
    let trailing = if matched { line_title(file, line_start, pos, &mut line_buf)? } else { None };
    Ok(ScanResult { offset: line_start, title, trailing })
}

/// transcript 未创建时没有标题，其他 I/O 错误交给渲染入口报告。
pub fn latest_title(transcript: &str) -> io::Result<Option<String>> {
    latest_title_with(transcript, &cache::path(&cache_name(transcript)))
}

fn latest_title_with(transcript: &str, cache_path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(transcript) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let cached = cache::load::<ScanCache>(cache_path).filter(|c| c.progress.matches(transcript, &file, &meta));
    let (start, title) = cached.as_ref().map_or((0, None), |c| (c.progress.offset, c.title.clone()));
    let result = scan(&file, start, title)?;
    if cached.is_none_or(|c| c.progress.offset != result.offset || c.title != result.title) {
        let progress = Progress::new(transcript.to_string(), &file, &meta, result.offset)?;
        let entry = ScanCache { progress, title: result.title };
        cache::store(cache_path, &entry);
        return Ok(result.trailing.or(entry.title));
    }
    Ok(result.trailing.or(result.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn equal_length_rewrite_invalidates_title() {
        let dir = crate::sys::testing::temp_dir("title-rewrite");
        let path = dir.join("t.jsonl");
        for title in ["Old", "New"] {
            writeln!(File::create(&path).unwrap(), r#"{{"type":"custom-title","customTitle":"{title}"}}"#).unwrap();
            assert_eq!(latest_title_with(path.to_str().unwrap(), &dir.join("cache.json")).unwrap().as_deref(), Some(title));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scans_incrementally() {
        let dir = std::env::temp_dir().join(format!("misc-session-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let mut f = File::create(&path).unwrap();
        // 很长的普通行跨越多个块
        writeln!(f, "{{\"type\":\"user\",\"text\":\"{}\"}}", "x".repeat(CHUNK * 2)).unwrap();
        writeln!(f, "{{\"type\":\"custom-title\",\"customTitle\":\"first\"}}").unwrap();
        writeln!(f, "{{\"type\":\"custom-title\",\"customTitle\":\"\"}}").unwrap();
        writeln!(f, "not json custom-title").unwrap();
        writeln!(f, "{{\"type\":\"user\",\"text\":\"mentions custom-title\"}}\r").unwrap();
        drop(f);
        let file = File::open(&path).unwrap();
        let r = scan(&file, 0, None).unwrap();
        assert_eq!(r.title.as_deref(), Some("first"));
        assert_eq!(r.offset, std::fs::metadata(&path).unwrap().len());

        // 追加：数字标题、无换行的残行
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        write!(f, "{{\"type\":\"custom-title\",\"customTitle\":42}}\n{{\"type\":\"custom-title\",\"customTitle\":\"tail\"}}").unwrap();
        drop(f);
        let r2 = scan(&file, r.offset, r.title).unwrap();
        assert_eq!(r2.title.as_deref(), Some("42"));
        assert_eq!(r2.trailing.as_deref(), Some("tail"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn long_lines_and_unwritable_cache() {
        let dir = std::env::temp_dir().join(format!("misc-session-name-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let pad = "custom-title ".repeat(CHUNK / 4);
        // 超长行流式解析：带标题的行生效，只在文本中提到 custom-title 的行不生效
        let titled = serde_json::json!({"pad": pad, "type": "custom-title", "customTitle": "long"});
        let mention = serde_json::json!({"type": "user", "text": pad});
        std::fs::write(&path, format!("\u{feff}{titled}\n{mention}\n")).unwrap();
        let transcript = path.to_str().unwrap();
        // 缓存路径的上级是普通文件：读写缓存失败，照常返回结果
        std::fs::write(dir.join("cache"), "").unwrap();
        assert_eq!(latest_title_with(transcript, &dir.join("cache/s.json")).unwrap().as_deref(), Some("long"));
        let cache_path = dir.join("ok/s.json");
        assert_eq!(latest_title_with(transcript, &cache_path).unwrap().as_deref(), Some("long"));
        assert_eq!(latest_title_with(transcript, &cache_path).unwrap().as_deref(), Some("long"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
