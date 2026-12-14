// 上下文窗口：stdin context_window 的归一化指标、模型标识与窗口大小推断（原版 context-window.ts、model-context.ts）。

use crate::claude::fmt;
use crate::claude::status::{CurrentUsage, ModelField, StatusJson, Usage};

const DEFAULT_CONTEXT_WINDOW_SIZE: f64 = 200_000.0;
const USABLE_CONTEXT_RATIO: f64 = 0.8;
const FALLBACK_ENV: &str = "CCSTATUSLINE_CONTEXT_SIZE_FALLBACK";

/// JS `\s` 与 `String.prototype.trim` 的空白字符集（含 U+FEFF，不含 U+0085）
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// JS `trim()`
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS `Math.min(a, b)`：任一为 NaN 时结果为 NaN
pub fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

fn non_negative(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite()).map(|x| x.max(0.0))
}

fn nullable(v: Option<Option<f64>>) -> Option<f64> {
    non_negative(v.flatten())
}

/// `getContextWindowMetrics` 中 widget 用到的字段
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowMetrics {
    /// 正的窗口大小
    pub window_size: Option<f64>,
    pub total_input_tokens: Option<f64>,
    pub total_output_tokens: Option<f64>,
    /// 上下文长度：current_usage 的 input+creation+read（不含 output），否则由 used_percentage 推算
    pub context_length_tokens: Option<f64>,
    /// 0–100
    pub used_percentage: Option<f64>,
}

/// 本轮缓存 token（`getContextWindowTurnCacheTokens` / 会话范围的 `getCacheTokens`）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheTokens {
    pub read: f64,
    pub creation: f64,
    pub input: f64,
}

struct UsageTokens {
    input: f64,
    output: f64,
    creation: f64,
    read: f64,
}

fn usage_tokens(u: &Usage) -> UsageTokens {
    UsageTokens {
        input: non_negative(u.input_tokens).unwrap_or(0.0),
        output: non_negative(u.output_tokens).unwrap_or(0.0),
        creation: non_negative(u.cache_creation_input_tokens).unwrap_or(0.0),
        read: non_negative(u.cache_read_input_tokens).unwrap_or(0.0),
    }
}

pub fn window_metrics(data: &StatusJson) -> WindowMetrics {
    let Some(Some(cw)) = &data.context_window else {
        return WindowMetrics::default();
    };
    let window_size = nullable(cw.context_window_size).filter(|w| *w > 0.0);
    let (current_total, context_length) = match &cw.current_usage {
        Some(Some(CurrentUsage::Number(n))) => {
            let n = non_negative(Some(*n));
            (n, n)
        }
        Some(Some(CurrentUsage::Usage(u))) => {
            let t = usage_tokens(u);
            (Some(t.input + t.output + t.creation + t.read), Some(t.input + t.creation + t.read))
        }
        _ => (None, None),
    };
    let raw_used = nullable(cw.used_percentage);
    let from_percentage = match (raw_used, window_size) {
        (Some(p), Some(w)) => Some(p / 100.0 * w),
        _ => None,
    };
    let used_tokens = current_total.or(from_percentage);
    let used_percentage = match (raw_used, used_tokens, window_size) {
        (Some(p), _, _) => Some(p.clamp(0.0, 100.0)),
        (None, Some(u), Some(w)) => Some((u / w * 100.0).clamp(0.0, 100.0)),
        _ => None,
    };
    WindowMetrics {
        window_size,
        total_input_tokens: nullable(cw.total_input_tokens),
        total_output_tokens: nullable(cw.total_output_tokens),
        context_length_tokens: context_length.or(used_tokens),
        used_percentage,
    }
}

/// current_usage 是对象时的本轮缓存 token
pub fn turn_cache_tokens(data: &StatusJson) -> Option<CacheTokens> {
    match &data.context_window {
        Some(Some(cw)) => match &cw.current_usage {
            Some(Some(CurrentUsage::Usage(u))) => {
                let t = usage_tokens(u);
                Some(CacheTokens { read: t.read, creation: t.creation, input: t.input })
            }
            _ => None,
        },
        _ => None,
    }
}

