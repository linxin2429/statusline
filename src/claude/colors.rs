// 颜色：颜色名（命名色、ansi256:N、hex:RRGGBB、gradient:…）到 SGR 序列、applyColors、powerline 主题表。

use super::fmt;
use super::gradient::{self, Rgb};
use super::settings::{Dim, Item, Settings};
use std::fmt::Write as _;

/// 颜色级别：colorLevel 0、1 → 16 色，2 → 256 色，3 → 真彩色
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorLevel {
    Ansi16,
    Ansi256,
    Truecolor,
}

impl ColorLevel {
    pub fn from_setting(color_level: u8) -> Self {
        match color_level {
            0 | 1 => ColorLevel::Ansi16,
            3 => ColorLevel::Truecolor,
            _ => ColorLevel::Ansi256,
        }
    }
}

/// 一个前景或背景色的 SGR 序列
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sgr {
    /// 16 色：单个参数，前景/背景已含在代码中（30–37、90–97、40–47、100–107）
    Basic(u8),
    /// `38;5;n` / `48;5;n`
    Ansi256 { background: bool, index: u8 },
    /// `38;2;r;g;b` / `48;2;r;g;b`
    Truecolor { background: bool, rgb: Rgb },
}

impl std::fmt::Display for Sgr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let layer = |background: bool| if background { 48 } else { 38 };
        match *self {
            Sgr::Basic(code) => write!(f, "\x1b[{code}m"),
            Sgr::Ansi256 { background, index } => write!(f, "\x1b[{};5;{index}m", layer(background)),
            Sgr::Truecolor { background, rgb: Rgb { r, g, b } } => write!(f, "\x1b[{};2;{r};{g};{b}m", layer(background)),
        }
    }
}

impl Sgr {
    /// 把序列追加到 `out`
    pub fn push_to(self, out: &mut String) {
        write!(out, "{self}").expect("写入 String 不会失败");
    }
}

struct NamedColor {
    name: &'static str,
    ansi16: u8,
    ansi256: u8,
    rgb: Rgb,
}

const fn nc(name: &'static str, ansi16: u8, ansi256: u8, (r, g, b): (u8, u8, u8)) -> NamedColor {
    NamedColor { name, ansi16, ansi256, rgb: Rgb { r, g, b } }
}

// COLOR_MAP（`gray`/`grey` 不在表中，等于无色）
static COLOR_MAP: [NamedColor; 32] = [
    nc("black", 30, 16, (0x00, 0x00, 0x00)),
    nc("red", 31, 160, (0xcc, 0x00, 0x00)),
    nc("green", 32, 70, (0x4e, 0x9a, 0x06)),
    nc("yellow", 33, 178, (0xc4, 0xa0, 0x00)),
    nc("blue", 34, 26, (0x34, 0x65, 0xa4)),
    nc("magenta", 35, 96, (0x75, 0x50, 0x7b)),
    nc("cyan", 36, 30, (0x06, 0x98, 0x9a)),
    nc("white", 37, 188, (0xd3, 0xd7, 0xcf)),
    nc("brightBlack", 90, 59, (0x55, 0x57, 0x53)),
    nc("brightRed", 91, 203, (0xef, 0x29, 0x29)),
    nc("brightGreen", 92, 155, (0x8a, 0xe2, 0x34)),
    nc("brightYellow", 93, 227, (0xfc, 0xe9, 0x4f)),
    nc("brightBlue", 94, 111, (0x72, 0x9f, 0xcf)),
    nc("brightMagenta", 95, 140, (0xad, 0x7f, 0xa8)),
    nc("brightCyan", 96, 80, (0x34, 0xe2, 0xe2)),
    nc("brightWhite", 97, 231, (0xee, 0xee, 0xec)),
    nc("bgBlack", 40, 16, (0x00, 0x00, 0x00)),
    nc("bgRed", 41, 160, (0xcc, 0x00, 0x00)),
    nc("bgGreen", 42, 70, (0x4e, 0x9a, 0x06)),
    nc("bgYellow", 43, 178, (0xc4, 0xa0, 0x00)),
    nc("bgBlue", 44, 26, (0x34, 0x65, 0xa4)),
    nc("bgMagenta", 45, 96, (0x75, 0x50, 0x7b)),
    nc("bgCyan", 46, 30, (0x06, 0x98, 0x9a)),
    nc("bgWhite", 47, 188, (0xd3, 0xd7, 0xcf)),
    nc("bgBrightBlack", 100, 59, (0x55, 0x57, 0x53)),
    nc("bgBrightRed", 101, 203, (0xef, 0x29, 0x29)),
    nc("bgBrightGreen", 102, 155, (0x8a, 0xe2, 0x34)),
    nc("bgBrightYellow", 103, 227, (0xfc, 0xe9, 0x4f)),
    nc("bgBrightBlue", 104, 111, (0x72, 0x9f, 0xcf)),
    nc("bgBrightMagenta", 105, 140, (0xad, 0x7f, 0xa8)),
    nc("bgBrightCyan", 106, 80, (0x34, 0xe2, 0xe2)),
    nc("bgBrightWhite", 107, 231, (0xee, 0xee, 0xec)),
];

