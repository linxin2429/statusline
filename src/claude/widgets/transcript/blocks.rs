// 5 小时计费块（jsonl-blocks.ts、jsonl-cache.ts）：扫描 Claude 配置目录 projects 下的 JSONL，
// 由最近的连续工作推算当前块的起点。有活动块时结果缓存到块结束为止，有效期内不再扫描；
// 没有活动块时缓存 JSONL 集合的状态，集合不变时只遍历目录、不解析文件。

use super::entry::Ts;
use super::jsonl;
use crate::claude::cache::{self, fnv1a};
use crate::claude::context::BlockMetrics;
use crate::claude::paths;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const BLOCK_MS: i64 = 5 * 3_600_000;
const LOOKBACK_HOURS: [i64; 3] = [10, 20, 48];

#[derive(Serialize, Deserialize)]
struct BlockCache {
    config_dir: String,
    result: Cached,
}

#[derive(Serialize, Deserialize)]
enum Cached {
    /// 活动块的起点
    Active(i64),
    /// 没有活动块时的 JSONL 集合状态
    Idle(Idle),
}

#[derive(Clone)]
struct Jsonl {
    path: PathBuf,
    mtime: i64,
    stamp: u64,
}

/// 文件集合不变且未越过回看窗口边界时复用完整扫描的空结果。
#[derive(Serialize, Deserialize)]
struct Idle {
    files: usize,
    signature: u64,
    /// 之后最早有文件移出某个回看窗口的时刻
    until_ms: i64,
}

fn signature(files: &[Jsonl]) -> u64 {
    // 目录遍历顺序不固定，扫描时还会按时间排序。
    files.iter().fold(0u64, |s, f| s.wrapping_add(f.stamp))
}

impl Idle {
    /// 有修改时间晚于 now 的文件（时钟回拨，可能含有未来的时间戳）时不缓存
    fn of(files: &[Jsonl], now: i64) -> Option<Idle> {
        if files.iter().any(|f| f.mtime > now) {
            return None;
        }
        // 文件在 mtime + 回看小时数之后移出该窗口
        let until_ms = files
            .iter()
            .flat_map(|f| LOOKBACK_HOURS.iter().map(move |h| f.mtime + h * 3_600_000))
            .filter(|&t| t >= now)
            .min()
            .unwrap_or(i64::MAX);
        Some(Idle { files: files.len(), signature: signature(files), until_ms })
    }

    fn still_idle(&self, files: &[Jsonl], now: i64) -> bool {
        self.files == files.len() && self.signature == signature(files) && now <= self.until_ms
    }
}

/// getCachedBlockMetrics：缓存的块未结束时直接返回（lastActivity 为当前时刻），否则重新扫描并缓存结果
pub fn cached_block_metrics(now: i64, cache_root: &Path) -> io::Result<Option<BlockMetrics>> {
    let config_dir = paths::absolute(&paths::claude_config_dir());
    let path = cache_root.join("block").join(format!("{:016x}.json", fnv1a(config_dir.as_os_str().as_bytes())));
    block_with_cache(&config_dir, now, &path)
}

fn block_with_cache(config_dir: &Path, now: i64, cache_path: &Path) -> io::Result<Option<BlockMetrics>> {
    let key = config_dir.to_string_lossy();
    let cached = cache::load::<BlockCache>(cache_path).filter(|c| c.config_dir == key).map(|c| c.result);
    if let Some(Cached::Active(start_ms)) = cached
        && now <= start_ms + BLOCK_MS
    {
        return Ok(Some(BlockMetrics { start_ms, last_activity_ms: now }));
    }
    let mut files = list_jsonl(config_dir)?;
    if let Some(Cached::Idle(idle)) = &cached
        && idle.still_idle(&files, now)
    {
        return Ok(None);
    }
    let block = find_block(&mut files, now)?;
    let result = match &block {
        Some(b) => Some(Cached::Active(b.start_ms)),
        None => Idle::of(&files, now).map(Cached::Idle),
    };
    if let Some(result) = result {
        cache::store(cache_path, &BlockCache { config_dir: key.into_owned(), result });
    }
    Ok(block)
}

/// 修改时间（Unix 毫秒）
fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
}

/// 错误信息带上出错的路径
fn at(path: &Path) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("读取 {} 失败: {e}", path.display()))
}

