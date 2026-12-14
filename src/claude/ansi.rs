// 转义序列识别（CSI、OSC 及其 C1 形式）、可见文本、显示宽度与带样式截断。

use super::width;
use std::borrow::Cow;

const ESC: char = '\u{1B}';
const BEL: char = '\u{7}';
const C1_CSI: char = '\u{9B}';
const C1_OSC: char = '\u{9D}';
const ST: char = '\u{9C}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Osc8Action {
    Open,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscTerminator {
    Bel,
    St,
}

#[derive(Clone, Copy, Debug)]
pub struct Escape {
    /// 序列结束的字节下标（不含）
    pub end: usize,
    /// OSC 8 超链接的开/关及结束符
    pub osc8: Option<(Osc8Action, OscTerminator)>,
}

fn parse_csi(s: &str, body_start: usize) -> Escape {
    let end = s[body_start..]
        .char_indices()
        .find(|&(_, c)| ('\u{40}'..='\u{7E}').contains(&c))
        .map(|(i, c)| body_start + i + c.len_utf8())
        .unwrap_or(s.len());
    Escape { end, osc8: None }
}

fn osc8_action(body: &str) -> Option<Osc8Action> {
    let rest = body.strip_prefix("8;")?;
    let url_start = rest.find(';')?;
    Some(if rest.len() > url_start + 1 { Osc8Action::Open } else { Osc8Action::Close })
}

fn parse_osc(s: &str, body_start: usize) -> Escape {
    let mut iter = s[body_start..].char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let at = body_start + i;
        let (end, terminator) = match c {
            BEL => (at + 1, OscTerminator::Bel),
            ST => (at + ST.len_utf8(), OscTerminator::St),
            ESC if matches!(iter.peek(), Some((_, '\\'))) => (at + 2, OscTerminator::St),
            _ => continue,
        };
        let osc8 = osc8_action(&s[body_start..at]).map(|a| (a, terminator));
        return Escape { end, osc8 };
    }
    Escape { end: s.len(), osc8: None }
}

/// ansi.ts `parseEscapeSequence(input, index)`；`i` 必须是字符边界
pub fn parse_escape(s: &str, i: usize) -> Option<Escape> {
    let mut chars = s[i..].chars();
    match chars.next()? {
        ESC => match chars.next() {
            Some('[') => Some(parse_csi(s, i + 2)),
            Some(']') => Some(parse_osc(s, i + 2)),
            Some(c) => Some(Escape { end: i + 1 + c.len_utf8(), osc8: None }),
            None => Some(Escape { end: s.len(), osc8: None }),
        },
        C1_CSI => Some(parse_csi(s, i + C1_CSI.len_utf8())),
        C1_OSC => Some(parse_osc(s, i + C1_OSC.len_utf8())),
        _ => None,
    }
}

fn may_contain_escape(s: &str) -> bool {
    s.contains(ESC) || s.contains(C1_CSI) || s.contains(C1_OSC)
}

/// 从 `from` 起下一个转义序列的起点（`parse_escape` 只在这三个字符处成立），没有时为 `s.len()`
fn next_escape_start(s: &str, from: usize) -> usize {
    s[from..].find([ESC, C1_CSI, C1_OSC]).map_or(s.len(), |p| from + p)
}

/// 文本切分出的一段：转义序列或显示簇
pub enum Piece<'a> {
    Escape(&'a str, Escape),
    Cluster(&'a str),
}

/// 依次切出转义序列与显示簇；显示簇不跨越下一个转义序列
pub struct Pieces<'a> {
    s: &'a str,
    i: usize,
    next_escape: usize,
}

pub fn pieces(s: &str) -> Pieces<'_> {
    Pieces { s, i: 0, next_escape: next_escape_start(s, 0) }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        let start = self.i;
        if start >= self.s.len() {
            return None;
        }
        if start == self.next_escape {
            let esc = parse_escape(self.s, start).expect("转义序列起点");
            self.i = esc.end;
            self.next_escape = next_escape_start(self.s, esc.end);
            return Some(Piece::Escape(&self.s[start..esc.end], esc));
        }
        self.i = start + width::cluster_end(&self.s[start..self.next_escape], 0);
        Some(Piece::Cluster(&self.s[start..self.i]))
    }
}

/// ansi.ts `getVisibleText`：删除所有转义序列
pub fn visible_text(s: &str) -> Cow<'_, str> {
    if !may_contain_escape(s) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some(esc) = parse_escape(s, i) {
            i = esc.end;
            continue;
        }
        let c = s[i..].chars().next().expect("字符边界");
        out.push(c);
        i += c.len_utf8();
    }
    Cow::Owned(out)
}

/// ansi.ts `getVisibleWidth`
pub fn visible_width(s: &str) -> usize {
    width::text_width(&visible_text(s))
}

