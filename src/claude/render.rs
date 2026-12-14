// 渲染引擎：预渲染全部 widget，按普通模式或 powerline 模式拼接每一行（分隔符、padding、merge、flex、
// autoAlign、主题、端帽、颜色覆盖、渐变、截断），并维护跨行的分隔符/主题/端帽序号。

use super::ansi;
use super::colors::{self, ColorLevel, Colors};
use super::context::{RenderContext, RenderError};
use super::fmt;
use super::gradient;
use super::settings::{Dim, FlexMode, Item, Merge, PaddingSide, Settings};
use super::widgets;
use std::borrow::Cow;
use std::collections::HashMap;

/// 预渲染结果（与该行的 item 一一对应）
pub struct PreRendered {
    pub content: String,
    pub plain_length: usize,
}

/// 渲染一行时用到的跨行序号
#[derive(Clone, Copy, Debug, Default)]
pub struct LineIndices {
    pub global_separator_index: usize,
    pub global_powerline_theme_index: usize,
    pub global_powerline_start_cap_index: usize,
}

fn is_layout(item: &Item) -> bool {
    item.widget_type == "separator" || item.widget_type == "flex-separator"
}

/// JS 真值的字符串选项（`undefined` 与 `""` 为假）
fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|v| !v.is_empty())
}

/// 颜色覆盖是否生效（非空且不是 `none`）
fn active_override(s: &Option<String>) -> Option<&str> {
    truthy(s).filter(|v| *v != "none")
}

fn padding_sides(padding: &str, side: PaddingSide) -> (&str, &str) {
    match side {
        PaddingSide::Left => (padding, ""),
        PaddingSide::Right => ("", padding),
        PaddingSide::Both => (padding, padding),
    }
}

/// `preRenderAllWidgets`：先行后 item，每个 item 渲染一次；minimalistMode 时强制 `rawValue: true`
pub fn pre_render_all(ctx: &RenderContext) -> Result<Vec<Vec<PreRendered>>, RenderError> {
    let mut lines = Vec::with_capacity(ctx.settings.lines.len());
    for line in &ctx.settings.lines {
        let mut out = Vec::with_capacity(line.len());
        for item in line {
            if is_layout(item) || widgets::lookup(&item.widget_type).is_none() {
                out.push(PreRendered { content: String::new(), plain_length: 0 });
                continue;
            }
            let effective = if ctx.minimalist() { Cow::Owned(Item { raw_value: Some(true), ..item.clone() }) } else { Cow::Borrowed(item) };
            let content = widgets::render(&effective, ctx)?;
            let plain_length = ansi::visible_width(&content);
            out.push(PreRendered { content, plain_length });
        }
        lines.push(out);
    }
    Ok(lines)
}

/// 渲染所有行，返回要输出的行（去掉转义序列后为空白的行不输出，也不推进跨行序号）
pub fn render_lines(ctx: &RenderContext) -> Result<Vec<String>, RenderError> {
    let settings = ctx.settings;
    let pre_lines = pre_render_all(ctx)?;
    let max_widths =
        if settings.powerline.enabled && settings.powerline.auto_align { calculate_max_widths(&pre_lines, settings) } else { Vec::new() };
    let mut indices = LineIndices::default();
    let mut out = Vec::new();
    for (items, pre) in settings.lines.iter().zip(&pre_lines) {
        if items.is_empty() {
            continue;
        }
        let line = render_status_line(items, ctx, &indices, pre, &max_widths)?;
        if fmt::js_trim(&ansi::visible_text(&line)).is_empty() {
            continue;
        }
        out.push(line);
        indices.global_separator_index += count_separator_slots(items, pre);
        if settings.powerline.enabled {
            indices.global_powerline_start_cap_index += count_powerline_start_cap_slots(items, pre);
            if settings.powerline.continue_theme_across_lines {
                indices.global_powerline_theme_index += count_powerline_theme_slots(items, pre);
            }
        }
    }
    Ok(out)
}

/// `hasNextRenderedWidgetBeforeSeparator`
fn has_next_rendered_before_separator(items: &[Item], pre: &[PreRendered], index: usize) -> bool {
    for j in index + 1..items.len() {
        if is_layout(&items[j]) {
            return false;
        }
        if !pre[j].content.is_empty() {
            return true;
        }
    }
    false
}

/// powerline autoAlign 的各列宽度（含 padding；合并的 widget 算作一列）
pub fn calculate_max_widths(lines: &[Vec<PreRendered>], settings: &Settings) -> Vec<usize> {
    let mut max_widths: Vec<usize> = Vec::new();
    let padding = settings.default_padding.as_deref().unwrap_or("");
    let (lead, trail) = padding_sides(padding, settings.default_padding_side);
    let pair = ansi::visible_width(lead) + ansi::visible_width(trail);
    for (items, pre) in settings.lines.iter().zip(lines) {
        // (内容宽度, 是否与下一个合并, merge 是否为 no-padding, excludeFromAutoAlign)
        let rendered: Vec<(usize, bool, bool, bool)> = items
            .iter()
            .enumerate()
            .filter(|(i, item)| !is_layout(item) && !pre[*i].content.is_empty())
            .map(|(i, item)| {
                let merges = item.merges() && has_next_rendered_before_separator(items, pre, i);
                (pre[i].plain_length, merges, item.merge == Some(Merge::NoPadding), item.exclude_from_auto_align())
            })
            .collect();
        let mut pos = 0;
        let mut i = 0;
        while i < rendered.len() {
            if rendered[i].3 {
                break;
            }
            let mut total = rendered[i].0 + pair;
            let mut j = i;
            while j + 1 < rendered.len() && rendered[j].1 {
                j += 1;
                total += rendered[j].0 + if rendered[j - 1].2 { 0 } else { pair };
            }
            match max_widths.get_mut(pos) {
                Some(m) => *m = (*m).max(total),
                None => max_widths.push(total),
            }
            i = j + 1;
            pos += 1;
        }
    }
    max_widths
}

