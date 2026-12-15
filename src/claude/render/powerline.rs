// powerline 模式：merge 标记与 autoAlign 列宽的预处理、元素（padding、merge、主题、前景覆盖）、flex 分段与端帽、
// 逐元素输出与整行截断。渲染每行时报告用掉的分隔符、主题色与端帽序号。

use super::{FLEX_PLACEHOLDER, Line, LineIndices, RenderedLine, effective_terminal_width, fit_to_width, padding_sides, spread_flex};
use crate::claude::ansi;
use crate::claude::colors::{self, ColorLevel, Colors, FgOverride, Overrides, Style};
use crate::claude::context::RenderContext;
use crate::claude::gradient::{self, Rgb};
use crate::claude::settings::{Dim, Item, Merge, PowerlineConfig, Settings};
use std::borrow::Cow;
use std::ops::Range;

/// 各 item 是否与下一个有内容的 widget 合并（之间不隔 separator/flex）；没有内容的 item 为 false
pub(super) fn merges_with_next(line: Line) -> Vec<bool> {
    let mut merges = vec![false; line.items.len()];
    // 从后往前：当前位置之后、下一个布局项之前是否有内容
    let mut next_rendered = false;
    for i in (0..line.items.len()).rev() {
        if line.items[i].is_layout() {
            next_rendered = false;
        } else if !line.pre[i].is_empty() {
            merges[i] = line.items[i].merges() && next_rendered;
            next_rendered = true;
        }
    }
    merges
}

/// autoAlign 的列：合并的连续元素算作一列，遇到列首 excludeFromAutoAlign 时停止
fn columns(len: usize, merges: impl Fn(usize) -> bool, excluded: impl Fn(usize) -> bool) -> impl Iterator<Item = Range<usize>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= len || excluded(start) {
            return None;
        }
        let mut end = start + 1;
        while end < len && merges(end - 1) {
            end += 1;
        }
        let column = start..end;
        start = end;
        Some(column)
    })
}

/// autoAlign 各列在所有行中的最大宽度（含 padding；no-padding 合并处不计两侧 padding）
pub(super) fn max_widths(settings: &Settings, pre_lines: &[Vec<String>], merges: &[Vec<bool>]) -> Vec<usize> {
    let (lead, trail) = padding_sides(settings);
    let pair = ansi::visible_width(lead) + ansi::visible_width(trail);
    let mut max_widths: Vec<usize> = Vec::new();
    for ((items, pre), merges) in settings.lines.iter().zip(pre_lines).zip(merges) {
        let line = Line { items, pre };
        let rendered: Vec<usize> = (0..items.len()).filter(|&i| line.rendered(i)).collect();
        let line_columns = columns(rendered.len(), |k| merges[rendered[k]], |k| items[rendered[k]].exclude_from_auto_align());
        for (pos, column) in line_columns.enumerate() {
            let start = column.start;
            let total: usize = column
                .map(|k| {
                    let padded = k == start || items[rendered[k - 1]].merge != Some(Merge::NoPadding);
                    ansi::visible_width(&pre[rendered[k]]) + if padded { pair } else { 0 }
                })
                .sum();
            match max_widths.get_mut(pos) {
                Some(m) => *m = (*m).max(total),
                None => max_widths.push(total),
            }
        }
    }
    max_widths
}

/// 有内容的 widget（padding、merge、主题与前景覆盖都已应用）
struct PlElement<'a> {
    content: String,
    /// 前景与背景已去掉空串；bold 含 globalBold
    style: Style<'a>,
    merges_with_next: bool,
    original_index: usize,
    item: &'a Item,
}

const FLEX_SENTINEL: &str = "\x01FLEX_SEP\x01";

