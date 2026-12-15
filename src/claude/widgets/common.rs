// 多个组共用的 widget 小工具：工作目录、maxWidth 截断、标签、符号覆盖、缺失提示、display 模式与进度条、
// 命令输出中的计数、外部命令输出上限。

use crate::claude::ansi;
use crate::claude::fmt::{self, js_trim};
use crate::claude::settings::Item;
use crate::claude::status::StatusJson;

/// Node `execSync` / `execFileSync` 默认的 maxBuffer：stdout 超过此字节数即失败
pub const NODE_MAX_BUFFER: usize = 1024 * 1024;

/// `resolveGitCwd`：stdin 的 cwd、workspace.current_dir、workspace.project_dir 中第一个 trim 后非空的原字符串
pub fn resolve_cwd(data: &StatusJson) -> Option<&str> {
    let ws = data.workspace.as_ref();
    [data.cwd.as_deref(), ws.and_then(|w| w.current_dir.as_deref()), ws.and_then(|w| w.project_dir.as_deref())]
        .into_iter()
        .flatten()
        .find(|c| !js_trim(c).is_empty())
}

/// item.maxWidth 为正时带省略号截断
pub fn apply_max_width(text: &str, item: &Item) -> String {
    ansi::apply_max_width(text, item.max_width, true).into_owned()
}

/// rawValue 时只输出值，否则 `标签 + 值`
pub fn raw_or_labeled(item: &Item, label: &str, value: &str) -> String {
    if item.raw_value() { value.to_string() } else { format!("{label}{value}") }
}

/// 符号覆盖：`item.character`（空串也是有效覆盖），否则默认符号
pub fn symbol<'a>(item: &'a Item, default: &'a str) -> &'a str {
    item.character.as_deref().unwrap_or(default)
}

/// 符号非空时为 `"<符号> <文本>"`，否则只有文本
pub fn with_symbol(symbol: &str, text: &str) -> String {
    if symbol.is_empty() { text.to_string() } else { format!("{symbol} {text}") }
}

/// rawValue 时只输出值，否则在值前加符号（见 [`symbol`]、[`with_symbol`]）
pub fn raw_or_symbol(item: &Item, default_symbol: &str, value: &str) -> String {
    if item.raw_value() { value.to_string() } else { with_symbol(symbol(item, default_symbol), value) }
}

/// 缺少数据时的提示：`metadata[flag]` 为 `"true"` 时不显示
pub fn unless_hidden(item: &Item, flag: &str, text: &str) -> Option<String> {
    (!item.metadata_flag(flag)).then(|| text.to_string())
}

/// 具名符号槽：`character` 槽同 [`symbol`]，其他槽取 `metadata[slot_id]`
pub fn slot_symbol<'a>(item: &'a Item, slot_id: &str, default: &'a str) -> &'a str {
    if slot_id == "character" { symbol(item, default) } else { item.metadata(slot_id).unwrap_or(default) }
}

/// 百分比类 widget 的 `metadata.display`
#[derive(Clone, Copy, PartialEq)]
pub enum Display {
    /// 未设置或无法识别：纯文本
    Time,
    Progress,
    ProgressShort,
    Slider,
    SliderOnly,
}

pub fn display_mode(item: &Item) -> Display {
    match item.metadata("display") {
        Some("progress") => Display::Progress,
        Some("progress-short") => Display::ProgressShort,
        Some("slider") => Display::Slider,
        Some("slider-only") => Display::SliderOnly,
        _ => Display::Time,
    }
}

/// 滑块宽度
pub const SLIDER_WIDTH: usize = 10;

fn bar(percent: f64, width: usize, cursor_percent: Option<f64>, filled_char: char) -> String {
    let clamped = percent.clamp(0.0, 100.0);
    let filled = fmt::round(clamped / 100.0 * width as f64) as usize;
    let cursor = cursor_percent.map(|c| ((c.clamp(0.0, 100.0) / 100.0 * width as f64).floor() as usize).min(width.saturating_sub(1)));
    (0..width)
        .map(|i| {
            if Some(i) == cursor {
                '│'
            } else if i < filled {
                filled_char
            } else {
                '░'
            }
        })
        .collect()
}

/// 进度条：百分比夹到 0..100，填充格数四舍五入；`█` 已过、`░` 剩余，可选 `│` 光标
pub fn rounded_bar(percent: f64, width: usize, cursor_percent: Option<f64>) -> String {
    bar(percent, width, cursor_percent, '█')
}

/// 滑块：同 [`rounded_bar`]，已用部分为 `▓`
pub fn slider_bar(percent: f64, width: usize, cursor_percent: Option<f64>) -> String {
    bar(percent, width, cursor_percent, '▓')
}