/// ansi.ts `stripSgrCodes`：删除 `ESC [ [0-9;]* m`
pub fn strip_sgr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("\x1b[") {
        let body = &rest[pos + 2..];
        let len = body.bytes().take_while(|b| b.is_ascii_digit() || *b == b';').count();
        if body.as_bytes().get(len) == Some(&b'm') {
            out.push_str(&rest[..pos]);
            rest = &body[len + 1..];
        } else {
            out.push_str(&rest[..pos + 1]);
            rest = &rest[pos + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// ansi.ts `truncateStyledText(text, maxWidth, { ellipsis })`。`max_width` 是 JS number（可以是小数）
pub fn truncate_styled(text: &str, max_width: f64, ellipsis: bool) -> String {
    if max_width.is_nan() {
        // 原版中与 NaN 的比较全为假，最终原样返回
        return text.to_string();
    }
    if max_width <= 0.0 {
        return String::new();
    }
    if visible_width(text) as f64 <= max_width {
        return text.to_string();
    }
    let ellipsis_str = if ellipsis { "..." } else { "" };
    let ellipsis_width = ellipsis_str.len() as f64;
    if ellipsis && max_width <= ellipsis_width {
        return ".".repeat(max_width as usize);
    }
    let target = (max_width - ellipsis_width).max(0.0);
    let mut out = String::new();
    let mut width = 0.0;
    let mut truncated = false;
    let mut open_osc8: Option<OscTerminator> = None;
    for piece in pieces(text) {
        match piece {
            Piece::Escape(seq, esc) => {
                out.push_str(seq);
                match esc.osc8 {
                    Some((Osc8Action::Open, t)) => open_osc8 = Some(t),
                    Some((Osc8Action::Close, _)) => open_osc8 = None,
                    None => {}
                }
            }
            Piece::Cluster(cluster) => {
                let w = width::cluster_width(cluster) as f64;
                if width + w > target {
                    truncated = true;
                    break;
                }
                out.push_str(cluster);
                width += w;
            }
        }
    }
    if !truncated {
        return text.to_string();
    }
    match open_osc8 {
        Some(OscTerminator::Bel) => out.push_str("\x1b]8;;\x07"),
        Some(OscTerminator::St) => out.push_str("\x1b]8;;\x1b\\"),
        None => {}
    }
    out.push_str(ellipsis_str);
    out
}

/// max-width.tsx `applyMaxWidth(text, maxWidth)`：`maxWidth` 为真值且 > 0 时带省略号截断
pub fn apply_max_width(text: &str, max_width: Option<f64>) -> String {
    match max_width {
        Some(w) if w > 0.0 => truncate_styled(text, w, true),
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(visible_text("\x1b[31mred\x1b[39m"), "red");
        assert_eq!(visible_text("\x1b]8;;http://x\x07link\x1b]8;;\x07"), "link");
        assert_eq!(visible_text("a\x1bxb"), "ab");
        assert_eq!(visible_text("a\x1b"), "a");
        assert_eq!(visible_text("a\u{9b}31mb"), "ab");
        assert_eq!(visible_text("a\x1b[12"), "a");
        assert_eq!(strip_sgr("\x1b[1;31mx\x1b[0m\x1b[?25h"), "x\x1b[?25h");
    }

    #[test]
    fn pieces_stop_at_escapes() {
        let parts: Vec<&str> = pieces("ae\u{301}\x1b[1m\u{301}x\u{200D}\x1b]8;;u\x07👍🏽\u{9b}0m")
            .map(|p| match p {
                Piece::Escape(s, _) | Piece::Cluster(s) => s,
            })
            .collect();
        assert_eq!(parts, vec!["a", "e\u{301}", "\x1b[1m", "\u{301}", "x\u{200D}", "\x1b]8;;u\x07", "👍🏽", "\u{9b}0m"]);
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate_styled("abcdef", 5.0, true), "ab...");
        assert_eq!(truncate_styled("abcdef", 3.0, true), "...");
        assert_eq!(truncate_styled("abcdef", 2.0, true), "..");
        assert_eq!(truncate_styled("abc", 3.0, true), "abc");
        assert_eq!(truncate_styled("abcdef", 0.0, true), "");
        assert_eq!(truncate_styled("\x1b[31mabcdef\x1b[39m", 5.0, true), "\x1b[31mab...");
        assert_eq!(truncate_styled("中文字符", 6.0, true), "中...");
        assert_eq!(truncate_styled("\x1b]8;;u\x1b\\abcdef\x1b]8;;\x1b\\", 5.0, true), "\x1b]8;;u\x1b\\ab\x1b]8;;\x1b\\...");
        assert_eq!(truncate_styled("\x1b]8;;u\x07abcdef\x1b]8;;\x07", 4.0, false), "\x1b]8;;u\x07abcd\x1b]8;;\x07");
        assert_eq!(truncate_styled("ab\x1b[1mcdef", 5.0, true), "ab\x1b[1m...");
    }
}
