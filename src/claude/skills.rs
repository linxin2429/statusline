// 技能调用记录：`--hook` 模式写入，skills widget 读取。
// 文件位置与格式沿用 ccstatusline（$HOME/.cache/ccstatusline/skills/skills-<session>.jsonl），两者的 hook 可以混用。

use super::{fmt, paths, time};
use crate::sys;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// 一个会话的技能使用统计
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkillsMetrics {
    pub total_invocations: usize,
    /// 去重后的技能名，最近使用的在前（空名跳过）
    pub unique_skills: Vec<String>,
    pub last_skill: Option<String>,
}

/// 会话的技能记录文件。session_id 含 `/` 或 NUL 时为 None：文件名不能离开 skills 目录
pub fn skills_file_path(session_id: &str) -> Option<PathBuf> {
    if session_id.contains(['/', '\0']) {
        return None;
    }
    Some(paths::absolute(&paths::home_dir().join(".cache/ccstatusline/skills").join(format!("skills-{session_id}.jsonl"))))
}

/// 逐行读取技能记录，无法解析的行跳过。文件不存在或读取失败时与原版一样为空统计（失败写日志）
pub fn get_skills_metrics(session_id: &str) -> SkillsMetrics {
    skills_file_path(session_id).map(|path| metrics_at(&path)).unwrap_or_default()
}

fn metrics_at(path: &Path) -> SkillsMetrics {
    read_metrics(path).unwrap_or_else(|e| {
        if e.kind() != io::ErrorKind::NotFound {
            eprintln!("statusline: 读取技能记录 {} 失败: {e}", path.display());
        }
        SkillsMetrics::default()
    })
}

fn is_json_space(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
}

