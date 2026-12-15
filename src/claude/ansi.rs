// 转义序列识别（CSI、OSC 及其 C1 形式）、可见文本、显示宽度与带样式截断。

use super::width;
use std::borrow::Cow;

const ESC: char = '\u{1B}';
const BEL: char = '\u{7}';
const C1_CSI: char = '\u{9B}';
const C1_OSC: char = '\u{9D}';
const C1_ST: char = '\u{9C}';

/// OSC 8 超链接的开头，后接 URL（关闭时为空）和结束符
pub const OSC8_PREFIX: &str = "\x1b]8;;";
/// 7 位的 String Terminator（ESC \）
pub const ST: &str = "\x1b\\";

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
            C1_ST => (at + C1_ST.len_utf8(), OscTerminator::St),
            ESC if matches!(iter.peek(), Some((_, '\\'))) => (at + 2, OscTerminator::St),
            _ => continue,
        };
        let osc8 = osc8_action(&s[body_start..at]).map(|a| (a, terminator));
        return Escape { end, osc8 };
    }
    Escape { end: s.len(), osc8: None }
}

/// ansi.ts `parseEscapeSequence(input, index)`；`i` 必须是字符边界
fn parse_escape(s: &str, i: usize) -> Option<Escape> {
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

/// 文本切分出的一段：转义序列，或两个转义序列之间的最长非空文本
pub enum Run<'a> {
    Escape(&'a str, Escape),
    Text(&'a str),
}

/// 依次切出转义序列与文本段
pub struct Runs<'a> {
    s: &'a str,
    i: usize,
}

pub fn runs(s: &str) -> Runs<'_> {
    Runs { s, i: 0 }
}

impl<'a> Iterator for Runs<'a> {
    type Item = Run<'a>;

    fn next(&mut self) -> Option<Run<'a>> {
        let start = self.i;
        if start >= self.s.len() {
            return None;
        }
        let text_end = next_escape_start(self.s, start);
        if text_end > start {
            self.i = text_end;
            return Some(Run::Text(&self.s[start..text_end]));
        }
        let esc = parse_escape(self.s, start).expect("转义序列起点");
        self.i = esc.end;
        Some(Run::Escape(&self.s[start..esc.end], esc))
    }
}

/// SGR 序列（`CSI 参数 m`）的参数部分；其他序列为 None
pub fn sgr_params(seq: &str) -> Option<&str> {
    let body = seq.strip_prefix("\x1b[").or_else(|| seq.strip_prefix(C1_CSI))?;
    body.strip_suffix('m').filter(|params| params.bytes().all(|b| b.is_ascii_digit() || b == b';' || b == b':'))
}

/// OSC 8 打开序列中的 URL；`seq` 是 [`Run::Escape`] 给出的完整序列，关闭序列与其他序列为 None
pub fn osc8_url(seq: &str) -> Option<&str> {
    let body = seq.strip_prefix("\x1b]").or_else(|| seq.strip_prefix(C1_OSC))?;
    let body = body.strip_suffix(BEL).or_else(|| body.strip_suffix(ST)).or_else(|| body.strip_suffix(C1_ST))?;
    let (_, url) = body.strip_prefix("8;")?.split_once(';')?;
    Some(url).filter(|u| !u.is_empty())
}

/// 文本切分出的一段：转义序列或显示簇
pub enum Piece<'a> {
    Escape(&'a str, Escape),
    Cluster(&'a str),
}

/// 依次切出转义序列与显示簇；显示簇不跨越下一个转义序列
pub struct Pieces<'a> {
    runs: Runs<'a>,
    /// 当前文本段中尚未切出的部分
    text: &'a str,
}

pub fn pieces(s: &str) -> Pieces<'_> {
    Pieces { runs: runs(s), text: "" }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        if self.text.is_empty() {
            match self.runs.next()? {
                Run::Escape(seq, esc) => return Some(Piece::Escape(seq, esc)),
                Run::Text(text) => self.text = text,
            }
        }
        let (cluster, rest) = self.text.split_at(width::cluster_end(self.text, 0));
        self.text = rest;
        Some(Piece::Cluster(cluster))
    }
}

/// ansi.ts `getVisibleText`：删除所有转义序列
pub fn visible_text(s: &str) -> Cow<'_, str> {
    if !may_contain_escape(s) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for run in runs(s) {
        if let Run::Text(text) = run {
            out.push_str(text);
        }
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

/// ansi.ts `truncateStyledText(text, maxWidth, { ellipsis })`。`max_width` 是 JS number（可以是小数）；
/// 不超宽或 `max_width` 为 NaN 时借用原文
pub fn truncate_styled(text: &str, max_width: f64, ellipsis: bool) -> Cow<'_, str> {
    if max_width.is_nan() {
        // 原版中与 NaN 的比较全为假，最终原样返回
        return Cow::Borrowed(text);
    }
    if max_width <= 0.0 {
        return Cow::Borrowed("");
    }
    if visible_width(text) as f64 <= max_width {
        return Cow::Borrowed(text);
    }
    let ellipsis_str = if ellipsis { "..." } else { "" };
    let ellipsis_width = ellipsis_str.len() as f64;
    if ellipsis && max_width <= ellipsis_width {
        return Cow::Owned(".".repeat(max_width as usize));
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
        return Cow::Borrowed(text);
    }
    // 截断处仍在超链接内时补上关闭序列，结束符与打开时相同
    if let Some(terminator) = open_osc8 {
        out.push_str(OSC8_PREFIX);
        match terminator {
            OscTerminator::Bel => out.push(BEL),
            OscTerminator::St => out.push_str(ST),
        }
    }
    out.push_str(ellipsis_str);
    Cow::Owned(out)
}

