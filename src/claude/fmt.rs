// 与原版 JS 一致的基础语义：空白与行终止符、trim、真值、String()、UTF-16 截取、Math.min/round、
// 数字格式 toFixed、Number→String、parseInt、formatTokens，以及正整数环境变量。

use serde_json::Value;

/// JS `\s` 与 `String.prototype.trim` 的空白字符集（与 `char::is_whitespace` 不同：含 U+FEFF，不含 U+0085）
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// JS 正则 `.` 不匹配的行终止符
pub fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// JS `String.prototype.trim()`
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS 真值判断。transcript 的 `entry::Scalar::truthy` 对概要值实现同样的规则
pub fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// 可缺失字符串的 JS 真值：缺失与空串为 None
pub fn truthy_str(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|v| !v.is_empty())
}

/// JS `String(value)`
pub fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => num(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        // Array.prototype.join：null 元素转为空串
        Value::Array(items) => {
            items.iter().map(|i| if i.is_null() { String::new() } else { js_to_string(i) }).collect::<Vec<_>>().join(",")
        }
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `s.substring(0, n)`：按 UTF-16 code unit 截取（n 向零取整，负数按 0）；切开的代理对输出为 U+FFFD
pub fn utf16_truncate(s: &str, n: f64) -> String {
    let limit = if n > 0.0 { n.trunc() } else { 0.0 };
    let mut units = 0.0;
    let mut out = String::new();
    for c in s.chars() {
        let len = c.len_utf16() as f64;
        if units + len > limit {
            if units < limit {
                out.push('\u{FFFD}');
            }
            break;
        }
        units += len;
        out.push(c);
    }
    out
}

/// JS `s[0]`（第一个 UTF-16 code unit；非 BMP 字符的高代理项输出为 U+FFFD）
pub fn first_unit(s: &str) -> String {
    match s.chars().next() {
        Some(c) if c.len_utf16() == 1 => c.to_string(),
        Some(_) => "\u{FFFD}".to_string(),
        None => String::new(),
    }
}

/// JS `Math.min(a, b)`：任一为 NaN 时结果为 NaN
pub fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// JS `Number.prototype.toString()`：最短往返表示，十进制指数小于 -6 或不小于 21 时用科学计数法（`1e+21`、`1e-7`）
pub fn num(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    // 最短往返的有效数字 digits 与十进制指数 n：x = 0.digits × 10^n
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').expect("LowerExp 含 e");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().expect("指数") + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(-n as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        let frac = if k == 1 { String::new() } else { format!(".{}", &digits[1..]) };
        format!("{}{frac}e{sign}{}", &digits[..1], e.abs())
    };
    if x < 0.0 { format!("-{body}") } else { body }
}

/// JS `x.toFixed(digits)`：恰好落在两个候选正中间时取绝对值较大者（Rust 的格式化取偶数）
pub fn to_fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() {
        return num(x);
    }
    let a = x.abs();
    let s = if is_exact_tie(a, digits) {
        // 平局点加半个单位后不再是平局，按普通舍入即可进位
        format!("{:.digits$}", a + 0.5 * 10f64.powi(-(digits as i32)))
    } else {
        format!("{a:.digits$}")
    };
    // JS 对 -0.0 与舍入为 0 的负数输出 "0.0" / "-0.0"：(-0.04).toFixed(1) === "-0.0"
    if x < 0.0 { format!("-{s}") } else { s }
}

/// `a` 的精确十进制展开是否恰好有 digits+1 位小数且末位为 5
fn is_exact_tie(a: f64, digits: usize) -> bool {
    if a == 0.0 {
        return false;
    }
    let bits = a.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i64;
    let mut mantissa = bits & ((1u64 << 52) - 1);
    let mut exp = if exp_bits == 0 {
        -1074
    } else {
        mantissa |= 1u64 << 52;
        exp_bits - 1075
    };
    exp += mantissa.trailing_zeros() as i64;
    // a = m × 2^exp（m 为奇数）的十进制展开恰有 -exp 位小数，末位必为 5
    exp < 0 && -exp == digits as i64 + 1
}

