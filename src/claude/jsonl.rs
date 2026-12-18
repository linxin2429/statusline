// JSONL 文件的流式读取原语：带 EINTR 重试的定位读取、文件区间 Reader（跳过开头 BOM），
// 以及按标记字节串筛选候选行的增量扫描。扫描用 64 KiB 缓冲，只有含标记的行才回读解析，内存与行长无关。

use super::fmt::js_trim;
use super::json;
use serde::de::DeserializeSeed;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;

pub const CHUNK: usize = 64 * 1024;
pub const BOM: &[u8] = b"\xEF\xBB\xBF";

/// 从 offset 读满 buf 或读到文件末尾，返回读到的字节数
pub fn read_full_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read_at(&mut buf[n..], offset + n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// 文件区间 [pos, end) 上的 Reader，借用外部缓冲区
struct RangeReader<'a> {
    file: &'a File,
    pos: u64,
    end: u64,
    buf: &'a mut [u8],
    at: usize,
    len: usize,
}

impl Read for RangeReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.len {
            let want = (self.end - self.pos).min(self.buf.len() as u64) as usize;
            if want == 0 {
                return Ok(0);
            }
            let n = read_full_at(self.file, &mut self.buf[..want], self.pos)?;
            if n == 0 {
                return Ok(0);
            }
            self.pos += n as u64;
            self.at = 0;
            self.len = n;
        }
        let k = out.len().min(self.len - self.at);
        out[..k].copy_from_slice(&self.buf[self.at..self.at + k]);
        self.at += k;
        Ok(k)
    }
}

/// 文件区间 [start, end) 上的 Reader，从文件开头读时跳过 BOM。buf 用作读缓冲
pub fn range_reader<'a>(file: &'a File, start: u64, end: u64, buf: &'a mut [u8]) -> io::Result<impl Read + 'a> {
    let mut head = [0u8; 3];
    let body = if start == 0 && end >= 3 && read_full_at(file, &mut head, 0)? == 3 && head == BOM { 3 } else { start };
    Ok(RangeReader { file, pos: body, end, buf, at: 0, len: 0 })
}

/// 逐字节查找固定字节串的 KMP 匹配器
pub(super) struct Kmp {
    needle: &'static [u8],
    /// 失配表：table[i] 为 needle[..=i] 最长的相等真前缀与后缀的长度
    table: Vec<usize>,
    state: usize,
}

impl Kmp {
    pub(super) fn new(needle: &'static [u8]) -> Self {
        assert!(!needle.is_empty(), "标记不能为空");
        let mut table = vec![0usize; needle.len()];
        let mut k = 0;
        for i in 1..needle.len() {
            while k > 0 && needle[i] != needle[k] {
                k = table[k - 1];
            }
            if needle[i] == needle[k] {
                k += 1;
            }
            table[i] = k;
        }
        Kmp { needle, table, state: 0 }
    }

    /// 送入一个字节，刚好匹配完整个标记时为 true
    pub(super) fn feed(&mut self, b: u8) -> bool {
        while self.state > 0 && b != self.needle[self.state] {
            self.state = self.table[self.state - 1];
        }
        if b == self.needle[self.state] {
            self.state += 1;
            if self.state == self.needle.len() {
                self.state = 0;
                return true;
            }
        }
        false
    }

    fn reset(&mut self) {
        self.state = 0;
    }
}

/// 从 start 扫描到文件末尾，对每个含 needle 的行调用 `on_line(行首, 行尾, 是否以换行结尾)`（行尾不含换行符）；
/// 文件末尾没有换行的行以 complete = false 最后报告一次。返回最后一个完整行之后的偏移（可作为下次的起点）
pub fn for_each_marked_line(
    file: &File,
    start: u64,
    needle: &'static [u8],
    mut on_line: impl FnMut(u64, u64, bool) -> io::Result<()>,
) -> io::Result<u64> {
    let mut kmp = Kmp::new(needle);
    let mut buf = vec![0u8; CHUNK];
    let (mut pos, mut line_start, mut marked) = (start, start, false);
    loop {
        let n = read_full_at(file, &mut buf, pos)?;
        if n == 0 {
            break;
        }
        for (i, &b) in buf[..n].iter().enumerate() {
            if b == b'\n' {
                let end = pos + i as u64;
                if marked {
                    on_line(line_start, end, true)?;
                }
                line_start = end + 1;
                marked = false;
                kmp.reset();
            } else if !marked {
                marked = kmp.feed(b);
            }
        }
        pos += n as u64;
    }
    if marked {
        on_line(line_start, pos, false)?;
    }
    Ok(line_start)
}