pub(super) fn render<'a>(
    ctx: &RenderContext,
    overrides: &'a Overrides<'a>,
    config: &PowerlineConfig,
    line: Line<'a>,
    merges: &[bool],
    max_widths: &[usize],
    indices: &LineIndices,
) -> RenderedLine {
    if line.items.iter().all(Item::is_layout) {
        return RenderedLine::default();
    }
    let terminal_width = effective_terminal_width(ctx);
    let (mut elements, theme_slots) = powerline_elements(ctx, overrides, config, line, merges, indices);
    if elements.is_empty() {
        return RenderedLine::default();
    }
    let segments = Segments::new(line.items, &elements);
    if config.auto_align {
        auto_align(&mut elements, max_widths);
    }
    let (mut text, separator_slots) = write_powerline(ctx.colors, overrides, config, indices, &elements, &segments);
    if segments.total_flex > 0 {
        let parts: Vec<&str> = text.split(FLEX_SENTINEL).collect();
        text = if ctx.codex().is_some() {
            parts.join(FLEX_PLACEHOLDER)
        } else {
            // 宽度未知或不为正时每个 flex 换成一个空格
            match terminal_width.filter(|w| *w > 0) {
                Some(w) => spread_flex(&parts, w),
                None => parts.join(" "),
            }
        };
    }
    let used = LineIndices {
        separator: separator_slots,
        theme: if config.continue_theme_across_lines { theme_slots } else { 0 },
        start_cap: segments.count(),
    };
    RenderedLine { text: fit_to_width(text, terminal_width), used }
}

/// 构造元素：合并时省略相邻的 padding，按主题与前景覆盖确定颜色。另返回主题色序号的用量（每个不与下一个合并的元素一个）
fn powerline_elements<'a>(
    ctx: &RenderContext,
    overrides: &'a Overrides<'a>,
    config: &PowerlineConfig,
    line: Line<'a>,
    merges: &[bool],
    indices: &LineIndices,
) -> (Vec<PlElement<'a>>, usize) {
    let theme =
        config.theme.as_deref().filter(|t| !t.is_empty() && *t != "custom").and_then(|t| colors::powerline_theme(t, ctx.colors.level));
    let theme_start = if config.continue_theme_across_lines { indices.theme } else { 0 };
    let mut theme_slots = 0;
    let (side_lead, side_trail) = padding_sides(ctx.settings);
    let mut elements: Vec<PlElement> = Vec::new();
    // 前一个元素以 no-padding 与本元素合并
    let mut omit_lead = false;
    for (i, item) in line.items.iter().enumerate() {
        if !line.rendered(i) {
            continue;
        }
        let preserve = item.keeps_command_colors();
        let text = if overrides.fg.is_some() && preserve { Cow::Owned(ansi::strip_sgr(&line.pre[i])) } else { Cow::Borrowed(&line.pre[i]) };
        let merges = merges[i];
        let omit_trail = item.merge == Some(Merge::NoPadding) && merges;
        let content = format!("{}{text}{}", if omit_lead { "" } else { side_lead }, if omit_trail { "" } else { side_trail });
        omit_lead = omit_trail;
        let mut style = Style::widget(item);
        style.bold |= ctx.settings.global_bold;
        if let Some(t) = theme {
            let k = theme_start + theme_slots;
            if !preserve {
                style.fg = Some(t.fg[k % t.fg.len()]);
            }
            style.bg = Some(t.bg[k % t.bg.len()]);
        }
        if !merges {
            theme_slots += 1;
        }
        // 渐变覆盖不改元素前景：有效渐变在输出时按列着色，无效渐变保留元素前景
        if let Some(FgOverride::Solid(color)) = overrides.fg {
            style.fg = Some(color);
        }
        style.fg = style.fg.filter(|c| !c.is_empty());
        style.bg = style.bg.filter(|c| !c.is_empty());
        elements.push(PlElement { content, style, merges_with_next: merges, original_index: i, item });
    }
    (elements, theme_slots)
}

/// flex 分隔符把一行分成若干段，每段各有首尾端帽
struct Segments {
    /// 第一个元素之前的 flex 数
    leading_flex: usize,
    total_flex: usize,
    /// 各元素之后紧跟的 flex 数
    flex_after: Vec<usize>,
    /// 各元素所在段的序号
    segment_of: Vec<usize>,
    /// 各元素是否是所在段的第一个元素
    starts_segment: Vec<bool>,
}

