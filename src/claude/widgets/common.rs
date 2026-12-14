// 多个组共用的 widget 小工具：JS 空白、工作目录、maxWidth 截断、标签、符号覆盖、进度条、外部命令输出上限。

use crate::claude::ansi;
use crate::claude::fmt;
use crate::claude::settings::Item;
use crate::claude::status::StatusJson;

pub use crate::claude::fmt::{is_js_space, js_trim};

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
    ansi::apply_max_width(text, item.max_width)
}

/// rawValue 时只输出值，否则 `标签 + 值`
pub fn raw_or_labeled(item: &Item, label: &str, value: &str) -> String {
    if item.raw_value() { value.to_string() } else { format!("{label}{value}") }
}

/// 符号覆盖：`item.character`（空串也是有效覆盖），否则默认符号
pub fn symbol<'a>(item: &'a Item, default: &'a str) -> &'a str {
    item.character.as_deref().unwrap_or(default)
}

/// 符号非空时为 `"<符号> "`
pub fn symbol_prefix(item: &Item, default: &str) -> String {
    let s = symbol(item, default);
    if s.is_empty() { String::new() } else { format!("{s} ") }
}

/// 具名符号槽：`character` 槽同 [`symbol`]，其他槽取 `metadata[slot_id]`
pub fn slot_symbol<'a>(item: &'a Item, slot_id: &str, default: &'a str) -> &'a str {
    if slot_id == "character" { symbol(item, default) } else { item.metadata(slot_id).unwrap_or(default) }
}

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

/// 计时进度条：`█` 已过、`░` 剩余，可选 `│` 光标
pub fn timer_progress_bar(percent: f64, width: usize, cursor_percent: Option<f64>) -> String {
    bar(percent, width, cursor_percent, '█')
}

/// 滑块：`▓` 已用、`░` 剩余，可选 `│` 光标（默认宽 10）
pub fn slider_bar(percent: f64, width: usize, cursor_percent: Option<f64>) -> String {
    bar(percent, width, cursor_percent, '▓')
}

/// 带方括号的用量进度条 `[███░░]`（百分比不做夹取）
pub fn usage_progress_bar(percent: f64, width: usize) -> String {
    let filled = (fmt::round(percent / 100.0 * width as f64).max(0.0) as usize).min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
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
        assert_eq!(timer_progress_bar(50.0, 4, None), "██░░");
        assert_eq!(timer_progress_bar(50.0, 4, Some(100.0)), "██░│");
        assert_eq!(slider_bar(25.0, 4, Some(50.0)), "▓░│░");
        assert_eq!(usage_progress_bar(25.0, 4), "[█░░░]");
    }
}
