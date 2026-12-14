// session-name 的数据：transcript 中最后一条 `type: "custom-title"` 且 customTitle 为真值的记录。
// 校验已扫描的完整行前缀后增量读取（`cache::Incremental`），文件被替换、截短或改写时重新扫描；
// 只有含 `custom-title` 字样的行才回读并解析，且只取出 `type` 与 `customTitle` 两个字段，内存与行长无关。

use crate::claude::cache::Incremental;
use crate::claude::fmt::{js_to_string, js_truthy};
use crate::claude::json::PickSeed;
use crate::claude::{jsonl, paths};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::path::Path;

const NEEDLE: &[u8] = b"custom-title";
const KEYS: [&str; 2] = ["type", "customTitle"];
/// 扫描缓存的格式版本，结构变化时递增
const CACHE_VERSION: u32 = 1;

/// 一行的标题：JSON 对象、`type === "custom-title"`、customTitle 为真值
fn line_title(file: &File, start: u64, end: u64, buf: &mut Vec<u8>) -> io::Result<Option<String>> {
    let Some(Some(fields)) = jsonl::read_line_json(file, start, end, buf, PickSeed(&KEYS))? else {
        return Ok(None);
    };
    match (&fields[0], &fields[1]) {
        (Some(Value::String(t)), Some(title)) if t == "custom-title" && js_truthy(title) => Ok(Some(js_to_string(title))),
        _ => Ok(None),
    }
}

/// 最后一个有效标题（已转为显示文本），缓存放在 `<cache_root>/session-name/`。缓存只保存完整行中的标题，
/// 末尾未换行的行只参与本次结果。transcript 未创建时没有标题，其他 I/O 错误交给渲染入口报告
pub fn latest_title(transcript: &Path, cache_root: &Path) -> io::Result<Option<String>> {
    let file = match File::open(transcript) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let abs = paths::absolute(transcript)?;
    let inc = Incremental::new(cache_root, "session-name", &abs, &file, &meta, CACHE_VERSION);
    let (start, mut title) = inc.resume::<Option<String>>().unwrap_or_default();
    let mut trailing = None;
    // 候选行的读缓冲，遇到第一条候选行时才分配
    let mut line_buf = Vec::new();
    let offset = jsonl::for_each_marked_line(&file, start, NEEDLE, |s, e, complete| {
        if let Some(t) = line_title(&file, s, e, &mut line_buf)? {
            if complete { title = Some(t) } else { trailing = Some(t) }
        }
        Ok(())
    })?;
    inc.commit(start, offset, &title)?;
    Ok(trailing.or(title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::io::Write;
    use std::os::unix::fs::FileExt;

    #[test]
    fn equal_length_rewrite_invalidates_title() {
        let dir = TempDir::new("title-rewrite");
        let path = dir.join("t.jsonl");
        for title in ["Old", "New"] {
            writeln!(File::create(&path).unwrap(), r#"{{"type":"custom-title","customTitle":"{title}"}}"#).unwrap();
            assert_eq!(latest_title(&path, &dir.join("cache")).unwrap().as_deref(), Some(title));
        }
    }

    #[test]
    fn in_place_rewrite_returns_new_title() {
        let dir = TempDir::new("title-in-place");
        let path = dir.join("t.jsonl");
        let root = dir.join("cache");
        std::fs::write(&path, "{\"type\":\"custom-title\",\"customTitle\":\"Old\"}\n").unwrap();
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("Old"));
        // 同一 inode 上改写已扫描的前缀，并追加内容（文件变长）
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.write_all_at(b"{\"type\":\"custom-title\",\"customTitle\":\"New\"}\n{\"type\":\"user\"}\n", 0).unwrap();
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("New"));
    }

    #[test]
    fn scans_incrementally() {
        let dir = TempDir::new("session-name");
        let path = dir.join("t.jsonl");
        let root = dir.join("cache");
        let mut f = File::create(&path).unwrap();
        // 很长的普通行跨越多个块
        writeln!(f, "{{\"type\":\"user\",\"text\":\"{}\"}}", "x".repeat(jsonl::CHUNK * 2)).unwrap();
        writeln!(f, "{{\"type\":\"custom-title\",\"customTitle\":\"first\"}}").unwrap();
        writeln!(f, "{{\"type\":\"custom-title\",\"customTitle\":\"\"}}").unwrap();
        writeln!(f, "not json custom-title").unwrap();
        writeln!(f, "{{\"type\":\"user\",\"text\":\"mentions custom-title\"}}\r").unwrap();
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("first"));

        // 追加：数字标题、无换行的残行（只参与本次结果）
        write!(f, "{{\"type\":\"custom-title\",\"customTitle\":42}}\n{{\"type\":\"custom-title\",\"customTitle\":\"tail\"}}").unwrap();
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("tail"));
        let file = File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        let saved = Incremental::new(&root, "session-name", &path, &file, &meta, CACHE_VERSION).resume::<Option<String>>().unwrap();
        assert_eq!(saved.1.as_deref(), Some("42"));
    }

    #[test]
    fn long_lines_and_unwritable_cache() {
        let dir = TempDir::new("session-name-long");
        let path = dir.join("t.jsonl");
        let pad = "custom-title ".repeat(jsonl::CHUNK / 4);
        // 超长行流式解析：带标题的行生效，只在文本中提到 custom-title 的行不生效
        let titled = serde_json::json!({"pad": pad, "type": "custom-title", "customTitle": "long"});
        let mention = serde_json::json!({"type": "user", "text": pad});
        std::fs::write(&path, format!("\u{feff}{titled}\n{mention}\n")).unwrap();
        // 缓存目录是普通文件：读写缓存失败，照常返回结果
        let blocked = dir.write("cache", "");
        assert_eq!(latest_title(&path, &blocked).unwrap().as_deref(), Some("long"));
        let root = dir.join("ok");
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("long"));
        assert_eq!(latest_title(&path, &root).unwrap().as_deref(), Some("long"));
    }
}
