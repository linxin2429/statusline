// misc 组：session-name、claude-session-id、claude-account-email、skills、vim-mode、sandbox-status、
// remote-control-status、voice-status、free-memory、current-working-dir、link、custom-command、run-state。
// 功能参考 docs/ccstatusline/07。读取外部文件失败时按原版降级为不显示。
// Codex 模式：session-name、sandbox-status、run-state 取 `ctx.codex()`；依赖 Claude 文件的 widget 不读取、不显示。

mod command;
mod files;
mod session_name;
mod url;

use crate::claude::context::{RenderContext, RenderError, lazy};
use crate::claude::fmt::{self, first_unit, js_trim};
use crate::claude::hyperlink;
use crate::claude::paths;
use crate::claude::settings::Item;
use crate::claude::skills::{self, SkillsMetrics};
use crate::claude::widgets::common;
use std::cell::OnceCell;
use std::path::Path;

kinds! {
    pub enum Kind {
        CurrentWorkingDir = "current-working-dir", "blue";
        CustomCommand = "custom-command", "white";
        Link = "link", "cyan";
        ClaudeSessionId = "claude-session-id", "cyan";
        ClaudeAccountEmail = "claude-account-email", "blue";
        SandboxStatus = "sandbox-status", "green";
        SessionName = "session-name", "cyan";
        FreeMemory = "free-memory", "cyan";
        Skills = "skills", "magenta";
        VimMode = "vim-mode", "green";
        VoiceStatus = "voice-status", "magenta";
        RemoteControlStatus = "remote-control-status", "blue";
        RunState = "run-state", "brightCyan";
    }
}

/// 分层 settings 中一次读出的开关：sandbox、voice
const SETTINGS_KEYS: [&str; 2] = ["sandbox", "voice"];

/// 本组在一次渲染内的缓存：同类 widget 出现多次时只读一次文件
#[derive(Default)]
pub struct State {
    session_title: OnceCell<Option<String>>,
    account_email: OnceCell<Option<String>>,
    /// 按 SETTINGS_KEYS 的顺序
    settings_flags: OnceCell<[Option<bool>; 2]>,
    remote_control: OnceCell<Option<bool>>,
    /// [`skills_metrics`]；None 表示 stdin 没有 session_id
    skills: OnceCell<Option<SkillsMetrics>>,
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    use Kind::*;
    let st = &ctx.widgets.misc;
    let codex = ctx.codex();
    Ok(match kind {
        // 数据来自 Claude 的 .claude.json、hook 记录、分层 settings 与 sessions 目录
        ClaudeAccountEmail | Skills | VoiceStatus | RemoteControlStatus if codex.is_some() => None,
        RunState => codex.map(|c| c.run_state.as_str()).filter(|s| !s.is_empty()).map(|s| common::raw_or_labeled(item, "状态: ", s)),
        SessionName => match codex {
            Some(c) => c.thread_name.as_deref().filter(|n| !n.is_empty()).map(|n| common::raw_or_labeled(item, "会话: ", n)),
            None => session_name(item, ctx)?,
        },
        SandboxStatus if codex.is_some() => {
            codex.and_then(|c| c.permissions.as_deref()).filter(|p| !p.is_empty()).map(|p| permissions_text(p, item))
        }
        ClaudeSessionId => ctx.data.session_id().map(|id| common::raw_or_labeled(item, "会话 ID: ", id)),
        ClaudeAccountEmail => {
            let email = st.account_email.get_or_init(|| files::account_email(&paths::claude_json_path(), &ctx.cache_dir));
            email.as_deref().map(|e| common::raw_or_labeled(item, "账户: ", e))
        }
        Skills => Some(skills_text(item, skills_metrics(ctx))),
        VimMode => vim_mode(item, ctx),
        SandboxStatus => settings_flag(ctx, 0).map(|e| sandbox_text(e, item)),
        VoiceStatus => settings_flag(ctx, 1).map(|e| voice_text(e, item)),
        RemoteControlStatus => {
            let enabled = *st.remote_control.get_or_init(|| ctx.data.session_id().and_then(files::remote_control_enabled));
            enabled.map(|e| remote_text(e, item))
        }
        FreeMemory => {
            let (used, total) = memory_usage()?;
            Some(common::raw_or_labeled(item, "内存: ", &format!("{}/{}", format_bytes(used), format_bytes(total))))
        }
        CurrentWorkingDir => current_working_dir(item, ctx),
        Link => Some(link(item)),
        // Codex 插件从安装目录启动，自定义命令仍需在会话的工作目录执行。
        CustomCommand => Some(command::render(item, ctx.data, codex.and(ctx.data.cwd.as_deref()))),
    })
}