/// `resolveEffectiveTerminalWidth`（isPreview 恒为 false）
fn effective_terminal_width(ctx: &RenderContext) -> Result<Option<i64>, RenderError> {
    let Some(detected) = ctx.terminal_width.filter(|w| *w != 0) else {
        return Ok(None);
    };
    Ok(Some(match ctx.settings.flex_mode {
        FlexMode::Full => detected - 6,
        FlexMode::FullMinus40 => detected - 40,
        FlexMode::FullUntilCompact => {
            let pct = widgets::context::context_percentage(ctx)?;
            if pct >= ctx.settings.compact_threshold { detected - 40 } else { detected - 6 }
        }
    }))
}

/// `formatSeparator`
fn format_separator(sep: &str) -> Cow<'_, str> {
    match sep {
        "|" => Cow::Borrowed(" | "),
        " " => Cow::Borrowed(" "),
        "," => Cow::Borrowed(", "),
        "-" => Cow::Borrowed(" - "),
        other => Cow::Borrowed(other),
    }
}

/// 按 flex 占位把剩余宽度均分（余数从左往右各加 1）
fn distribute_flex(parts: &[String], terminal_width: i64) -> String {
    let content: i64 = parts.iter().map(|p| ansi::visible_width(p) as i64).sum();
    let flex_count = parts.len() as i64 - 1;
    let total = (terminal_width - content).max(0);
    let (per, extra) = if flex_count > 0 { (total / flex_count, total % flex_count) } else { (0, 0) };
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            let n = per + if (i as i64 - 1) < extra { 1 } else { 0 };
            out.push_str(&" ".repeat(n as usize));
        }
        out.push_str(part);
    }
    out
}

/// `renderStatusLine`
pub fn render_status_line(
    items: &[Item],
    ctx: &RenderContext,
    indices: &LineIndices,
    pre: &[PreRendered],
    max_widths: &[usize],
) -> Result<String, RenderError> {
    if ctx.settings.powerline.enabled { render_powerline(items, ctx, indices, pre, max_widths) } else { render_normal(items, ctx, pre) }
}

/// 普通模式的元素
struct Element<'a> {
    content: String,
    kind: ElementKind,
    item: &'a Item,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ElementKind {
    Separator,
    Flex,
    Widget,
}

