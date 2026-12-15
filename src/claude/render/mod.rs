// 渲染引擎：预渲染全部 widget，按布局（普通模式、powerline）逐行拼接，跳过空白行，累计各行自报的跨行序号。

mod plain;
mod powerline;

use super::ansi;
use super::colors::Overrides;
use super::context::{RenderContext, RenderError};
use super::fmt;
use super::settings::{FlexMode, Item, PaddingSide, PowerlineConfig, Settings};
use super::widgets;
use std::borrow::{Borrow, Cow};
use std::ops::AddAssign;

/// Codex 模式下 flex-separator 位置输出的占位字符，`codex::tree` 把它换成 spacer
pub const FLEX_PLACEHOLDER: &str = "\u{1F}";

/// 跨行延续的序号（只有 powerline 使用）：分隔符、主题色（continueThemeAcrossLines 时）、端帽
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LineIndices {
    separator: usize,
    theme: usize,
    start_cap: usize,
}

impl AddAssign for LineIndices {
    fn add_assign(&mut self, used: Self) {
        self.separator += used.separator;
        self.theme += used.theme;
        self.start_cap += used.start_cap;
    }
}

/// 一行的渲染结果与它用掉的跨行序号
#[derive(Default)]
struct RenderedLine {
    text: String,
    used: LineIndices,
}

/// 一行的 item 与预渲染内容（一一对应）
#[derive(Clone, Copy)]
struct Line<'a> {
    items: &'a [Item],
    pre: &'a [String],
}

impl Line<'_> {
    /// 第 `i` 个 item 是有内容的 widget
    fn rendered(&self, i: usize) -> bool {
        !self.items[i].is_layout() && !self.pre[i].is_empty()
    }
}

/// 布局模式，每次渲染确定一次
enum Layout<'a> {
    Plain,
    /// 各行的 merge 标记与 autoAlign 列宽在逐行渲染前算好
    Powerline {
        config: &'a PowerlineConfig,
        merges: Vec<Vec<bool>>,
        max_widths: Vec<usize>,
    },
}

impl<'a> Layout<'a> {
    fn new(settings: &'a Settings, pre_lines: &[Vec<String>]) -> Self {
        let config = &settings.powerline;
        if !config.enabled {
            return Layout::Plain;
        }
        let merges: Vec<Vec<bool>> =
            settings.lines.iter().zip(pre_lines).map(|(items, pre)| powerline::merges_with_next(Line { items, pre })).collect();
        let max_widths = if config.auto_align { powerline::max_widths(settings, pre_lines, &merges) } else { Vec::new() };
        Layout::Powerline { config, merges, max_widths }
    }
}

/// `preRenderAllWidgets`：先行后 item，每个 item 渲染一次（minimalistMode 的 `rawValue: true` 已在加载配置时设置）；
/// separator、flex 与未注册的类型为空串
fn pre_render_all(ctx: &RenderContext) -> Result<Vec<Vec<String>>, RenderError> {
    ctx.settings
        .lines
        .iter()
        .map(|line| line.iter().map(|item| if item.widget().is_some() { widgets::render(item, ctx) } else { Ok(String::new()) }).collect())
        .collect()
}

/// 渲染所有行，返回要输出的行（去掉转义序列后为空白的行不输出，也不推进跨行序号）
pub fn render_lines(ctx: &RenderContext) -> Result<Vec<String>, RenderError> {
    let settings = ctx.settings;
    let pre_lines = pre_render_all(ctx)?;
    let layout = Layout::new(settings, &pre_lines);
    let overrides = Overrides::new(settings);
    let mut indices = LineIndices::default();
    let mut out = Vec::new();
    for (n, (items, pre)) in settings.lines.iter().zip(&pre_lines).enumerate() {
        if items.is_empty() {
            continue;
        }
        let line = render_line(ctx, &overrides, &layout, n, Line { items, pre }, &indices);
        if fmt::js_trim(&ansi::visible_text(&line.text)).is_empty() {
            continue;
        }
        indices += line.used;
        out.push(line.text);
    }
    Ok(out)
}

/// 按布局渲染第 `n` 行
fn render_line<'a>(
    ctx: &RenderContext,
    overrides: &'a Overrides<'a>,
    layout: &Layout,
    n: usize,
    line: Line<'a>,
    indices: &LineIndices,
) -> RenderedLine {
    match layout {
        Layout::Plain => plain::render(ctx, overrides, line),
        Layout::Powerline { config, merges, max_widths } => {
            powerline::render(ctx, overrides, config, line, &merges[n], max_widths, indices)
        }
    }
}