/// 本会话的技能使用统计（`--hook` 写入的记录）；stdin 没有 session_id 时为 None
fn skills_metrics<'c>(ctx: &'c RenderContext) -> Option<&'c SkillsMetrics> {
    ctx.widgets.misc.skills.get_or_init(|| ctx.data.session_id().map(skills::get_skills_metrics)).as_ref()
}

// ---------- session-name ----------

fn session_name(item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    let Some(path) = ctx.data.transcript_path() else {
        return Ok(None);
    };
    let title = lazy(&ctx.widgets.misc.session_title, || {
        session_name::latest_title(Path::new(path), &ctx.cache_dir).map_err(|e| RenderError::new(e.to_string()))
    })?;
    Ok(title.as_deref().map(|t| common::raw_or_labeled(item, "会话: ", t)))
}

// ---------- skills ----------

fn skills_text(item: &Item, metrics: Option<&SkillsMetrics>) -> String {
    let raw = item.raw_value();
    let hide_when_empty = item.metadata_flag("hideWhenEmpty");
    let label = |value: &str| if raw { value.to_string() } else { format!("技能: {value}") };
    let empty = || {
        if hide_when_empty {
            String::new()
        } else if raw {
            "none".to_string()
        } else {
            "技能: 无".to_string()
        }
    };
    match item.metadata("mode") {
        Some("count") => {
            let total = metrics.map_or(0, |m| m.total_invocations);
            if hide_when_empty && total == 0 { String::new() } else { label(&total.to_string()) }
        }
        Some("list") => {
            let unique = metrics.map_or(&[][..], |m| &m.unique_skills[..]);
            if unique.is_empty() {
                return empty();
            }
            let limit = fmt::parse_int(item.metadata("listLimit").unwrap_or("0")).filter(|n| *n > 0).map_or(unique.len(), |n| n as usize);
            label(&unique[..limit.min(unique.len())].join(", "))
        }
        _ => match metrics.and_then(|m| m.last_skill.as_deref()).filter(|s| !s.is_empty()) {
            Some(skill) => label(skill),
            None => empty(),
        },
    }
}

// ---------- vim-mode ----------

fn vim_mode(item: &Item, ctx: &RenderContext) -> Option<String> {
    let mode = ctx.data.vim.as_ref()?.as_ref()?.mode.as_deref()?;
    let format = pick_format(item, &["icon-dash-letter", "icon-letter", "icon", "letter", "word"]);
    let nerd_font = matches!(format, "icon-dash-letter" | "icon-letter" | "icon") && item.metadata_flag("nerdFont");
    let icon = if nerd_font { "\u{E62B}" } else { "v" };
    let letter = match mode {
        "NORMAL" => "N".to_string(),
        "INSERT" => "I".to_string(),
        _ => first_unit(mode),
    };
    Some(match format {
        "icon-dash-letter" => format!("{icon}-{letter}"),
        "icon-letter" => format!("{icon} {letter}"),
        "icon" => icon.to_string(),
        "letter" => letter,
        _ => mode.to_string(),
    })
}

// ---------- sandbox / voice / remote-control ----------

/// 分层 settings 的项目目录：workspace.project_dir、cwd、workspace.current_dir 中第一个非空白值，否则进程 cwd
fn settings_cwd<'c>(ctx: &'c RenderContext) -> &'c Path {
    let ws = ctx.data.workspace.as_ref();
    [ws.and_then(|w| w.project_dir.as_deref()), ctx.data.cwd.as_deref(), ws.and_then(|w| w.current_dir.as_deref())]
        .into_iter()
        .flatten()
        .find(|s| !js_trim(s).is_empty())
        .map_or(Path::new("."), Path::new)
}

/// 分层 settings 中 `SETTINGS_KEYS[i].enabled`；第一次用到时一并读出所有开关
fn settings_flag(ctx: &RenderContext, i: usize) -> Option<bool> {
    ctx.widgets.misc.settings_flags.get_or_init(|| files::layered_enabled(settings_cwd(ctx), &SETTINGS_KEYS))[i]
}

