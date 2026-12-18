// 磁盘缓存：JSON 文件的读取与原子写入、过期清理、增量扫描的断点（Resumable 信封）、键哈希与文件时间。
// 缓存只用来加速，读写失败写 stderr 日志后按未命中或跳过处理，不影响渲染结果。
// 缓存可能含有从受保护文件复制出的内容（账户邮箱、会话标题），目录按 0700、文件按 0600 创建。

pub use crate::progress::fnv1a;
use crate::progress::{FileStamp, Progress};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 长期未更新的缓存文件在同目录新建缓存时清理
const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);

/// 按绝对路径分文件的缓存位置：`<root>/<dir>/<fnv1a(key):016x>.json`
pub fn keyed_path(root: &Path, dir: &str, key: &Path) -> PathBuf {
    root.join(dir).join(format!("{:016x}.json", fnv1a(key.as_os_str().as_bytes())))
}

/// sha256 十六进制的前 16 位（依次哈希各段）
pub fn sha256_hex16(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 修改时间（Unix 毫秒，向下取整）
pub fn mtime_ms(meta: &Metadata) -> i64 {
    meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
}

/// 递归创建目录，新建的各级目录为 0700
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// 增量扫描缓存的信封：格式版本、已处理到的进度（含前缀指纹）与扫描状态
#[derive(Serialize, Deserialize)]
struct Resumable<T> {
    v: u32,
    progress: Progress,
    state: T,
}

/// 一个被增量扫描的文件与它的缓存。缓存键是文件的字面规范化绝对路径，文件本身另由 inode 与前缀指纹校验
pub struct Incremental<'a> {
    cache_file: PathBuf,
    key: String,
    file: &'a File,
    meta: &'a Metadata,
    version: u32,
}

impl<'a> Incremental<'a> {
    /// 缓存放在 `<cache_root>/<dir>/` 下，按 `abs` 分文件；`version` 不同的缓存视为未命中
    pub fn new(cache_root: &Path, dir: &str, abs: &Path, file: &'a File, meta: &'a Metadata, version: u32) -> Self {
        Incremental { cache_file: keyed_path(cache_root, dir, abs), key: abs.to_string_lossy().into_owned(), file, meta, version }
    }

    /// 上次保存的 (偏移, 状态)；缓存缺失、版本不同，或文件被替换、截短、改写时为 None
    pub fn resume<T: DeserializeOwned>(&self) -> Option<(u64, T)> {
        let r = load::<Resumable<T>>(&self.cache_file)?;
        (r.v == self.version && r.progress.matches(&self.key, self.file, self.meta)).then_some((r.progress.offset, r.state))
    }

    /// 从 `start` 扫描到 `offset`（完整行之后）时保存状态；没有新的完整行时不写。
    /// 计算前缀指纹的读取错误向上报告，写缓存失败只写日志
    pub fn commit<T: Serialize>(&self, start: u64, offset: u64, state: &T) -> io::Result<()> {
        if offset == start {
            return Ok(());
        }
        let progress = Progress::new(self.key.clone(), self.file, self.meta, offset)?;
        store(&self.cache_file, &Resumable { v: self.version, progress, state });
        Ok(())
    }
}