/// SGR 30–37（40–47）第 `index` 个标准色的名字：black、red … white
pub fn standard_color_name(index: u8) -> &'static str {
    assert!(index < 8, "标准色序号 {index} 超出 0–7");
    COLOR_MAP[index as usize].name
}

/// xterm 256 色调色板中第 `index` 个颜色（0–15 为 xterm 默认的 16 色）
pub fn xterm_rgb(index: u8) -> Rgb {
    const BASIC: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00),
        (0xcd, 0x00, 0x00),
        (0x00, 0xcd, 0x00),
        (0xcd, 0xcd, 0x00),
        (0x00, 0x00, 0xee),
        (0xcd, 0x00, 0xcd),
        (0x00, 0xcd, 0xcd),
        (0xe5, 0xe5, 0xe5),
        (0x7f, 0x7f, 0x7f),
        (0xff, 0x00, 0x00),
        (0x00, 0xff, 0x00),
        (0xff, 0xff, 0x00),
        (0x5c, 0x5c, 0xff),
        (0xff, 0x00, 0xff),
        (0x00, 0xff, 0xff),
        (0xff, 0xff, 0xff),
    ];
    const CUBE: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
    match index {
        0..=15 => {
            let (r, g, b) = BASIC[index as usize];
            Rgb { r, g, b }
        }
        16..=231 => {
            let i = (index - 16) as usize;
            Rgb { r: CUBE[i / 36], g: CUBE[i / 6 % 6], b: CUBE[i % 6] }
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232);
            Rgb { r: v, g: v, b: v }
        }
    }
}

/// colors.ts `bgToFg`
pub fn bg_to_fg(name: Option<&str>) -> Option<String> {
    let name = name.filter(|n| !n.is_empty())?;
    if name.starts_with("ansi256:") || name.starts_with("hex:") {
        return Some(name.to_string());
    }
    if let Some(base) = name.strip_prefix("bgBright") {
        let mut chars = base.chars();
        let first: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        return Some(format!("bright{first}{}", chars.as_str().to_lowercase()));
    }
    if let Some(base) = name.strip_prefix("bg") {
        let mut chars = base.chars();
        let first: String = chars.next().map(|c| c.to_lowercase().collect()).unwrap_or_default();
        return Some(format!("{first}{}", chars.as_str()));
    }
    Some(name.to_string())
}

/// colors.ts `applyParensDim`：最内层 `(...)` 片段变暗
pub fn apply_parens_dim(text: &str, bold: bool) -> String {
    let reset = if bold { "\x1b[22;1m" } else { "\x1b[22m" };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let after = &rest[open + 1..];
        match after.find(['(', ')']) {
            Some(rel) if after.as_bytes()[rel] == b')' => {
                out.push_str(&rest[..open]);
                out.push_str("\x1b[2m");
                out.push_str(&rest[open..open + 1 + rel + 1]);
                out.push_str(reset);
                rest = &after[rel + 1..];
            }
            Some(rel) => {
                out.push_str(&rest[..open + 1 + rel]);
                rest = &after[rel..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// 一段文本的样式。fg/bg 为 None 或空串时无色
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style<'a> {
    pub fg: Option<&'a str>,
    pub bg: Option<&'a str>,
    pub bold: bool,
    pub dim: Option<Dim>,
}

impl<'a> Style<'a> {
    /// widget 自身：`color ?? 默认色`，空串 color 保持无色
    pub fn widget(item: &'a Item) -> Self {
        Style { fg: Some(item.color.as_deref().unwrap_or(item.default_color())), ..Self::own_attrs(item) }
    }

    /// separator item：`color ?? "gray"`（gray 没有序列）
    pub fn separator_item(item: &'a Item) -> Self {
        Style { fg: Some(item.color.as_deref().unwrap_or("gray")), ..Self::own_attrs(item) }
    }

    /// 分隔符继承前一个 item 的样式：`color || 默认色`，空串 color 也回退；separator/flex 没有默认色
    pub fn inherited_from(item: &'a Item) -> Self {
        let fg = fmt::truthy_str(&item.color).or_else(|| (!item.is_layout()).then(|| item.default_color()));
        Style { fg, ..Self::own_attrs(item) }
    }

    /// padding：只有 item 的背景
    pub fn padding(item: &'a Item) -> Self {
        Style { bg: item.background_color.as_deref(), ..Style::default() }
    }

    /// item 的背景、bold 与 dim，无前景
    fn own_attrs(item: &'a Item) -> Self {
        Style { fg: None, bg: item.background_color.as_deref(), bold: item.bold(), dim: item.dim }
    }
}

/// 前景覆盖 `overrideForegroundColor`
#[derive(Debug, PartialEq)]
pub enum FgOverride<'a> {
    Solid(&'a str),
    /// `gradient:` 开头的规格。色标不足两个（无效渐变）时为 None：普通模式仍清除各段前景（16 色除外）但不做整行着色，
    /// powerline 保留各元素前景
    Gradient(Option<Vec<Rgb>>),
}

/// 一次渲染的颜色覆盖：设置值非空且不是 `none` 时生效
#[derive(Debug, PartialEq)]
pub struct Overrides<'a> {
    pub fg: Option<FgOverride<'a>>,
    pub bg: Option<&'a str>,
}

impl<'a> Overrides<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        let active = |s: &'a Option<String>| fmt::truthy_str(s).filter(|v| *v != "none");
        let fg = active(&settings.override_foreground_color).map(|o| {
            if gradient::is_gradient_spec(Some(o)) {
                FgOverride::Gradient(gradient::parse_gradient_spec(Some(o)))
            } else {
                FgOverride::Solid(o)
            }
        });
        Overrides { fg, bg: active(&settings.override_background_color) }
    }

    /// 任一覆盖生效
    pub fn any(&self) -> bool {
        self.fg.is_some() || self.bg.is_some()
    }

    /// 有效前景渐变的色标
    pub fn gradient(&self) -> Option<&[Rgb]> {
        match &self.fg {
            Some(FgOverride::Gradient(Some(stops))) => Some(stops),
            _ => None,
        }
    }
}