/// 进度条：百分比夹到 0..100，填充格数向下取整，没有光标
pub fn floored_bar(percent: f64, width: usize) -> String {
    let filled = ((percent.clamp(0.0, 100.0) / 100.0 * width as f64).floor() as usize).min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

/// 带方括号的进度条 `[███░░]`：填充格数四舍五入后夹到 0..width（百分比本身不夹取）
pub fn bracketed_bar(percent: f64, width: usize) -> String {
    let filled = (fmt::round(percent / 100.0 * width as f64).max(0.0) as usize).min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
}

/// 分隔符 [`count_before_word`] 的规则
#[derive(Clone, Copy)]
pub enum Sep {
    /// 正好一个空格
    Space,
    /// 至少一个 JS 空白
    AnySpace,
}

/// 正则 `(\d+)<sep>word` 第一个匹配的数字串。
/// `\d+` 贪婪且后面必须是分隔符，所以只需检查每段完整数字串之后的内容
pub fn count_before_word<'a>(text: &'a str, word: &str, sep: Sep) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let rest = &text[i..];
        let after_sep = match sep {
            Sep::Space => rest.strip_prefix(' '),
            Sep::AnySpace => {
                let t = rest.trim_start_matches(fmt::is_js_space);
                (t.len() < rest.len()).then_some(t)
            }
        };
        if after_sep.is_some_and(|t| t.starts_with(word)) {
            return Some(&text[start..i]);
        }
    }
    None
}

/// 根目录最后一段：去掉末尾的 `/`、`\`，取最后一个非空段；没有时用去尾后的串（为空则用原串）
pub fn root_dir_name(root: &str) -> &str {
    let trimmed = root.trim_end_matches(['/', '\\']);
    let normalized = if trimmed.is_empty() { root } else { trimmed };
    normalized.split(['/', '\\']).rfind(|s| !s.is_empty()).unwrap_or(normalized)
}

/// WHATWG URL 的百分号解码：`%` 后跟两位十六进制时解码，其余字节原样保留
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::Fixture;

    #[test]
    fn cwd_priority() {
        let f = Fixture::new(r#"{"cwd":" 　","workspace":{"current_dir":"","project_dir":"/p"}}"#);
        assert_eq!(resolve_cwd(&f.data), Some("/p"));
        let f = Fixture::new(r#"{"cwd":" /a ","workspace":{"current_dir":"/c"}}"#);
        assert_eq!(resolve_cwd(&f.data), Some(" /a "));
        let f = Fixture::new("{}");
        assert_eq!(resolve_cwd(&f.data), None);
    }

    #[test]
    fn bars() {
        assert_eq!(rounded_bar(50.0, 4, None), "██░░");
        assert_eq!(rounded_bar(50.0, 4, Some(100.0)), "██░│");
        assert_eq!(slider_bar(25.0, 4, Some(50.0)), "▓░│░");
        assert_eq!(floored_bar(62.0, 4), "██░░");
        assert_eq!(floored_bar(150.0, 4), "████");
        assert_eq!(bracketed_bar(25.0, 4), "[█░░░]");
        assert_eq!(bracketed_bar(130.0, 4), "[████]");
    }

    #[test]
    fn counts_before_word() {
        assert_eq!(count_before_word("1 file, 12 insertions", "insertion", Sep::Space), Some("12"));
        assert_eq!(count_before_word("12  insertions", "insertion", Sep::Space), None);
        assert_eq!(count_before_word("a12\t\ninsertions", "insertion", Sep::AnySpace), Some("12"));
        assert_eq!(count_before_word("12insertions", "insertion", Sep::AnySpace), None);
    }

    #[test]
    fn symbol_helpers() {
        let plain = crate::claude::widgets::testing::item(r#"{"type":"git-conflicts"}"#);
        let custom = crate::claude::widgets::testing::item(r#"{"type":"git-conflicts","character":"","rawValue":false}"#);
        let raw = crate::claude::widgets::testing::item(r#"{"type":"git-conflicts","rawValue":true,"metadata":{"hide":"true"}}"#);
        assert_eq!(raw_or_symbol(&plain, "⚠", "3"), "⚠ 3");
        assert_eq!(raw_or_symbol(&custom, "⚠", "3"), "3");
        assert_eq!(raw_or_symbol(&raw, "⚠", "3"), "3");
        assert_eq!(unless_hidden(&plain, "hide", "x").as_deref(), Some("x"));
        assert_eq!(unless_hidden(&raw, "hide", "x"), None);
    }
}
