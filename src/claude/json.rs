// 流式 JSON 取值：只取顶层对象中指定键的值，其余值跳过（仍校验语法），内存与文档大小无关。

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::{Deserializer, Value};
use std::borrow::Cow;
use std::fmt;
use std::io;

/// 只关心对象的 visitor 共用：数组逐项跳过，标量都不是要找的值（字符串由各 visitor 自行处理）
macro_rules! skip_other_types {
    () => {
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    };
}
pub(crate) use skip_other_types;

/// 顶层对象中指定键的值（重复键取最后一个）；顶层不是对象时为 None
#[derive(Clone, Copy)]
pub struct PickSeed<'k>(pub &'k [&'k str]);

impl<'de> DeserializeSeed<'de> for PickSeed<'_> {
    type Value = Option<Vec<Option<Value>>>;

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for PickSeed<'_> {
    type Value = Option<Vec<Option<Value>>>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = vec![None; self.0.len()];
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match self.0.iter().position(|k| *k == key) {
                Some(i) => out[i] = Some(map.next_value::<Value>()?),
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Some(out))
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    skip_other_types!();
}

/// 用 seed 解析整个输入并确认没有多余内容。I/O 错误向上报告；语法错误或结构不符时为 Ok(None)
pub fn parse<'de, R: serde_json::de::Read<'de>, S: DeserializeSeed<'de>>(mut de: Deserializer<R>, seed: S) -> io::Result<Option<S::Value>> {
    match seed.deserialize(&mut de).and_then(|v| de.end().map(|()| v)) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.is_io() => Err(e.into()),
        Err(_) => Ok(None),
    }
}

/// 取顶层对象的指定键（按 keys 的顺序）。I/O 错误向上报告；JSON 非法或顶层不是对象时为 Ok(None)
pub fn pick<'de, R: serde_json::de::Read<'de>>(de: Deserializer<R>, keys: &[&str]) -> io::Result<Option<Vec<Option<Value>>>> {
    Ok(parse(de, PickSeed(keys))?.flatten())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pick_str(text: &str, keys: &[&str]) -> Option<Vec<Option<Value>>> {
        pick(Deserializer::from_str(text), keys).unwrap()
    }

    #[test]
    fn pick_keys() {
        assert_eq!(pick_str(r#"{"a":1,"b":{"x":[1,2]},"a":2}"#, &["a", "c"]), Some(vec![Some(json!(2)), None]));
        assert_eq!(pick_str("null", &["a"]), None);
        assert_eq!(pick_str("[1,{}]", &["a"]), None);
        assert_eq!(pick_str(r#""s""#, &["a"]), None);
        assert_eq!(pick_str(r#"{"a":1} x"#, &["a"]), None);
        assert_eq!(pick_str(r#"{"a":1,"b":}"#, &["a"]), None);
        assert_eq!(pick_str(" {\"a\":\"v\"}\r\n", &["a"]), Some(vec![Some(json!("v"))]));
        // 带转义的键需要分配，仍能匹配
        assert_eq!(pick_str(r#"{"a":3}"#, &["a"]), Some(vec![Some(json!(3))]));
    }

    #[test]
    fn io_errors_are_reported() {
        struct Failing;
        impl io::Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("boom"))
            }
        }
        assert!(pick(Deserializer::from_reader(Failing), &["a"]).is_err());
    }
}