fn render_normal(items: &[Item], ctx: &RenderContext, pre: &[PreRendered]) -> Result<String, RenderError> {
    let settings = ctx.settings;
    let colors = &ctx.colors;
    let fg_override = active_override(&settings.override_foreground_color);
    let bg_override = active_override(&settings.override_background_color);
    // `applyColorsWithOverride`
    let paint = |text: &str, fg: Option<&str>, bg: Option<&str>, bold: bool, dim: Option<Dim>| -> String {
        let mut fg = fg;
        if let Some(o) = fg_override {
            if !gradient::is_gradient_spec(Some(o)) {
                fg = Some(o);
            } else if colors.level != ColorLevel::Ansi16 {
                fg = None;
            }
        }
        let bg = bg_override.or(bg);
        colors.apply(text, fg, bg, settings.global_bold || bold, dim)
    };
    let detected = ctx.terminal_width;
    let terminal_width = effective_terminal_width(ctx)?;

    let mut elements: Vec<Element> = Vec::new();
    let mut has_flex = false;
    for (i, item) in items.iter().enumerate() {
        if item.widget_type == "separator" {
            let has_content_before =
                items[..i].iter().zip(pre).rposition(|(it, _)| !is_layout(it)).is_some_and(|j| !pre[j].content.is_empty());
            if !has_content_before {
                continue;
            }
            let sep_char = item.character.as_deref().or(settings.default_separator.as_deref()).unwrap_or("|");
            let formatted = format_separator(sep_char);
            let mut color: Option<&str> = Some(item.color.as_deref().unwrap_or("gray"));
            let mut bg = item.background_color.as_deref();
            let mut bold = item.bold();
            let mut dim = item.dim;
            if settings.inherit_separator_colors && i > 0 && truthy(&item.color).is_none() && truthy(&item.background_color).is_none() {
                let prev = &items[i - 1];
                if !is_layout(prev) {
                    color = Some(truthy(&prev.color).unwrap_or_else(|| widgets::default_color(&prev.widget_type)));
                    bg = prev.background_color.as_deref();
                    bold = prev.bold();
                    dim = prev.dim;
                }
            }
            elements.push(Element { content: paint(&formatted, color, bg, bold, dim), kind: ElementKind::Separator, item });
            continue;
        }
        if item.widget_type == "flex-separator" {
            elements.push(Element { content: "FLEX".to_string(), kind: ElementKind::Flex, item });
            has_flex = true;
            continue;
        }
        let text = &pre[i].content;
        if text.is_empty() {
            continue;
        }
        let default_color = widgets::default_color(&item.widget_type);
        let content = if item.widget_type == "custom-command" && item.preserve_colors() {
            match item.max_width {
                Some(mw) if mw > 0.0 && ansi::visible_width(text) as f64 > mw => ansi::truncate_styled(text, mw, false),
                _ => text.clone(),
            }
        } else {
            paint(text, Some(item.color.as_deref().unwrap_or(default_color)), item.background_color.as_deref(), item.bold(), item.dim)
        };
        elements.push(Element { content, kind: ElementKind::Widget, item });
    }
    if elements.is_empty() {
        return Ok(String::new());
    }
    while elements.last().is_some_and(|e| e.kind == ElementKind::Separator) {
        elements.pop();
    }

    let padding = settings.default_padding.as_deref().unwrap_or("");
    let (side_lead, side_trail) = padding_sides(padding, settings.default_padding_side);
    let default_sep = truthy(&settings.default_separator).map(format_separator);
    let has_color_override = fg_override.is_some() || bg_override.is_some();
    let mut finals: Vec<String> = Vec::with_capacity(elements.len() * 2);
    for (index, elem) in elements.iter().enumerate() {
        let prev = if index > 0 { Some(&elements[index - 1]) } else { None };
        if let (Some(sep), Some(prev)) = (&default_sep, prev)
            && elem.kind != ElementKind::Flex
            && prev.kind != ElementKind::Flex
            && !prev.item.merges()
        {
            if settings.inherit_separator_colors {
                let mut color = truthy(&prev.item.color);
                if color.is_none() && !is_layout(prev.item) {
                    color = Some(widgets::default_color(&prev.item.widget_type));
                }
                finals.push(paint(sep, color, prev.item.background_color.as_deref(), prev.item.bold(), prev.item.dim));
            } else if has_color_override {
                finals.push(paint(sep, None, None, false, None));
            } else {
                finals.push(sep.to_string());
            }
        }
        if elem.kind != ElementKind::Widget {
            finals.push(elem.content.clone());
            continue;
        }
        let next = elements.get(index + 1);
        let omit_lead = prev.is_some_and(|p| p.item.merge == Some(Merge::NoPadding));
        let omit_trail = elem.item.merge == Some(Merge::NoPadding) && next.is_some_and(|n| n.kind == ElementKind::Widget);
        if padding.is_empty() {
            finals.push(elem.content.clone());
            continue;
        }
        let item_bg = truthy(&elem.item.background_color);
        let piece = |side: &str, omit: bool| -> String {
            if omit || side.is_empty() {
                String::new()
            } else if item_bg.is_some() || has_color_override {
                paint(side, None, elem.item.background_color.as_deref(), false, None)
            } else {
                colors.chalk_reset(side)
            }
        };
        finals.push(format!("{}{}{}", piece(side_lead, omit_lead), elem.content, piece(side_trail, omit_trail)));
    }

    let mut line = match terminal_width {
        Some(tw) if has_flex && tw != 0 => {
            let mut parts: Vec<String> = vec![String::new()];
            for e in finals {
                if e == "FLEX" {
                    parts.push(String::new());
                } else {
                    parts.last_mut().expect("至少一段").push_str(&e);
                }
            }
            distribute_flex(&parts, tw)
        }
        _ if has_flex => {
            let gray_sep = colors.chalk_gray(" | ");
            finals.iter().map(|e| if e == "FLEX" { gray_sep.as_str() } else { e.as_str() }).collect()
        }
        _ => finals.concat(),
    };
    // `terminalWidth ?? detectedWidth`
    let max_width = match terminal_width {
        Some(w) => Some(w),
        None => detected,
    };
    if let Some(mw) = max_width.filter(|w| *w > 0)
        && ansi::visible_width(&line) as i64 > mw
    {
        line = ansi::truncate_styled(&line, mw as f64, true);
    }
    if let Some(stops) = gradient::parse_gradient_spec(settings.override_foreground_color.as_deref()) {
        line = gradient::apply_line_gradient(&line, &stops, colors.level);
    }
    Ok(line)
}

/// powerline 模式的 widget 元素
struct PlElement<'a> {
    content: String,
    bg: Option<String>,
    fg: Option<String>,
    merges_with_next: bool,
    original_index: usize,
    item: &'a Item,
}

impl PlElement<'_> {
    fn preserve_colors(&self) -> bool {
        self.item.widget_type == "custom-command" && self.item.preserve_colors()
    }
}

const FLEX_SENTINEL: &str = "\x01FLEX_SEP\x01";

