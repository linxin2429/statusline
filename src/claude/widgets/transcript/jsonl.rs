// 逐行解析 JSONL。行在 64 KiB 块内时直接按切片解析；超长行（如带图片的工具结果）用流式 Reader 解析，
// 只解析需要的字段、其余跳过，所以内存与行长无关。正向读取用于统计，反向读取用于 cache-timer。

use super::entry::{AgentScan, Entry};
use std::fs::File;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;

const CHUNK: usize = 64 * 1024;
const BOM: &[u8] = b"\xEF\xBB\xBF";

/// 正向读取到的一行
pub struct Line {
    /// 解析结果；JSON 无效时为 None
    pub entry: Option<Entry>,
    /// 行内收集到的 agentId（只在要求收集且 JSON 有效时非空）
    pub agents: Vec<String>,
    /// 下一行的起始偏移
    pub next: u64,
    /// 以换行结尾；false 表示文件末尾没有换行的最后一行（可能正在写入）
    pub complete: bool,
}

/// 从 offset 读满 buf 或读到文件末尾，返回读到的字节数
fn read_full_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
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

fn strip_bom(bytes: &[u8], start: u64) -> &[u8] {
    if start == 0 { bytes.strip_prefix(BOM).unwrap_or(bytes) } else { bytes }
}

fn parse_slice(bytes: &[u8], start: u64, agents: bool) -> (Option<Entry>, Vec<String>) {
    let bytes = strip_bom(bytes, start);
    let entry = serde_json::from_slice::<Entry>(bytes).ok();
    let mut found = Vec::new();
    if agents && entry.is_some() && memchr::memmem::find(bytes, b"\"agentId\"").is_some() {
        let mut scan = AgentScan::default();
        scan.feed(bytes);
        found = scan.found;
    }
    (entry, found)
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

/// 流式解析文件区间 [start, end) 的一行。I/O 错误向上报告，JSON 无效时为 None
fn parse_range(file: &File, start: u64, end: u64, buf: &mut [u8]) -> io::Result<Option<Entry>> {
    let mut de = serde_json::Deserializer::from_reader(range_reader(file, start, end, buf)?);
    let parsed = serde::Deserialize::deserialize(&mut de).and_then(|e: Entry| de.end().map(|()| e));
    match parsed {
        Ok(e) => Ok(Some(e)),
        Err(e) if e.is_io() => Err(io::Error::from(e)),
        Err(_) => Ok(None),
    }
}

/// 从 start 起正向逐行读取到文件末尾。agents 为 true 时同时收集 agentId
pub fn for_each_line(file: &File, start: u64, agents: bool, mut f: impl FnMut(Line)) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK];
    // buf[..len] 对应文件区间 [buf_start, buf_start + len)，pos 是当前行首
    let (mut buf_start, mut len, mut pos, mut eof) = (start, 0usize, start, false);
    loop {
        let rel = (pos - buf_start) as usize;
        if let Some(i) = memchr::memchr(b'\n', &buf[rel..len]) {
            let (entry, agents) = parse_slice(&buf[rel..rel + i], pos, agents);
            pos += i as u64 + 1;
            f(Line { entry, agents, next: pos, complete: true });
            continue;
        }
        if eof {
            if rel < len {
                let (entry, agents) = parse_slice(&buf[rel..len], pos, agents);
                f(Line { entry, agents, next: buf_start + len as u64, complete: false });
            }
            return Ok(());
        }
        buf.copy_within(rel..len, 0);
        len -= rel;
        buf_start = pos;
        if len == CHUNK {
            let line = long_line(file, pos, &mut buf, agents)?;
            pos = line.next;
            let complete = line.complete;
            f(line);
            if !complete {
                return Ok(());
            }
            buf_start = pos;
            len = 0;
            continue;
        }
        let want = CHUNK - len;
        let n = read_full_at(file, &mut buf[len..], buf_start + len as u64)?;
        eof = n < want;
        len += n;
    }
}

/// 超过一个块的行：先找到行尾（同时扫描 agentId），再流式解析。buf 进入时是该行的前 CHUNK 字节
fn long_line(file: &File, start: u64, buf: &mut [u8], agents: bool) -> io::Result<Line> {
    let mut scan = agents.then(AgentScan::default);
    let (mut off, mut n) = (start, buf.len());
    let (end, complete) = loop {
        let nl = memchr::memchr(b'\n', &buf[..n]);
        if let Some(s) = scan.as_mut() {
            s.feed(&buf[..nl.unwrap_or(n)]);
        }
        if let Some(i) = nl {
            break (off + i as u64, true);
        }
        off += n as u64;
        n = read_full_at(file, buf, off)?;
        if n == 0 {
            break (off, false);
        }
    };
    let entry = parse_range(file, start, end, buf)?;
    let agents = match (&entry, scan) {
        (Some(_), Some(s)) => s.found,
        _ => Vec::new(),
    };
    Ok(Line { entry, agents, next: if complete { end + 1 } else { end }, complete })
}