/// `resolvePaddingSides`：defaultPadding 按 defaultPaddingSide 分到前后
fn padding_sides(settings: &Settings) -> (&str, &str) {
    let padding = settings.default_padding.as_deref().unwrap_or("");
    match settings.default_padding_side {
        PaddingSide::Left => (padding, ""),
        PaddingSide::Right => ("", padding),
        PaddingSide::Both => (padding, padding),
    }
}

/// `resolveEffectiveTerminalWidth`（isPreview 恒为 false）
fn effective_terminal_width(ctx: &RenderContext) -> Option<i64> {
    let detected = ctx.terminal_width.filter(|w| *w != 0)?;
    Some(match ctx.settings.flex_mode {
        FlexMode::Full => detected - 6,
        FlexMode::FullMinus40 => detected - 40,
        FlexMode::FullUntilCompact => {
            let pct = widgets::context::context_percentage(ctx);
            if pct >= ctx.settings.compact_threshold { detected - 40 } else { detected - 6 }
        }
    })
}

/// 连接被 flex 分开的各段，把剩余宽度均分给各 flex 位置（余数从左往右各加 1；宽度不足时不留空白）
fn spread_flex<S: Borrow<str>>(parts: &[S], width: i64) -> String {
    let content: i64 = parts.iter().map(|p| ansi::visible_width(p.borrow()) as i64).sum();
    let flex_count = parts.len() as i64 - 1;
    let total = (width - content).max(0);
    let (per, extra) = if flex_count > 0 { (total / flex_count, total % flex_count) } else { (0, 0) };
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            let n = per + if (i as i64 - 1) < extra { 1 } else { 0 };
            out.push_str(&" ".repeat(n as usize));
        }
        out.push_str(part.borrow());
    }
    out
}

