// 普通模式（powerline 关闭）：元素列表、自动分隔符与 padding 拼接、flex、截断与整行前景渐变。

use super::{FLEX_PLACEHOLDER, Line, RenderedLine, effective_terminal_width, fit_to_width, padding_sides, spread_flex};
use crate::claude::ansi;
use crate::claude::colors::{ColorLevel, Colors, FgOverride, Overrides, Style};
use crate::claude::context::RenderContext;
use crate::claude::fmt::truthy_str;
use crate::claude::gradient;
use crate::claude::settings::{Item, Merge, Settings};

/// flex-separator 元素的内容。拼接后按元素值切分 flex 位置，内容恰好等于它的其他元素也算 flex
const FLEX: &str = "FLEX";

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

/// `applyColorsWithOverride`：套用颜色覆盖与 globalBold
struct PlainPainter<'a> {
    colors: Colors,
    overrides: &'a Overrides<'a>,
    global_bold: bool,
}

impl<'a> PlainPainter<'a> {
    fn paint(&self, text: &str, mut style: Style<'a>) -> String {
        match self.overrides.fg {
            Some(FgOverride::Solid(color)) => style.fg = Some(color),
            // 渐变由整行着色，有效与否都清除前景；16 色时保留
            Some(FgOverride::Gradient(_)) if self.colors.level != ColorLevel::Ansi16 => style.fg = None,
            _ => {}
        }
        style.bg = self.overrides.bg.or(style.bg);
        style.bold |= self.global_bold;
        self.colors.apply(text, style)
    }
}

pub(super) fn render<'a>(ctx: &RenderContext, overrides: &'a Overrides<'a>, line: Line<'a>) -> RenderedLine {
    let settings = ctx.settings;
    let painter = PlainPainter { colors: ctx.colors, overrides, global_bold: settings.global_bold };
    let (elements, has_flex) = plain_elements(line, settings, &painter);
    if elements.is_empty() {
        return RenderedLine::default();
    }
    let finals = join_plain(elements, settings, &painter);
    let terminal_width = effective_terminal_width(ctx);
    let text = if has_flex {
        let mut parts = vec![String::new()];
        for e in finals {
            if e == FLEX {
                parts.push(String::new());
            } else {
                parts.last_mut().expect("至少一段").push_str(&e);
            }
        }
        if ctx.codex().is_some() {
            parts.join(FLEX_PLACEHOLDER)
        } else {
            // 宽度未知或为 0 时 flex 显示为灰色 ` | `；负宽度也走均分（不留空白）
            match terminal_width.filter(|w| *w != 0) {
                Some(w) => spread_flex(&parts, w),
                None => parts.join(&ctx.colors.chalk_gray(" | ")),
            }
        }
    } else {
        finals.concat()
    };
    let mut text = fit_to_width(text, terminal_width);
    // 整行前景渐变在截断之后，省略号也着色
    if let Some(stops) = overrides.gradient() {
        text = gradient::apply_line_gradient(&text, stops, ctx.colors.level);
    }
    RenderedLine { text, used: Default::default() }
}

/// `formatSeparator`
fn format_separator(sep: &str) -> &str {
    match sep {
        "|" => " | ",
        "," => ", ",
        "-" => " - ",
        other => other,
    }
}

/// 元素列表（结尾的 separator 已去掉）与是否含 flex
fn plain_elements<'a>(line: Line<'a>, settings: &Settings, painter: &PlainPainter<'a>) -> (Vec<Element<'a>>, bool) {
    let Line { items, pre } = line;
    let mut elements: Vec<Element> = Vec::new();
    let mut has_flex = false;
    for (i, item) in items.iter().enumerate() {
        if item.is_separator() {
            // 前面最近的非布局 item 有内容才保留
            let has_content_before = items[..i].iter().rposition(|it| !it.is_layout()).is_some_and(|j| !pre[j].is_empty());
            if !has_content_before {
                continue;
            }
            let sep_char = item.character.as_deref().or(settings.default_separator.as_deref()).unwrap_or("|");
            let mut style = Style::separator_item(item);
            if settings.inherit_separator_colors
                && i > 0
                && truthy_str(&item.color).is_none()
                && truthy_str(&item.background_color).is_none()
                && !items[i - 1].is_layout()
            {
                style = Style::inherited_from(&items[i - 1]);
            }
            elements.push(Element { content: painter.paint(format_separator(sep_char), style), kind: ElementKind::Separator, item });
            continue;
        }
        if item.is_flex_separator() {
            elements.push(Element { content: FLEX.to_string(), kind: ElementKind::Flex, item });
            has_flex = true;
            continue;
        }
        let text = &pre[i];
        if text.is_empty() {
            continue;
        }
        let content = if item.keeps_command_colors() {
            // 保留命令颜色：截断时不加省略号，不套任何颜色、覆盖与 globalBold
            ansi::apply_max_width(text, item.max_width, false).into_owned()
        } else {
            painter.paint(text, Style::widget(item))
        };
        elements.push(Element { content, kind: ElementKind::Widget, item });
    }
    while elements.last().is_some_and(|e| e.kind == ElementKind::Separator) {
        elements.pop();
    }
    (elements, has_flex)
}

/// 插入自动分隔符（defaultSeparator）并给 widget 加 padding，返回拼接前的各段
fn join_plain<'a>(mut elements: Vec<Element<'a>>, settings: &Settings, painter: &PlainPainter<'a>) -> Vec<String> {
    let (lead, trail) = padding_sides(settings);
    let default_sep = truthy_str(&settings.default_separator).map(format_separator);
    let has_color_override = painter.overrides.any();
    let mut finals: Vec<String> = Vec::with_capacity(elements.len() * 2);
    for index in 0..elements.len() {
        let elem = &elements[index];
        let prev = index.checked_sub(1).map(|p| &elements[p]);
        let next_kind = elements.get(index + 1).map(|e| e.kind);
        if let (Some(sep), Some(prev)) = (default_sep, prev)
            && elem.kind != ElementKind::Flex
            && prev.kind != ElementKind::Flex
            && !prev.item.merges()
        {
            finals.push(if settings.inherit_separator_colors {
                painter.paint(sep, Style::inherited_from(prev.item))
            } else if has_color_override {
                painter.paint(sep, Style::default())
            } else {
                sep.to_string()
            });
        }
        let omit_lead = prev.is_some_and(|p| p.item.merge == Some(Merge::NoPadding));
        let (kind, item) = (elem.kind, elem.item);
        let content = std::mem::take(&mut elements[index].content);
        if kind != ElementKind::Widget || (lead.is_empty() && trail.is_empty()) {
            finals.push(content);
            continue;
        }
        let omit_trail = item.merge == Some(Merge::NoPadding) && next_kind == Some(ElementKind::Widget);
        let piece = |side: &str, omit: bool| -> String {
            if omit || side.is_empty() {
                String::new()
            } else if truthy_str(&item.background_color).is_some() || has_color_override {
                painter.paint(side, Style::padding(item))
            } else {
                painter.colors.chalk_reset(side)
            }
        };
        finals.push(format!("{}{content}{}", piece(lead, omit_lead), piece(trail, omit_trail)));
    }
    finals
}
