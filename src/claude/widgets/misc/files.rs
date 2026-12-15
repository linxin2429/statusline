// misc 组读取的 Claude 文件：`.claude.json` 中的账户邮箱、分层 settings 中的 sandbox/voice 开关、
// sessions 目录中的远程控制状态。读取失败按原版降级为“不显示”；本程序自己的缓存读写失败只写日志。

use crate::claude::{cache, json, paths};
use serde::{Deserialize, Serialize};
use serde_json::{Deserializer, Value};
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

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

/// `.claude.json` 的 `oauthAccount.emailAddress`（非空字符串）。文件可能有数 MB，流式解析并按文件状态缓存结果，
/// 缓存放在 `<cache_root>/claude-account-email.json`。读取出错时不显示，也不缓存
pub fn account_email(claude_json: &Path, cache_root: &Path) -> Option<String> {
    let meta = fs::metadata(claude_json).ok()?;
    if meta.is_dir() {
        return None;
    }
    let stamp = FileStamp {
        path: claude_json.to_string_lossy().into_owned(),
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
    };
    let cache_path = cache_root.join("claude-account-email.json");
    if let Some(cached) = cache::load::<EmailCache>(&cache_path)
        && cached.stamp == stamp
    {
        return cached.email;
    }
    let file = fs::File::open(claude_json).ok()?;
    let picked = json::pick(Deserializer::from_reader(BufReader::with_capacity(64 * 1024, file)), &["oauthAccount"]).ok()?;
    let email = match picked.and_then(|mut v| v.remove(0)) {
        Some(Value::Object(account)) => match account.get("emailAddress") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        },
        _ => None,
    };
    let entry = EmailCache { stamp, email };
    cache::store(&cache_path, &entry);
    entry.email
}

// ---------- 分层 settings：sandbox、voice ----------

/// 按优先级读取分层 Claude settings 中各 `<key>.enabled`（一次读取所有文件）：每个键由第一个布尔值决定；
/// 都没有布尔值时，只要有文件存在（含读取或解析失败）即为 false；全部不存在时为 None
pub fn layered_enabled<const N: usize>(cwd: &Path, keys: &[&str; N]) -> [Option<bool>; N] {
    let mut found = [None; N];
    let mut any_existed = false;
    for candidate in paths::layered_settings_candidates(cwd) {
        if found.iter().all(Option::is_some) {
            break;
        }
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
        let Ok(Some(sections)) = json::pick(Deserializer::from_str(&text), keys) else {
            continue;
        };
        for (slot, section) in found.iter_mut().zip(sections) {
            if slot.is_none()
                && let Some(Value::Object(section)) = section
                && let Some(Value::Bool(enabled)) = section.get("enabled")
            {
                *slot = Some(*enabled);
            }
        }
    }
    found.map(|f| f.or(any_existed.then_some(false)))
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
        let text = String::from_utf8_lossy(&bytes);
        let Ok(Some(fields)) = json::pick(Deserializer::from_str(&text), &["sessionId", "bridgeSessionId"]) else {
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
    use crate::testing::TempDir;

    #[test]
    fn email_with_unwritable_cache() {
        let dir = TempDir::new("email");
        let claude_json = dir.write(".claude.json", r#"{"oauthAccount":{"emailAddress":"a@b.c"}}"#);
        // 缓存目录是普通文件：读写缓存失败，照常返回结果
        let blocked = dir.write("cache", "");
        assert_eq!(account_email(&claude_json, &blocked).as_deref(), Some("a@b.c"));
        let root = dir.join("ok");
        assert_eq!(account_email(&claude_json, &root).as_deref(), Some("a@b.c"));
        assert!(root.join("claude-account-email.json").exists());
        assert_eq!(account_email(&claude_json, &root).as_deref(), Some("a@b.c"));
    }

    #[test]
    fn email_read_error_is_not_cached() {
        let dir = TempDir::new("email-io");
        let root = dir.join("c");
        let cache_file = root.join("claude-account-email.json");
        // 内容无效是确定的结果，会被缓存
        let bad = dir.write("bad.json", "{");
        assert_eq!(account_email(&bad, &root), None);
        assert!(cache_file.exists());
        fs::remove_file(&cache_file).unwrap();
        // 能打开但读取出错（地址 0 未映射，读取报 EIO）：不显示，也不写缓存
        assert_eq!(account_email(Path::new("/proc/self/mem"), &root), None);
        assert!(!cache_file.exists());
    }
}
