// Claude transcript 与 Codex rollout 共用的增量读取进度。
use serde::{Deserialize, Serialize};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};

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

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    path: String,
    dev: u64,
    ino: u64,
    size: u64,
    changed: (i64, i64),
    pub offset: u64,
    fp: u64,
}

impl Progress {
    pub fn new(path: String, file: &File, meta: &Metadata, offset: u64) -> io::Result<Self> {
        Ok(Self {
            path,
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            offset,
            fp: fingerprint(file, offset)?,
        })
    }

    pub fn matches(&self, path: &str, file: &File, meta: &Metadata) -> bool {
        self.path == path && self.dev == meta.dev() && self.ino == meta.ino()
            && self.offset <= meta.len()
            // 等长改写也可能只改动文件中段。
            && (meta.len() > self.size || (meta.len() == self.size && self.changed == (meta.ctime(), meta.ctime_nsec())))
            && fingerprint(file, self.offset).ok() == Some(self.fp)
    }
}
