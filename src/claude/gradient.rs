// gradient.ts：渐变色规格解析、OKLab 插值取色与按字符/按列着色。

use super::ansi;
use super::colors::ColorLevel;
use super::fmt;
use super::width;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

const PREFIX: &str = "gradient:";

const PRESETS: &[(&str, &[&str])] = &[
    ("atlas", &["#feac5e", "#c779d0", "#4bc0c8"]),
    ("cristal", &["#bdfff3", "#4ac29a"]),
    ("teen", &["#77a1d3", "#79cbca", "#e684ae"]),
    ("mind", &["#473b7b", "#3584a7", "#30d2be"]),
    ("morning", &["#ff5f6d", "#ffc371"]),
    ("vice", &["#5ee7df", "#b490ca"]),
    ("passion", &["#f43b47", "#453a94"]),
    ("fruit", &["#ff4e50", "#f9d423"]),
    ("instagram", &["#833ab4", "#fd1d1d", "#fcb045"]),
    ("retro", &["#3f51b1", "#5a55ae", "#7b5fac", "#8f6aae", "#a86aa4", "#cc6b8e", "#f18271", "#f3a469", "#f7c978"]),
    ("summer", &["#fdbb2d", "#22c1c3"]),
    ("rainbow", &["#ff0000", "#ffff00", "#00ff00", "#00ffff", "#0000ff", "#ff00ff", "#ff0000"]),
    ("pastel", &["#aee9d8", "#cdeeb0", "#f6f0a8", "#f7c8a8", "#f3aecb", "#c3b6f0", "#aee9d8"]),
];

/// gradient.ts `isGradientSpec`
pub fn is_gradient_spec(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.starts_with(PREFIX))
}

/// `/^[0-9A-Fa-f]{6}$/` 解析为颜色
pub fn hex_to_rgb(hex: &str) -> Option<Rgb> {
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let ch = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("已校验的十六进制");
    Some(Rgb { r: ch(0), g: ch(2), b: ch(4) })
}

fn resolve_stop(stop: &str) -> Option<Rgb> {
    if let Some(rest) = stop.strip_prefix("hex:") {
        return hex_to_rgb(rest);
    }
    if let Some(rest) = stop.strip_prefix('#') {
        return hex_to_rgb(rest);
    }
    hex_to_rgb(stop)
}

/// `gradient:<预设名>` 或 `gradient:<色1>,<色2>…`（也可用 `-` 分隔），至少两个有效色标
pub fn parse_gradient_spec(value: Option<&str>) -> Option<Vec<Rgb>> {
    let body = fmt::js_trim(value?.strip_prefix(PREFIX)?);
    if body.is_empty() {
        return None;
    }
    let lower = body.to_lowercase();
    let stops: Vec<Rgb> = match PRESETS.iter().find(|(name, _)| *name == lower) {
        Some((_, preset)) => preset.iter().filter_map(|s| resolve_stop(s)).collect(),
        None => {
            let sep = if body.contains(',') { ',' } else { '-' };
            body.split(sep).map(fmt::js_trim).filter(|s| !s.is_empty()).filter_map(resolve_stop).collect()
        }
    };
    if stops.len() >= 2 { Some(stops) } else { None }
}