/// `getModelContextIdentifier`：空串等同没有标识
pub fn model_identifier(model: Option<&ModelField>) -> Option<String> {
    let id = match model? {
        ModelField::Name(s) => js_trim(s).to_string(),
        ModelField::Info { id, display_name } => {
            let id = id.as_deref().map(js_trim);
            let display = display_name.as_deref().map(js_trim);
            match (id, display) {
                (Some(i), Some(d)) if !i.is_empty() && !d.is_empty() => format!("{i} {d}"),
                // `id ?? displayName`：id 为空串时也不回退
                (Some(i), _) => i.to_string(),
                (None, d) => d?.to_string(),
            }
        }
    };
    (!id.is_empty()).then_some(id)
}

/// 窗口配置：stdin 窗口 > 模型名推断 > 环境变量 > 200000
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextConfig {
    pub max_tokens: f64,
    pub usable_tokens: f64,
}

fn config_of(max_tokens: f64) -> ContextConfig {
    ContextConfig { max_tokens, usable_tokens: (max_tokens * USABLE_CONTEXT_RATIO).floor() }
}

fn fallback_window_size() -> f64 {
    std::env::var_os(FALLBACK_ENV)
        .filter(|v| !v.is_empty())
        .and_then(|v| fmt::parse_int(&v.to_string_lossy()))
        .filter(|n| *n > 0)
        .map_or(DEFAULT_CONTEXT_WINDOW_SIZE, |n| n as f64)
}