/// skill 与 session_id 都是字符串的记录，返回 skill
fn parse_record(line: &str) -> Option<String> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(o)) => match (o.get("skill"), o.get("session_id")) {
            (Some(Value::String(skill)), Some(Value::String(_))) => Some(skill.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn read_metrics(path: &Path) -> io::Result<SkillsMetrics> {
    // 原版把整个文件 JS trim 后按 \n 切分、逐行 JSON.parse：只有第一个非空行开头和最后一个非空行结尾的
    // JS 空白被去掉，其余行首尾只允许 JSON 空白
    let mut skills: Vec<String> = Vec::new();
    // 结尾带非 JSON 空白的记录，只有它所在的行是最后一个非空行时才有效
    let mut valid_if_last: Option<String> = None;
    let mut first = true;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let body = fmt::js_trim(line);
        if body.is_empty() {
            continue;
        }
        valid_if_last = None;
        let lead = &line[..line.len() - line.trim_start_matches(fmt::is_js_space).len()];
        let trail = &line[line.trim_end_matches(fmt::is_js_space).len()..];
        if !std::mem::take(&mut first) && !is_json_space(lead) {
            continue;
        }
        let Some(skill) = parse_record(body) else { continue };
        if is_json_space(trail) {
            skills.push(skill);
        } else {
            valid_if_last = Some(skill);
        }
    }
    skills.extend(valid_if_last);
    let mut unique: Vec<String> = Vec::new();
    for skill in skills.iter().rev() {
        if !skill.is_empty() && !unique.contains(skill) {
            unique.push(skill.clone());
        }
    }
    Ok(SkillsMetrics { total_invocations: skills.len(), unique_skills: unique, last_skill: skills.last().cloned() })
}

/// 提示词开头的斜杠命令名：`/name`，后接空白或结束
fn slash_command(prompt: &str) -> Option<&str> {
    let rest = prompt.strip_prefix('/')?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-'))).unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    match rest[end..].chars().next() {
        None => Some(&rest[..end]),
        Some(c) if fmt::is_js_space(c) => Some(&rest[..end]),
        Some(_) => None,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `--hook` 模式：从 hook 输入中识别技能调用（PreToolUse 的 Skill 工具、UserPromptSubmit 的斜杠命令）并追加一条记录。
/// 输入不是可识别的 hook 事件时什么都不做；写文件失败时返回错误。
pub fn handle_hook_input(input: &str) -> io::Result<()> {
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(input) else {
        return Ok(());
    };
    let Some(session_id) = obj.get("session_id").filter(|v| truthy(v)) else {
        return Ok(());
    };
    let event = obj.get("hook_event_name");
    let event_is = |name: &str| event.and_then(Value::as_str) == Some(name);
    let skill = if event_is("PreToolUse") && obj.get("tool_name").and_then(Value::as_str) == Some("Skill") {
        obj.get("tool_input").and_then(|t| t.get("skill")).cloned().unwrap_or(Value::Null)
    } else if event_is("UserPromptSubmit") {
        obj.get("prompt").and_then(Value::as_str).and_then(slash_command).map_or(Value::Null, |s| Value::String(s.to_string()))
    } else {
        Value::Null
    };
    if !truthy(&skill) {
        return Ok(());
    }
    let session_key = match session_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let Some(path) = skills_file_path(&session_key) else {
        eprintln!("statusline: session_id 含路径分隔符，不记录技能调用");
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let directory = fs::File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
        if directory.metadata()?.permissions().mode() & 0o077 != 0 {
            directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    let entry = json!({
        "timestamp": time::to_iso(sys::now_ms()),
        "session_id": session_id,
        "skill": skill,
        "source": event.cloned().unwrap_or(Value::Null),
    });
    let mut line = entry.to_string();
    line.push('\n');
    let mut file = fs::OpenOptions::new().append(true).create(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path)?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands() {
        assert_eq!(slash_command("/review:deep now"), Some("review:deep"));
        assert_eq!(slash_command("/x"), Some("x"));
        assert_eq!(slash_command("/a.b"), None);
        assert_eq!(slash_command(" /x"), None);
        assert_eq!(slash_command("/"), None);
        assert_eq!(slash_command("/x\u{3000}y"), Some("x"));
        assert_eq!(slash_command("/x\u{FEFF}y"), Some("x"));
        assert_eq!(slash_command("/x\u{85}y"), None);
    }

    #[test]
    fn record_lines_follow_js_trim_and_json_parse() {
        let rec = |s: &str| format!(r#"{{"skill":"{s}","session_id":"s"}}"#);
        let file = std::env::temp_dir().join(format!("statusline-skills-{}-js.jsonl", std::process::id()));
        let read = |content: &str| {
            fs::write(&file, content).unwrap();
            let m = metrics_at(&file);
            fs::remove_file(&file).unwrap();
            m
        };
        // 第一行开头的 BOM 与最后一行结尾的 NBSP 被整体 trim 去掉；中间行开头的 NBSP、结尾的 U+0085 使 JSON.parse 失败
        let m = read(&format!("\u{FEFF}{}\n\u{a0}{}\n{}\u{85}\n {}\r\n{}\u{a0}\n \n", rec("a"), rec("b"), rec("c"), rec("d"), rec("e")));
        assert_eq!((m.total_invocations, m.unique_skills), (3, vec!["e".to_string(), "d".to_string(), "a".to_string()]));
        // 结尾带 NBSP 的行不是最后一行时无效
        let m = read(&format!("{}\u{a0}\n{}\n", rec("a"), rec("b")));
        assert_eq!((m.total_invocations, m.last_skill), (1, Some("b".to_string())));
    }

    #[test]
    fn session_id_stays_in_skills_dir() {
        assert!(skills_file_path("/../../x").is_none());
        assert!(skills_file_path("a\0b").is_none());
        assert_eq!(skills_file_path("..").unwrap().file_name().unwrap(), "skills-...jsonl");
        assert_eq!(get_skills_metrics("../x"), SkillsMetrics::default());
        let hook = r#"{"session_id":"/../../../../../../tmp/escaped","hook_event_name":"UserPromptSubmit","prompt":"/review"}"#;
        handle_hook_input(hook).unwrap();
        assert!(!Path::new("/tmp/escaped.jsonl").exists());
    }

    #[test]
    fn unreadable_record_is_empty() {
        // 记录路径是目录：读取失败，按原版返回空统计
        let dir = std::env::temp_dir().join(format!("statusline-skills-{}.jsonl", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let metrics = metrics_at(&dir);
        fs::remove_dir(&dir).unwrap();
        assert_eq!(metrics, SkillsMetrics::default());
        let file = std::env::temp_dir().join(format!("statusline-skills-{}-ok.jsonl", std::process::id()));
        fs::write(&file, "{\"skill\":\"a\",\"session_id\":\"s\"}\nbad\n").unwrap();
        let metrics = metrics_at(&file);
        fs::remove_file(&file).unwrap();
        assert_eq!(metrics.total_invocations, 1);
    }
}
