// 与原版 JS 一致的基础语义：空白字符集与 trim，数字格式 toFixed、Number→String、Math.round、parseInt 与 formatTokens。

/// JS `\s` 与 `String.prototype.trim` 的空白字符集（与 `char::is_whitespace` 不同：含 U+FEFF，不含 U+0085）
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// JS `String.prototype.trim()`
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JS `Number.prototype.toString()`：整数不带小数点，其他取最短往返表示（不使用科学计数法）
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
    format!("{x}")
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
    }

    #[test]
    fn js_number_formatting() {
        assert_eq!(num(3.0), "3");
        assert_eq!(num(-0.0), "0");
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(0.1 + 0.2), "0.30000000000000004");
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