pub fn context_config(model_identifier: Option<&str>, window_size: Option<f64>) -> ContextConfig {
    if let Some(w) = window_size.filter(|w| w.is_finite() && *w > 0.0) {
        return config_of(w);
    }
    match model_identifier.and_then(parse_context_window_size) {
        Some(inferred) => config_of(inferred),
        None => config_of(fallback_window_size()),
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 从 `i` 起匹配 `\d+(?:[,_]\d+)*(?:\.\d+)?`，返回结束位置。后面紧跟 `\s*[km]`，回溯不会产生其他匹配
fn match_number(s: &[char], mut i: usize) -> Option<usize> {
    let digits = |i: usize| s[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let n = digits(i);
    if n == 0 {
        return None;
    }
    i += n;
    while i < s.len() && (s[i] == ',' || s[i] == '_') && digits(i + 1) > 0 {
        i += 1 + digits(i + 1);
    }
    if i < s.len() && s[i] == '.' && digits(i + 1) > 0 {
        i += 1 + digits(i + 1);
    }
    Some(i)
}

fn skip_space(s: &[char], mut i: usize) -> usize {
    while i < s.len() && is_js_space(s[i]) {
        i += 1;
    }
    i
}

/// 从 `i` 起匹配 `(数字)\s*([km])`，返回（数字的结束位置、单位、单位之后的位置）
fn match_amount(s: &[char], i: usize) -> Option<(usize, char, usize)> {
    let num_end = match_number(s, i)?;
    let j = skip_space(s, num_end);
    let unit = s.get(j)?.to_ascii_lowercase();
    matches!(unit, 'k' | 'm').then_some((num_end, unit, j + 1))
}

fn starts_with_ci(s: &[char], i: usize, word: &str) -> bool {
    let n = word.len();
    i + n <= s.len() && s[i..i + n].iter().zip(word.chars()).all(|(a, b)| a.to_ascii_lowercase() == b)
}

/// `parseFloat(值去掉 , _) * 单位`，取整；非正或非有限为 None
fn amount_value(s: &[char], start: usize, end: usize, unit: char) -> Option<f64> {
    let text: String = s[start..end].iter().filter(|c| **c != ',' && **c != '_').collect();
    let parsed: f64 = text.parse().ok()?;
    (parsed.is_finite() && parsed > 0.0).then(|| fmt::round(parsed * if unit == 'm' { 1e6 } else { 1000.0 }))
}

/// 第一个正则 `(?:\(|\[)\s*(数字)\s*([km])\s*(?:\)|\])`（不区分大小写）的第一个匹配
fn delimited_match(s: &[char]) -> Option<(usize, usize, char)> {
    (0..s.len()).find_map(|i| {
        if s[i] != '(' && s[i] != '[' {
            return None;
        }
        let start = skip_space(s, i + 1);
        let (end, unit, after) = match_amount(s, start)?;
        let close = skip_space(s, after);
        matches!(s.get(close), Some(')' | ']')).then_some((start, end, unit))
    })
}

/// 第二个正则 `\b(数字)\s*([km])(?:\s*(?:token\s*)?context)?\b`（不区分大小写）的第一个匹配
fn bare_match(s: &[char]) -> Option<(usize, usize, char)> {
    let boundary = |i: usize| -> bool {
        let before = i > 0 && is_word(s[i - 1]);
        let after = i < s.len() && is_word(s[i]);
        before != after
    };
    (0..s.len()).find_map(|i| {
        if !boundary(i) {
            return None;
        }
        let (end, unit, after) = match_amount(s, i)?;
        // 可选的 context 后缀：带上它满足 \b 就用它，否则回退到单位之后检查 \b
        let mut j = skip_space(s, after);
        if starts_with_ci(s, j, "token") {
            j = skip_space(s, j + 5);
        }
        if starts_with_ci(s, j, "context") && boundary(j + 7) {
            return Some((i, end, unit));
        }
        boundary(after).then_some((i, end, unit))
    })
}

/// `parseContextWindowSize`：从模型名推断窗口大小，如 `(1M)`、`[1.5m]`、`500K token context`
pub fn parse_context_window_size(identifier: &str) -> Option<f64> {
    let s: Vec<char> = identifier.chars().collect();
    if let Some((start, end, unit)) = delimited_match(&s)
        && let Some(v) = amount_value(&s, start, end, unit)
    {
        return Some(v);
    }
    let (start, end, unit) = bare_match(&s)?;
    amount_value(&s, start, end, unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_window_from_model_name() {
        let p = parse_context_window_size;
        assert_eq!(p("Opus 4.6 (1M context)"), Some(1e6));
        assert_eq!(p("claude-opus-4-6[1m]"), Some(1e6));
        assert_eq!(p("x [1.5m]"), Some(1.5e6));
        assert_eq!(p("x (1_000k)"), Some(1e6));
        assert_eq!(p("x (1,000 K]"), Some(1e6));
        assert_eq!(p("Sonnet 500K token context"), Some(500_000.0));
        assert_eq!(p("foo-128k"), Some(128_000.0));
        assert_eq!(p("claude-opus-4-6"), None);
        assert_eq!(p("x 1Mcontexts"), None);
        assert_eq!(p("x 1M contexts"), Some(1e6));
        assert_eq!(p("a1m"), None);
        // 第一个匹配的值不为正时不再继续找
        assert_eq!(p("x (0k) 300k"), None);
        assert_eq!(p("x (0k) [2m]"), None);
        assert_eq!(p("x [0k] y300k"), None);
        assert_eq!(p("x [0k] 300k"), None);
        assert_eq!(p("x (2m) 300k"), Some(2e6));
        assert_eq!(p("x 1.5.3m 2m"), Some(5.3e6));
        assert_eq!(p("x 1M tokencontext_"), Some(1e6));
        assert_eq!(p("x 2\u{212A}"), None);
    }

    #[test]
    fn identifier_rules() {
        let info = |id: Option<&str>, d: Option<&str>| ModelField::Info { id: id.map(Into::into), display_name: d.map(Into::into) };
        assert_eq!(model_identifier(Some(&info(Some(" a "), Some(" b ")))), Some("a b".into()));
        assert_eq!(model_identifier(Some(&info(Some("  "), Some("Opus (1M)")))), None);
        assert_eq!(model_identifier(Some(&info(None, Some("Opus")))), Some("Opus".into()));
        assert_eq!(model_identifier(Some(&info(Some("a"), Some("")))), Some("a".into()));
        assert_eq!(model_identifier(Some(&ModelField::Name("\u{feff}x ".into()))), Some("x".into()));
        assert_eq!(model_identifier(None), None);
    }

    #[test]
    fn config_priority() {
        assert_eq!(context_config(Some("x (1m)"), Some(300_000.0)).max_tokens, 300_000.0);
        assert_eq!(context_config(Some("x (1m)"), None), ContextConfig { max_tokens: 1e6, usable_tokens: 800_000.0 });
        assert_eq!(context_config(None, Some(1.0)).usable_tokens, 0.0);
    }
}
