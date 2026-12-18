// Claude transcript 与 Codex rollout 共用的增量读取进度。
use serde::{Deserialize, Serialize};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

const FINGERPRINT_LEN: usize = 64;

pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// 文件追加时只核对已处理区间首尾各 64 字节，避免每次重读整个文件。
fn fingerprint(file: &File, offset: u64) -> io::Result<u64> {
    let len = (offset as usize).min(FINGERPRINT_LEN);
    let mut buf = [0u8; 2 * FINGERPRINT_LEN];
    file.read_exact_at(&mut buf[..len], 0)?;
    file.read_exact_at(&mut buf[len..2 * len], offset - len as u64)?;
    Ok(fnv1a(&buf[..2 * len]))
}

/// 同时识别原子替换、原地改写和追加。时间戳使用文件系统提供的纳秒精度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    changed: (i64, i64),
    #[serde(default)]
    modified: (i64, i64),
}

impl FileStamp {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
        }
    }

    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        match fs::metadata(path) {
            Ok(meta) => Ok(Some(Self::of(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn mtime_ms(&self) -> i64 {
        self.modified.0 * 1000 + self.modified.1 / 1_000_000
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    path: String,
    #[serde(flatten)]
    stamp: FileStamp,
    pub offset: u64,
    fp: u64,
}

impl Progress {
    pub fn new(path: String, file: &File, meta: &Metadata, offset: u64) -> io::Result<Self> {
        Ok(Self { path, stamp: FileStamp::of(meta), offset, fp: fingerprint(file, offset)? })
    }

    /// size 含尚未写完的记录，offset 仅到最后一个已处理的记录。
    pub fn unchanged(&self, path: &str, meta: &Metadata) -> bool {
        self.path == path && self.stamp == FileStamp::of(meta)
    }

    pub fn matches(&self, path: &str, file: &File, meta: &Metadata) -> bool {
        let appended = meta.len() > self.stamp.size && meta.dev() == self.stamp.dev && meta.ino() == self.stamp.ino;
        self.path == path
            && self.offset <= meta.len()
            && (self.stamp == FileStamp::of(meta) || appended)
            && fingerprint(file, self.offset).ok() == Some(self.fp)
    }
}
