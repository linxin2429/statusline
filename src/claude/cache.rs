// 本程序的磁盘缓存（$HOME/.cache/statusline/）：JSON 文件的读取与原子写入、过期清理、内容指纹。
// 缓存只用来加速，读写失败写 stderr 日志后按未命中或跳过处理，不影响渲染结果。
// 缓存可能含有从受保护文件复制出的内容（账户邮箱、会话标题），目录按 0700、文件按 0600 创建。

use super::paths;
pub use crate::progress::{Progress, fnv1a};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 长期未更新的缓存文件在同目录新建缓存时清理
const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);

/// 缓存目录下的文件路径，如 `cache::path("git/abcd.json")`
pub fn path(name: &str) -> PathBuf {
    paths::cache_dir().join(name)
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
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match serde_json::from_reader(io::BufReader::new(file)) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.is_io() => Err(e.into()),
        Err(_) => Ok(None),
    }
}

/// 原子写入 JSON 缓存（流式序列化），失败写日志后跳过。新建缓存文件时顺带清理同目录下长期未更新的缓存
pub fn store<T: Serialize>(path: &Path, value: &T) {
    let fresh = fs::symlink_metadata(path).is_err();
    match write_with(path, |w| serde_json::to_writer(w, value).map_err(io::Error::from)) {
        Err(e) => eprintln!("statusline: 写入缓存 {} 失败: {e}", path.display()),
        Ok(()) if fresh => {
            if let Some(dir) = path.parent() {
                prune_stale(dir, path);
            }
        }
        Ok(()) => {}
    }
}

/// 原子写入任意内容，错误由调用方处理
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, |w| w.write_all(bytes))
}

/// 创建上级目录（新建的各级目录为 0700），写 0600 的临时文件后 rename
fn write_with(path: &Path, write: impl FnOnce(&mut io::BufWriter<File>) -> io::Result<()>) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other(format!("缓存路径没有上级目录: {}", path.display())))?;
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    // 同 pid 的旧进程异常退出时可能留下临时文件；删除失败时由下面的 create_new 报告
    let _ = fs::remove_file(&tmp);
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|f| {
            let mut w = io::BufWriter::new(f);
            write(&mut w)?;
            w.flush()
        })
        .and_then(|()| fs::rename(&tmp, path));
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
    use std::os::unix::fs::PermissionsExt;

    /// 把文件修改时间设为一年前
    pub fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
        File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn round_trip_and_permissions() {
        let dir = std::env::temp_dir().join(format!("statusline-cache-test-{}", std::process::id()));
        let p = dir.join("sub/x.json");
        store(&p, &vec![1, 2, 3]);
        assert_eq!(load::<Vec<i32>>(&p), Some(vec![1, 2, 3]));
        assert_eq!(load::<String>(&p), None);
        assert_eq!(load::<Vec<i32>>(&dir.join("missing.json")), None);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("sub")), mode(&p)), (0o700, 0o700, 0o600));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unwritable_cache_is_skipped() {
        let dir = std::env::temp_dir().join(format!("statusline-cache-ro-{}", std::process::id()));
        // 上级是普通文件：创建目录失败，读写都按未命中或跳过处理
        fs::write(&dir, "").unwrap();
        let p = dir.join("x.json");
        store(&p, &1);
        assert_eq!(load::<i32>(&p), None);
        fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn new_cache_prunes_stale_files() {
        let dir = std::env::temp_dir().join(format!("statusline-cache-prune-{}", std::process::id()));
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
        fs::remove_dir_all(&dir).unwrap();
    }
}