fn pick_format<'a>(item: &'a Item, formats: &[&'static str]) -> &'a str {
    match item.metadata("format") {
        Some(f) if formats.contains(&f) => f,
        _ => formats[0],
    }
}

fn sandbox_text(enabled: bool, item: &Item) -> String {
    let format = pick_format(item, &["glyph", "text", "word"]);
    let nerd_font = format == "glyph" && item.metadata_flag("nerdFont");
    let raw = item.raw_value();
    let raw_state = if enabled { "ON" } else { "OFF" };
    let state = if enabled { "启用" } else { "关闭" };
    let glyph = match (nerd_font, enabled) {
        (true, true) => "\u{F023}",
        (true, false) => "\u{F09C}",
        (false, true) => "●",
        (false, false) => "○",
    };
    match (format, raw) {
        ("glyph", true) => glyph.to_string(),
        ("glyph", false) => format!("SB: {glyph}"),
        (_, true) => raw_state.to_string(),
        ("text", false) => format!("SB: {state}"),
        _ => format!("沙箱: {state}"),
    }
}

/// Codex 的权限模式（`thread.permissions.display_name`）：标签随 format，word 为「沙箱」，其余为「SB」
fn permissions_text(permissions: &str, item: &Item) -> String {
    let label = if pick_format(item, &["glyph", "text", "word"]) == "word" { "沙箱: " } else { "SB: " };
    common::raw_or_labeled(item, label, permissions)
}

/// voice-status 与 remote-control-status 共用的 icon、icon-text、text、word 格式
struct IconFormat {
    emoji: &'static str,
    nerd_on: &'static str,
    nerd_off: &'static str,
    word: &'static str,
}

/// 返回 None 表示 format 不是这四种之一（由调用方处理）
fn icon_status(enabled: bool, item: &Item, format: &str, icons: &IconFormat) -> Option<String> {
    let raw = item.raw_value();
    let nerd_font = (format == "icon" || (format == "icon-text" && !raw)) && item.metadata_flag("nerdFont");
    let state = match (raw, enabled) {
        (true, true) => "on",
        (true, false) => "off",
        (false, true) => "启用",
        (false, false) => "关闭",
    };
    let dot = if enabled { "◉" } else { "○" };
    let icon = match (nerd_font, enabled) {
        (true, true) => icons.nerd_on,
        (true, false) => icons.nerd_off,
        (false, _) => icons.emoji,
    };
    Some(match format {
        "icon" if nerd_font => icon.to_string(),
        "icon" if raw => dot.to_string(),
        "icon" => format!("{icon} {dot}"),
        "icon-text" if raw => state.to_string(),
        "icon-text" => format!("{icon} {state}"),
        "text" => state.to_string(),
        "word" if raw => state.to_string(),
        "word" => format!("{} {state}", icons.word),
        _ => return None,
    })
}

fn voice_text(enabled: bool, item: &Item) -> String {
    let format = pick_format(item, &["icon", "icon-text", "text", "word"]);
    let icons = IconFormat { emoji: "🎤", nerd_on: "\u{F130}", nerd_off: "\u{F131}", word: "语音" };
    icon_status(enabled, item, format, &icons).expect("四种格式之一")
}

fn remote_text(enabled: bool, item: &Item) -> String {
    let format = pick_format(item, &["icon", "icon-text", "text", "word", "label-check", "label-mark"]);
    let icons = IconFormat { emoji: "📡", nerd_on: "\u{F1EB}", nerd_off: "\u{F6AC}", word: "远程" };
    if let Some(text) = icon_status(enabled, item, format, &icons) {
        return text;
    }
    let mark = match (format, enabled) {
        ("label-check", true) => "✅",
        ("label-check", false) => "❌",
        (_, true) => "✓",
        (_, false) => "✗",
    };
    if item.raw_value() { mark.to_string() } else { format!("远程 {mark}") }
}

// ---------- free-memory ----------

/// (已用, 总量) 字节：/proc/meminfo 的 MemTotal 与 MemTotal - MemAvailable，缺失或为 0 时用 sysinfo
fn memory_usage() -> Result<(u64, u64), RenderError> {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let field = |name: &str| {
        info.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            .map(|kb| kb * 1024)
            .filter(|n| *n > 0)
    };
    let (total, free) = (field("MemTotal:"), field("MemAvailable:"));
    let (total, free) = match (total, free) {
        (Some(t), Some(f)) => (t, f),
        _ => {
            let (sys_total, sys_free) = crate::sys::system_memory().map_err(|e| RenderError::new(format!("sysinfo: {e}")))?;
            (total.unwrap_or(sys_total), free.unwrap_or(sys_free))
        }
    };
    Ok((total.saturating_sub(free), total))
}

/// G 保留一位小数、M/K 取整（JS toFixed：恰好一半时进位）；阈值按原始字节数判断
fn format_bytes(bytes: u64) -> String {
    const KB: u128 = 1 << 10;
    const MB: u128 = 1 << 20;
    const GB: u128 = 1 << 30;
    let b = bytes as u128;
    if b >= GB {
        let n = (20 * b + GB) / (2 * GB);
        format!("{}.{}G", n / 10, n % 10)
    } else if b >= MB {
        format!("{}M", (2 * b + MB) / (2 * MB))
    } else if b >= KB {
        format!("{}K", (2 * b + KB) / (2 * KB))
    } else {
        format!("{bytes}B")
    }
}

// ---------- current-working-dir ----------

fn split_path(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).collect()
}

