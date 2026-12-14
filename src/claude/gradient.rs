// gradient.ts：渐变色规格解析、OKLab 插值取色与按字符/按列着色。

use super::ansi;
use super::colors::{ColorLevel, Sgr};
use super::fmt;
use super::width;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

const PREFIX: &str = "gradient:";

/// 预设名与逗号分隔的色标
const PRESETS: &[(&str, &str)] = &[
    ("atlas", "#feac5e,#c779d0,#4bc0c8"),
    ("cristal", "#bdfff3,#4ac29a"),
    ("teen", "#77a1d3,#79cbca,#e684ae"),
    ("mind", "#473b7b,#3584a7,#30d2be"),
    ("morning", "#ff5f6d,#ffc371"),
    ("vice", "#5ee7df,#b490ca"),
    ("passion", "#f43b47,#453a94"),
    ("fruit", "#ff4e50,#f9d423"),
    ("instagram", "#833ab4,#fd1d1d,#fcb045"),
    ("retro", "#3f51b1,#5a55ae,#7b5fac,#8f6aae,#a86aa4,#cc6b8e,#f18271,#f3a469,#f7c978"),
    ("summer", "#fdbb2d,#22c1c3"),
    ("rainbow", "#ff0000,#ffff00,#00ff00,#00ffff,#0000ff,#ff00ff,#ff0000"),
    ("pastel", "#aee9d8,#cdeeb0,#f6f0a8,#f7c8a8,#f3aecb,#c3b6f0,#aee9d8"),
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

/// 规格中依次出现的有效色标；`gradient:<预设名>` 或 `gradient:<色1>,<色2>…`（也可用 `-` 分隔）
fn valid_stops(value: Option<&str>) -> Option<impl Iterator<Item = Rgb> + '_> {
    let body = fmt::js_trim(value?.strip_prefix(PREFIX)?);
    if body.is_empty() {
        return None;
    }
    let lower = body.to_lowercase();
    let (list, sep) = match PRESETS.iter().find(|(name, _)| *name == lower) {
        Some((_, preset)) => (*preset, ','),
        None => (body, if body.contains(',') { ',' } else { '-' }),
    };
    Some(list.split(sep).map(fmt::js_trim).filter(|s| !s.is_empty()).filter_map(resolve_stop))
}

/// 渐变规格的全部色标，至少两个有效色标
pub fn parse_gradient_spec(value: Option<&str>) -> Option<Vec<Rgb>> {
    let stops: Vec<Rgb> = valid_stops(value)?.collect();
    if stops.len() >= 2 { Some(stops) } else { None }
}

/// 有效渐变规格（同 `parse_gradient_spec`）的第一个色标
pub fn first_stop(value: &str) -> Option<Rgb> {
    let mut stops = valid_stops(Some(value))?;
    let first = stops.next()?;
    stops.next().map(|_| first)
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

/// 一次着色调用内的渐变：色标只换算一次 OKLab
struct Ramp<'a> {
    stops: &'a [Rgb],
    labs: Vec<Lab>,
    level: ColorLevel,
}

impl<'a> Ramp<'a> {
    fn new(stops: &'a [Rgb], level: ColorLevel) -> Self {
        Ramp { stops, labs: stops.iter().map(|&c| rgb_to_oklab(c)).collect(), level }
    }

    /// gradient.ts `sampleGradient`
    fn sample(&self, t: f64) -> Rgb {
        match self.stops {
            [] => return Rgb { r: 0, g: 0, b: 0 },
            [only] => return *only,
            _ => {}
        }
        let n = self.labs.len();
        let scaled = t.clamp(0.0, 1.0) * (n - 1) as f64;
        let lower = ((n - 2) as f64).min(scaled.floor()) as usize;
        let fraction = scaled - lower as f64;
        let (a, b) = (&self.labs[lower], &self.labs[lower + 1]);
        oklab_to_rgb(Lab { l: a.l + (b.l - a.l) * fraction, a: a.a + (b.a - a.a) * fraction, b: a.b + (b.b - a.b) * fraction })
    }

    /// gradient.ts `gradientCodeAt`（前景）
    fn code_at(&self, t: f64) -> Sgr {
        let rgb = self.sample(t);
        if self.level == ColorLevel::Truecolor {
            Sgr::Truecolor { background: false, rgb }
        } else {
            Sgr::Ansi256 { background: false, index: rgb_to_ansi256(rgb) }
        }
    }

    fn push_code_at(&self, out: &mut String, t: f64) {
        write!(out, "{}", self.code_at(t)).expect("写入 String 不会失败");
    }
}

/// gradient.ts `applyGradientToText`：按非空白码点着色（widget 前景渐变），结果追加到 `out`
pub fn apply_gradient_to_text(out: &mut String, text: &str, stops: &[Rgb], level: ColorLevel) {
    let painted = |c: &char| !fmt::is_js_space(*c);
    let visible: usize = if level == ColorLevel::Ansi16 {
        0
    } else {
        ansi::runs(text)
            .map(|run| match run {
                ansi::Run::Text(t) => t.chars().filter(painted).count(),
                ansi::Run::Escape(..) => 0,
            })
            .sum()
    };
    if visible == 0 {
        out.push_str(text);
        return;
    }
    let ramp = Ramp::new(stops, level);
    let denominator = visible.saturating_sub(1).max(1) as f64;
    out.reserve(text.len() * 4);
    let mut index = 0usize;
    for run in ansi::runs(text) {
        match run {
            ansi::Run::Escape(seq, _) => out.push_str(seq),
            ansi::Run::Text(t) => {
                for c in t.chars() {
                    if painted(&c) {
                        ramp.push_code_at(out, index as f64 / denominator);
                        index += 1;
                    }
                    out.push(c);
                }
            }
        }
    }
}