/// 从文件末尾（size）向前逐行解析，f 返回 Break 时停止
pub fn for_each_line_rev(file: &File, size: u64, mut f: impl FnMut(Option<Entry>) -> ControlFlow<()>) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK];
    // buf 中缓存的文件区间 [ws, we)
    let mut window: Option<(u64, u64)> = None;
    let mut end = size;
    loop {
        let (start, long) = loop {
            if let Some((ws, _)) = window.filter(|&(ws, we)| ws <= end && end <= we) {
                let rel = (end - ws) as usize;
                if let Some(i) = memchr::memrchr(b'\n', &buf[..rel]) {
                    break (ws + i as u64 + 1, false);
                }
                if ws == 0 {
                    break (0, false);
                }
                if rel == CHUNK {
                    break (find_line_start(file, ws, &mut buf)?, true);
                }
            }
            let ws = end.saturating_sub(CHUNK as u64);
            let want = (end - ws) as usize;
            if read_full_at(file, &mut buf[..want], ws)? < want {
                // 读取期间文件被截短
                return Ok(());
            }
            window = Some((ws, end));
        };
        let entry = if long {
            window = None;
            parse_range(file, start, end, &mut buf)?
        } else {
            let ws = window.map_or(0, |w| w.0);
            parse_slice(&buf[(start - ws) as usize..(end - ws) as usize], start, false).0
        };
        if f(entry).is_break() || start == 0 {
            return Ok(());
        }
        end = start - 1;
    }
}

/// 已知 [before, …) 一段没有换行，向前找到所在行的行首
fn find_line_start(file: &File, before: u64, buf: &mut [u8]) -> io::Result<u64> {
    let mut pos = before;
    while pos > 0 {
        let ws = pos.saturating_sub(buf.len() as u64);
        let want = (pos - ws) as usize;
        if read_full_at(file, &mut buf[..want], ws)? < want {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "读取期间文件被截短"));
        }
        if let Some(i) = memchr::memrchr(b'\n', &buf[..want]) {
            return Ok(ws + i as u64 + 1);
        }
        pos = ws;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str, content: &[u8]) -> (std::path::PathBuf, File) {
        let dir = std::env::temp_dir().join(format!("statusline-jsonl-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        std::fs::File::create(&p).unwrap().write_all(content).unwrap();
        let f = File::open(&p).unwrap();
        (dir, f)
    }

    fn content() -> Vec<u8> {
        let big = "x".repeat(200_000);
        let mut s = Vec::new();
        s.extend_from_slice(BOM);
        s.extend_from_slice(b"{\"type\":\"user\"}\n  \nnot json\n");
        s.extend_from_slice(format!("{{\"type\":\"assistant\",\"c\":\"{big}\",\"toolUseResult\":{{\"agentId\":\"a1\"}}}}\r\n").as_bytes());
        s.extend_from_slice(b"{\"type\":\"system\",\"agentId\":\"a2\"}\n{\"type\":\"user\"");
        s
    }

    #[test]
    fn forward_handles_long_lines_and_partial_tail() {
        let (dir, f) = temp("fwd", &content());
        let mut seen = Vec::new();
        for_each_line(&f, 0, true, |l| seen.push((l.entry.map(|e| e.kind), l.agents, l.complete))).unwrap();
        use super::super::entry::Kind::*;
        assert_eq!(
            seen,
            vec![
                (Some(User), vec![], true),
                (None, vec![], true),
                (None, vec![], true),
                (Some(Assistant), vec!["a1".to_string()], true),
                (Some(System), vec!["a2".to_string()], true),
                (None, vec![], false),
            ]
        );
        // 从中间偏移继续
        let mut kinds = Vec::new();
        let offset = memchr::memmem::find(&content(), b"{\"type\":\"system\"").unwrap() as u64;
        for_each_line(&f, offset, false, |l| kinds.push(l.entry.map(|e| e.kind))).unwrap();
        assert_eq!(kinds, vec![Some(System), None]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backward_visits_lines_in_reverse() {
        let mut c = content();
        c.extend_from_slice(b",\"x\":1}\n");
        let (dir, f) = temp("rev", &c);
        let mut kinds = Vec::new();
        for_each_line_rev(&f, c.len() as u64, |e| {
            kinds.push(e.map(|e| e.kind));
            ControlFlow::Continue(())
        })
        .unwrap();
        use super::super::entry::Kind::*;
        assert_eq!(kinds, vec![None, Some(User), Some(System), Some(Assistant), None, None, Some(User)]);
        let mut first = Vec::new();
        for_each_line_rev(&f, c.len() as u64, |e| {
            first.push(e.is_some());
            if e.is_some() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .unwrap();
        assert_eq!(first, vec![false, true]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