fn path_separator(path: &str) -> &'static str {
    if path.contains('\\') && !path.contains('/') { "\\" } else { "/" }
}

/// fish 风格缩写：首段与末段保留，中间段取首字符（点开头的取前两个字符）
fn fish_style(path: &str, home: &str) -> String {
    let sep = path_separator(path);
    let normalized = match path.strip_prefix(home) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    };
    let parts = split_path(&normalized);
    let last = parts.len().saturating_sub(1);
    let abbreviated: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            if i == 0 || i == last {
                part.to_string()
            } else if part.starts_with('.') && part.len() > 1 {
                format!(".{}", first_unit(&part[1..]))
            } else {
                first_unit(part)
            }
        })
        .collect();
    let joined = abbreviated.join(sep);
    if !normalized.starts_with('~') && normalized.starts_with('/') { format!("{sep}{joined}") } else { joined }
}

fn abbreviate_home(path: &str, home: &str) -> String {
    if path == home {
        return "~".to_string();
    }
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

fn current_working_dir(item: &Item, ctx: &RenderContext) -> Option<String> {
    let cwd = ctx.data.cwd.as_deref().filter(|c| !c.is_empty())?;
    let home = paths::home_dir();
    let home = home.to_string_lossy();
    let display = if item.metadata_flag("fishStyle") {
        fish_style(cwd, &home)
    } else {
        let mut display = if item.metadata_flag("abbreviateHome") { abbreviate_home(cwd, &home) } else { cwd.to_string() };
        let segments = item.metadata("segments").filter(|s| !s.is_empty()).and_then(fmt::parse_int).filter(|n| *n > 0);
        if let Some(n) = segments {
            let sep = path_separator(&display);
            let parts = split_path(&display);
            if parts.len() as i64 > n {
                let selected = parts[parts.len() - n as usize..].join(sep);
                let prefix = if display.starts_with('~') { format!("~{sep}") } else { String::new() };
                display = format!("{prefix}...{sep}{selected}");
            }
        }
        display
    };
    let text = if item.raw_value() { display } else { format!("cwd: {display}") };
    Some(common::with_symbol(common::symbol(item, ""), &text))
}

// ---------- link ----------

fn link(item: &Item) -> String {
    let url = js_trim(item.metadata("url").unwrap_or(""));
    let text = item.metadata("text").map(js_trim).filter(|t| !t.is_empty());
    let label = text.unwrap_or(if url.is_empty() { "无 URL" } else { url });
    let display = if item.raw_value() { label.to_string() } else { format!("🔗 {label}") };
    match url::parse(url) {
        Some(parsed) if !parsed.is_file || parsed.pathname != "/" => hyperlink::render_osc8_link(&parsed.href, &display),
        _ => display,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::context::Codex;
    use crate::claude::widgets::testing::{Fixture, item};

    fn render_with(f: &Fixture, json: &str) -> String {
        crate::claude::widgets::render(&item(json), &f.ctx()).unwrap()
    }

    #[test]
    fn session_id() {
        let f = Fixture::new(r#"{"session_id":"abc"}"#);
        assert_eq!(render_with(&f, r#"{"type":"claude-session-id"}"#), "会话 ID: abc");
        assert_eq!(render_with(&f, r#"{"type":"claude-session-id","rawValue":true}"#), "abc");
        let f = Fixture::new(r#"{"session_id":""}"#);
        assert_eq!(render_with(&f, r#"{"type":"claude-session-id"}"#), "");
    }

    #[test]
    fn session_name_without_transcript() {
        let f = Fixture::new(r#"{"transcript_path":""}"#);
        assert_eq!(render_with(&f, r#"{"type":"session-name"}"#), "");
        let f = Fixture::new(r#"{"transcript_path":"/nonexistent/t.jsonl"}"#);
        assert_eq!(render_with(&f, r#"{"type":"session-name"}"#), "");
    }

    #[test]
    fn session_name_from_state() {
        let f = Fixture::new(r#"{"transcript_path":"/x/t.jsonl"}"#);
        let ctx = f.ctx();
        ctx.widgets.misc.session_title.set(Some("标题".into())).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"session-name"}"#), &ctx).unwrap(), "会话: 标题");
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"session-name","rawValue":true}"#), &ctx).unwrap(), "标题");
    }

    #[test]
    fn account_email_from_state() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.misc.account_email.set(Some("a@b.c".into())).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"claude-account-email"}"#), &ctx).unwrap(), "账户: a@b.c");
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"claude-account-email","rawValue":true}"#), &ctx).unwrap(), "a@b.c");
        let ctx = f.ctx();
        ctx.widgets.misc.account_email.set(None).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"claude-account-email"}"#), &ctx).unwrap(), "");
    }

    #[test]
    fn skills_modes() {
        let m =
            SkillsMetrics { total_invocations: 4, unique_skills: vec!["b".into(), "a".into(), "c".into()], last_skill: Some("b".into()) };
        let r = |json: &str, m: Option<&SkillsMetrics>| skills_text(&item(json), m);
        assert_eq!(r(r#"{"type":"skills"}"#, Some(&m)), "技能: b");
        assert_eq!(r(r#"{"type":"skills","rawValue":true,"metadata":{"mode":"bogus"}}"#, Some(&m)), "b");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"count"}}"#, Some(&m)), "技能: 4");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"list"}}"#, Some(&m)), "技能: b, a, c");
        assert_eq!(r(r#"{"type":"skills","rawValue":true,"metadata":{"mode":"list","listLimit":"2abc"}}"#, Some(&m)), "b, a");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"list","listLimit":"-1"}}"#, Some(&m)), "技能: b, a, c");
        let empty = SkillsMetrics { total_invocations: 1, unique_skills: vec![], last_skill: Some(String::new()) };
        assert_eq!(r(r#"{"type":"skills"}"#, Some(&empty)), "技能: 无");
        assert_eq!(r(r#"{"type":"skills","rawValue":true}"#, Some(&empty)), "none");
        assert_eq!(r(r#"{"type":"skills","metadata":{"hideWhenEmpty":"true"}}"#, Some(&empty)), "");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"count","hideWhenEmpty":"true"}}"#, Some(&empty)), "技能: 1");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"count","hideWhenEmpty":"true"}}"#, None), "");
        assert_eq!(r(r#"{"type":"skills","rawValue":true,"metadata":{"mode":"count"}}"#, None), "0");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"list"}}"#, None), "技能: 无");
        assert_eq!(r(r#"{"type":"skills","metadata":{"mode":"list","hideWhenEmpty":"true"}}"#, None), "");
        // 通过注入共享数据走完整分派
        let f = Fixture::new(r#"{"session_id":"s"}"#);
        let ctx = f.ctx();
        ctx.widgets.misc.skills.set(Some(m.clone())).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"skills"}"#), &ctx).unwrap(), "技能: b");
    }

    #[test]
    fn vim_modes() {
        let f = Fixture::new(r#"{"vim":{"mode":"NORMAL"}}"#);
        assert_eq!(render_with(&f, r#"{"type":"vim-mode"}"#), "v-N");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"nerdFont":"true"}}"#), "\u{E62B}-N");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"icon-letter","nerdFont":"true"}}"#), "\u{E62B} N");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"icon"}}"#), "v");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"letter","nerdFont":"true"}}"#), "N");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"word"}}"#), "NORMAL");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"zzz"}}"#), "v-N");
        let f = Fixture::new(r#"{"vim":{"mode":"INSERT"}}"#);
        assert_eq!(render_with(&f, r#"{"type":"vim-mode"}"#), "v-I");
        let f = Fixture::new(r#"{"vim":{"mode":"VISUAL"}}"#);
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"letter"}}"#), "V");
        let f = Fixture::new(r#"{"vim":{"mode":""}}"#);
        assert_eq!(render_with(&f, r#"{"type":"vim-mode"}"#), "v-");
        assert_eq!(render_with(&f, r#"{"type":"vim-mode","metadata":{"format":"letter"}}"#), "");
        for stdin in [r#"{"vim":null}"#, r#"{"vim":{}}"#, "{}"] {
            assert_eq!(render_with(&Fixture::new(stdin), r#"{"type":"vim-mode"}"#), "");
        }
    }

    #[test]
    fn sandbox_formats() {
        let t = |enabled, json: &str| sandbox_text(enabled, &item(json));
        assert_eq!(t(true, r#"{"type":"sandbox-status"}"#), "SB: ●");
        assert_eq!(t(false, r#"{"type":"sandbox-status","rawValue":true}"#), "○");
        assert_eq!(t(true, r#"{"type":"sandbox-status","metadata":{"nerdFont":"true"}}"#), "SB: \u{F023}");
        assert_eq!(t(false, r#"{"type":"sandbox-status","rawValue":true,"metadata":{"nerdFont":"true"}}"#), "\u{F09C}");
        assert_eq!(t(true, r#"{"type":"sandbox-status","metadata":{"format":"text","nerdFont":"true"}}"#), "SB: 启用");
        assert_eq!(t(false, r#"{"type":"sandbox-status","rawValue":true,"metadata":{"format":"text"}}"#), "OFF");
        assert_eq!(t(false, r#"{"type":"sandbox-status","metadata":{"format":"word"}}"#), "沙箱: 关闭");
        assert_eq!(t(true, r#"{"type":"sandbox-status","rawValue":true,"metadata":{"format":"word"}}"#), "ON");
    }

    #[test]
    fn voice_formats() {
        let t = |enabled, json: &str| voice_text(enabled, &item(json));
        assert_eq!(t(true, r#"{"type":"voice-status"}"#), "🎤 ◉");
        assert_eq!(t(false, r#"{"type":"voice-status","rawValue":true}"#), "○");
        assert_eq!(t(true, r#"{"type":"voice-status","rawValue":true,"metadata":{"nerdFont":"true"}}"#), "\u{F130}");
        assert_eq!(t(false, r#"{"type":"voice-status","metadata":{"format":"icon-text","nerdFont":"true"}}"#), "\u{F131} 关闭");
        assert_eq!(t(true, r#"{"type":"voice-status","rawValue":true,"metadata":{"format":"icon-text","nerdFont":"true"}}"#), "on");
        assert_eq!(t(false, r#"{"type":"voice-status","metadata":{"format":"text"}}"#), "关闭");
        assert_eq!(t(true, r#"{"type":"voice-status","metadata":{"format":"word"}}"#), "语音 启用");
        assert_eq!(t(true, r#"{"type":"voice-status","rawValue":true,"metadata":{"format":"word"}}"#), "on");
    }

    #[test]
    fn remote_formats() {
        let t = |enabled, json: &str| remote_text(enabled, &item(json));
        assert_eq!(t(true, r#"{"type":"remote-control-status"}"#), "📡 ◉");
        assert_eq!(t(false, r#"{"type":"remote-control-status","metadata":{"nerdFont":"true"}}"#), "\u{F6AC}");
        assert_eq!(t(true, r#"{"type":"remote-control-status","metadata":{"format":"word"}}"#), "远程 启用");
        assert_eq!(t(true, r#"{"type":"remote-control-status","metadata":{"format":"label-check"}}"#), "远程 ✅");
        assert_eq!(t(false, r#"{"type":"remote-control-status","rawValue":true,"metadata":{"format":"label-check"}}"#), "❌");
        assert_eq!(t(true, r#"{"type":"remote-control-status","rawValue":true,"metadata":{"format":"label-mark"}}"#), "✓");
        assert_eq!(t(false, r#"{"type":"remote-control-status","metadata":{"format":"label-mark"}}"#), "远程 ✗");
    }

    #[test]
    fn remote_and_settings_fallbacks() {
        // 没有 session_id 时 remote-control 不显示
        assert_eq!(render_with(&Fixture::new("{}"), r#"{"type":"remote-control-status"}"#), "");
        let f = Fixture::new(r#"{"workspace":{"project_dir":"  ","current_dir":"/c"},"cwd":""}"#);
        assert_eq!(settings_cwd(&f.ctx()), Path::new("/c"));
        let f = Fixture::new(r#"{"workspace":{"project_dir":"/p"},"cwd":"/w"}"#);
        assert_eq!(settings_cwd(&f.ctx()), Path::new("/p"));
        assert_eq!(settings_cwd(&Fixture::new("{}").ctx()), Path::new("."));
    }

    #[test]
    fn free_memory() {
        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(1536), "2K");
        assert_eq!(format_bytes(1024 * 1024 - 1), "1024K");
        assert_eq!(format_bytes(3 * 1024 * 1024 / 2), "2M");
        assert_eq!(format_bytes((51u64 << 30) / 4), "12.8G");
        assert_eq!(format_bytes((1u64 << 30) - 1), "1024M");
        assert_eq!(format_bytes(16 << 30), "16.0G");
        let (used, total) = memory_usage().unwrap();
        assert!(total > 0 && used <= total);
        let text = render_with(&Fixture::new("{}"), r#"{"type":"free-memory"}"#);
        assert!(text.starts_with("内存: ") && text.contains('/'), "{text}");
        assert!(!render_with(&Fixture::new("{}"), r#"{"type":"free-memory","rawValue":true}"#).starts_with("内存"));
    }

    #[test]
    fn cwd_variants() {
        let home = "/h/u";
        assert_eq!(fish_style("/h/u/aa/bb/cc", home), "~/a/b/cc");
        assert_eq!(fish_style("/h/ux/aa/bb/cc", home), "~x/a/b/cc");
        assert_eq!(fish_style("/a/😀x/.😀y/z", home), "/a/\u{FFFD}/.\u{FFFD}/z");
        assert_eq!(fish_style("/a/.cfg/中文/z", home), "/a/.c/中/z");
        assert_eq!(fish_style("C:\\Users\\dev\\Documents\\proj", home), "C:\\U\\d\\D\\proj");
        assert_eq!(fish_style("/", home), "/");
        assert_eq!(fish_style("rel/aa/bb", home), "rel/a/bb");
        assert_eq!(abbreviate_home("/h/u", home), "~");
        assert_eq!(abbreviate_home("/h/u/x", home), "~/x");
        assert_eq!(abbreviate_home("/h/ux", home), "/h/ux");

        let f = Fixture::new(r#"{"cwd":"/a/b/c/d"}"#);
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir"}"#), "cwd: /a/b/c/d");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"character":"📁"}"#), "📁 /a/b/c/d");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"2x"}}"#), ".../c/d");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"4"}}"#), "/a/b/c/d");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"abc"}}"#), "/a/b/c/d");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"-1"}}"#), "/a/b/c/d");
        assert_eq!(
            render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"fishStyle":"true","segments":"1"}}"#),
            "/a/b/c/d"
        );
        let f = Fixture::new(r#"{"cwd":"~/a/b/c"}"#);
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"2"}}"#), "~/.../b/c");
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"3"}}"#), "~/.../a/b/c");
        let f = Fixture::new(r#"{"cwd":"C:\\x\\y\\z"}"#);
        assert_eq!(render_with(&f, r#"{"type":"current-working-dir","rawValue":true,"metadata":{"segments":"1"}}"#), "...\\z");
        assert_eq!(render_with(&Fixture::new(r#"{"cwd":""}"#), r#"{"type":"current-working-dir"}"#), "");
    }

    #[test]
    fn links() {
        let l = |json: &str| link(&item(json));
        assert_eq!(
            l(r#"{"type":"link","metadata":{"url":"https://Example.COM","text":"Docs"}}"#),
            "\x1b]8;;https://example.com/\x1b\\🔗 Docs\x1b]8;;\x1b\\"
        );
        assert_eq!(
            l(r#"{"type":"link","rawValue":true,"metadata":{"url":"  https://example.com/a b  "}}"#),
            "\x1b]8;;https://example.com/a%20b\x1b\\https://example.com/a b\x1b]8;;\x1b\\"
        );
        assert_eq!(l(r#"{"type":"link"}"#), "🔗 无 URL");
        assert_eq!(l(r#"{"type":"link","rawValue":true}"#), "无 URL");
        assert_eq!(l(r#"{"type":"link","metadata":{"url":"ftp://example.com/x"}}"#), "🔗 ftp://example.com/x");
        assert_eq!(l(r#"{"type":"link","metadata":{"url":"file:///"}}"#), "🔗 file:///");
        assert_eq!(l(r#"{"type":"link","metadata":{"url":"not a url","text":"  "}}"#), "🔗 not a url");
        assert_eq!(l(r#"{"type":"link","metadata":{"url":"javascript:alert(1)","text":"JS"}}"#), "🔗 JS");
        assert_eq!(l(r#"{"type":"link","metadata":{"url":"file:///tmp/x"}}"#), "\x1b]8;;file:///tmp/x\x1b\\🔗 file:///tmp/x\x1b]8;;\x1b\\");
    }

    #[test]
    fn codex_fields() {
        let f = Fixture::new(r#"{"session_id":"t1","cwd":"/a/b","transcript_path":"/x/t.jsonl"}"#);
        let mut c = crate::claude::widgets::testing::codex();
        c.run_state = "working".into();
        c.thread_name = Some("修复".into());
        c.permissions = Some("Workspace write".into());
        let ctx = f.codex_ctx(&c);
        // 注入 Claude 数据源的结果：Codex 模式不使用
        ctx.widgets.misc.session_title.set(Some("Claude 标题".into())).unwrap();
        ctx.widgets.misc.settings_flags.set([Some(true), Some(true)]).unwrap();
        let r = |json: &str| crate::claude::widgets::render(&item(json), &ctx).unwrap();
        assert_eq!(r(r#"{"type":"run-state"}"#), "状态: working");
        assert_eq!(r(r#"{"type":"run-state","rawValue":true}"#), "working");
        assert_eq!(r(r#"{"type":"session-name"}"#), "会话: 修复");
        assert_eq!(r(r#"{"type":"session-name","rawValue":true}"#), "修复");
        assert_eq!(r(r#"{"type":"sandbox-status"}"#), "SB: Workspace write");
        assert_eq!(r(r#"{"type":"sandbox-status","metadata":{"format":"word"}}"#), "沙箱: Workspace write");
        assert_eq!(r(r#"{"type":"sandbox-status","rawValue":true,"metadata":{"format":"text"}}"#), "Workspace write");
        assert_eq!(r(r#"{"type":"claude-session-id","rawValue":true}"#), "t1");
        assert_eq!(r(r#"{"type":"current-working-dir"}"#), "cwd: /a/b");
        let empty = Codex { run_state: String::new(), ..crate::claude::widgets::testing::codex() };
        let ctx = f.codex_ctx(&empty);
        let r = |json: &str| crate::claude::widgets::render(&item(json), &ctx).unwrap();
        for ty in ["run-state", "session-name", "sandbox-status"] {
            assert_eq!(r(&format!(r#"{{"type":"{ty}"}}"#)), "", "{ty}");
        }
        // Claude 模式没有运行状态
        assert_eq!(render_with(&f, r#"{"type":"run-state"}"#), "");
    }

    #[test]
    fn codex_skips_claude_files() {
        let f = Fixture::new(r#"{"session_id":"t1"}"#);
        let c = crate::claude::widgets::testing::codex();
        let ctx = f.codex_ctx(&c);
        // 即使数据已在缓存中，Codex 模式也不显示
        ctx.widgets.misc.account_email.set(Some("a@b.c".into())).unwrap();
        ctx.widgets.misc.settings_flags.set([Some(true), Some(true)]).unwrap();
        ctx.widgets.misc.remote_control.set(Some(true)).unwrap();
        ctx.widgets
            .misc
            .skills
            .set(Some(SkillsMetrics { total_invocations: 1, unique_skills: vec!["a".into()], last_skill: None }))
            .unwrap();
        for ty in ["claude-account-email", "skills", "voice-status", "remote-control-status", "vim-mode"] {
            assert_eq!(crate::claude::widgets::render(&item(&format!(r#"{{"type":"{ty}"}}"#)), &ctx).unwrap(), "", "{ty}");
        }
        // 数据未注入时也不读取文件（OnceCell 保持为空）
        let ctx = f.codex_ctx(&c);
        for ty in ["claude-account-email", "skills", "voice-status", "remote-control-status", "session-name", "sandbox-status"] {
            assert_eq!(crate::claude::widgets::render(&item(&format!(r#"{{"type":"{ty}"}}"#)), &ctx).unwrap(), "", "{ty}");
        }
        let st = &ctx.widgets.misc;
        assert!(st.account_email.get().is_none() && st.settings_flags.get().is_none() && st.remote_control.get().is_none());
        assert!(st.skills.get().is_none() && st.session_title.get().is_none());
    }

    #[test]
    fn minimalist_forces_raw() {
        let f = Fixture::with_settings(
            r#"{"session_id":"abc","cwd":"/a/b"}"#,
            r#"{"version":3,"minimalistMode":true,"lines":[[{"id":"1","type":"claude-session-id"},{"id":"2","type":"current-working-dir"}]]}"#,
        );
        let lines = crate::claude::render::render_lines(&f.ctx()).unwrap();
        let text = crate::claude::ansi::visible_text(&lines[0]).into_owned();
        assert!(text.contains("abc") && !text.contains("会话 ID") && !text.contains("cwd:"), "{text}");
    }
}