/// ansi.ts `applyLineGradientSegment`：按显示簇与列号着色并追加到 `out`，返回 (下一列, 是否着色)。
/// 颜色级别或总宽度不支持渐变时原样追加
pub fn apply_line_gradient_segment(
    out: &mut String,
    text: &str,
    stops: &[Rgb],
    level: ColorLevel,
    start_column: usize,
    total_width: usize,
) -> (usize, bool) {
    if stops.is_empty() || level == ColorLevel::Ansi16 || total_width <= 1 {
        out.push_str(text);
        return (start_column + ansi::visible_width(text), false);
    }
    let ramp = Ramp::new(stops, level);
    let denominator = (total_width - 1) as f64;
    out.reserve(text.len() * 4);
    let mut column = start_column;
    for piece in ansi::pieces(text) {
        match piece {
            ansi::Piece::Escape(seq, _) => out.push_str(seq),
            ansi::Piece::Cluster(cluster) => {
                ramp.push_code_at(out, column as f64 / denominator);
                out.push_str(cluster);
                column += width::cluster_width(cluster);
            }
        }
    }
    (column, true)
}

/// ansi.ts `applyLineGradient`
pub fn apply_line_gradient(text: &str, stops: &[Rgb], level: ColorLevel) -> String {
    let total = ansi::visible_width(text);
    let mut out = String::new();
    let (_, painted) = apply_line_gradient_segment(&mut out, text, stops, level, 0, total);
    if painted {
        out.push_str("\x1b[39m");
    }
    out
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
        for (name, _) in PRESETS {
            assert!(parse_gradient_spec(Some(&format!("gradient:{name}"))).unwrap().len() >= 2, "{name}");
        }
        assert_eq!(parse_gradient_spec(Some("gradient:Atlas")).unwrap()[2], Rgb { r: 0x4b, g: 0xc0, b: 0xc8 });
    }

    #[test]
    fn first_stop_matches_full_parse() {
        for spec in [
            "gradient:atlas",
            "gradient: RETRO ",
            "gradient:zz,ff0000,00ff00",
            "gradient:ff0000-00ff00-zz",
            "gradient:ff0000",
            "gradient:ff0000,zz",
            "gradient:",
            "red",
        ] {
            assert_eq!(first_stop(spec), parse_gradient_spec(Some(spec)).map(|s| s[0]), "{spec}");
        }
    }

    fn text_gradient(text: &str, stops: &[Rgb], level: ColorLevel) -> String {
        let mut out = String::new();
        apply_gradient_to_text(&mut out, text, stops, level);
        out
    }

    #[test]
    fn text_gradient_skips_js_spaces() {
        let stops = parse_gradient_spec(Some("gradient:ff0000,0000ff")).unwrap();
        assert_eq!(text_gradient("\u{FEFF} ", &stops, ColorLevel::Truecolor), "\u{FEFF} ");
        assert_eq!(text_gradient("\u{85}\u{FEFF}a", &stops, ColorLevel::Truecolor), "\x1b[38;2;255;0;0m\u{85}\u{FEFF}\x1b[38;2;0;0;255ma");
        // 转义序列原样保留且不计入着色的字符
        assert_eq!(text_gradient("a\x1b[1m b", &stops, ColorLevel::Ansi256), "\x1b[38;5;196ma\x1b[1m \x1b[38;5;21mb");
        assert_eq!(text_gradient("ab", &stops, ColorLevel::Ansi16), "ab");
    }

    #[test]
    fn line_gradient_reports_painting() {
        let stops = parse_gradient_spec(Some("gradient:ff0000,0000ff")).unwrap();
        assert_eq!(
            apply_line_gradient("a\x1b[1mb", &stops, ColorLevel::Truecolor),
            "\x1b[38;2;255;0;0ma\x1b[1m\x1b[38;2;0;0;255mb\x1b[39m"
        );
        assert_eq!(apply_line_gradient("ab", &stops, ColorLevel::Ansi16), "ab");
        assert_eq!(apply_line_gradient("a", &stops, ColorLevel::Truecolor), "a");
        let mut out = String::from(">");
        assert_eq!(apply_line_gradient_segment(&mut out, "中b", &stops, ColorLevel::Truecolor, 1, 4), (4, true));
        assert_eq!(out, ">\x1b[38;2;179;79;128m中\x1b[38;2;0;0;255mb");
    }

    #[test]
    fn endpoints_round_trip() {
        let stops = parse_gradient_spec(Some("gradient:atlas")).unwrap();
        let ramp = Ramp::new(&stops, ColorLevel::Truecolor);
        assert_eq!(ramp.sample(0.0), Rgb { r: 254, g: 172, b: 94 });
        assert_eq!(ramp.sample(1.0), Rgb { r: 0x4b, g: 0xc0, b: 0xc8 });
    }
}