fn srgb_to_linear(channel: u8) -> f64 {
    let n = channel as f64 / 255.0;
    if n <= 0.04045 { n / 12.92 } else { ((n + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(channel: f64) -> u8 {
    let v = if channel <= 0.0031308 { 12.92 * channel } else { 1.055 * channel.powf(1.0 / 2.4) - 0.055 };
    fmt::round(v.clamp(0.0, 1.0) * 255.0) as u8
}

struct Lab {
    l: f64,
    a: f64,
    b: f64,
}

fn rgb_to_oklab(c: Rgb) -> Lab {
    let lr = srgb_to_linear(c.r);
    let lg = srgb_to_linear(c.g);
    let lb = srgb_to_linear(c.b);
    let l = 0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb;
    let m = 0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb;
    let s = 0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb;
    let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
    Lab {
        l: 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        a: 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        b: 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    }
}

fn oklab_to_rgb(lab: Lab) -> Rgb {
    let l = lab.l + 0.3963377774 * lab.a + 0.2158037573 * lab.b;
    let m = lab.l - 0.1055613458 * lab.a - 0.0638541728 * lab.b;
    let s = lab.l - 0.0894841775 * lab.a - 1.291485548 * lab.b;
    let (l, m, s) = (l.powf(3.0), m.powf(3.0), s.powf(3.0));
    Rgb {
        r: linear_to_srgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        g: linear_to_srgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        b: linear_to_srgb(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
    }
}

/// gradient.ts `sampleGradient`
pub fn sample_gradient(stops: &[Rgb], t: f64) -> Rgb {
    let Some(&first) = stops.first() else {
        return Rgb { r: 0, g: 0, b: 0 };
    };
    if stops.len() == 1 {
        return first;
    }
    let clamped = t.clamp(0.0, 1.0);
    let scaled = clamped * (stops.len() - 1) as f64;
    let lower = ((stops.len() - 2) as f64).min(scaled.floor()) as usize;
    let fraction = scaled - lower as f64;
    let a = rgb_to_oklab(stops[lower]);
    let b = rgb_to_oklab(stops[lower + 1]);
    oklab_to_rgb(Lab { l: a.l + (b.l - a.l) * fraction, a: a.a + (b.a - a.a) * fraction, b: a.b + (b.b - a.b) * fraction })
}

/// gradient.ts `rgbToAnsi256`
pub fn rgb_to_ansi256(c: Rgb) -> u8 {
    if c.r == c.g && c.g == c.b {
        if c.r < 8 {
            return 16;
        }
        if c.r > 248 {
            return 231;
        }
        return (fmt::round((c.r as f64 - 8.0) / 247.0 * 24.0) + 232.0) as u8;
    }
    let q = |v: u8| fmt::round(v as f64 / 255.0 * 5.0);
    (16.0 + 36.0 * q(c.r) + 6.0 * q(c.g) + q(c.b)) as u8
}

/// gradient.ts `gradientCodeAt`
pub fn gradient_code_at(stops: &[Rgb], t: f64, level: ColorLevel) -> String {
    let c = sample_gradient(stops, t);
    if level == ColorLevel::Truecolor { format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b) } else { format!("\x1b[38;5;{}m", rgb_to_ansi256(c)) }
}

/// gradient.ts `applyGradientToText`：按非空白码点着色（widget 前景渐变）
pub fn apply_gradient_to_text(text: &str, stops: &[Rgb], level: ColorLevel) -> String {
    if level == ColorLevel::Ansi16 || text.is_empty() {
        return text.to_string();
    }
    let mut visible = 0usize;
    let mut i = 0;
    while i < text.len() {
        if let Some(esc) = ansi::parse_escape(text, i) {
            i = esc.end;
            continue;
        }
        let c = text[i..].chars().next().expect("字符边界");
        if !fmt::is_js_space(c) {
            visible += 1;
        }
        i += c.len_utf8();
    }
    if visible == 0 {
        return text.to_string();
    }
    let denominator = visible.saturating_sub(1).max(1) as f64;
    let mut out = String::with_capacity(text.len() * 4);
    let mut index = 0usize;
    let mut i = 0;
    while i < text.len() {
        if let Some(esc) = ansi::parse_escape(text, i) {
            out.push_str(&text[i..esc.end]);
            i = esc.end;
            continue;
        }
        let c = text[i..].chars().next().expect("字符边界");
        if !fmt::is_js_space(c) {
            out.push_str(&gradient_code_at(stops, index as f64 / denominator, level));
            index += 1;
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// ansi.ts `applyLineGradientSegment`：按显示簇与列号着色，返回 (文本, 下一列)
pub fn apply_line_gradient_segment(
    text: &str,
    stops: &[Rgb],
    level: ColorLevel,
    start_column: usize,
    total_width: usize,
) -> (String, usize) {
    if stops.is_empty() || level == ColorLevel::Ansi16 || total_width <= 1 {
        return (text.to_string(), start_column + ansi::visible_width(text));
    }
    let denominator = (total_width - 1) as f64;
    let mut out = String::with_capacity(text.len() * 4);
    let mut column = start_column;
    let mut i = 0;
    while i < text.len() {
        if let Some(esc) = ansi::parse_escape(text, i) {
            out.push_str(&text[i..esc.end]);
            i = esc.end;
            continue;
        }
        // 簇不跨越下一个转义序列
        let mut seg_end = i;
        while seg_end < text.len() && ansi::parse_escape(text, seg_end).is_none() {
            seg_end += text[seg_end..].chars().next().expect("字符边界").len_utf8();
        }
        let end = i + width::cluster_end(&text[i..seg_end], 0);
        out.push_str(&gradient_code_at(stops, column as f64 / denominator, level));
        out.push_str(&text[i..end]);
        column += width::cluster_width(&text[i..end]);
        i = end;
    }
    (out, column)
}

/// ansi.ts `applyLineGradient`
pub fn apply_line_gradient(text: &str, stops: &[Rgb], level: ColorLevel) -> String {
    let total = ansi::visible_width(text);
    let (out, _) = apply_line_gradient_segment(text, stops, level, 0, total);
    if out == text { out } else { out + "\x1b[39m" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_specs() {
        assert_eq!(parse_gradient_spec(Some("gradient: RETRO ")).unwrap().len(), 9);
        assert_eq!(parse_gradient_spec(Some("gradient:#ff0000,hex:00ff00")).unwrap().len(), 2);
        assert_eq!(parse_gradient_spec(Some("gradient:ff0000-00ff00-zz")).unwrap().len(), 2);
        assert!(parse_gradient_spec(Some("gradient:ff0000")).is_none());
        assert!(parse_gradient_spec(Some("gradient:  ")).is_none());
        assert!(parse_gradient_spec(Some("red")).is_none());
        assert_eq!(parse_gradient_spec(Some("gradient:\u{FEFF}ff0000,\u{FEFF}00ff00")).unwrap().len(), 2);
        assert!(parse_gradient_spec(Some("gradient:ff0000,\u{85}00ff00")).is_none());
    }

    #[test]
    fn text_gradient_skips_js_spaces() {
        let stops = parse_gradient_spec(Some("gradient:ff0000,0000ff")).unwrap();
        assert_eq!(apply_gradient_to_text("\u{FEFF} ", &stops, ColorLevel::Truecolor), "\u{FEFF} ");
        assert_eq!(
            apply_gradient_to_text("\u{85}\u{FEFF}a", &stops, ColorLevel::Truecolor),
            "\x1b[38;2;255;0;0m\u{85}\u{FEFF}\x1b[38;2;0;0;255ma"
        );
    }

    #[test]
    fn endpoints_round_trip() {
        let stops = parse_gradient_spec(Some("gradient:atlas")).unwrap();
        assert_eq!(sample_gradient(&stops, 0.0), Rgb { r: 254, g: 172, b: 94 });
    }
}
