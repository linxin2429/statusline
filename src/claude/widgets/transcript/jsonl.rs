// 逐行解析 transcript 记录。行在 64 KiB 块内时直接按切片解析；超长行（如带图片的工具结果）用流式 Reader 解析，
// 只解析需要的字段、其余跳过，所以内存与行长无关。正向读取用于统计，反向读取用于 cache-timer。

use super::entry::{AgentScan, Entry};
use crate::claude::json;
use crate::claude::jsonl::{BOM, CHUNK, Kmp, LineJson, range_reader, read_full_at};
use crate::claude::widgets::{context::effort, misc::session_name};
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::ops::ControlFlow;

/// 只读取调用方需要的字段。仅标题和力度时，普通行不解析 JSON。
#[derive(Clone, Copy, Default)]
pub struct Fields {
    pub entries: bool,
    pub agents: bool,
    pub title: bool,
    pub effort: bool,
}

/// 正向读取到的一行
pub struct Line {
    /// 解析结果；JSON 无效时为 None
    pub entry: Option<Entry>,
    /// 行内收集到的 agentId（只在要求收集且 JSON 有效时非空）
    pub agents: Vec<String>,
    pub title: Option<String>,
    pub effort: Option<Option<String>>,
    /// 下一行的起始偏移
    pub next: u64,
    /// 以换行结尾；false 表示文件末尾没有换行的最后一行（可能正在写入）
    pub complete: bool,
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

/// 流式解析文件区间 [start, end) 的一行。I/O 错误向上报告，JSON 无效时为 None
fn parse_range(file: &File, start: u64, end: u64, buf: &mut [u8]) -> io::Result<Option<Entry>> {
    json::parse(serde_json::Deserializer::from_reader(range_reader(file, start, end, buf)?), PhantomData::<Entry>)
}

fn short_line(bytes: &[u8], start: u64, complete: bool, fields: Fields) -> io::Result<Line> {
    let (entry, agents) = if fields.entries { parse_slice(bytes, start, fields.agents) } else { (None, Vec::new()) };
    let mut raw = LineJson::Slice(bytes);
    let title = if fields.title && memchr::memmem::find(bytes, session_name::NEEDLE).is_some() {
        session_name::line_title(&mut raw)?
    } else {
        None
    };
    let effort = if fields.effort && memchr::memmem::find(bytes, effort::MARKER).is_some() { effort::decision(&mut raw)? } else { None };
    Ok(Line { entry, agents, title, effort, next: start + bytes.len() as u64 + u64::from(complete), complete })
}

/// 从 start 起正向逐行读取到文件末尾。
pub fn for_each_line(file: &File, start: u64, fields: Fields, mut f: impl FnMut(Line)) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK];
    // buf[..len] 对应文件区间 [buf_start, buf_start + len)，pos 是当前行首
    let (mut buf_start, mut len, mut pos, mut eof) = (start, 0usize, start, false);
    loop {
        let rel = (pos - buf_start) as usize;
        if let Some(i) = memchr::memchr(b'\n', &buf[rel..len]) {
            f(short_line(&buf[rel..rel + i], pos, true, fields)?);
            pos += i as u64 + 1;
            continue;
        }
        if eof {
            if rel < len {
                f(short_line(&buf[rel..len], pos, false, fields)?);
            }
            return Ok(());
        }
        buf.copy_within(rel..len, 0);
        len -= rel;
        buf_start = pos;
        if len == CHUNK {
            let line = long_line(file, pos, &mut buf, fields)?;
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

/// 超长行先定位行尾，同时收集 agentId 和跨块的候选标记，再复用同一块缓冲流式解析。
fn long_line(file: &File, start: u64, buf: &mut Vec<u8>, fields: Fields) -> io::Result<Line> {
    let mut scan = fields.agents.then(AgentScan::default);
    let mut title = fields.title.then(|| Kmp::new(session_name::NEEDLE));
    let mut effort = fields.effort.then(|| Kmp::new(effort::MARKER));
    let (mut has_title, mut has_effort) = (false, false);
    let (mut off, mut n) = (start, buf.len());
    let (end, complete) = loop {
        let nl = memchr::memchr(b'\n', &buf[..n]);
        let bytes = &buf[..nl.unwrap_or(n)];
        if let Some(s) = scan.as_mut() {
            s.feed(bytes);
        }
        if !has_title && let Some(m) = &mut title {
            has_title = bytes.iter().any(|&b| m.feed(b));
        }
        if !has_effort && let Some(m) = &mut effort {
            has_effort = bytes.iter().any(|&b| m.feed(b));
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
    let entry = if fields.entries { parse_range(file, start, end, buf)? } else { None };
    let mut raw = LineJson::Range(file, start, end, buf);
    let title = if has_title { session_name::line_title(&mut raw)? } else { None };
    let effort = if has_effort { effort::decision(&mut raw)? } else { None };
    let agents = match (&entry, scan) {
        (Some(_), Some(s)) => s.found,
        _ => Vec::new(),
    };
    Ok(Line { entry, agents, title, effort, next: end + u64::from(complete), complete })
}

/// 从文件末尾向前解析到已知的完整行边界，返回最早读到的行首，以及末行是否以换行结尾。
pub fn for_each_line_rev(
    file: &File,
    from: u64,
    size: u64,
    mut f: impl FnMut(Option<Entry>) -> ControlFlow<()>,
) -> io::Result<(u64, bool)> {
    let mut buf = vec![0u8; CHUNK];
    // buf 中缓存的文件区间 [ws, we)
    let mut window: Option<(u64, u64)> = None;
    let mut end = size;
    let mut complete = false;
    loop {
        let (start, long) = loop {
            if let Some((ws, _)) = window.filter(|&(ws, we)| ws <= end && end <= we) {
                let rel = (end - ws) as usize;
                if let Some(i) = memchr::memrchr(b'\n', &buf[..rel]) {
                    break (ws + i as u64 + 1, false);
                }
                if ws == from {
                    break (from, false);
                }
                if rel == CHUNK {
                    break (find_line_start(file, from, ws, &mut buf)?, true);
                }
            }
            let ws = end.saturating_sub(CHUNK as u64).max(from);
            let want = (end - ws) as usize;
            if read_full_at(file, &mut buf[..want], ws)? < want {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "读取期间文件被截短"));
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
        complete |= start == size;
        if f(entry).is_break() || start == from {
            return Ok((start, complete));
        }
        end = start - 1;
    }
}

/// 已知 [before, …) 一段没有换行，向前找到所在行的行首
fn find_line_start(file: &File, from: u64, before: u64, buf: &mut [u8]) -> io::Result<u64> {
    let mut pos = before;
    while pos > from {
        let ws = pos.saturating_sub(buf.len() as u64).max(from);
        let want = (pos - ws) as usize;
        if read_full_at(file, &mut buf[..want], ws)? < want {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "读取期间文件被截短"));
        }
        if let Some(i) = memchr::memrchr(b'\n', &buf[..want]) {
            return Ok(ws + i as u64 + 1);
        }
        pos = ws;
    }
    Ok(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    fn temp(name: &str, content: &[u8]) -> (TempDir, File) {
        let dir = TempDir::new(&format!("jsonl-{name}"));
        let f = File::open(dir.write("t.jsonl", content)).unwrap();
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
        let (_dir, f) = temp("fwd", &content());
        let mut seen = Vec::new();
        let fields = Fields { entries: true, agents: true, ..Fields::default() };
        for_each_line(&f, 0, fields, |l| seen.push((l.entry.map(|e| e.kind), l.agents, l.complete))).unwrap();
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
        for_each_line(&f, offset, Fields { entries: true, ..Fields::default() }, |l| kinds.push(l.entry.map(|e| e.kind))).unwrap();
        assert_eq!(kinds, vec![Some(System), None]);
    }

    #[test]
    fn backward_visits_lines_in_reverse() {
        let mut c = content();
        c.extend_from_slice(b",\"x\":1}\n");
        let (_dir, f) = temp("rev", &c);
        let mut kinds = Vec::new();
        for_each_line_rev(&f, 0, c.len() as u64, |e| {
            kinds.push(e.map(|e| e.kind));
            ControlFlow::Continue(())
        })
        .unwrap();
        use super::super::entry::Kind::*;
        assert_eq!(kinds, vec![None, Some(User), Some(System), Some(Assistant), None, None, Some(User)]);
        let mut first = Vec::new();
        for_each_line_rev(&f, 0, c.len() as u64, |e| {
            first.push(e.is_some());
            if e.is_some() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .unwrap();
        assert_eq!(first, vec![false, true]);
    }
}
