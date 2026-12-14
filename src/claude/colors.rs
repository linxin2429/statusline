// 颜色：颜色名（命名色、ansi256:N、hex:RRGGBB、gradient:…）到 SGR 序列、applyColors、powerline 主题表。

use super::fmt;
use super::gradient;
use super::settings::Dim;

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

struct NamedColor {
    name: &'static str,
    ansi16: u8,
    ansi256: u8,
    rgb: (u8, u8, u8),
}

const fn nc(name: &'static str, ansi16: u8, ansi256: u8, rgb: (u8, u8, u8)) -> NamedColor {
    NamedColor { name, ansi16, ansi256, rgb }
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

/// 一次渲染使用的颜色环境：chalk 的 level 等于 settings.colorLevel
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub chalk_level: u8,
    pub level: ColorLevel,
}

impl Colors {
    pub fn new(color_level: u8) -> Self {
        Colors { chalk_level: color_level, level: ColorLevel::from_setting(color_level) }
    }

    /// colors.ts `getColorAnsiCode(colorName, colorLevel, isBackground)`
    pub fn ansi_code(&self, name: Option<&str>, is_background: bool) -> String {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return String::new();
        };
        if gradient::is_gradient_spec(Some(name)) {
            let Some(stops) = gradient::parse_gradient_spec(Some(name)) else {
                return String::new();
            };
            let first = stops[0];
            let kind = if is_background { 48 } else { 38 };
            return match self.level {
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
        if self.chalk_level == 0 {
            return String::new();
        }
        // 命名颜色的前景/背景由名字决定，与 isBackground 无关
        let kind = if name.starts_with("bg") { 48 } else { 38 };
        match self.level {
            ColorLevel::Ansi16 => format!("\x1b[{}m", entry.ansi16),
            ColorLevel::Ansi256 => format!("\x1b[{kind};5;{}m", entry.ansi256),
            ColorLevel::Truecolor => format!("\x1b[{kind};2;{};{};{}m", entry.rgb.0, entry.rgb.1, entry.rgb.2),
        }
    }

    /// colors.ts `applyColors(text, fg, bg, bold, colorLevel, dim)`
    pub fn apply(&self, text: &str, fg: Option<&str>, bg: Option<&str>, bold: bool, dim: Option<Dim>) -> String {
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
        if let Some(bg) = bg {
            let code = self.ansi_code(Some(bg), true);
            if !code.is_empty() {
                prefix.push_str(&code);
                suffix.insert_str(0, "\x1b[49m");
            }
        }
        if let Some(fg) = fg {
            if let Some(stops) = gradient::parse_gradient_spec(Some(fg))
                && self.level != ColorLevel::Ansi16
            {
                return prefix + &gradient::apply_gradient_to_text(&styled, &stops, self.level) + "\x1b[39m" + &suffix;
            }
            let code = self.ansi_code(Some(fg), false);
            if !code.is_empty() {
                prefix.push_str(&code);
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
        if self.chalk_level == 0 || text.is_empty() {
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

    #[test]
    fn codes() {
        let c2 = Colors::new(2);
        assert_eq!(c2.ansi_code(Some("red"), false), "\x1b[38;5;160m");
        assert_eq!(c2.ansi_code(Some("bgRed"), false), "\x1b[48;5;160m");
        assert_eq!(c2.ansi_code(Some("red"), true), "\x1b[38;5;160m");
        assert_eq!(c2.ansi_code(Some("gray"), false), "");
        assert_eq!(c2.ansi_code(Some("ansi256:-0"), false), "\x1b[38;5;0m");
        assert_eq!(c2.ansi_code(Some("ansi256:12abc"), true), "\x1b[48;5;12m");
        assert_eq!(c2.ansi_code(Some("hex:FF0080"), false), "\x1b[38;2;255;0;128m");
        let c0 = Colors::new(0);
        assert_eq!(c0.ansi_code(Some("red"), false), "");
        assert_eq!(c0.ansi_code(Some("ansi256:5"), false), "\x1b[38;5;5m");
        assert_eq!(Colors::new(1).ansi_code(Some("bgBrightRed"), true), "\x1b[101m");
        assert_eq!(Colors::new(3).ansi_code(Some("cyan"), false), "\x1b[38;2;6;152;154m");
    }

    #[test]
    fn apply_colors() {
        let c = Colors::new(2);
        assert_eq!(c.apply("⚠ invalid config", Some("red"), None, false, None), "\x1b[38;5;160m⚠ invalid config\x1b[39m");
        assert_eq!(
            c.apply("x", Some("red"), Some("bgBlue"), true, Some(Dim::Bool(true))),
            "\x1b[1m\x1b[2m\x1b[48;5;26m\x1b[38;5;160mx\x1b[39m\x1b[49m\x1b[22m"
        );
        assert_eq!(c.apply("a (b) (c(d)) e", None, None, false, Some(Dim::Parens)), "a \x1b[2m(b)\x1b[22m (c\x1b[2m(d)\x1b[22m) e");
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
}
