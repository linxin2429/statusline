// Python 的值语义：真值判断、int 与 float 运算、str() 与 repr(float)。状态栏文字按 Python 版的写法生成。
use serde_json::Value;

// Python 真值判断。
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// Python 的 int 与 float（bool 也是 int）。
#[derive(Clone, Copy)]
pub(super) enum Number {
    Int(i128),
    Float(f64),
}

impl Number {
    pub(super) fn of(value: &Value) -> Option<Number> {
        match value {
            Value::Bool(b) => Some(Number::Int(*b as i128)),
            Value::Number(n) => Some(match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => Number::Int(i.into()),
                (_, Some(u)) => Number::Int(u.into()),
                _ => Number::Float(n.as_f64().expect("JSON 数字")),
            }),
            _ => None,
        }
    }

    pub(super) fn float(self) -> f64 {
        match self {
            Number::Int(i) => i as f64,
            Number::Float(f) => f,
        }
    }

    pub(super) fn combine(self, other: Number, int: fn(i128, i128) -> i128, float: fn(f64, f64) -> f64) -> Number {
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => Number::Int(int(a, b)),
            _ => Number::Float(float(self.float(), other.float())),
        }
    }
}

// Python repr(float)：最短往返表示，指数小于 -4 或不小于 16 时用科学计数法。
pub(super) fn float_repr(x: f64) -> String {
    let sci = format!("{x:e}");
    let (mantissa, exponent) = sci.split_once('e').expect("{:e} 含指数");
    let exponent: i32 = exponent.parse().expect("指数");
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        let body = if point <= 0 {
            format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
        } else if point as usize >= digits.len() {
            format!("{digits}{}.0", "0".repeat(point as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        };
        format!("{sign}{body}")
    } else {
        let tail = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        let mark = if exponent < 0 { '-' } else { '+' };
        format!("{sign}{}{tail}e{mark}{:02}", &digits[..1], exponent.unsigned_abs())
    }
}

// Python str() 对 JSON 值：字符串取原文，数字按 int 或 float 的 repr。
pub(super) fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(_) => match Number::of(value) {
            Some(Number::Int(i)) => i.to_string(),
            Some(Number::Float(f)) => float_repr(f),
            None => unreachable!(),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn float_repr_and_display() {
        for (value, text) in [
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e16, "1e+16"),
            (123456.75, "123456.75"),
            (-2.5e-7, "-2.5e-07"),
            (1e15, "1000000000000000.0"),
            (0.5, "0.5"),
            (5e300, "5e+300"),
        ] {
            assert_eq!(float_repr(value), text);
        }
        assert_eq!(display(&json!(7)), "7");
        assert_eq!(display(&json!("x")), "x");
    }
}