/// `<dir>/**/*.jsonl`：跳过以 `.` 开头的目录和文件，跟随符号链接（已访问的目录不重复进入）。
/// 枚举失败时不能根据部分文件推断活动块。
fn collect_jsonl(dir: &Path, visited: &mut HashSet<(u64, u64)>, out: &mut Vec<Jsonl>) -> io::Result<()> {
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        let entry = entry.map_err(at(dir))?;
        let name = entry.file_name();
        let name = name.as_bytes();
        if name.starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type().map_err(at(&path))?;
        let meta = if file_type.is_symlink() {
            match fs::metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(at(&path)(e)),
            }
        } else if file_type.is_file() || file_type.is_dir() {
            entry.metadata().map_err(at(&path))?
        } else {
            continue;
        };
        if meta.is_dir() {
            if visited.insert((meta.dev(), meta.ino())) {
                collect_jsonl(&path, visited, out)?;
            }
        } else if meta.is_file() && name.ends_with(b".jsonl") {
            let mut hash = DefaultHasher::new();
            (&path, meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()).hash(&mut hash);
            out.push(Jsonl { path, mtime: mtime_ms(&meta), stamp: hash.finish() });
        }
    }
    Ok(())
}

/// 文件中带 usage（input/output_tokens 都是数字）、非 sidechain、时间戳为有效字符串的记录时间。
fn file_timestamps(path: &Path, out: &mut Vec<i64>) -> io::Result<()> {
    let file = File::open(path)?;
    jsonl::for_each_line(&file, 0, false, |line| {
        let Some(e) = line.entry else { return };
        let Some(u) = e.usage() else { return };
        if u.input.is_none() || u.output.is_none() || e.sidechain {
            return;
        }
        if let Ts::Str(Some(ms)) = e.ts {
            out.push(ms);
        }
    })?;
    Ok(())
}

/// `<configDir>/projects` 尚未创建是正常空结果。
fn list_jsonl(config_dir: &Path) -> io::Result<Vec<Jsonl>> {
    let projects = config_dir.join("projects");
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    let meta = match fs::metadata(&projects) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(files),
        Err(e) => return Err(at(&projects)(e)),
    };
    visited.insert((meta.dev(), meta.ino()));
    collect_jsonl(&projects, &mut visited, &mut files)?;
    Ok(files)
}