/// 组合扫描直接借用块内的候选行；单独筛选和超长行按文件区间读取。
pub enum LineJson<'a> {
    Slice(&'a [u8]),
    Range(&'a File, u64, u64, &'a mut Vec<u8>),
}

impl LineJson<'_> {
    /// 不超过一个块的行与原版一样先 JS trim 再解析；更长的行流式解析（只跳过 JSON 空白与开头的 BOM）。
    pub fn parse<T, S>(&mut self, seed: S) -> io::Result<Option<T>>
    where
        S: for<'de> DeserializeSeed<'de, Value = T>,
    {
        let bytes = match self {
            Self::Slice(bytes) => *bytes,
            Self::Range(file, start, end, buf) => {
                let len = (*end - *start) as usize;
                buf.resize(CHUNK, 0);
                if len > CHUNK {
                    return json::parse(serde_json::Deserializer::from_reader(range_reader(file, *start, *end, buf)?), seed);
                }
                file.read_exact_at(&mut buf[..len], *start)?;
                &buf[..len]
            }
        };
        let text = String::from_utf8_lossy(bytes);
        json::parse(serde_json::Deserializer::from_str(js_trim(&text)), seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    /// 每个候选行的 (行首, 行尾, 完整) 与返回的偏移
    fn marked(content: &[u8], start: u64, needle: &'static [u8]) -> (Vec<(u64, u64, bool)>, u64) {
        let dir = TempDir::new("jsonl-marked");
        let file = File::open(dir.write("t.jsonl", content)).unwrap();
        let mut lines = Vec::new();
        let offset = for_each_marked_line(&file, start, needle, |s, e, c| {
            lines.push((s, e, c));
            Ok(())
        })
        .unwrap();
        (lines, offset)
    }

    #[test]
    fn marked_lines() {
        // 标记跨越块边界；KMP 在部分匹配失败后仍能找到重叠的标记
        let mut content = vec![b'x'; CHUNK - 3];
        content.extend_from_slice(b"aab-mark\nab\nmark tail");
        let first_end = (CHUNK - 3 + 8) as u64;
        let (lines, offset) = marked(&content, 0, b"ab-mark");
        assert_eq!(lines, vec![(0, first_end, true)]);
        assert_eq!(offset, first_end + 4);
        // 末尾没有换行的行：以 complete = false 报告，偏移停在它的行首
        let (lines, offset) = marked(&content, 0, b"mark");
        assert_eq!(lines, vec![(0, first_end, true), (first_end + 4, content.len() as u64, false)]);
        assert_eq!(offset, first_end + 4);
        // 从中间偏移开始
        assert_eq!(marked(&content, first_end + 1, b"mark").0, vec![(first_end + 4, content.len() as u64, false)]);
        // 超过一个块的行
        let mut long = vec![b'y'; 3 * CHUNK];
        long.extend_from_slice(b"mark\nend\n");
        let (lines, offset) = marked(&long, 0, b"mark");
        assert_eq!(lines, vec![(0, 3 * CHUNK as u64 + 4, true)]);
        assert_eq!(offset, long.len() as u64);
    }

    #[test]
    fn line_json_short_and_long() {
        let dir = TempDir::new("jsonl-line");
        let long = serde_json::json!({"pad": "z".repeat(2 * CHUNK), "a": 1}).to_string();
        let content = format!("\u{feff} {{\"a\":2}}\u{a0}\n{long}\nnot json\n");
        let file = File::open(dir.write("t.jsonl", &content)).unwrap();
        let mut buf = Vec::new();
        let keys: &[&str] = &["a"];
        let mut read = |s: usize, e: usize| LineJson::Range(&file, s as u64, e as u64, &mut buf).parse(json::PickSeed(keys)).unwrap();
        let first = content.find('\n').unwrap();
        let second = first + 1 + long.len();
        assert_eq!(read(0, first), Some(Some(vec![Some(serde_json::json!(2))])));
        assert_eq!(read(first + 1, second), Some(Some(vec![Some(serde_json::json!(1))])));
        assert_eq!(read(second + 1, content.len() - 1), None);
    }
}