/// JS `Math.round`：x.5 向正无穷取整
pub fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// JS `parseInt(s, 10)`：跳过前导 JS 空白，可选符号，取最长的数字前缀；没有数字时为 None
pub fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim_start_matches(is_js_space);
    let (negative, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    // 超出 i64 的数字串按饱和处理（原版得到不精确的大数，同样远超任何有效配置值）
    let n = rest[..digits].parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { -n } else { n })
}

/// 环境变量按 parseInt 解析为正整数；未设置、无数字前缀或不为正时为 None
pub fn positive_int_env(name: &str) -> Option<i64> {
    let raw = std::env::var_os(name)?;
    parse_int(&raw.to_string_lossy()).filter(|n| *n > 0)
}

/// format-tokens.ts `formatTokens(count, decimals)`：1.2k、3.4M
pub fn format_tokens(count: f64, decimals: usize) -> String {
    if count >= 1e6 - 500.0 / 10f64.powi(decimals as i32) {
        return format!("{}M", to_fixed(count / 1e6, 1));
    }
    if count >= 1000.0 {
        return format!("{}k", to_fixed(count / 1000.0, decimals));
    }
    num(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_space() {
        assert_eq!(js_trim("\u{FEFF} a \u{3000}\r\n"), "a");
        assert_eq!(js_trim("\u{85}a"), "\u{85}a");
        assert_eq!(parse_int("\u{FEFF}12"), Some(12));
        assert_eq!(parse_int("\u{85}12"), None);
        assert!(is_js_line_terminator('\u{2028}') && !is_js_line_terminator('\u{85}'));
    }

    #[test]
    fn js_values() {
        assert_eq!(js_to_string(&serde_json::json!([1, null, [2, 3], {"a": 1}])), "1,,2,3,[object Object]");
        assert_eq!(js_to_string(&serde_json::json!(42.0)), "42");
        assert!(!js_truthy(&serde_json::json!(0)) && js_truthy(&serde_json::json!([])) && !js_truthy(&serde_json::json!("")));
        assert_eq!(utf16_truncate("中文字符测试", 2.0), "中文");
        assert_eq!(utf16_truncate("a😀b", 2.0), "a\u{FFFD}");
        assert_eq!(utf16_truncate("abc", -1.0), "");
        assert_eq!(utf16_truncate("abcdef", 2.9), "ab");
        assert_eq!((first_unit("😀"), first_unit("ab"), first_unit("")), ("\u{FFFD}".into(), "a".into(), String::new()));
        assert!(js_min(1.0, f64::NAN).is_nan());
        assert_eq!(js_min(100.0, 42.0), 42.0);
    }

    #[test]
    fn js_number_formatting() {
        assert_eq!(num(3.0), "3");
        assert_eq!(num(-0.0), "0");
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(0.1 + 0.2), "0.30000000000000004");
        for (x, s) in [
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (1e20, "100000000000000000000"),
            (5e-324, "5e-324"),
            (-1.25e-5, "-0.0000125"),
            (1.5e300, "1.5e+300"),
            (123.456, "123.456"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(num(x), s);
        }
        assert_eq!(to_fixed(0.125, 2), "0.13");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(12.5, 0), "13");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(0.35, 1), "0.3");
        assert_eq!(to_fixed(-1.25, 1), "-1.3");
        assert_eq!(to_fixed(99.95, 1), "100.0");
        assert_eq!(to_fixed(42.0, 1), "42.0");
        assert_eq!(round(2.5), 3.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(parse_int(" 90abc"), Some(90));
        assert_eq!(parse_int("-3"), Some(-3));
        assert_eq!(parse_int("abc"), None);
    }

    #[test]
    fn tokens() {
        assert_eq!(format_tokens(999.0, 1), "999");
        assert_eq!(format_tokens(1234.0, 1), "1.2k");
        assert_eq!(format_tokens(999_950.0, 1), "1.0M");
        assert_eq!(format_tokens(999_949.0, 1), "999.9k");
        assert_eq!(format_tokens(50_000.0, 0), "50k");
        assert_eq!(format_tokens(2_500_000.0, 1), "2.5M");
    }
}