/// findMostRecentBlockStartTime(configDir, 5)，files 来自 list_jsonl
fn find_block(files: &mut [Jsonl], now: i64) -> io::Result<Option<BlockMetrics>> {
    if files.is_empty() {
        return Ok(None);
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.mtime));

    // 回看窗口逐级扩大，文件集合只增不减，每个文件只读一次
    let mut timestamps: Vec<i64> = Vec::new();
    let mut files_read = 0;
    let mut most_recent: Option<i64> = None;
    let mut work_start: Option<i64> = None;
    for (k, hours) in LOOKBACK_HOURS.iter().enumerate() {
        let cutoff = now - hours * 3_600_000;
        while files_read < files.len() && files[files_read].mtime >= cutoff {
            let path = &files[files_read].path;
            file_timestamps(path, &mut timestamps).map_err(at(path))?;
            files_read += 1;
        }
        if timestamps.is_empty() {
            continue;
        }
        timestamps.sort_unstable_by(|a, b| b.cmp(a));
        let recent = *most_recent.get_or_insert(timestamps[0]);
        if now - recent > BLOCK_MS {
            return Ok(None);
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
    let (Some(most_recent), Some(work_start)) = (most_recent, work_start) else { return Ok(None) };

    // 从连续工作起点开始按升序划分块：超过当前块终点的时间戳开启新块，起点取 UTC 整点
    let mut current: Option<(i64, i64)> = None;
    for &t in timestamps.iter().rev().filter(|&&t| t >= work_start) {
        if current.is_none_or(|(_, end)| t > end) {
            let start = t - t.rem_euclid(3_600_000);
            let block = (start, start + BLOCK_MS);
            current = Some(block);
            // 块由其中的时间戳开启，所以必然有活动；第一个包含当前时刻的块即为结果
            if now >= block.0 && now <= block.1 {
                return Ok(Some(BlockMetrics { start_ms: block.0, last_activity_ms: most_recent }));
            }
        }
    }
    Ok(None)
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
        let b = block_at(&root, now).unwrap();
        assert_eq!(iso(b.start_ms), "2026-01-01T08:00:00.000Z");
        assert_eq!(b.last_activity_ms, now - 600_000);
        // 最近活动超过 5 小时
        assert_eq!(block_at(&root, now + 6 * 3_600_000), None);
        // 块从 08:00 到 13:00；13:30 时仍在连续工作范围内，但当前时刻不在任何块中
        assert_eq!(block_at(&root, now + 90 * 60_000), None);
        assert_eq!(block_at(&root.join("none"), now), None);
        fs::remove_dir_all(&root).unwrap();
    }

    fn block_at(config_dir: &Path, now: i64) -> Option<BlockMetrics> {
        find_block(&mut list_jsonl(config_dir).unwrap(), now).unwrap()
    }

    fn write_at(path: &Path, content: &str, mtime_ms: i64) {
        fs::write(path, content).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(mtime_ms as u64);
        File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn incomplete_scan_cannot_be_cached() {
        let root = crate::sys::testing::temp_dir("incomplete-scan");
        let projects = root.join("projects");
        fs::create_dir(&projects).unwrap();
        let path = projects.join("entry.jsonl");
        let now = crate::sys::now_ms();
        let mut files = [Jsonl { path: path.clone(), mtime: now, stamp: 0 }];
        assert!(find_block(&mut files, now).is_err());
        fs::create_dir(&path).unwrap();
        assert!(find_block(&mut files, now).is_err());
        fs::remove_dir(&path).unwrap();
        write_at(&path, &line(&time::to_iso(now), ""), now);
        assert!(find_block(&mut files, now).unwrap().is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_result_cached_until_new_activity() {
        let root = std::env::temp_dir().join(format!("statusline-blocks-idle-{}", std::process::id()));
        let p = root.join("projects/a");
        fs::create_dir_all(&p).unwrap();
        let cache_path = root.join("cache/block.json");
        let now = time::parse_iso("2026-01-01T12:00:00Z").unwrap();
        let iso = |ms: i64| time::to_iso(ms);
        let old = now - 6 * 3_600_000;
        write_at(&p.join("x.jsonl"), &line(&iso(old), ""), old);
        assert_eq!(block_with_cache(&root, now, &cache_path).unwrap(), None);
        // 替换文件并保留 mtime，旧的空结果也应失效。
        let recent = line(&iso(now - 600_000), "");
        write_at(&p.join("new"), &recent, old);
        fs::rename(p.join("new"), p.join("x.jsonl")).unwrap();
        let b = block_with_cache(&root, now, &cache_path).unwrap().unwrap();
        assert_eq!(iso(b.start_ms), "2026-01-01T11:00:00.000Z");
        assert_eq!(block_with_cache(&root, now + 60_000, &cache_path).unwrap().map(|b| b.start_ms), Some(b.start_ms));
        // 块结束后重新扫描：没有活动块
        let later = now + 6 * 3_600_000;
        assert_eq!(block_with_cache(&root, later, &cache_path).unwrap(), None);
        // 新增文件（修改时间不是最新）也使缓存失效
        write_at(&p.join("y.jsonl"), &line(&iso(later - 60_000), ""), now - 3 * 3_600_000);
        assert_eq!(
            block_with_cache(&root, later, &cache_path).unwrap().map(|b| iso(b.start_ms)).as_deref(),
            Some("2026-01-01T17:00:00.000Z")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn idle_state_expires_when_lookback_window_changes() {
        let now = 100 * 3_600_000;
        let file = |path: &str, mtime| Jsonl { path: path.into(), mtime, stamp: fnv1a(path.as_bytes()) };
        let files = vec![file("a", now - 6 * 3_600_000), file("b", now - 15 * 3_600_000)];
        let idle = Idle::of(&files, now).unwrap();
        // a 在 4 小时后移出 10 小时窗口；b 已在 10 小时窗口外，5 小时后移出 20 小时窗口
        assert_eq!((idle.files, idle.until_ms), (2, now + 4 * 3_600_000));
        assert!(idle.still_idle(&files, now + 4 * 3_600_000));
        assert!(!idle.still_idle(&files, now + 4 * 3_600_000 + 1));
        assert!(!idle.still_idle(&files[..1], now));
        // 文件数不变，但较早的文件被更新的文件替换
        assert!(!idle.still_idle(&[files[0].clone(), file("c", now - 14 * 3_600_000)], now));
        // 修改时间晚于当前时刻时不缓存
        assert!(Idle::of(&[file("c", now + 1)], now).is_none());
        let empty = Idle::of(&[], now).unwrap();
        assert!(empty.still_idle(&[], now + 1_000 * 3_600_000));
    }
}
