// 本程序的磁盘缓存（$HOME/.cache/statusline/）：JSON 文件的读取与原子写入。

use super::paths;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// 缓存目录下的文件路径，如 `cache::path("git/abcd.json")`
pub fn path(name: &str) -> PathBuf {
    paths::cache_dir().join(name)
}

/// 读取 JSON 缓存（流式解析，不整体读入内存）。文件不存在或内容无法解析（旧版本格式、被截断）视为未命中；
/// 其他 I/O 错误向上报告。
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let file = match fs::File::open(path) {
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

/// 原子写入 JSON 缓存（流式序列化）：创建上级目录，写临时文件后 rename
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    write_with(path, |w| serde_json::to_writer(w, value).map_err(io::Error::from))
}

/// 原子写入任意内容
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, |w| w.write_all(bytes))
}

fn write_with(path: &Path, write: impl FnOnce(&mut io::BufWriter<fs::File>) -> io::Result<()>) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other(format!("缓存路径没有上级目录: {}", path.display())))?;
    fs::create_dir_all(dir)?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = fs::File::create(&tmp)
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

/// 文件修改时间距今的毫秒数（文件不存在时为 None），用于按 TTL 判断缓存是否过期
pub fn age_ms(path: &Path) -> io::Result<Option<i64>> {
    match fs::metadata(path) {
        Ok(meta) => {
            let modified = meta.modified()?;
            let age = std::time::SystemTime::now().duration_since(modified).unwrap_or_default();
            Ok(Some(age.as_millis() as i64))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("statusline-cache-test-{}", std::process::id()));
        let p = dir.join("sub/x.json");
        write_json(&p, &vec![1, 2, 3]).unwrap();
        assert_eq!(read_json::<Vec<i32>>(&p).unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(read_json::<String>(&p).unwrap(), None);
        assert_eq!(read_json::<Vec<i32>>(&dir.join("missing.json")).unwrap(), None);
        assert!(age_ms(&p).unwrap().unwrap() >= 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