/// 一次渲染使用的颜色环境：chalk 的 level 等于 settings.colorLevel
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    /// chalk 的 level 不为 0：命名颜色与 chalk 样式生效
    chalk_enabled: bool,
    pub level: ColorLevel,
    /// 命名颜色在任何颜色级别都输出 16 色序列（Codex 把 30–37/40–47 映射为跟随终端主题的颜色名）
    named_as_ansi16: bool,
}

impl Colors {
    pub fn new(color_level: u8) -> Self {
        Colors { chalk_enabled: color_level != 0, level: ColorLevel::from_setting(color_level), named_as_ansi16: false }
    }

    /// Codex 模式：命名颜色保持 16 色以跟随 Codex 的终端主题，hex、ansi256 与渐变仍按颜色级别输出
    pub fn for_codex(color_level: u8) -> Self {
        Colors { named_as_ansi16: true, ..Colors::new(color_level) }
    }

    /// colors.ts `getColorAnsiCode(colorName, colorLevel, isBackground)` 的颜色解析；无色时为 None
    pub fn resolve(&self, name: &str, background: bool) -> Option<Sgr> {
        match name.split_once(':') {
            Some(("gradient", _)) => {
                // 取第一个色标，按颜色级别降级，16 色时无色
                let first = gradient::first_stop(name)?;
                match self.level {
                    ColorLevel::Ansi16 => None,
                    ColorLevel::Ansi256 => Some(Sgr::Ansi256 { background, index: gradient::rgb_to_ansi256(first) }),
                    ColorLevel::Truecolor => Some(Sgr::Truecolor { background, rgb: first }),
                }
            }
            Some(("ansi256", code)) => {
                let index = fmt::parse_int(code).and_then(|c| u8::try_from(c).ok())?;
                Some(Sgr::Ansi256 { background, index })
            }
            Some(("hex", hex)) => gradient::hex_to_rgb(hex).map(|rgb| Sgr::Truecolor { background, rgb }),
            _ => {
                let entry = COLOR_MAP.iter().find(|c| c.name == name).filter(|_| self.chalk_enabled)?;
                // 命名颜色的前景/背景由名字决定，与 isBackground 无关
                let background = name.starts_with("bg");
                Some(match self.level {
                    _ if self.named_as_ansi16 => Sgr::Basic(entry.ansi16),
                    ColorLevel::Ansi16 => Sgr::Basic(entry.ansi16),
                    ColorLevel::Ansi256 => Sgr::Ansi256 { background, index: entry.ansi256 },
                    ColorLevel::Truecolor => Sgr::Truecolor { background, rgb: entry.rgb },
                })
            }
        }
    }

    /// 把颜色的 SGR 序列追加到 `out`；无色时不追加
    pub fn push_code(&self, out: &mut String, name: Option<&str>, is_background: bool) {
        if let Some(sgr) = name.and_then(|n| self.resolve(n, is_background)) {
            sgr.push_to(out);
        }
    }

