// 超额金额的货币格式：等价于 `amount.toLocaleString("en-US", { style: "currency", currency, 两位小数 })`。

/// en-US 下有专用符号的货币（其余合法代码显示为“代码 + U+00A0”）
const SYMBOLS: [(&str, &str); 23] = [
    ("USD", "$"),
    ("EUR", "€"),
    ("GBP", "£"),
    ("JPY", "¥"),
    ("INR", "₹"),
    ("KRW", "₩"),
    ("ILS", "₪"),
    ("PHP", "₱"),
    ("VND", "₫"),
    ("AUD", "A$"),
    ("BRL", "R$"),
    ("CAD", "CA$"),
    ("CNY", "CN¥"),
    ("HKD", "HK$"),
    ("MXN", "MX$"),
    ("NZD", "NZ$"),
    ("TWD", "NT$"),
    ("XCD", "EC$"),
    ("XXX", "¤"),
    ("XAF", "FCFA\u{a0}"),
    ("XOF", "F\u{202f}CFA\u{a0}"),
    ("XPF", "CFPF\u{a0}"),
    ("XCG", "Cg.\u{a0}"),
];

/// `formatUsageCurrency`：货币代码不是 3 个 ASCII 字母时按 USD；固定两位小数、千分位、负号在最前
pub fn format_usage_currency(amount: f64, currency: Option<&str>) -> String {
    let code = currency
        .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()))
        .map_or_else(|| "USD".to_string(), str::to_ascii_uppercase);
    let prefix = SYMBOLS.iter().find(|(c, _)| *c == code).map_or_else(|| format!("{code}\u{a0}"), |(_, s)| s.to_string());
    let sign = if amount.is_sign_negative() { "-" } else { "" };
    format!("{sign}{prefix}{}", grouped_fixed2(amount.abs()))
}

/// 非负数保留两位小数：在最短往返十进制表示上按“中点远离零”取整（ICU 的 halfExpand），整数部分加千分位
fn grouped_fixed2(a: f64) -> String {
    // Rust 的 Display 给出最短往返表示，且不使用科学计数法
    let repr = format!("{a}");
    let (int_part, frac_part) = repr.split_once('.').unwrap_or((&repr, ""));
    let mut digits: Vec<u8> = int_part.bytes().chain(frac_part.bytes().chain(std::iter::repeat(b'0')).take(2)).collect();
    if frac_part.as_bytes().get(2).is_some_and(|&d| d >= b'5') {
        // 进位：从最低位向上加一
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let (int_digits, frac_digits) = digits.split_at(digits.len() - 2);
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (i, &d) in int_digits.iter().enumerate() {
        if i > 0 && (int_digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(d as char);
    }
    out.push('.');
    out.extend(frac_digits.iter().map(|&d| d as char));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_expand_rounding_and_grouping() {
        let usd = |a| format_usage_currency(a, None);
        assert_eq!(usd(1.005), "$1.01");
        assert_eq!(usd(0.005), "$0.01");
        assert_eq!(usd(37.655), "$37.66");
        assert_eq!(usd(9.995), "$10.00");
        assert_eq!(usd(999.995), "$1,000.00");
        assert_eq!(usd(123456789.125), "$123,456,789.13");
        assert_eq!(usd(1e21), "$1,000,000,000,000,000,000,000.00");
        assert_eq!(usd(1e-7), "$0.00");
        assert_eq!(usd(-0.001), "-$0.00");
        assert_eq!(usd(-1.5), "-$1.50");
        assert_eq!(usd(0.0), "$0.00");
    }

    #[test]
    fn currency_codes() {
        assert_eq!(format_usage_currency(1.5, Some("eur")), "€1.50");
        assert_eq!(format_usage_currency(1234567.891, Some("JPY")), "¥1,234,567.89");
        assert_eq!(format_usage_currency(1.5, Some("XYZ")), "XYZ\u{a0}1.50");
        assert_eq!(format_usage_currency(1500.0, Some("XOF")), "F\u{202f}CFA\u{a0}1,500.00");
        assert_eq!(format_usage_currency(1.5, Some("dollars")), "$1.50");
        assert_eq!(format_usage_currency(1.5, Some("")), "$1.50");
        assert_eq!(format_usage_currency(1.5, Some("U S")), "$1.50");
    }
}
