// session-name 的数据：transcript 中最后一条 `type: "custom-title"` 且 customTitle 为真值的记录。
// transcript 只追加，按文件身份与已扫描到的完整行偏移做增量缓存，每次只读新增部分；
// 只有含 `custom-title` 字样的行才回读并解析，内存与最长的匹配行成正比。

use super::{files, js_to_string, js_trim, js_truthy};
use crate::claude::cache;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

const NEEDLE: &[u8] = b"custom-title";
const CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct ScanCache {
    path: String,
    dev: u64,
    ino: u64,
    /// 已扫描的完整行的结束偏移（下一行的起点）
    offset: u64,
    /// offset 之前最后一个有效标题（已转为显示文本）
    title: Option<String>,
}

fn cache_name(path: &str) -> String {
    // FNV-1a 64：只用于区分不同 transcript 的缓存文件
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("session-name/{h:016x}.json")
}

/// 一行的标题：JSON 对象、`type === "custom-title"`、customTitle 为真值
fn line_title(file: &File, start: u64, end: u64) -> io::Result<Option<String>> {
    let mut buf = vec![0u8; (end - start) as usize];
    file.read_exact_at(&mut buf, start)?;
    let text = String::from_utf8_lossy(&buf);
    let Some(fields) = files::pick(js_trim(&text), &["type", "customTitle"]) else {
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
                if matched && let Some(t) = line_title(file, line_start, end)? {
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
    let trailing = if matched { line_title(file, line_start, pos)? } else { None };
    Ok(ScanResult { offset: line_start, title, trailing })
}

/// transcript 中最后一个会话标题；文件不可读时为 None（原版同样不显示）
pub fn latest_title(transcript: &str) -> io::Result<Option<String>> {
    let Ok(file) = File::open(Path::new(transcript)) else {
        return Ok(None);
    };
    let Ok(meta) = file.metadata() else {
        return Ok(None);
    };
    if meta.is_dir() {
        return Ok(None);
    }
    let cache_path = cache::path(&cache_name(transcript));
    let cached = cache::read_json::<ScanCache>(&cache_path)?
        .filter(|c| c.path == transcript && c.dev == meta.dev() && c.ino == meta.ino() && c.offset <= meta.size());
    let (start, title) = cached.as_ref().map_or((0, None), |c| (c.offset, c.title.clone()));
    let Ok(result) = scan(&file, start, title) else {
        return Ok(None);
    };
    if cached.is_none_or(|c| c.offset != result.offset || c.title != result.title) {
        let entry =
            ScanCache { path: transcript.to_string(), dev: meta.dev(), ino: meta.ino(), offset: result.offset, title: result.title };
        cache::write_json(&cache_path, &entry)?;
        return Ok(result.trailing.or(entry.title));
    }
    Ok(result.trailing.or(result.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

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
}