impl Segments {
    fn new(items: &[Item], elements: &[PlElement]) -> Self {
        let n = elements.len();
        let mut s =
            Segments { leading_flex: 0, total_flex: 0, flex_after: vec![0; n], segment_of: vec![0; n], starts_segment: vec![false; n] };
        // 下一个要遇到的元素
        let mut next: usize = 0;
        let mut pending_flex = false;
        let mut segment = 0;
        for (i, item) in items.iter().enumerate() {
            if item.is_flex_separator() {
                s.total_flex += 1;
                match next.checked_sub(1) {
                    None => s.leading_flex += 1,
                    Some(last) => {
                        pending_flex = true;
                        s.flex_after[last] += 1;
                    }
                }
                continue;
            }
            if !elements.get(next).is_some_and(|e| e.original_index == i) {
                continue;
            }
            if next == 0 {
                s.starts_segment[next] = true;
            } else if pending_flex {
                segment += 1;
                s.starts_segment[next] = true;
            }
            pending_flex = false;
            s.segment_of[next] = segment;
            next += 1;
        }
        s
    }

    /// 段数，即本行用掉的端帽序号
    fn count(&self) -> usize {
        self.segment_of.last().map_or(0, |s| s + 1)
    }
}

/// autoAlign：各列补空格到 `max_widths` 的宽度，空格加在列的最后一个元素之后
fn auto_align(elements: &mut [PlElement], max_widths: &[usize]) {
    let line_columns: Vec<Range<usize>> =
        columns(elements.len(), |k| elements[k].merges_with_next, |k| elements[k].item.exclude_from_auto_align()).collect();
    for (column, &max_width) in line_columns.into_iter().zip(max_widths) {
        let combined: usize = elements[column.clone()].iter().map(|e| ansi::visible_width(&e.content)).sum();
        if max_width > combined {
            elements[column.end - 1].content.push_str(&" ".repeat(max_width - combined));
        }
    }
}

/// 元素的 bold/dim 与其后各处的复位序列。
/// 元素之后紧跟分隔符或端帽时 bold 延续到它们，dim 总在元素内容之后复位
#[derive(Clone, Copy)]
struct Weight {
    bold: bool,
    dim: bool,
}

impl Weight {
    fn of(style: &Style) -> Self {
        Weight { bold: style.bold, dim: style.dim == Some(Dim::Bool(true)) }
    }

    /// 元素内容之后；`followed`：后面紧跟分隔符或端帽
    fn reset_after_content(self, followed: bool) -> &'static str {
        if self.dim && self.bold && followed {
            "\x1b[22;1m"
        } else if self.dim || (self.bold && !followed) {
            "\x1b[22m"
        } else {
            ""
        }
    }

    /// 分隔符或行尾端帽之后
    fn reset_after_trailer(self) -> &'static str {
        if self.bold || self.dim { "\x1b[22m" } else { "" }
    }

    /// flex 之前的端帽之后
    fn reset_before_flex(self) -> &'static str {
        if self.bold { "\x1b[22m" } else { "" }
    }
}

/// 前景渐变覆盖：跨元素按列连续着色（保留命令颜色的元素不参与）
struct LineGradient<'a> {
    stops: &'a [Rgb],
    width: usize,
    column: usize,
}

/// 第 `segment` 段的端帽（端帽序号跨行延续）
fn cap<'a>(caps: &'a [String], indices: &LineIndices, segment: usize) -> &'a str {
    if caps.is_empty() { "" } else { &caps[(indices.start_cap + segment) % caps.len()] }
}

/// 端帽：有背景时前景取该背景色
fn push_cap(out: &mut String, colors: Colors, cap: &str, bg: Option<&str>) {
    if cap.is_empty() {
        return;
    }
    match bg {
        Some(bg) => {
            colors.push_code(out, colors::bg_to_fg(Some(bg)).as_deref(), false);
            out.push_str(cap);
            out.push_str("\x1b[39m");
        }
        None => out.push_str(cap),
    }
}

/// 元素文本及其后的颜色复位；保留命令颜色的元素只加背景，之后全部复位
fn push_element(out: &mut String, colors: Colors, el: &PlElement, followed: bool, gradient: Option<&mut LineGradient>) {
    let Style { fg, bg, bold, dim } = el.style;
    if el.item.keeps_command_colors() {
        colors.push_code(out, bg, true);
        out.push_str(&el.content);
        out.push_str("\x1b[0m");
        return;
    }
    let weight = Weight::of(&el.style);
    if weight.bold {
        out.push_str("\x1b[1m");
    }
    if weight.dim {
        out.push_str("\x1b[2m");
    }
    let text =
        if dim == Some(Dim::Parens) { Cow::Owned(colors::apply_parens_dim(&el.content, bold)) } else { Cow::Borrowed(el.content.as_str()) };
    if gradient.is_none() {
        colors.push_code(out, fg, false);
    }
    colors.push_code(out, bg, true);
    match gradient {
        Some(g) => {
            (g.column, _) = gradient::apply_line_gradient_segment(out, &text, g.stops, colors.level, g.column, g.width);
        }
        None => out.push_str(&text),
    }
    out.push_str("\x1b[49m\x1b[39m");
    out.push_str(weight.reset_after_content(followed));
}