    /// colors.ts `applyColors(text, fg, bg, bold, colorLevel, dim)`
    pub fn apply(&self, text: &str, style: Style) -> String {
        let Style { fg, bg, bold, dim } = style;
        let styled = if dim == Some(Dim::Parens) { apply_parens_dim(text, bold) } else { text.to_string() };
        let fg = fg.filter(|s| !s.is_empty());
        let bg = bg.filter(|s| !s.is_empty());
        let dim_all = dim == Some(Dim::Bool(true));
        if fg.is_none() && bg.is_none() && !bold && !dim_all {
            return styled;
        }
        let mut prefix = String::new();
        let mut suffix = String::new();
        if bold {
            prefix.push_str("\x1b[1m");
        }
        if dim_all {
            prefix.push_str("\x1b[2m");
        }
        if bold || dim_all {
            suffix.insert_str(0, "\x1b[22m");
        }
        if let Some(sgr) = bg.and_then(|bg| self.resolve(bg, true)) {
            sgr.push_to(&mut prefix);
            suffix.insert_str(0, "\x1b[49m");
        }
        if let Some(fg) = fg {
            if let Some(stops) = gradient::parse_gradient_spec(Some(fg))
                && self.level != ColorLevel::Ansi16
            {
                gradient::apply_gradient_to_text(&mut prefix, &styled, &stops, self.level);
                prefix.push_str("\x1b[39m");
                prefix.push_str(&suffix);
                return prefix;
            }
            if let Some(sgr) = self.resolve(fg, false) {
                sgr.push_to(&mut prefix);
                suffix.insert_str(0, "\x1b[39m");
            }
        }
        prefix + &styled + &suffix
    }

    /// chalk 的 `reset(text)`
    pub fn chalk_reset(&self, text: &str) -> String {
        self.chalk_style(text, "\x1b[0m", "\x1b[0m")
    }

    /// chalk 的 `gray(text)`（任何级别都是 ansi16 的 90）
    pub fn chalk_gray(&self, text: &str) -> String {
        self.chalk_style(text, "\x1b[90m", "\x1b[39m")
    }

    fn chalk_style(&self, text: &str, open: &str, close: &str) -> String {
        if !self.chalk_enabled || text.is_empty() {
            return text.to_string();
        }
        let mut s = text.to_string();
        if s.contains('\x1b') {
            s = s.replace(close, &format!("{close}{open}"));
        }
        if s.contains('\n') {
            let mut out = String::with_capacity(s.len() + 16);
            let mut rest = s.as_str();
            while let Some(pos) = rest.find('\n') {
                let (line, cr) = match rest[..pos].strip_suffix('\r') {
                    Some(l) => (l, true),
                    None => (&rest[..pos], false),
                };
                out.push_str(line);
                out.push_str(close);
                out.push_str(if cr { "\r\n" } else { "\n" });
                out.push_str(open);
                rest = &rest[pos + 1..];
            }
            out.push_str(rest);
            s = out;
        }
        format!("{open}{s}{close}")
    }
}