fn render_powerline(
    items: &[Item],
    ctx: &RenderContext,
    indices: &LineIndices,
    pre: &[PreRendered],
    max_widths: &[usize],
) -> Result<String, RenderError> {
    let settings = ctx.settings;
    let config = &settings.powerline;
    let colors: &Colors = &ctx.colors;
    let level = colors.level;
    let separators = &config.separators;
    let start_caps = &config.start_caps;
    let end_caps = &config.end_caps;
    let start_cap_index = indices.global_powerline_start_cap_index;
    let cap = |caps: &Vec<String>, offset: usize| -> String {
        if caps.is_empty() { String::new() } else { caps[(start_cap_index + offset) % caps.len()].clone() }
    };
    let theme = config.theme.as_deref().filter(|t| !t.is_empty() && *t != "custom").and_then(|t| colors::powerline_theme(t, level));
    let fg_override = active_override(&settings.override_foreground_color);
    let gradient_stops = gradient::parse_gradient_spec(settings.override_foreground_color.as_deref());

    if items.iter().all(is_layout) {
        return Ok(String::new());
    }
    let terminal_width = effective_terminal_width(ctx)?;
    let mut theme_index = if config.continue_theme_across_lines { indices.global_powerline_theme_index } else { 0 };

    let can_merge_with_next = |index: usize| items[index].merges() && has_next_rendered_before_separator(items, pre, index);
    let previous_rendered = |index: usize| -> Option<usize> {
        for j in (0..index).rev() {
            if is_layout(&items[j]) {
                return None;
            }
            if !pre[j].content.is_empty() {
                return Some(j);
            }
        }
        None
    };

    let padding = settings.default_padding.as_deref().unwrap_or("");
    let (side_lead, side_trail) = padding_sides(padding, settings.default_padding_side);
    let mut elements: Vec<PlElement> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if is_layout(item) || pre[i].content.is_empty() {
            continue;
        }
        let mut text = Cow::Borrowed(pre[i].content.as_str());
        let preserve = item.widget_type == "custom-command" && item.preserve_colors();
        if fg_override.is_some() && preserve {
            text = Cow::Owned(ansi::strip_sgr(&text));
        }
        let merges = can_merge_with_next(i);
        let omit_lead = previous_rendered(i).is_some_and(|p| items[p].merge == Some(Merge::NoPadding) && can_merge_with_next(p));
        let omit_trail = item.merge == Some(Merge::NoPadding) && merges;
        let content = format!("{}{}{}", if omit_lead { "" } else { side_lead }, text, if omit_trail { "" } else { side_trail });
        let mut fg: Option<String> = Some(item.color.clone().unwrap_or_else(|| widgets::default_color(&item.widget_type).to_string()));
        let mut bg = item.background_color.clone();
        if let Some(t) = theme {
            if !preserve {
                fg = Some(t.fg[theme_index % t.fg.len()].to_string());
            }
            bg = Some(t.bg[theme_index % t.bg.len()].to_string());
            if !merges {
                theme_index += 1;
            }
        }
        if let Some(o) = fg_override
            && !gradient::is_gradient_spec(Some(o))
        {
            fg = Some(o.to_string());
        }
        elements.push(PlElement { content, bg, fg, merges_with_next: merges, original_index: i, item });
    }
    if elements.is_empty() {
        return Ok(String::new());
    }

    // 段与 flex 占位
    let rendered_by_original: HashMap<usize, usize> = elements.iter().enumerate().map(|(k, e)| (e.original_index, k)).collect();
    let mut flex_after: HashMap<usize, usize> = HashMap::new();
    let mut start_cap_before: HashMap<usize, usize> = HashMap::new();
    let mut segment_of: HashMap<usize, usize> = HashMap::new();
    let mut leading_flex = 0;
    let mut total_flex = 0;
    let mut last_rendered: Option<usize> = None;
    let mut pending_flex = 0;
    let mut segment = 0;
    let mut has_segment = false;
    for (i, item) in items.iter().enumerate() {
        if item.widget_type == "separator" {
            continue;
        }
        if item.widget_type == "flex-separator" {
            total_flex += 1;
            match last_rendered {
                None => leading_flex += 1,
                Some(r) => {
                    pending_flex += 1;
                    *flex_after.entry(r).or_insert(0) += 1;
                }
            }
            continue;
        }
        if let Some(&r) = rendered_by_original.get(&i) {
            if !has_segment {
                start_cap_before.insert(r, segment);
                pending_flex = 0;
                has_segment = true;
            } else if pending_flex > 0 {
                segment += 1;
                start_cap_before.insert(r, segment);
                pending_flex = 0;
            }
            segment_of.insert(r, segment);
            last_rendered = Some(r);
        }
    }

    if config.auto_align {
        let mut pos = 0;
        let mut i = 0;
        while i < elements.len() {
            if elements[i].item.exclude_from_auto_align() {
                break;
            }
            let prev_merged = i > 0 && elements[i - 1].merges_with_next;
            if !prev_merged {
                if let Some(&max_width) = max_widths.get(pos) {
                    let mut combined = ansi::visible_width(&elements[i].content);
                    let mut j = i;
                    while j + 1 < elements.len() && elements[j].merges_with_next {
                        j += 1;
                        combined += ansi::visible_width(&elements[j].content);
                    }
                    if max_width > combined {
                        elements[j].content.push_str(&" ".repeat(max_width - combined));
                    }
                    i = j;
                }
                pos += 1;
            }
            i += 1;
        }
    }

    let gradient_width: usize = match &gradient_stops {
        Some(_) if level != ColorLevel::Ansi16 => {
            elements.iter().filter(|e| !e.preserve_colors()).map(|e| ansi::visible_width(&e.content)).sum()
        }
        _ => 0,
    };
    let mut gradient_column = 0;
    let fg_code = |name: Option<&str>| colors.ansi_code(name, false);
    let bg_code = |name: Option<&str>| colors.ansi_code(name, true);
    let cap_with_bg = |out: &mut String, cap_text: &str, bg: Option<&str>| match bg {
        Some(bg) => {
            out.push_str(&fg_code(colors::bg_to_fg(Some(bg)).as_deref()));
            out.push_str(cap_text);
            out.push_str("\x1b[39m");
        }
        None => out.push_str(cap_text),
    };

    let mut result = FLEX_SENTINEL.repeat(leading_flex);
    let mut local_separator_index = 0;
    let n = elements.len();
    for i in 0..n {
        let el = &elements[i];
        let next = elements.get(i + 1);
        let bold = settings.global_bold || el.item.bold();
        let dim = el.item.dim == Some(Dim::Bool(true));
        let needs_separator = i + 1 < n && !separators.is_empty() && !el.merges_with_next;
        let flex_count_after = flex_after.get(&i).copied().unwrap_or(0);
        let segment_offset = segment_of.get(&i).copied().unwrap_or(0);
        let is_last = i == n - 1;
        let has_end_cap_after = !cap(end_caps, segment_offset).is_empty() && (flex_count_after > 0 || is_last);
        let el_bg = truthy(&el.bg);
        let el_fg = truthy(&el.fg);
        if let Some(&offset) = start_cap_before.get(&i) {
            let start = cap(start_caps, offset);
            if !start.is_empty() {
                cap_with_bg(&mut result, &start, el_bg);
            }
        }
        let preserve = el.preserve_colors();
        if bold && !preserve {
            result.push_str("\x1b[1m");
        }
        if dim && !preserve {
            result.push_str("\x1b[2m");
        }
        let text_stops = if !preserve && gradient_width > 1 { gradient_stops.as_deref() } else { None };
        let styled = if el.item.dim == Some(Dim::Parens) && !preserve {
            Cow::Owned(colors::apply_parens_dim(&el.content, bold))
        } else {
            Cow::Borrowed(el.content.as_str())
        };
        if el_fg.is_some() && !preserve && text_stops.is_none() {
            result.push_str(&fg_code(el_fg));
        }
        if el_bg.is_some() {
            result.push_str(&bg_code(el_bg));
        }
        if let Some(stops) = text_stops {
            let (text, next_col) = gradient::apply_line_gradient_segment(&styled, stops, level, gradient_column, gradient_width);
            result.push_str(&text);
            gradient_column = next_col;
        } else {
            result.push_str(&styled);
        }
        if preserve {
            result.push_str("\x1b[0m");
        } else {
            result.push_str("\x1b[49m\x1b[39m");
            if dim && bold && (needs_separator || has_end_cap_after) {
                result.push_str("\x1b[22;1m");
            } else if dim || (bold && !needs_separator && !has_end_cap_after) {
                result.push_str("\x1b[22m");
            }
        }
        if flex_count_after > 0 {
            let end = cap(end_caps, segment_offset);
            if !end.is_empty() {
                cap_with_bg(&mut result, &end, el_bg);
            }
            if bold {
                result.push_str("\x1b[22m");
            }
            result.push_str(&FLEX_SENTINEL.repeat(flex_count_after));
            continue;
        }
        if needs_separator {
            let next = next.expect("needs_separator 意味着存在下一个元素");
            let sep_index = (indices.global_separator_index + local_separator_index) % separators.len();
            let separator = &separators[sep_index];
            let invert = config.separator_invert_background.get(sep_index).copied().unwrap_or(false);
            let next_bg = truthy(&next.bg);
            let out = match (el_bg, next_bg) {
                (Some(a), Some(b)) => {
                    let (fg, bg) = if invert {
                        (if a == b { next.fg.clone() } else { colors::bg_to_fg(Some(b)) }, a)
                    } else {
                        (if a == b { el.fg.clone() } else { colors::bg_to_fg(Some(a)) }, b)
                    };
                    format!("{}{}{separator}\x1b[39m\x1b[49m", fg_code(fg.as_deref()), bg_code(Some(bg)))
                }
                (Some(a), None) => format!("{}{separator}\x1b[39m", fg_code(colors::bg_to_fg(Some(a)).as_deref())),
                (None, Some(b)) => format!("{}{separator}\x1b[39m", fg_code(colors::bg_to_fg(Some(b)).as_deref())),
                (None, None) => separator.clone(),
            };
            result.push_str(&out);
            if bold || dim {
                result.push_str("\x1b[22m");
            }
            local_separator_index += 1;
        }
    }
    // 最后一个元素的端帽
    {
        let last_index = n - 1;
        let last = &elements[last_index];
        let bold = settings.global_bold || last.item.bold();
        let dim = last.item.dim == Some(Dim::Bool(true));
        let end = cap(end_caps, segment_of.get(&last_index).copied().unwrap_or(0));
        let has_flex_after = flex_after.get(&last_index).copied().unwrap_or(0) > 0;
        if !end.is_empty() && !has_flex_after {
            cap_with_bg(&mut result, &end, truthy(&last.bg));
            if bold || dim {
                result.push_str("\x1b[22m");
            }
        }
    }
    let tw = terminal_width.filter(|w| *w > 0);
    if total_flex > 0 {
        let parts: Vec<String> = result.split(FLEX_SENTINEL).map(str::to_string).collect();
        result = match tw {
            Some(w) => distribute_flex(&parts, w),
            None => parts.join(" "),
        };
    }
    if let Some(w) = tw
        && ansi::visible_width(&result) as i64 > w
    {
        result = ansi::truncate_styled(&result, w as f64, true);
    }
    Ok(result)
}