/// 读取 JSON 缓存（流式解析，不整体读入内存）。文件不存在或内容无法解析（旧版本格式、被截断）视为未命中；
/// 其他 I/O 错误写日志后同样视为未命中
pub fn load<T: DeserializeOwned>(path: &Path) -> Option<T> {
    read_json(path).unwrap_or_else(|e| {
        eprintln!("statusline: 读取缓存 {} 失败: {e}", path.display());
        None
    })
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match File::open(path) {
        Ok(f) => parse_json(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 用同一描述符取版本和内容，损坏的 JSON 也保留版本用于有条件地替换。
pub fn read_stamped<T: DeserializeOwned>(path: &Path) -> io::Result<(Option<FileStamp>, Option<T>)> {
    match File::open(path) {
        Ok(f) => Ok((Some(FileStamp::of(&f.metadata()?)), parse_json(f)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((None, None)),
        Err(e) => Err(e),
    }
}

fn parse_json<T: DeserializeOwned>(file: File) -> io::Result<Option<T>> {
    match serde_json::from_reader(io::BufReader::new(file)) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.is_io() => Err(e.into()),
        Err(_) => Ok(None),
    }
}

/// 原子写入 JSON 缓存（流式序列化），失败写日志后跳过。新建缓存文件时顺带清理同目录下长期未更新的缓存
pub fn store<T: Serialize>(path: &Path, value: &T) {
    if let Err(e) = store_json(path, value, fs::symlink_metadata(path).is_err()) {
        eprintln!("statusline: 写入缓存 {} 失败: {e}", path.display());
    }
}

fn store_json<T: Serialize>(path: &Path, value: &T, fresh: bool) -> io::Result<File> {
    let file = write_with(path, |w| serde_json::to_writer(w, value).map_err(io::Error::from))?;
    if fresh && let Some(dir) = path.parent() {
        prune_stale(dir, path);
    }
    Ok(file)
}

/// Git 查询可能跨越另一次刷新。只在提交时对目录加锁，其他进程已换过文件则放弃这次写入。
pub fn store_if_current<T: Serialize>(path: &Path, expected: Option<FileStamp>, value: &T) -> io::Result<Option<FileStamp>> {
    let dir = path.parent().ok_or_else(|| io::Error::other("缓存路径没有上级目录"))?;
    ensure_private_dir(dir)?;
    let guard = File::open(dir)?;
    match guard.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    if FileStamp::read(path)? != expected {
        return Ok(None);
    }
    let file = store_json(path, value, expected.is_none())?;
    Ok(Some(FileStamp::of(&file.metadata()?)))
}

/// 原子写入任意内容，失败写日志后跳过；不清理同目录的其他文件
pub fn store_bytes(path: &Path, bytes: &[u8]) {
    if let Err(e) = write_atomic(path, bytes) {
        eprintln!("statusline: 写入缓存 {} 失败: {e}", path.display());
    }
}

/// 原子写入任意内容，错误由调用方处理
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, |w| w.write_all(bytes)).map(drop)
}

/// 创建上级目录（新建的各级目录为 0700），写 0600 的临时文件后 rename
fn write_with(path: &Path, write: impl FnOnce(&mut io::BufWriter<&File>) -> io::Result<()>) -> io::Result<File> {
    let dir = path.parent().ok_or_else(|| io::Error::other(format!("缓存路径没有上级目录: {}", path.display())))?;
    ensure_private_dir(dir)?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    // 同 pid 的旧进程异常退出时可能留下临时文件；删除失败时由下面的 create_new 报告
    let _ = fs::remove_file(&tmp);
    let result = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|f| {
        let mut w = io::BufWriter::new(&f);
        write(&mut w)?;
        w.flush()?;
        drop(w);
        fs::rename(&tmp, path)?;
        Ok(f)
    });
    if result.is_err() {
        // 清理失败不影响原始错误
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 删除目录中长期未更新的缓存文件（不进入子目录）
fn prune_stale(dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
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

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::os::unix::fs::PermissionsExt;

    /// 把文件修改时间设为一年前
    pub fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
        File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn round_trip_and_permissions() {
        let tmp = TempDir::new("cache");
        // 缓存目录由 store 新建
        let dir = tmp.join("c");
        let p = dir.join("sub/x.json");
        store(&p, &vec![1, 2, 3]);
        assert_eq!(load::<Vec<i32>>(&p), Some(vec![1, 2, 3]));
        assert_eq!(load::<String>(&p), None);
        assert_eq!(load::<Vec<i32>>(&dir.join("missing.json")), None);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("sub")), mode(&p)), (0o700, 0o700, 0o600));
    }

    #[test]
    fn unwritable_cache_is_skipped() {
        let tmp = TempDir::new("cache-ro");
        // 上级是普通文件：创建目录失败，读写都按未命中或跳过处理
        let p = tmp.write("c", "").join("x.json");
        store(&p, &1);
        assert_eq!(load::<i32>(&p), None);
    }

    #[test]
    fn failed_write_or_rename_cleans_up_and_allows_retry() {
        let dir = TempDir::new("cache-retry");
        let path = dir.write("cache", "old");
        let error = write_with(&path, |w| {
            w.write_all(&[b'x'; 16384])?;
            Err(io::Error::other("interrupted"))
        });
        assert_eq!(error.unwrap_err().to_string(), "interrupted");
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(store_if_current(&path, FileStamp::read(&path).unwrap(), &2).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir(&path).unwrap();
        let stamp = store_if_current(&path, None, &3).unwrap().unwrap();
        assert_eq!(read_stamped::<i32>(&path).unwrap(), (Some(stamp), Some(3)));
    }

    #[test]
    fn helpers() {
        assert_eq!(sha256_hex16(&[b"abc"]), "ba7816bf8f01cfea");
        assert_eq!(sha256_hex16(&[b"a", b"bc"]), "ba7816bf8f01cfea");
        assert_eq!(keyed_path(Path::new("/r"), "d", Path::new("/x")), PathBuf::from(format!("/r/d/{:016x}.json", fnv1a(b"/x"))));
    }

    #[test]
    fn resumable_rejects_rewritten_prefix() {
        use std::os::unix::fs::FileExt;
        let tmp = TempDir::new("cache-resume");
        let path = tmp.write("t.jsonl", "aaaa\n");
        let root = tmp.join("c");
        let file = File::open(&path).unwrap();
        let resume = |version| {
            let meta = file.metadata().unwrap();
            Incremental::new(&root, "d", &path, &file, &meta, version).resume::<String>()
        };
        let meta = file.metadata().unwrap();
        let inc = Incremental::new(&root, "d", &path, &file, &meta, 1);
        // 没有新的完整行时不写
        inc.commit(0, 0, &"s".to_string()).unwrap();
        assert_eq!(resume(1), None);
        inc.commit(0, 5, &"s".to_string()).unwrap();
        assert_eq!(resume(1), Some((5, "s".to_string())));
        assert_eq!(resume(2), None);
        // 追加：仍然命中
        let writer = OpenOptions::new().write(true).open(&path).unwrap();
        writer.write_all_at(b"tail\n", 5).unwrap();
        assert_eq!(resume(1), Some((5, "s".to_string())));
        // 同一 inode 上改写已处理的前缀并变长：指纹不一致
        writer.write_all_at(b"bbbb\nmore\n", 0).unwrap();
        assert_eq!(resume(1), None);
    }

    #[test]
    fn new_cache_prunes_stale_files() {
        let tmp = TempDir::new("cache-prune");
        let dir = tmp.join("c");
        let (old, kept, fresh) = (dir.join("old.json"), dir.join("kept.json"), dir.join("new.json"));
        store(&old, &1);
        store(&kept, &2);
        fs::create_dir(dir.join("sub")).unwrap();
        age(&old);
        // 已存在的缓存更新时不清理
        store(&kept, &3);
        assert!(old.exists());
        store(&fresh, &4);
        assert!(!old.exists());
        assert!(kept.exists() && fresh.exists() && dir.join("sub").is_dir());
    }
}