/// 终端宽度大于 0 且行超宽时带省略号截断
fn fit_to_width(line: String, terminal_width: Option<i64>) -> String {
    let Some(w) = terminal_width.filter(|w| *w > 0) else {
        return line;
    };
    match ansi::truncate_styled(&line, w as f64, true) {
        Cow::Owned(truncated) => truncated,
        Cow::Borrowed(_) => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::Fixture;
    use serde_json::{Value, json};

    // 期望输出与原版 ccstatusline-zh 2.2.25 在相同配置、相同 CCSTATUSLINE_WIDTH 下的输出一致
    fn render(width: Option<i64>, settings: Value) -> Vec<String> {
        let mut f = fixture(settings);
        f.terminal_width = width;
        render_lines(&f.ctx()).unwrap()
    }

    /// 配置中未写 id 的 item 按位置补上 id
    fn fixture(mut settings: Value) -> Fixture {
        for line in settings["lines"].as_array_mut().unwrap() {
            for (i, it) in line.as_array_mut().unwrap().iter_mut().enumerate() {
                it.as_object_mut().unwrap().entry("id").or_insert_with(|| i.to_string().into());
            }
        }
        Fixture::with_settings(r#"{"model":"M"}"#, &settings.to_string())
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

    /// Codex 模式：flex 位置输出占位字符，与宽度无关
    #[test]
    fn codex_flex_placeholder() {
        use crate::claude::context::{Codex, Source};
        let codex = Codex {
            run_state: "ready".into(),
            rate: Ok(None),
            thread_name: None,
            service_tier: None,
            permissions: None,
            tokens: None,
            limits: Vec::new(),
        };
        let render_codex = |width: Option<i64>, settings: Value| {
            let mut f = fixture(settings);
            f.terminal_width = width;
            let mut ctx = f.ctx();
            ctx.source = Source::Codex(&codex);
            render_lines(&ctx).unwrap()
        };
        let p = FLEX_PLACEHOLDER;
        let plain = json!({"colorLevel": 1, "lines": [[flex(), t("A", json!({"color": "red"})), flex(), flex(), t("B", json!({}))]]});
        for width in [None, Some(40)] {
            assert_eq!(render_codex(width, plain.clone()), vec![format!("{p}\x1b[31mA\x1b[39m{p}{p}\x1b[37mB\x1b[39m")]);
        }
        let powerline = json!({
            "colorLevel": 1,
            "powerline": {"enabled": true, "separators": [">"], "startCaps": ["["], "endCaps": ["]"]},
            "lines": [[t("D", json!({"backgroundColor": "bgRed"})), flex(), t("E", json!({"backgroundColor": "bgBlue"}))]],
        });
        assert_eq!(
            render_codex(None, powerline),
            vec![format!(
                "\x1b[31m[\x1b[39m\x1b[37m\x1b[41mD\x1b[49m\x1b[39m\x1b[31m]\x1b[39m{p}\x1b[34m[\x1b[39m\x1b[37m\x1b[44mE\x1b[49m\x1b[39m\x1b[34m]\x1b[39m"
            )]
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
    fn invalid_gradient_override() {
        // 普通模式清除前景且不着色；powerline 保留元素前景
        let settings = |powerline: bool| {
            json!({
                "colorLevel": 3,
                "overrideForegroundColor": "gradient:ff0000",
                "powerline": {"enabled": powerline, "separators": [">"]},
                "lines": [[t("A", json!({"color": "red"}))]],
            })
        };
        assert_eq!(render(Some(120), settings(false)), vec!["A"]);
        assert_eq!(render(Some(120), settings(true)), vec!["\x1b[38;2;204;0;0mA\x1b[49m\x1b[39m"]);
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

    /// 改为自报之前，主流程在每个输出行之后按预渲染内容重算的序号增量，作为自报序号的基准
    mod recount {
        use crate::claude::settings::Item;

        /// `countSeparatorSlots`
        pub fn separator_slots(items: &[Item], pre: &[String]) -> usize {
            let mut count = 0;
            let mut has_prev = false;
            let mut prev_merges = false;
            for (i, item) in items.iter().enumerate() {
                if item.is_separator() {
                    if has_prev {
                        prev_merges = false;
                    }
                    continue;
                }
                if item.is_flex_separator() {
                    has_prev = false;
                    prev_merges = false;
                    continue;
                }
                if pre[i].is_empty() {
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
        pub fn start_cap_slots(items: &[Item], pre: &[String]) -> usize {
            let mut pending = false;
            let mut has_segment = false;
            let mut count = 0;
            for (i, item) in items.iter().enumerate() {
                if item.is_separator() {
                    continue;
                }
                if item.is_flex_separator() {
                    if has_segment {
                        pending = true;
                    }
                    continue;
                }
                if pre[i].is_empty() {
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
        pub fn theme_slots(items: &[Item], pre: &[String]) -> usize {
            let mut prev: Option<&Item> = None;
            let mut count = 0;
            for (i, item) in items.iter().enumerate() {
                if item.is_layout() {
                    prev = None;
                    continue;
                }
                if pre[i].is_empty() {
                    continue;
                }
                if !prev.is_some_and(Item::merges) {
                    count += 1;
                }
                prev = Some(item);
            }
            count
        }
    }

    /// 逐行渲染，每行自报的序号增量与重算结果一致
    fn assert_indices_match_recount(settings: Value) {
        let f = fixture(settings.clone());
        let ctx = f.ctx();
        let pre_lines = pre_render_all(&ctx).unwrap();
        let layout = Layout::new(ctx.settings, &pre_lines);
        let overrides = Overrides::new(ctx.settings);
        let continue_theme = ctx.settings.powerline.continue_theme_across_lines;
        let mut indices = LineIndices::default();
        for (n, (items, pre)) in ctx.settings.lines.iter().zip(&pre_lines).enumerate() {
            let line = render_line(&ctx, &overrides, &layout, n, Line { items, pre }, &indices);
            let expected = LineIndices {
                separator: recount::separator_slots(items, pre),
                theme: if continue_theme { recount::theme_slots(items, pre) } else { 0 },
                start_cap: recount::start_cap_slots(items, pre),
            };
            assert_eq!(line.used, expected, "第 {n} 行：{settings}");
            indices += line.used;
        }
    }

    fn powerline(lines: Value) -> Value {
        json!({
            "colorLevel": 1,
            "powerline": {"enabled": true, "separators": [">", "|"], "startCaps": ["["], "endCaps": ["]"], "theme": "nord",
                          "continueThemeAcrossLines": true},
            "lines": lines,
        })
    }

    #[test]
    fn indices_for_merge_patterns() {
        let a = || t("A", json!({}));
        let empty = || t("", json!({}));
        let merged = || t("M", json!({"merge": true}));
        let no_padding = || t("N", json!({"merge": "no-padding"}));
        let sep = || json!({"type": "separator"});
        let lines = json!([
            // 跨过空 widget 合并
            [merged(), empty(), a(), a()],
            // separator 截断合并
            [merged(), sep(), a(), a()],
            // flex 之前的合并
            [no_padding(), flex(), a(), merged(), flex()],
            // 行尾的合并
            [a(), merged()],
            [a(), no_padding(), empty()],
        ]);
        let settings = powerline(lines);
        assert_indices_match_recount(settings.clone());
        // 普通模式不使用序号
        let mut plain = settings;
        plain["powerline"]["enabled"] = false.into();
        let f = fixture(plain);
        let ctx = f.ctx();
        let pre_lines = pre_render_all(&ctx).unwrap();
        let line = render_line(
            &ctx,
            &Overrides::new(ctx.settings),
            &Layout::Plain,
            0,
            Line { items: &ctx.settings.lines[0], pre: &pre_lines[0] },
            &LineIndices::default(),
        );
        assert_eq!(line.used, LineIndices::default());
    }

    #[test]
    fn indices_for_random_patterns() {
        // xorshift64，固定种子
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n) as usize
        };
        for _ in 0..400 {
            let lines: Vec<Value> = (0..1 + next(3))
                .map(|_| {
                    (0..next(9))
                        .map(|_| match next(8) {
                            0 => t("A", json!({})),
                            1 => t("", json!({})),
                            2 => t("M", json!({"merge": true})),
                            3 => t("N", json!({"merge": "no-padding"})),
                            4 => t("", json!({"merge": true})),
                            5 => json!({"type": "separator"}),
                            6 => flex(),
                            _ => t("X", json!({"merge": true, "excludeFromAutoAlign": true})),
                        })
                        .collect()
                })
                .collect();
            let mut settings = powerline(Value::Array(lines));
            let pl = &mut settings["powerline"];
            pl["continueThemeAcrossLines"] = (next(2) == 0).into();
            pl["autoAlign"] = (next(2) == 0).into();
            if next(3) == 0 {
                pl["separators"] = json!([]);
            }
            if next(3) == 0 {
                pl["theme"] = "custom".into();
            }
            if next(2) == 0 {
                settings["defaultPadding"] = " ".into();
            }
            assert_indices_match_recount(settings);
        }
    }

    fn lines(settings: &str) -> Vec<String> {
        let f = Fixture::with_settings("{}", settings);
        render_lines(&f.ctx()).unwrap()
    }

    fn visible(settings: &str) -> Vec<String> {
        lines(settings).iter().map(|l| ansi::visible_text(l).into_owned()).collect()
    }

    fn text(id: &str, s: &str) -> String {
        format!(r#"{{"id":"{id}","type":"custom-text","customText":"{s}"}}"#)
    }

    #[test]
    fn separators_and_colors() {
        let s = format!(r#"{{"colorLevel":0,"lines":[[{},{{"id":"s","type":"separator"}},{}],[]]}}"#, text("a", "A"), text("b", "B"));
        assert_eq!(lines(&s), vec!["A | B"]);
        let s = format!(r#"{{"lines":[[{},{{"id":"s","type":"separator"}},{}]]}}"#, text("a", "A"), text("b", "B"));
        assert_eq!(lines(&s), vec!["\x1b[38;5;188mA\x1b[39m | \x1b[38;5;188mB\x1b[39m"]);
        // 前面没有内容的分隔符与结尾的分隔符不输出
        let s =
            format!(r#"{{"colorLevel":0,"lines":[[{{"id":"s","type":"separator"}},{},{{"id":"t","type":"separator"}}]]}}"#, text("a", "A"));
        assert_eq!(lines(&s), vec!["A"]);
    }

    #[test]
    fn default_separator_padding_and_merge() {
        let s = format!(
            r#"{{"colorLevel":0,"defaultSeparator":"|","defaultPadding":" ","lines":[[{},{},{}]]}}"#,
            text("a", "A").replace('}', r#","merge":"no-padding"}"#),
            text("b", "B"),
            text("c", "C")
        );
        assert_eq!(lines(&s), vec![" AB  |  C "]);
    }

    #[test]
    fn flex_and_truncate() {
        let s = format!(
            r#"{{"colorLevel":0,"flexMode":"full","lines":[[{},{{"id":"f","type":"flex-separator"}},{}]]}}"#,
            text("a", "A"),
            text("b", "B")
        );
        let mut f = Fixture::with_settings("{}", &s);
        f.terminal_width = Some(16);
        assert_eq!(render_lines(&f.ctx()).unwrap(), vec!["A        B"]);
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}]]}}"#, text("a", &"x".repeat(80)));
        f = Fixture::with_settings("{}", &s);
        f.terminal_width = Some(60);
        assert_eq!(render_lines(&f.ctx()).unwrap(), vec![format!("{}...", "x".repeat(17))]);
        f.terminal_width = None;
        assert_eq!(render_lines(&f.ctx()).unwrap()[0].len(), 80);
    }

    #[test]
    fn minimalist_and_empty_lines() {
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}],[{}],[]]}}"#, text("a", ""), text("b", "B"));
        assert_eq!(lines(&s), vec!["B"]);
        // 按 JS trim 判断空行：只含 U+FEFF 的行不输出，只含 U+0085 的行输出
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}],[{}]]}}"#, text("a", "\u{FEFF}"), text("b", "\u{85}"));
        assert_eq!(lines(&s), vec!["\u{85}"]);
    }

    #[test]
    fn powerline_theme_and_caps() {
        let s = format!(
            r#"{{"colorLevel":1,"powerline":{{"enabled":true,"theme":"nord","startCaps":["<"],"endCaps":[">"]}},"lines":[[{},{}]]}}"#,
            text("a", "A"),
            text("b", "B")
        );
        let out = &lines(&s)[0];
        assert_eq!(ansi::visible_text(out), "<A\u{E0B0}B>");
        assert!(out.starts_with("\x1b[96m<\x1b[39m\x1b[30m\x1b[106mA"));
    }

    #[test]
    fn powerline_separator_index_continues_across_lines() {
        let s = format!(
            r#"{{"colorLevel":0,"powerline":{{"enabled":true,"separators":["1","2","3"]}},"lines":[[{},{}],[{},{}]]}}"#,
            text("a", "A"),
            text("b", "B"),
            text("c", "C"),
            text("d", "D")
        );
        assert_eq!(visible(&s), vec!["A1B", "C2D"]);
    }

    #[test]
    fn powerline_auto_align_pads_columns() {
        let s = format!(
            r#"{{"colorLevel":0,"powerline":{{"enabled":true,"separators":["|"],"autoAlign":true}},"lines":[[{},{}],[{},{}]]}}"#,
            text("a", "AAAA"),
            text("b", "B"),
            text("c", "C"),
            text("d", "DD")
        );
        assert_eq!(visible(&s), vec!["AAAA|B ", "C   |DD"]);
    }

    #[test]
    fn inherit_separator_colors_and_overrides() {
        let s = format!(
            r#"{{"colorLevel":1,"inheritSeparatorColors":true,"lines":[[{},{{"id":"s","type":"separator"}},{}]]}}"#,
            text("a", "A").replace('}', r#","color":"red"}"#),
            text("b", "B")
        );
        assert_eq!(lines(&s), vec!["\x1b[31mA\x1b[39m\x1b[31m | \x1b[39m\x1b[37mB\x1b[39m"]);
        let s = format!(
            r#"{{"colorLevel":1,"overrideForegroundColor":"yellow","overrideBackgroundColor":"bgBlue","lines":[[{}]]}}"#,
            text("a", "A")
        );
        assert_eq!(lines(&s), vec!["\x1b[44m\x1b[33mA\x1b[39m\x1b[49m"]);
        let s = format!(r#"{{"colorLevel":1,"globalBold":true,"lines":[[{}]]}}"#, text("a", "A").replace('}', r#","dim":"parens"}"#));
        assert_eq!(lines(&s), vec!["\x1b[1m\x1b[37mA\x1b[39m\x1b[22m"]);
    }

    #[test]
    fn gradient_override() {
        let s = format!(r#"{{"colorLevel":3,"overrideForegroundColor":"gradient:ff0000,0000ff","lines":[[{}]]}}"#, text("a", "AB"));
        assert_eq!(lines(&s), vec!["\x1b[38;2;255;0;0mA\x1b[38;2;0;0;255mB\x1b[39m"]);
    }
}