/// `countSeparatorSlots`
pub fn count_separator_slots(items: &[Item], pre: &[PreRendered]) -> usize {
    let mut count = 0;
    let mut has_prev = false;
    let mut prev_merges = false;
    for (i, item) in items.iter().enumerate() {
        match item.widget_type.as_str() {
            "separator" => {
                if has_prev {
                    prev_merges = false;
                }
                continue;
            }
            "flex-separator" => {
                has_prev = false;
                prev_merges = false;
                continue;
            }
            _ => {}
        }
        if pre[i].content.is_empty() {
            continue;
        }
        if has_prev && !prev_merges {
            count += 1;
        }
        has_prev = true;
        prev_merges = item.merges();
    }
    count
}

/// `countPowerlineStartCapSlots`
pub fn count_powerline_start_cap_slots(items: &[Item], pre: &[PreRendered]) -> usize {
    let mut pending = false;
    let mut has_segment = false;
    let mut count = 0;
    for (i, item) in items.iter().enumerate() {
        match item.widget_type.as_str() {
            "separator" => continue,
            "flex-separator" => {
                if has_segment {
                    pending = true;
                }
                continue;
            }
            _ => {}
        }
        if pre[i].content.is_empty() {
            continue;
        }
        if !has_segment {
            has_segment = true;
            count = 1;
        } else if pending {
            count += 1;
            pending = false;
        }
    }
    count
}

