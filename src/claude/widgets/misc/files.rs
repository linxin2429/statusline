// misc 组读取的 Claude 文件：`.claude.json` 中的账户邮箱、分层 settings 中的 sandbox/voice 开关、
// sessions 目录中的远程控制状态。读取失败按原版降级为“不显示”；本程序自己的缓存读写错误照常报告。

use crate::claude::{cache, paths};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// 只取 JSON 顶层对象中指定键的值（重复键取最后一个），其余值跳过但仍校验语法
struct PickSeed<'k>(&'k [&'k str]);

impl<'de> DeserializeSeed<'de> for PickSeed<'_> {
    /// None：顶层不是对象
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
        while let Some(key) = map.next_key::<String>()? {
            match self.0.iter().position(|k| *k == key) {
                Some(i) => out[i] = Some(map.next_value::<Value>()?),
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Some(out))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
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

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// 从文本中取顶层对象的指定键；JSON 非法或顶层不是对象时为 None
pub fn pick(text: &str, keys: &[&str]) -> Option<Vec<Option<Value>>> {
    let mut de = serde_json::Deserializer::from_str(text);
    let picked = PickSeed(keys).deserialize(&mut de).ok()?;
    de.end().ok()?;
    picked
}

fn pick_reader(reader: impl io::Read, keys: &[&str]) -> Option<Vec<Option<Value>>> {
    let mut de = serde_json::Deserializer::from_reader(reader);
    let picked = PickSeed(keys).deserialize(&mut de).ok()?;
    de.end().ok()?;
    picked
}

// ---------- claude-account-email ----------

/// 上次解析 `.claude.json` 的结果；文件身份、大小与修改时间都不变时直接使用
#[derive(Serialize, Deserialize)]
struct EmailCache {
    stamp: FileStamp,
    email: Option<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct FileStamp {
    path: String,
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
}

/// `.claude.json` 的 `oauthAccount.emailAddress`（非空字符串）。文件可能有数 MB，流式解析并按文件状态缓存结果
pub fn account_email() -> io::Result<Option<String>> {
    let path = paths::claude_json_path();
    let Ok(meta) = fs::metadata(&path) else {
        return Ok(None);
    };
    if meta.is_dir() {
        return Ok(None);
    }
    let stamp = FileStamp {
        path: path.to_string_lossy().into_owned(),
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
    };
    let cache_path = cache::path("claude-account-email.json");
    if let Some(cached) = cache::read_json::<EmailCache>(&cache_path)?
        && cached.stamp == stamp
    {
        return Ok(cached.email);
    }
    let Ok(file) = fs::File::open(&path) else {
        return Ok(None);
    };
    let picked = pick_reader(BufReader::with_capacity(64 * 1024, file), &["oauthAccount"]);
    let email = match picked.and_then(|mut v| v.remove(0)) {
        Some(Value::Object(account)) => match account.get("emailAddress") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        },
        _ => None,
    };
    let entry = EmailCache { stamp, email };
    cache::write_json(&cache_path, &entry)?;
    Ok(entry.email)
}

// ---------- 分层 settings：sandbox、voice ----------

/// 按优先级读取分层 Claude settings 中 `<key>.enabled`：第一个布尔值决定结果；
/// 都没有布尔值时，只要有文件存在（含读取或解析失败）即为 false；全部不存在时为 None
pub fn layered_enabled(cwd: &Path, key: &str) -> Option<bool> {
    let mut any_existed = false;
    for candidate in paths::layered_settings_candidates(cwd) {
        let bytes = match fs::read(&candidate) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                any_existed = true;
                continue;
            }
        };
        any_existed = true;
        let text = String::from_utf8_lossy(&bytes);
        if let Some(Some(Value::Object(section))) = pick(&text, &[key]).and_then(|mut v| v.pop())
            && let Some(Value::Bool(enabled)) = section.get("enabled")
        {
            return Some(*enabled);
        }
    }
    any_existed.then_some(false)
}

// ---------- remote-control-status ----------

/// `<配置目录>/sessions/*.json` 中 `sessionId` 等于当前会话的第一个文件（按文件名字节序）：
/// `bridgeSessionId` 为非空字符串时启用。目录不可读或没有匹配时为 None
pub fn remote_control_enabled(session_id: &str) -> Option<bool> {
    let dir = paths::claude_config_dir().join("sessions");
    let mut names: Vec<_> = fs::read_dir(&dir).ok()?.filter_map(|e| e.ok().map(|e| e.file_name())).collect();
    names.sort_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
    for name in names {
        if !name.as_encoded_bytes().ends_with(b".json") {
            continue;
        }
        let Ok(bytes) = fs::read(dir.join(&name)) else {
            continue;
        };
        let Some(fields) = pick(&String::from_utf8_lossy(&bytes), &["sessionId", "bridgeSessionId"]) else {
            continue;
        };
        let (sid, bridge) = (&fields[0], &fields[1]);
        let schema_ok = matches!(sid, None | Some(Value::String(_))) && matches!(bridge, None | Some(Value::String(_) | Value::Null));
        if !schema_ok || sid.as_ref().and_then(Value::as_str) != Some(session_id) {
            continue;
        }
        return Some(matches!(bridge, Some(Value::String(s)) if !s.is_empty()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pick_keys() {
        assert_eq!(pick(r#"{"a":1,"b":{"x":[1,2]},"a":2}"#, &["a", "c"]), Some(vec![Some(json!(2)), None]));
        assert_eq!(pick("null", &["a"]), None);
        assert_eq!(pick("[1,{}]", &["a"]), None);
        assert_eq!(pick(r#"{"a":1} x"#, &["a"]), None);
        assert_eq!(pick(r#"{"a":1,"b":}"#, &["a"]), None);
        assert_eq!(pick(" {\"a\":\"v\"}\r\n", &["a"]), Some(vec![Some(json!("v"))]));
    }
}