/// max-width.tsx `applyMaxWidth(text, maxWidth)`：`maxWidth` 为真值且 > 0 时截断，`ellipsis` 决定是否加省略号
pub fn apply_max_width(text: &str, max_width: Option<f64>, ellipsis: bool) -> Cow<'_, str> {
    match max_width {
        Some(w) if w > 0.0 => truncate_styled(text, w, ellipsis),
        _ => Cow::Borrowed(text),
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

    /// 文本段原样给出，转义序列标为 `E(..)`
    fn run_parts(s: &str) -> Vec<String> {
        runs(s)
            .map(|r| match r {
                Run::Escape(seq, _) => format!("E({seq})"),
                Run::Text(text) => text.to_string(),
            })
            .collect()
    }

    #[test]
    fn run_boundaries() {
        // CSI、BEL 与 ST（7 位和 C1）结尾的 OSC、C1 CSI、C1 OSC，多字节文本不被拆开
        assert_eq!(
            run_parts("中\x1b[1;31m文\x1b]8;;u\x07é\x1b]0;t\x1b\\👍🏽\u{9b}0m字\u{9d}8;;v\u{9c}z"),
            vec![
                "中",
                "E(\x1b[1;31m)",
                "文",
                "E(\x1b]8;;u\x07)",
                "é",
                "E(\x1b]0;t\x1b\\)",
                "👍🏽",
                "E(\u{9b}0m)",
                "字",
                "E(\u{9d}8;;v\u{9c})",
                "z"
            ]
        );
        // 相邻的转义序列各自成段，两字符转义吃掉下一个字符
        assert_eq!(run_parts("\x1b[0m\x1b[1mx\x1bya"), vec!["E(\x1b[0m)", "E(\x1b[1m)", "x", "E(\x1by)", "a"]);
        // 未结束的 CSI、OSC 与末尾的单个 ESC 延伸到文本末尾
        assert_eq!(run_parts("ab\x1b[12"), vec!["ab", "E(\x1b[12)"]);
        assert_eq!(run_parts("ab\x1b]8;;u 中"), vec!["ab", "E(\x1b]8;;u 中)"]);
        assert_eq!(run_parts("ab\x1b"), vec!["ab", "E(\x1b)"]);
        assert_eq!(run_parts("中文"), vec!["中文"]);
        assert!(run_parts("").is_empty());

        let osc8: Vec<_> = runs("\x1b]8;;u\x07a\x1b]8;;\x1b\\\u{9d}8;id=1;v\u{9c}")
            .filter_map(|r| match r {
                Run::Escape(_, esc) => Some(esc.osc8),
                Run::Text(_) => None,
            })
            .collect();
        assert_eq!(
            osc8,
            vec![
                Some((Osc8Action::Open, OscTerminator::Bel)),
                Some((Osc8Action::Close, OscTerminator::St)),
                Some((Osc8Action::Open, OscTerminator::St))
            ]
        );
    }

    #[test]
    fn sgr_and_osc8_fields() {
        assert_eq!(sgr_params("\x1b[1;38;5;196m"), Some("1;38;5;196"));
        assert_eq!(sgr_params("\x1b[m"), Some(""));
        assert_eq!(sgr_params("\u{9b}4:3m"), Some("4:3"));
        assert_eq!(sgr_params("\x1b[?25h"), None);
        assert_eq!(sgr_params("\x1b[2K"), None);
        assert_eq!(sgr_params("\x1b]8;;u\x07"), None);
        assert_eq!(osc8_url("\x1b]8;;https://a/b?c=1;d\x07"), Some("https://a/b?c=1;d"));
        assert_eq!(osc8_url("\x1b]8;id=1;http://x\x1b\\"), Some("http://x"));
        assert_eq!(osc8_url("\u{9d}8;;file:///t\u{9c}"), Some("file:///t"));
        assert_eq!(osc8_url("\x1b]8;;\x07"), None);
        assert_eq!(osc8_url("\x1b]0;title\x07"), None);
        assert_eq!(osc8_url("\x1b[31m"), None);
    }

    #[test]
    fn truncation_borrows_when_fits() {
        assert!(matches!(truncate_styled("\x1b[31mabc\x1b[39m", 3.0, true), Cow::Borrowed("\x1b[31mabc\x1b[39m")));
        assert!(matches!(truncate_styled("abc", f64::NAN, true), Cow::Borrowed("abc")));
        assert!(matches!(truncate_styled("abcdef", 5.0, true), Cow::Owned(_)));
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