/// `countPowerlineThemeSlots`
pub fn count_powerline_theme_slots(items: &[Item], pre: &[PreRendered]) -> usize {
    let mut prev: Option<&Item> = None;
    let mut count = 0;
    for (i, item) in items.iter().enumerate() {
        if is_layout(item) {
            prev = None;
            continue;
        }
        if pre[i].content.is_empty() {
            continue;
        }
        if !prev.is_some_and(Item::merges) {
            count += 1;
        }
        prev = Some(item);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::{Fixture, item};
    use serde_json::{Value, json};

    // 期望输出与原版 ccstatusline-zh 2.2.25 在相同配置、相同 CCSTATUSLINE_WIDTH 下的输出一致
    fn render(width: Option<i64>, mut settings: Value) -> Vec<String> {
        for line in settings["lines"].as_array_mut().unwrap() {
            for (i, it) in line.as_array_mut().unwrap().iter_mut().enumerate() {
                it.as_object_mut().unwrap().entry("id").or_insert_with(|| i.to_string().into());
            }
        }
        let mut f = Fixture::with_settings(r#"{"model":"M"}"#, &settings.to_string());
        f.terminal_width = width;
        render_lines(&f.ctx()).unwrap()
    }

    fn t(text: &str, extra: Value) -> Value {
        let mut v = json!({"type": "custom-text", "customText": text});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn cmd(command: &str, extra: Value) -> Value {
        let mut v = json!({"type": "custom-command", "commandPath": command});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn flex() -> Value {
        json!({"type": "flex-separator"})
    }

    #[test]
    fn powerline_caps_and_separator_colors() {
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "powerline": {"enabled": true, "separators": ["\u{E0B0}", "\u{E0B2}"], "separatorInvertBackground": [false, true],
                              "startCaps": ["\u{E0B6}"], "endCaps": ["\u{E0B4}"]},
                "lines": [
                    [t("A", json!({"color": "white", "backgroundColor": "bgRed"})), t("B", json!({"color": "black", "backgroundColor": "bgBlue"})),
                     t("C", json!({"color": "yellow", "backgroundColor": "bgBlue"})), t("D", json!({"color": "cyan"}))],
                    [t("E", json!({"color": "white"})), t("F", json!({"color": "black", "backgroundColor": "bgGreen"})),
                     t("G", json!({"color": "red", "backgroundColor": "bgGreen"}))],
                    [t("H", json!({})), t("I", json!({}))],
                ],
            }),
        );
        assert_eq!(
            out,
            vec![
                // 背景不同：前景取前一段背景；背景相同：反色分隔符取下一段前景；下一段无背景：只设前景
                "\x1b[31m\u{E0B6}\x1b[39m\x1b[37m\x1b[41mA\x1b[49m\x1b[39m\x1b[31m\x1b[44m\u{E0B0}\x1b[39m\x1b[49m\x1b[30m\x1b[44mB\x1b[49m\x1b[39m\x1b[33m\x1b[44m\u{E0B2}\x1b[39m\x1b[49m\x1b[33m\x1b[44mC\x1b[49m\x1b[39m\x1b[34m\u{E0B0}\x1b[39m\x1b[36mD\x1b[49m\x1b[39m\u{E0B4}",
                // 分隔符序号跨行延续；前一段无背景：前景取下一段背景
                "\u{E0B6}\x1b[37mE\x1b[49m\x1b[39m\x1b[32m\u{E0B2}\x1b[39m\x1b[30m\x1b[42mF\x1b[49m\x1b[39m\x1b[30m\x1b[42m\u{E0B0}\x1b[39m\x1b[49m\x1b[31m\x1b[42mG\x1b[49m\x1b[39m\x1b[32m\u{E0B4}\x1b[39m",
                "\u{E0B6}\x1b[37mH\x1b[49m\x1b[39m\u{E0B2}\x1b[37mI\x1b[49m\x1b[39m\u{E0B4}",
            ]
        );
    }

    #[test]
    fn powerline_bold_dim_resets() {
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "powerline": {"enabled": true, "separators": [">"], "endCaps": ["]"]},
                "lines": [[
                    t("A", json!({"bold": true, "backgroundColor": "bgRed"})),
                    t("B", json!({"dim": true, "backgroundColor": "bgBlue"})),
                    t("C", json!({"bold": true, "dim": true, "backgroundColor": "bgRed"})),
                    t("D (x)", json!({"dim": "parens", "backgroundColor": "bgGreen"})),
                    t("E", json!({"bold": true, "dim": true, "backgroundColor": "bgBlue"})),
                ]],
            }),
        );
        assert_eq!(
            out,
            vec![
                "\x1b[1m\x1b[37m\x1b[41mA\x1b[49m\x1b[39m\x1b[31m\x1b[44m>\x1b[39m\x1b[49m\x1b[22m\x1b[2m\x1b[37m\x1b[44mB\x1b[49m\x1b[39m\x1b[22m\x1b[34m\x1b[41m>\x1b[39m\x1b[49m\x1b[22m\x1b[1m\x1b[2m\x1b[37m\x1b[41mC\x1b[49m\x1b[39m\x1b[22;1m\x1b[31m\x1b[42m>\x1b[39m\x1b[49m\x1b[22m\x1b[37m\x1b[42mD \x1b[2m(x)\x1b[22m\x1b[49m\x1b[39m\x1b[32m\x1b[44m>\x1b[39m\x1b[49m\x1b[1m\x1b[2m\x1b[37m\x1b[44mE\x1b[49m\x1b[39m\x1b[22;1m\x1b[34m]\x1b[39m\x1b[22m"
            ]
        );
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "powerline": {"enabled": true, "separators": [">"]},
                "lines": [
                    [t("A", json!({"bold": true, "backgroundColor": "bgRed"})), t("B", json!({"bold": true, "dim": true, "backgroundColor": "bgBlue"}))],
                    [t("C", json!({"dim": true})), t("D", json!({"bold": true}))],
                ],
            }),
        );
        assert_eq!(
            out,
            vec![
                "\x1b[1m\x1b[37m\x1b[41mA\x1b[49m\x1b[39m\x1b[31m\x1b[44m>\x1b[39m\x1b[49m\x1b[22m\x1b[1m\x1b[2m\x1b[37m\x1b[44mB\x1b[49m\x1b[39m\x1b[22m",
                "\x1b[2m\x1b[37mC\x1b[49m\x1b[39m\x1b[22m>\x1b[22m\x1b[1m\x1b[37mD\x1b[49m\x1b[39m\x1b[22m",
            ]
        );
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "globalBold": true,
                "powerline": {"enabled": true, "separators": [">"], "endCaps": ["]"]},
                "lines": [[t("A", json!({"backgroundColor": "bgRed"})), t("B", json!({"backgroundColor": "bgBlue"}))]],
            }),
        );
        assert_eq!(
            out,
            vec![
                "\x1b[1m\x1b[37m\x1b[41mA\x1b[49m\x1b[39m\x1b[31m\x1b[44m>\x1b[39m\x1b[49m\x1b[22m\x1b[1m\x1b[37m\x1b[44mB\x1b[49m\x1b[39m\x1b[34m]\x1b[39m\x1b[22m"
            ]
        );
    }

    #[test]
    fn powerline_flex_segments_and_caps() {
        let settings = json!({
            "colorLevel": 1,
            "flexMode": "full",
            "powerline": {"enabled": true, "separators": [">"], "startCaps": ["[", "{"], "endCaps": ["]", "}"]},
            "lines": [
                [flex(), t("A", json!({"backgroundColor": "bgRed"})), t("B", json!({"backgroundColor": "bgBlue"})), flex(),
                 t("C", json!({"bold": true, "backgroundColor": "bgGreen"})), flex()],
                [t("D", json!({"backgroundColor": "bgRed"})), flex(), t("E", json!({"backgroundColor": "bgBlue"}))],
            ],
        });
        assert_eq!(
            render(Some(40), settings.clone()),
            vec![
                // 每段各有端帽，端帽序号按段推进并跨行延续；最后一个元素后有 flex 时端帽放在 flex 之前
                "         \x1b[31m[\x1b[39m\x1b[37m\x1b[41mA\x1b[49m\x1b[39m\x1b[31m\x1b[44m>\x1b[39m\x1b[49m\x1b[37m\x1b[44mB\x1b[49m\x1b[39m\x1b[34m]\x1b[39m         \x1b[32m{\x1b[39m\x1b[1m\x1b[37m\x1b[42mC\x1b[49m\x1b[39m\x1b[32m}\x1b[39m\x1b[22m        ",
                "\x1b[31m[\x1b[39m\x1b[37m\x1b[41mD\x1b[49m\x1b[39m\x1b[31m]\x1b[39m                            \x1b[34m{\x1b[39m\x1b[37m\x1b[44mE\x1b[49m\x1b[39m\x1b[34m}\x1b[39m",
            ]
        );
        // 宽度未知：flex 换成一个空格
        assert_eq!(
            render(None, settings)[1],
            "\x1b[31m[\x1b[39m\x1b[37m\x1b[41mD\x1b[49m\x1b[39m\x1b[31m]\x1b[39m \x1b[34m{\x1b[39m\x1b[37m\x1b[44mE\x1b[49m\x1b[39m\x1b[34m}\x1b[39m"
        );
    }

    #[test]
    fn truncation_across_segments() {
        let out = render(
            Some(30),
            json!({
                "colorLevel": 1,
                "flexMode": "full",
                "powerline": {"enabled": true, "separators": [">"], "endCaps": ["]"]},
                "lines": [[t(&"a".repeat(15), json!({"backgroundColor": "bgRed"})), t(&"b".repeat(15), json!({"backgroundColor": "bgBlue", "bold": true}))]],
            }),
        );
        assert_eq!(
            out,
            vec!["\x1b[37m\x1b[41maaaaaaaaaaaaaaa\x1b[49m\x1b[39m\x1b[31m\x1b[44m>\x1b[39m\x1b[49m\x1b[1m\x1b[37m\x1b[44mbbbbb..."]
        );
        let out = render(
            Some(40),
            json!({
                "colorLevel": 1,
                "flexMode": "full",
                "lines": [[t(&"a".repeat(12), json!({"color": "red"})), json!({"type": "separator"}),
                           t(&"b".repeat(12), json!({"backgroundColor": "bgBlue"})), flex(), t(&"c".repeat(12), json!({"bold": true}))]],
            }),
        );
        assert_eq!(out, vec!["\x1b[31maaaaaaaaaaaa\x1b[39m | \x1b[44m\x1b[37mbbbbbbbbbbbb\x1b[39m\x1b[49m\x1b[1m\x1b[37mcccc..."]);
    }

    #[test]
    fn powerline_gradient_skips_preserved_colors() {
        let out = render(
            Some(120),
            json!({
                "colorLevel": 3,
                "overrideForegroundColor": "gradient:ff0000,0000ff",
                "powerline": {"enabled": true, "separators": [">"]},
                "lines": [[t("AB", json!({"backgroundColor": "bgRed"})), cmd("printf '\\033[32mX'", json!({"preserveColors": true})),
                           t("CD", json!({"backgroundColor": "bgBlue"}))]],
            }),
        );
        assert_eq!(
            out,
            vec![
                "\x1b[48;2;204;0;0m\x1b[38;2;255;0;0mA\x1b[38;2;179;79;128mB\x1b[49m\x1b[39m\x1b[38;2;204;0;0m>\x1b[39mX\x1b[0m\x1b[38;2;52;101;164m>\x1b[39m\x1b[48;2;52;101;164m\x1b[38;2;101;78;194mC\x1b[38;2;0;0;255mD\x1b[49m\x1b[39m"
            ]
        );
    }

    #[test]
    fn preserved_command_colors() {
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "powerline": {"enabled": true, "separators": [">"]},
                "lines": [[cmd("printf '\\033[31mX'", json!({"preserveColors": true, "backgroundColor": "bgBlue", "bold": true})),
                           t("Y", json!({"backgroundColor": "bgRed", "bold": true}))]],
            }),
        );
        assert_eq!(
            out,
            vec!["\x1b[44m\x1b[31mX\x1b[0m\x1b[34m\x1b[41m>\x1b[39m\x1b[49m\x1b[22m\x1b[1m\x1b[37m\x1b[41mY\x1b[49m\x1b[39m\x1b[22m"]
        );
        // 前景覆盖时去掉命令输出的 SGR；主题背景仍然生效
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "overrideForegroundColor": "magenta",
                "powerline": {"enabled": true, "separators": [">"], "theme": "nord"},
                "lines": [[cmd("printf '\\033[31mX'", json!({"preserveColors": true})), t("Y", json!({}))]],
            }),
        );
        assert_eq!(out, vec!["\x1b[106mX\x1b[0m\x1b[96m\x1b[100m>\x1b[39m\x1b[49m\x1b[35m\x1b[100mY\x1b[49m\x1b[39m"]);
        let out = render(
            Some(120),
            json!({
                "colorLevel": 1,
                "lines": [[cmd("printf '\\033[32mabcdef'", json!({"preserveColors": true, "maxWidth": 3})), json!({"type": "separator"}),
                           t("Z", json!({"bold": true, "dim": true}))]],
            }),
        );
        assert_eq!(out, vec!["... | \x1b[1m\x1b[2m\x1b[37mZ\x1b[39m\x1b[22m"]);
    }

    #[test]
    fn slot_counts() {
        let items: Vec<Item> = [
            r#"{"type":"custom-text"}"#,
            r#"{"type":"custom-text","merge":true}"#,
            r#"{"type":"custom-text"}"#,
            r#"{"type":"separator"}"#,
            r#"{"type":"custom-text"}"#,
            r#"{"type":"flex-separator"}"#,
            r#"{"type":"custom-text"}"#,
            r#"{"type":"custom-text"}"#,
        ]
        .iter()
        .map(|j| item(j))
        .collect();
        let pre: Vec<PreRendered> =
            ["a", "b", "c", "", "d", "", "", "f"].iter().map(|s| PreRendered { content: s.to_string(), plain_length: s.len() }).collect();
        assert_eq!(count_separator_slots(&items, &pre), 2);
        assert_eq!(count_powerline_start_cap_slots(&items, &pre), 2);
        assert_eq!(count_powerline_theme_slots(&items, &pre), 4);
    }
}
