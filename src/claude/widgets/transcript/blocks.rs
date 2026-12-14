// 5 小时计费块（jsonl-blocks.ts、jsonl-cache.ts）：扫描 Claude 配置目录 projects 下的 JSONL，
// 由最近的连续工作推算当前块的起点。结果缓存到块结束为止，有效期内不再扫描。

use super::entry::Ts;
use super::jsonl;
use super::scan::fnv1a;
use crate::claude::context::BlockMetrics;
use crate::claude::{cache, paths};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const BLOCK_MS: i64 = 5 * 3_600_000;
const LOOKBACK_HOURS: [i64; 3] = [10, 20, 48];

#[derive(Serialize, Deserialize)]
struct BlockCache {
    start_ms: i64,
    config_dir: String,
}

/// getCachedBlockMetrics：缓存的块未结束时直接返回（lastActivity 为当前时刻），否则重新扫描并缓存非空结果
pub fn cached_block_metrics(now: i64, cache_root: &Path) -> Option<BlockMetrics> {
    let config_dir = paths::absolute(&paths::claude_config_dir());
    let key = config_dir.to_string_lossy();
    let path = cache_root.join("block").join(format!("{:016x}.json", fnv1a(config_dir.as_os_str().as_bytes())));
    match cache::read_json::<BlockCache>(&path) {
        Ok(Some(c)) if c.config_dir == key && now <= c.start_ms + BLOCK_MS => {
            return Some(BlockMetrics { start_ms: c.start_ms, last_activity_ms: now });
        }
        Ok(_) => {}
        Err(e) => eprintln!("statusline: 读取块缓存 {} 失败: {e}", path.display()),
    }
    let block = find_block(&config_dir, now)?;
    if let Err(e) = cache::write_json(&path, &BlockCache { start_ms: block.start_ms, config_dir: key.into_owned() }) {
        eprintln!("statusline: 写入块缓存 {} 失败: {e}", path.display());
    }
    Some(block)
}

/// 修改时间（Unix 毫秒）
fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
}

/// `<dir>/**/*.jsonl`：跳过以 `.` 开头的目录和文件，跟随符号链接（已访问的目录不重复进入）。
/// 目录读取失败时跳过；普通文件 stat 失败时返回 None（原版整个函数抛错后返回 null）
fn collect_jsonl(dir: &Path, visited: &mut Vec<(u64, u64)>, out: &mut Vec<(PathBuf, i64)>) -> Option<()> {
    let Ok(entries) = fs::read_dir(dir) else { return Some(()) };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.as_bytes();
        if name.starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else { continue };
        let meta = if file_type.is_symlink() {
            match fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            }
        } else if file_type.is_file() || file_type.is_dir() {
            entry.metadata().ok()?
        } else {
            continue;
        };
        if meta.is_dir() {
            let id = (meta.dev(), meta.ino());
            if !visited.contains(&id) {
                visited.push(id);
                collect_jsonl(&path, visited, out)?;
            }
        } else if meta.is_file() && name.ends_with(b".jsonl") {
            out.push((path, mtime_ms(&meta)));
        }
    }
    Some(())
}

/// 文件中带 usage（input/output_tokens 都是数字）、非 sidechain、时间戳为有效字符串的记录时间；读取出错时为空
fn file_timestamps(path: &Path, out: &mut Vec<i64>) {
    let before = out.len();
    let Ok(file) = File::open(path) else { return };
    let read = jsonl::for_each_line(&file, 0, false, |line| {
        let Some(e) = line.entry else { return };
        let Some(u) = e.usage() else { return };
        if u.input.is_none() || u.output.is_none() || e.sidechain {
            return;
        }
        if let Ts::Str(Some(ms)) = e.ts {
            out.push(ms);
        }
    });
    if read.is_err() {
        out.truncate(before);
    }
}