/// powerline 主题的一组颜色
pub struct ThemeColors {
    pub fg: [&'static str; 5],
    pub bg: [&'static str; 5],
}

struct Theme {
    name: &'static str,
    levels: [ThemeColors; 3],
}

macro_rules! tc {
    ([$($f:expr),*], [$($b:expr),*]) => { ThemeColors { fg: [$($f),*], bg: [$($b),*] } };
}

static THEMES: [Theme; 10] = [
    Theme {
        name: "nord",
        levels: [
            tc!(
                ["black", "brightWhite", "brightWhite", "black", "black"],
                ["bgBrightCyan", "bgBrightBlack", "bgBlue", "bgBrightYellow", "bgBrightGreen"]
            ),
            tc!(
                ["ansi256:16", "ansi256:254", "ansi256:231", "ansi256:231", "ansi256:16"],
                ["ansi256:73", "ansi256:239", "ansi256:25", "ansi256:96", "ansi256:152"]
            ),
            tc!(
                ["hex:2E3440", "hex:D8DEE9", "hex:FDF6E3", "hex:2E3440", "hex:2E3440"],
                ["hex:88C0D0", "hex:4C566A", "hex:5E81AC", "hex:B48EAD", "hex:A3BE8C"]
            ),
        ],
    },
    Theme {
        name: "nord-aurora",
        levels: [
            tc!(
                ["brightWhite", "black", "black", "black", "black"],
                ["bgRed", "bgBrightYellow", "bgBrightBlue", "bgGreen", "bgBrightMagenta"]
            ),
            tc!(
                ["ansi256:231", "ansi256:16", "ansi256:231", "ansi256:16", "ansi256:16"],
                ["ansi256:131", "ansi256:220", "ansi256:68", "ansi256:108", "ansi256:176"]
            ),
            tc!(
                ["hex:ECEFF4", "hex:2E3440", "hex:FDF6E3", "hex:2E3440", "hex:2E3440"],
                ["hex:BF616A", "hex:EBCB8B", "hex:5E81AC", "hex:A3BE8C", "hex:B48EAD"]
            ),
        ],
    },
    Theme {
        name: "monokai",
        levels: [
            tc!(
                ["black", "brightWhite", "black", "white", "black"],
                ["bgBrightGreen", "bgBrightBlack", "bgBrightYellow", "bgMagenta", "bgBrightCyan"]
            ),
            tc!(
                ["ansi256:235", "ansi256:255", "ansi256:235", "ansi256:16", "ansi256:235"],
                ["ansi256:148", "ansi256:238", "ansi256:186", "ansi256:141", "ansi256:81"]
            ),
            tc!(
                ["hex:272822", "hex:F8F8F2", "hex:272822", "hex:272822", "hex:272822"],
                ["hex:A6E22E", "hex:49483E", "hex:E6DB74", "hex:AE81FF", "hex:66D9EF"]
            ),
        ],
    },
    Theme {
        name: "solarized",
        levels: [
            tc!(
                ["brightWhite", "black", "brightWhite", "black", "black"],
                ["bgBlue", "bgBrightYellow", "bgBrightBlack", "bgCyan", "bgBrightWhite"]
            ),
            tc!(
                ["ansi256:231", "ansi256:234", "ansi256:254", "ansi256:16", "ansi256:234"],
                ["ansi256:33", "ansi256:136", "ansi256:240", "ansi256:37", "ansi256:254"]
            ),
            tc!(
                ["hex:073642", "hex:073642", "hex:FDF6E3", "hex:073642", "hex:073642"],
                ["hex:268BD2", "hex:B58900", "hex:586E75", "hex:2AA198", "hex:EEE8D5"]
            ),
        ],
    },
    Theme {
        name: "minimal",
        levels: [
            tc!(
                ["brightWhite", "black", "white", "black", "black"],
                ["bgBrightBlack", "bgBrightWhite", "bgBlack", "bgWhite", "bgBrightWhite"]
            ),
            tc!(
                ["ansi256:255", "ansi256:232", "ansi256:255", "ansi256:232", "ansi256:252"],
                ["ansi256:240", "ansi256:251", "ansi256:233", "ansi256:248", "ansi256:236"]
            ),
            tc!(
                ["hex:FFFFFF", "hex:1C1C1C", "hex:FFFFFF", "hex:1C1C1C", "hex:E4E4E4"],
                ["hex:585858", "hex:D0D0D0", "hex:1A1A1A", "hex:A8A8A8", "hex:303030"]
            ),
        ],
    },
    Theme {
        name: "dracula",
        levels: [
            tc!(
                ["brightWhite", "black", "brightWhite", "black", "white"],
                ["bgMagenta", "bgBrightWhite", "bgRed", "bgBrightCyan", "bgBrightBlack"]
            ),
            tc!(
                ["ansi256:235", "ansi256:235", "ansi256:235", "ansi256:235", "ansi256:231"],
                ["ansi256:141", "ansi256:253", "ansi256:204", "ansi256:117", "ansi256:236"]
            ),
            tc!(
                ["hex:282A36", "hex:282A36", "hex:282A36", "hex:282A36", "hex:F8F8F2"],
                ["hex:BD93F9", "hex:F8F8F2", "hex:FF5555", "hex:8BE9FD", "hex:44475A"]
            ),
        ],
    },
    Theme {
        name: "catppuccin",
        levels: [
            tc!(
                ["black", "brightWhite", "black", "brightWhite", "black"],
                ["bgBrightMagenta", "bgBrightBlack", "bgBrightGreen", "bgBlue", "bgBrightYellow"]
            ),
            tc!(
                ["ansi256:235", "ansi256:255", "ansi256:235", "ansi256:235", "ansi256:235"],
                ["ansi256:176", "ansi256:238", "ansi256:150", "ansi256:210", "ansi256:111"]
            ),
            tc!(
                ["hex:1E1E2E", "hex:CDD6F4", "hex:1E1E2E", "hex:1E1E2E", "hex:CDD6F4"],
                ["hex:CBA6F7", "hex:45475A", "hex:A6E3A1", "hex:F38BA8", "hex:585B70"]
            ),
        ],
    },
    Theme {
        name: "gruvbox",
        levels: [
            tc!(
                ["brightWhite", "black", "black", "brightWhite", "black"],
                ["bgRed", "bgBrightYellow", "bgBrightWhite", "bgBlue", "bgBrightGreen"]
            ),
            tc!(
                ["ansi256:16", "ansi256:235", "ansi256:235", "ansi256:16", "ansi256:235"],
                ["ansi256:167", "ansi256:214", "ansi256:246", "ansi256:109", "ansi256:142"]
            ),
            tc!(
                ["hex:EBDBB2", "hex:282828", "hex:282828", "hex:FDF6E3", "hex:282828"],
                ["hex:CC241D", "hex:FABD2F", "hex:A89984", "hex:458588", "hex:98971A"]
            ),
        ],
    },
    Theme {
        name: "onedark",
        levels: [
            tc!(
                ["black", "brightWhite", "black", "brightWhite", "black"],
                ["bgBrightBlue", "bgBrightBlack", "bgBrightGreen", "bgRed", "bgBrightYellow"]
            ),
            tc!(
                ["ansi256:235", "ansi256:251", "ansi256:235", "ansi256:16", "ansi256:235"],
                ["ansi256:75", "ansi256:237", "ansi256:114", "ansi256:204", "ansi256:180"]
            ),
            tc!(
                ["hex:282C34", "hex:ABB2BF", "hex:282C34", "hex:282C34", "hex:282C34"],
                ["hex:61AFEF", "hex:3E4452", "hex:98C379", "hex:E06C75", "hex:E5C07B"]
            ),
        ],
    },
    Theme {
        name: "tokyonight",
        levels: [
            tc!(
                ["brightWhite", "black", "brightWhite", "black", "black"],
                ["bgBlue", "bgBrightWhite", "bgMagenta", "bgBrightYellow", "bgBrightCyan"]
            ),
            tc!(
                ["ansi256:16", "ansi256:234", "ansi256:16", "ansi256:234", "ansi256:234"],
                ["ansi256:111", "ansi256:248", "ansi256:176", "ansi256:221", "ansi256:80"]
            ),
            tc!(
                ["hex:1A1B26", "hex:1A1B26", "hex:1A1B26", "hex:1A1B26", "hex:1A1B26"],
                ["hex:7AA2F7", "hex:D5D6DB", "hex:BB9AF7", "hex:E0AF68", "hex:7DCFFF"]
            ),
        ],
    },
];

/// 主题名（区分大小写）对应颜色级别的配色；`custom` 与未知名为 None
pub fn powerline_theme(name: &str, level: ColorLevel) -> Option<&'static ThemeColors> {
    let theme = THEMES.iter().find(|t| t.name == name)?;
    Some(
        &theme.levels[match level {
            ColorLevel::Ansi16 => 0,
            ColorLevel::Ansi256 => 1,
            ColorLevel::Truecolor => 2,
        }],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(colors: Colors, name: &str, is_background: bool) -> String {
        let mut out = String::new();
        colors.push_code(&mut out, Some(name), is_background);
        out
    }

    #[test]
    fn codes() {
        let c2 = Colors::new(2);
        assert_eq!(code(c2, "red", false), "\x1b[38;5;160m");
        assert_eq!(code(c2, "bgRed", false), "\x1b[48;5;160m");
        assert_eq!(code(c2, "red", true), "\x1b[38;5;160m");
        assert_eq!(code(c2, "gray", false), "");
        assert_eq!(code(c2, "ansi256:-0", false), "\x1b[38;5;0m");
        assert_eq!(code(c2, "ansi256:12abc", true), "\x1b[48;5;12m");
        assert_eq!(code(c2, "hex:FF0080", false), "\x1b[38;2;255;0;128m");
        let c0 = Colors::new(0);
        assert_eq!(code(c0, "red", false), "");
        assert_eq!(code(c0, "ansi256:5", false), "\x1b[38;5;5m");
        assert_eq!(code(Colors::new(1), "bgBrightRed", true), "\x1b[101m");
        assert_eq!(code(Colors::new(3), "cyan", false), "\x1b[38;2;6;152;154m");
        let mut out = String::from("x");
        c2.push_code(&mut out, None, false);
        assert_eq!(out, "x");
    }

    /// Codex 模式：命名颜色在任何级别都是 16 色，其他颜色语法仍按级别输出，colorLevel 0 仍无色
    #[test]
    fn codex_named_colors_stay_ansi16() {
        for level in [1, 2, 3] {
            let c = Colors::for_codex(level);
            assert_eq!(code(c, "cyan", false), "\x1b[36m");
            assert_eq!(code(c, "bgBlue", false), "\x1b[44m");
            assert_eq!(code(c, "brightCyan", false), "\x1b[96m");
        }
        assert_eq!(code(Colors::for_codex(3), "hex:FF0080", false), "\x1b[38;2;255;0;128m");
        assert_eq!(code(Colors::for_codex(2), "ansi256:30", false), "\x1b[38;5;30m");
        assert_eq!(code(Colors::for_codex(0), "cyan", false), "");
    }

    /// 改写前的 `ansi_code`，作为 `Sgr` 序列化的对照
    fn reference_ansi_code(color_level: u8, name: Option<&str>, is_background: bool) -> String {
        let level = ColorLevel::from_setting(color_level);
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return String::new();
        };
        if gradient::is_gradient_spec(Some(name)) {
            let Some(stops) = gradient::parse_gradient_spec(Some(name)) else {
                return String::new();
            };
            let first = stops[0];
            let kind = if is_background { 48 } else { 38 };
            return match level {
                ColorLevel::Ansi16 => String::new(),
                ColorLevel::Ansi256 => format!("\x1b[{kind};5;{}m", gradient::rgb_to_ansi256(first)),
                ColorLevel::Truecolor => format!("\x1b[{kind};2;{};{};{}m", first.r, first.g, first.b),
            };
        }
        if let Some(rest) = name.strip_prefix("ansi256:") {
            if let Some(code) = fmt::parse_int(rest).filter(|c| (0..=255).contains(c)) {
                let kind = if is_background { 48 } else { 38 };
                return format!("\x1b[{kind};5;{code}m");
            }
            return String::new();
        }
        if let Some(hex) = name.strip_prefix("hex:") {
            return match gradient::hex_to_rgb(hex) {
                Some(c) => {
                    let kind = if is_background { 48 } else { 38 };
                    format!("\x1b[{kind};2;{};{};{}m", c.r, c.g, c.b)
                }
                None => String::new(),
            };
        }
        let Some(entry) = COLOR_MAP.iter().find(|c| c.name == name) else {
            return String::new();
        };
        if color_level == 0 {
            return String::new();
        }
        let kind = if name.starts_with("bg") { 48 } else { 38 };
        match level {
            ColorLevel::Ansi16 => format!("\x1b[{}m", entry.ansi16),
            ColorLevel::Ansi256 => format!("\x1b[{kind};5;{}m", entry.ansi256),
            ColorLevel::Truecolor => format!("\x1b[{kind};2;{};{};{}m", entry.rgb.r, entry.rgb.g, entry.rgb.b),
        }
    }

    #[test]
    fn sgr_matches_reference() {
        let mut names: Vec<String> = COLOR_MAP.iter().map(|c| c.name.to_string()).collect();
        names.extend((-2..=257).map(|n| format!("ansi256:{n}")));
        names.extend(THEMES.iter().flat_map(|t| &t.levels).flat_map(|l| l.fg.iter().chain(&l.bg)).map(|s| s.to_string()));
        names.extend(
            [
                "",
                "gray",
                "Red",
                "bg",
                "ansi256:",
                "ansi256: 12",
                "ansi256:12abc",
                "ansi256:x",
                "hex:",
                "hex:FF0080",
                "hex:ff0080",
                "hex:FF008",
                "hex:FF0080A",
                "hex:GG0080",
                "#FF0080",
                "gradient:",
                "gradient:ff0000",
                "gradient:ff0000,zz",
                "gradient:808080,0000ff",
                "gradient: RETRO ",
                "gradient:rainbow",
                "gradient:#123456-hex:abcdef",
                "gradient:zz,ff0000,00ff00",
            ]
            .map(str::to_string),
        );
        for color_level in 0..=3 {
            let colors = Colors::new(color_level);
            for name in &names {
                for is_background in [false, true] {
                    assert_eq!(
                        code(colors, name, is_background),
                        reference_ansi_code(color_level, Some(name), is_background),
                        "{name:?} level {color_level} bg {is_background}"
                    );
                }
            }
        }
        // 取样的 hex 色与灰阶首色标的渐变（覆盖 rgbToAnsi256 的灰阶分支）
        for v in (0..=255u8).step_by(5) {
            let name = format!("hex:{v:02X}{:02X}{v:02x}", 255 - v);
            let gradient = format!("gradient:{v:02x}{v:02x}{v:02x},000000");
            for color_level in 0..=3 {
                for n in [&name, &gradient] {
                    assert_eq!(code(Colors::new(color_level), n, true), reference_ansi_code(color_level, Some(n), true), "{n}");
                }
            }
        }
    }

    #[test]
    fn apply_colors() {
        let c = Colors::new(2);
        let fg = |fg| Style { fg: Some(fg), ..Style::default() };
        assert_eq!(c.apply("⚠ invalid config", fg("red")), "\x1b[38;5;160m⚠ invalid config\x1b[39m");
        assert_eq!(
            c.apply("x", Style { fg: Some("red"), bg: Some("bgBlue"), bold: true, dim: Some(Dim::Bool(true)) }),
            "\x1b[1m\x1b[2m\x1b[48;5;26m\x1b[38;5;160mx\x1b[39m\x1b[49m\x1b[22m"
        );
        assert_eq!(
            c.apply("a (b) (c(d)) e", Style { dim: Some(Dim::Parens), ..Style::default() }),
            "a \x1b[2m(b)\x1b[22m (c\x1b[2m(d)\x1b[22m) e"
        );
        // 空串颜色无色；widget 渐变前景按字符着色
        assert_eq!(c.apply("x", Style { fg: Some(""), bg: Some(""), ..Style::default() }), "x");
        assert_eq!(c.apply("ab", fg("gradient:ff0000,0000ff")), "\x1b[38;5;196ma\x1b[38;5;21mb\x1b[39m");
    }

    #[test]
    fn style_rules() {
        use crate::claude::widgets::testing::item;
        let missing = item(r#"{"type":"git-branch","bold":true,"backgroundColor":"bgRed"}"#);
        let empty = item(r#"{"type":"git-branch","color":"","dim":"parens"}"#);
        let separator = item(r#"{"type":"separator"}"#);
        // `color ?? 默认色` 保留空串；`color || 默认色` 回退
        assert_eq!(Style::widget(&missing), Style { fg: Some("magenta"), bg: Some("bgRed"), bold: true, dim: None });
        assert_eq!(Style::widget(&empty).fg, Some(""));
        assert_eq!(Style::inherited_from(&empty), Style { fg: Some("magenta"), bg: None, bold: false, dim: Some(Dim::Parens) });
        assert_eq!(Style::inherited_from(&separator).fg, None);
        assert_eq!(Style::separator_item(&separator).fg, Some("gray"));
        assert_eq!(Style::padding(&missing), Style { bg: Some("bgRed"), ..Style::default() });
    }

    #[test]
    fn overrides() {
        let parse = |json: &str| crate::claude::settings::parse_settings(&serde_json::from_str(json).unwrap()).unwrap();
        let s = parse(r#"{"overrideForegroundColor":"none","overrideBackgroundColor":""}"#);
        assert_eq!(Overrides::new(&s), Overrides { fg: None, bg: None });
        let s = parse(r#"{"overrideForegroundColor":"red","overrideBackgroundColor":"bgBlue"}"#);
        assert_eq!(Overrides::new(&s), Overrides { fg: Some(FgOverride::Solid("red")), bg: Some("bgBlue") });
        let s = parse(r#"{"overrideForegroundColor":"gradient:ff0000"}"#);
        assert_eq!(Overrides::new(&s), Overrides { fg: Some(FgOverride::Gradient(None)), bg: None });
        let s = parse(r#"{"overrideForegroundColor":"gradient:ff0000,0000ff"}"#);
        assert_eq!(Overrides::new(&s).gradient().map(<[Rgb]>::len), Some(2));
    }

    #[test]
    fn chalk_helpers() {
        let c = Colors::new(1);
        assert_eq!(c.chalk_reset(" "), "\x1b[0m \x1b[0m");
        assert_eq!(c.chalk_reset(""), "");
        assert_eq!(c.chalk_reset("a\r\nb"), "\x1b[0ma\x1b[0m\r\n\x1b[0mb\x1b[0m");
        assert_eq!(c.chalk_gray(" | "), "\x1b[90m | \x1b[39m");
        assert_eq!(Colors::new(0).chalk_gray(" | "), " | ");
    }

    #[test]
    fn bg_to_fg_names() {
        assert_eq!(bg_to_fg(Some("bgBrightBLUE")).as_deref(), Some("brightBlue"));
        assert_eq!(bg_to_fg(Some("bgRed")).as_deref(), Some("red"));
        assert_eq!(bg_to_fg(Some("hex:112233")).as_deref(), Some("hex:112233"));
        assert_eq!(bg_to_fg(Some("")), None);
    }

    #[test]
    fn xterm_palette() {
        let rgb = |r, g, b| Rgb { r, g, b };
        assert_eq!(standard_color_name(0), "black");
        assert_eq!(standard_color_name(7), "white");
        assert_eq!(xterm_rgb(1), rgb(0xcd, 0, 0));
        assert_eq!(xterm_rgb(12), rgb(0x5c, 0x5c, 0xff));
        assert_eq!(xterm_rgb(16), rgb(0, 0, 0));
        assert_eq!(xterm_rgb(30), rgb(0, 0x87, 0x87));
        assert_eq!(xterm_rgb(196), rgb(0xff, 0, 0));
        assert_eq!(xterm_rgb(231), rgb(0xff, 0xff, 0xff));
        assert_eq!(xterm_rgb(232), rgb(8, 8, 8));
        assert_eq!(xterm_rgb(255), rgb(0xee, 0xee, 0xee));
    }
}