/// 分隔符：颜色取两侧元素的背景色（反色时互换），两侧背景相同时前景取元素前景
fn push_separator(out: &mut String, colors: Colors, separator: &str, invert: bool, el: &PlElement, next: &PlElement) {
    match (el.style.bg, next.style.bg) {
        (Some(a), Some(b)) => {
            let (fg, bg) = if invert {
                (if a == b { next.style.fg.map(Cow::Borrowed) } else { colors::bg_to_fg(Some(b)).map(Cow::Owned) }, a)
            } else {
                (if a == b { el.style.fg.map(Cow::Borrowed) } else { colors::bg_to_fg(Some(a)).map(Cow::Owned) }, b)
            };
            colors.push_code(out, fg.as_deref(), false);
            colors.push_code(out, Some(bg), true);
            out.push_str(separator);
            out.push_str("\x1b[39m\x1b[49m");
        }
        (Some(bg), None) | (None, Some(bg)) => {
            colors.push_code(out, colors::bg_to_fg(Some(bg)).as_deref(), false);
            out.push_str(separator);
            out.push_str("\x1b[39m");
        }
        (None, None) => out.push_str(separator),
    }
}

/// 依次输出端帽、元素与分隔符，flex 位置写入占位符。另返回分隔符序号的用量：
/// 每个后面还有元素、不与下一个合并且之后没有 flex 的元素一个（没有配置分隔符时也计数）
fn write_powerline(
    colors: Colors,
    overrides: &Overrides,
    config: &PowerlineConfig,
    indices: &LineIndices,
    elements: &[PlElement],
    segments: &Segments,
) -> (String, usize) {
    let mut line_gradient = overrides
        .gradient()
        .filter(|_| colors.level != ColorLevel::Ansi16)
        .map(|stops| {
            let width = elements.iter().filter(|e| !e.item.keeps_command_colors()).map(|e| ansi::visible_width(&e.content)).sum();
            LineGradient { stops, width, column: 0 }
        })
        .filter(|g| g.width > 1);
    let mut out = FLEX_SENTINEL.repeat(segments.leading_flex);
    let mut separator_slots = 0;
    for (i, el) in elements.iter().enumerate() {
        let next = elements.get(i + 1);
        let weight = Weight::of(&el.style);
        let bg = el.style.bg;
        let segment = segments.segment_of[i];
        let end_cap = cap(&config.end_caps, indices, segment);
        let flex_after = segments.flex_after[i];
        let joined = next.filter(|_| !el.merges_with_next);
        let separator_before = joined.filter(|_| !config.separators.is_empty());
        let end_cap_after = !end_cap.is_empty() && (flex_after > 0 || next.is_none());
        if segments.starts_segment[i] {
            push_cap(&mut out, colors, cap(&config.start_caps, indices, segment), bg);
        }
        push_element(&mut out, colors, el, separator_before.is_some() || end_cap_after, line_gradient.as_mut());
        if flex_after > 0 {
            push_cap(&mut out, colors, end_cap, bg);
            out.push_str(weight.reset_before_flex());
            out.push_str(&FLEX_SENTINEL.repeat(flex_after));
        } else if joined.is_some() {
            if let Some(next) = separator_before {
                let k = (indices.separator + separator_slots) % config.separators.len();
                let invert = config.separator_invert_background.get(k).copied().unwrap_or(false);
                push_separator(&mut out, colors, &config.separators[k], invert, el, next);
                out.push_str(weight.reset_after_trailer());
            }
            separator_slots += 1;
        } else if next.is_none() && !end_cap.is_empty() {
            push_cap(&mut out, colors, end_cap, bg);
            out.push_str(weight.reset_after_trailer());
        }
    }
    (out, separator_slots)
}