/// findMostRecentBlockStartTime(configDir, 5)
fn find_block(config_dir: &Path, now: i64) -> Option<BlockMetrics> {
    let projects = config_dir.join("projects");
    let mut files = Vec::new();
    let mut visited = Vec::new();
    if let Ok(meta) = fs::metadata(&projects) {
        visited.push((meta.dev(), meta.ino()));
    }
    collect_jsonl(&projects, &mut visited, &mut files)?;
    if files.is_empty() {
        return None;
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.1));

    // 回看窗口逐级扩大，文件集合只增不减，每个文件只读一次
    let mut timestamps: Vec<i64> = Vec::new();
    let mut files_read = 0;
    let mut most_recent: Option<i64> = None;
    let mut work_start: Option<i64> = None;
    for (k, hours) in LOOKBACK_HOURS.iter().enumerate() {
        let cutoff = now - hours * 3_600_000;
        while files_read < files.len() && files[files_read].1 >= cutoff {
            file_timestamps(&files[files_read].0, &mut timestamps);
            files_read += 1;
        }
        if timestamps.is_empty() {
            continue;
        }
        timestamps.sort_unstable_by(|a, b| b.cmp(a));
        let recent = *most_recent.get_or_insert(timestamps[0]);
        if now - recent > BLOCK_MS {
            return None;
        }
        let mut start = recent;
        let mut found_gap = false;
        for pair in timestamps.windows(2) {
            if pair[0] - pair[1] >= BLOCK_MS {
                found_gap = true;
                break;
            }
            start = pair[1];
        }
        work_start = Some(start);
        if found_gap || k == LOOKBACK_HOURS.len() - 1 {
            break;
        }
    }
    let (most_recent, work_start) = (most_recent?, work_start?);

    // 从连续工作起点开始按升序划分块：超过当前块终点的时间戳开启新块，起点取 UTC 整点
    let mut current: Option<(i64, i64)> = None;
    for &t in timestamps.iter().rev().filter(|&&t| t >= work_start) {
        if current.is_none_or(|(_, end)| t > end) {
            let start = t - t.rem_euclid(3_600_000);
            let block = (start, start + BLOCK_MS);
            current = Some(block);
            // 块由其中的时间戳开启，所以必然有活动；第一个包含当前时刻的块即为结果
            if now >= block.0 && now <= block.1 {
                return Some(BlockMetrics { start_ms: block.0, last_activity_ms: most_recent });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::time;

    fn line(ts: &str, extra: &str) -> String {
        format!(r#"{{"timestamp":"{ts}","message":{{"usage":{{"input_tokens":1,"output_tokens":1}}}}{extra}}}"#)
    }

    #[test]
    fn finds_block_start_from_continuous_work() {
        let root = std::env::temp_dir().join(format!("statusline-blocks-{}", std::process::id()));
        let p = root.join("projects");
        fs::create_dir_all(p.join("a/sub")).unwrap();
        fs::create_dir_all(p.join(".hidden")).unwrap();
        let now = time::parse_iso("2026-01-01T12:00:00Z").unwrap();
        let iso = |ms: i64| time::to_iso(ms);
        // 连续工作从 08:40 开始（与更早的 01:00 间隔超过 5 小时）
        fs::write(
            p.join("a/x.jsonl"),
            [line(&iso(now - 11 * 3_600_000), ""), line(&iso(now - 3 * 3_600_000 - 20 * 60_000), ""), line(&iso(now - 600_000), "")]
                .join("\n"),
        )
        .unwrap();
        // sidechain、缺 output_tokens、隐藏目录、非 .jsonl 都不计
        fs::write(p.join("a/sub/y.jsonl"), line(&iso(now - 4 * 3_600_000), r#","isSidechain":true"#)).unwrap();
        fs::write(p.join(".hidden/z.jsonl"), line(&iso(now - 4 * 3_600_000), "")).unwrap();
        fs::write(p.join("a/w.txt"), line(&iso(now - 4 * 3_600_000), "")).unwrap();
        let b = find_block(&root, now).unwrap();
        assert_eq!(iso(b.start_ms), "2026-01-01T08:00:00.000Z");
        assert_eq!(b.last_activity_ms, now - 600_000);
        // 最近活动超过 5 小时
        assert_eq!(find_block(&root, now + 6 * 3_600_000), None);
        // 块从 08:00 到 13:00；13:30 时仍在连续工作范围内，但当前时刻不在任何块中
        assert_eq!(find_block(&root, now + 90 * 60_000), None);
        assert_eq!(find_block(&root.join("none"), now), None);
        fs::remove_dir_all(&root).unwrap();
    }
}
