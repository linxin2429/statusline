// 技能调用记录：`--hook` 模式写入，skills widget 读取。
// 文件位置与格式沿用 ccstatusline（$HOME/.cache/ccstatusline/skills/skills-<session>.jsonl），两者的 hook 可以混用。

use super::{paths, time};
use crate::sys;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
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

fn read_metrics(path: &Path) -> io::Result<SkillsMetrics> {
    let mut skills: Vec<String> = Vec::new();
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(line)
            && let (Some(Value::String(skill)), Some(Value::String(_))) = (o.get("skill"), o.get("session_id"))
        {
            skills.push(skill.clone());
        }
    }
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
        Some(c) if c.is_whitespace() => Some(&rest[..end]),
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
    if input.trim().is_empty() {
        return Ok(());
    }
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
        fs::create_dir_all(dir)?;
    }
    let entry = json!({
        "timestamp": time::to_iso(sys::now_ms()),
        "session_id": session_id,
        "skill": skill,
        "source": event.cloned().unwrap_or(Value::Null),
    });
    let mut line = entry.to_string();
    line.push('\n');
    fs::OpenOptions::new().append(true).create(true).open(&path)?.write_all(line.as_bytes())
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
