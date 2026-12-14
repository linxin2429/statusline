// PR/MR 与 CI 状态：渲染时只读缓存，缺失或过期时启动后台子进程（自身可执行文件）通过 gh/glab 刷新。
// 成功结果兼容 ccstatusline 的缓存。失败单独记录，退避期间显示不可用。

use super::REVIEW_REFRESH_FLAG;
use super::remote::parse_remote_url;
use super::repo::hash16;
use crate::claude::status::number_value;
use crate::claude::widgets::common::is_js_space;
use crate::claude::{cache, paths};
use crate::sys;
use serde::Serialize;
use serde_json::Value;
use std::fs::{self, DirBuilder};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 缓存超过 30 秒视为过期
const CACHE_TTL_MS: f64 = 30_000.0;
const CLI_TIMEOUT: Duration = Duration::from_millis(5000);
/// 刷新锁超过 30 秒视为遗留，可以删除重建
const LOCK_STALE_MS: f64 = 30_000.0;
const TITLE_MAX_UNITS: usize = 30;
const GH_METADATA_FIELDS: &str = "url,number,title,state,reviewDecision";
const GH_CHECKS_FIELDS: &str = "url,number,title,state,reviewDecision,statusCheckRollup";

/// CI 检查汇总
#[derive(Clone, Debug, PartialEq)]
pub struct Checks {
    /// `failing`、`pending` 或 `passing`
    pub state: String,
    pub failing: f64,
    pub pending: f64,
    pub success: f64,
}

/// 当前分支的 PR/MR
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewData {
    pub number: f64,
    pub url: String,
    pub title: String,
    pub state: String,
    pub review_decision: String,
    /// `gh` 或 `glab`；旧缓存可能没有
    pub provider: Option<String>,
    pub checks: Option<Checks>,
}

/// 状态标签：MERGED/CLOSED 优先，其次评审结论，最后是原样的 state
pub fn status_label<'a>(state: &'a str, review_decision: &str) -> &'a str {
    match (state, review_decision) {
        ("MERGED", _) => "MERGED",
        ("CLOSED", _) => "CLOSED",
        (_, "APPROVED") => "APPROVED",
        (_, "CHANGES_REQUESTED") => "CHANGES_REQ",
        _ => state,
    }
}

/// 标题按 UTF-16 码元截断为 29 个加 `…`（被截断的代理对变成 U+FFFD）
pub fn truncate_title(title: &str) -> String {
    let units: Vec<u16> = title.encode_utf16().collect();
    if units.len() <= TITLE_MAX_UNITS {
        return title.to_string();
    }
    format!("{}…", String::from_utf16_lossy(&units[..TITLE_MAX_UNITS - 1]))
}

fn cache_dir() -> PathBuf {
    paths::home_dir().join(".cache/ccstatusline/git-review")
}

/// 缓存文件：`git-review-<sha256(cwd NUL ref) 前 16 位>.json`
fn cache_path(cwd: &str, reference: &str) -> PathBuf {
    cache_dir().join(format!("git-review-{}.json", hash16(&[cwd.as_bytes(), b"\0", reference.as_bytes()])))
}

fn lock_path(cache_path: &Path) -> PathBuf {
    let mut s = cache_path.as_os_str().to_owned();
    s.push(".lock");
    PathBuf::from(s)
}

fn mtime_ms(m: &fs::Metadata) -> f64 {
    m.mtime() as f64 * 1000.0 + m.mtime_nsec() as f64 / 1e6
}

type Lookup = Result<Option<ReviewData>, String>;

#[derive(Debug)]
pub enum ReviewStatus {
    Pending,
    Ready(Option<ReviewData>),
    Unavailable,
}

struct Cached {
    data: Lookup,
    checks_queried: bool,
    stale: bool,
}

fn is_review_data(v: &Value) -> bool {
    v.get("number").is_some_and(Value::is_number) && v.get("url").is_some_and(Value::is_string)
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn review_from(v: &Value) -> ReviewData {
    let checks = v.get("checks").filter(|c| c.is_object()).map(|c| Checks {
        state: c.get("state").and_then(Value::as_str).unwrap_or("undefined").to_string(),
        failing: c.get("failing").and_then(Value::as_f64).unwrap_or(0.0),
        pending: c.get("pending").and_then(Value::as_f64).unwrap_or(0.0),
        success: c.get("success").and_then(Value::as_f64).unwrap_or(0.0),
    });
    ReviewData {
        number: v.get("number").and_then(Value::as_f64).unwrap_or(0.0),
        url: str_field(v, "url"),
        title: str_field(v, "title"),
        state: str_field(v, "state"),
        review_decision: str_field(v, "reviewDecision"),
        provider: v.get("provider").and_then(Value::as_str).map(str::to_string),
        checks,
    }
}

/// 缓存内容（已 trim）→ (data, checksQueried)。空内容表示“没有 PR”；也接受旧版直接存放 data 的格式
fn decode(content: &str) -> Option<(Option<ReviewData>, bool)> {
    if content.is_empty() {
        return Some((None, true));
    }
    let v: Value = serde_json::from_str(content).ok()?;
    if let Some(o) = v.as_object()
        && o.get("version").and_then(Value::as_f64) == Some(1.0)
        && let Some(checks_queried) = o.get("checksQueried").and_then(Value::as_bool)
    {
        match o.get("data") {
            Some(Value::Null) => return Some((None, true)),
            Some(d) if is_review_data(d) => return Some((Some(review_from(d)), checks_queried)),
            _ => {}
        }
    }
    is_review_data(&v).then(|| (Some(review_from(&v)), v.get("checks").is_some()))
}

/// 从同一个文件描述符获取时间戳和内容，避免后台原子替换时读取两个版本。
fn read_cache(path: &Path, now_ms: i64) -> io::Result<Option<Cached>> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let stale = now_ms as f64 - mtime_ms(&meta) > CACHE_TTL_MS;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let content = content.trim_matches(is_js_space);
    if let Some((data, checks_queried)) = decode(content) {
        return Ok(Some(Cached { data: Ok(data), checks_queried, stale }));
    }
    if let Ok(failure) = serde_json::from_str::<Value>(content)
        && failure["version"] == 2
        && let Some(reason) = failure["error"].as_str()
    {
        return Ok(Some(Cached { data: Err(reason.to_owned()), checks_queried: true, stale }));
    }
    Ok(None)
}

/// 缓存缺失、过期或缺少 checks 时安排后台刷新，过期的状态不再显示。
pub fn get_cached(cwd: &str, reference: &str, include_checks: bool, now_ms: i64) -> Result<ReviewStatus, String> {
    let path = cache_path(cwd, reference);
    let cached = read_cache(&path, now_ms).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let needs_refresh = cached.as_ref().is_none_or(|c| c.stale || (include_checks && !c.checks_queried));
    if needs_refresh {
        schedule_refresh(cwd, reference, &path, include_checks, now_ms)?;
    }
    match cached.filter(|c| !c.stale) {
        Some(c) => c.data.map(ReviewStatus::Ready),
        None => Ok(ReviewStatus::Pending),
    }
}

/// 建刷新锁（O_EXCL），只有他人持锁时才跳过刷新。
fn create_lock(cache_path: &Path, now_ms: i64) -> io::Result<Option<PathBuf>> {
    DirBuilder::new().recursive(true).mode(0o700).create(cache_dir())?;
    let lock = lock_path(cache_path);
    for _ in 0..2 {
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&lock) {
            Ok(_) => return Ok(Some(lock)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let meta = match fs::metadata(&lock) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if now_ms as f64 - mtime_ms(&meta) <= LOCK_STALE_MS {
            return Ok(None);
        }
        if let Err(e) = fs::remove_file(&lock)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(None)
}

/// 把缓存引用交给后台进程，避免它在 checkout 后重新推导分支与锁路径。
fn schedule_refresh(cwd: &str, reference: &str, cache_path: &Path, include_checks: bool, now_ms: i64) -> Result<(), String> {
    let Some(lock) = create_lock(cache_path, now_ms).map_err(|e| format!("创建刷新锁失败: {e}"))? else {
        return Ok(());
    };
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut cmd = Command::new(exe);
        cmd.arg(REVIEW_REFRESH_FLAG)
            .arg(cwd)
            .arg(if include_checks { "checks" } else { "metadata" })
            .arg(reference)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid 是 async-signal-safe，在 fork 后的子进程中调用
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
    });
    if let Err(e) = spawned {
        let _ = fs::remove_file(&lock);
        return Err(format!("无法启动刷新进程: {e}"));
    }
    Ok(())
}

// ---------- 后台刷新子进程 ----------

/// 刷新子进程入口，`args` 是标志之后的参数。参数不全时什么也不做
pub fn refresh_from_cli(args: &[String]) -> i32 {
    let (Some(cwd), Some(mode), Some(reference)) = (args.first(), args.get(1), args.get(2)) else {
        return 0;
    };
    if cwd.is_empty() || !(mode == "metadata" || mode == "checks") || !reference.starts_with("branch:") && !reference.starts_with("head:") {
        return 0;
    }
    let path = cache_path(cwd, reference);
    let result = fetch(cwd, reference, &path, mode == "checks");
    if let Err(e) = fs::remove_file(lock_path(&path))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("statusline: 删除 PR 刷新锁失败: {e}");
    }
    if let Err(e) = result {
        eprintln!("statusline: 刷新 PR 失败: {e}");
        return 1;
    }
    0
}

/// 刷新用的 git 调用不经缓存，允许仓库没有 origin。
fn git_for_cache(args: &[&str], cwd: &str) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd).env("LC_ALL", "C");
    let c = sys::run_capture_all(&mut cmd, CLI_TIMEOUT).map_err(|e| format!("git {}: {e}", args[0]))?;
    if c.status.success() {
        Ok(String::from_utf8_lossy(&c.stdout).trim_matches(is_js_space).to_string())
    } else if args[0] == "remote" && String::from_utf8_lossy(&c.stderr).contains("No such remote") {
        Ok(String::new())
    } else {
        Err(format!("git {}: {}", args[0], c.status))
    }
}

fn named_provider(host: &str) -> Option<&'static str> {
    if host.contains("github") {
        Some("gh")
    } else if host.contains("gitlab") {
        Some("glab")
    } else {
        None
    }
}

/// `ssh -G -- <host>` 中的 hostname（SSH 别名解析），失败时用原主机名。
/// `--` 使以 `-` 开头的主机名（来自 remote URL）不会被当作 ssh 选项
fn resolve_ssh_alias(host: &str) -> String {
    if let Ok(c) = sys::run_capture(Command::new("ssh").args(["-G", "--", host]), None, CLI_TIMEOUT)
        && c.status.success()
    {
        let out = String::from_utf8_lossy(&c.stdout);
        for line in out.trim_matches(is_js_space).split('\n') {
            let line = line.trim_matches(is_js_space);
            // `/^hostname\s+(.+)$/i`
            if line.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("hostname")) {
                let rest = &line[8..];
                let value = rest.trim_start_matches(is_js_space);
                if value.len() < rest.len() && !value.is_empty() {
                    return value.to_lowercase();
                }
            }
        }
    }
    host.to_string()
}

/// 实际访问的主机：SSH 远程且主机名不含 github/gitlab 时按 ssh 配置解析别名
fn effective_host(url: &str, host: &str) -> String {
    let host = host.to_lowercase();
    let lower = url.trim_matches(is_js_space).to_lowercase();
    let is_ssh = lower.starts_with("ssh://") || !lower.contains("://");
    if !is_ssh || named_provider(&host).is_some() { host } else { resolve_ssh_alias(&host) }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
    Some(left.clamp(Duration::from_millis(1), CLI_TIMEOUT))
}

fn cli_authed(cli: &str, host: &str) -> bool {
    sys::run_capture(Command::new(cli).args(["auth", "status", "--hostname", host]), None, CLI_TIMEOUT).is_ok_and(|c| c.status.success())
}

fn provider_candidates(host: Option<&str>) -> Vec<&'static str> {
    let Some(host) = host else {
        return vec!["gh", "glab"];
    };
    if let Some(p) = named_provider(host) {
        return vec![p];
    }
    ["glab", "gh"].into_iter().filter(|cli| cli_authed(cli, host)).collect()
}

/// 只有明确的无结果响应才清空旧 PR。错误信息只保留退出状态，不复制可能带有凭据的 CLI 输出。
fn query_json(cli: &str, args: &[&str], cwd: &str, deadline: Instant) -> Result<Option<Value>, String> {
    let timeout = remaining(deadline).ok_or_else(|| format!("{cli} 超时"))?;
    let mut cmd = Command::new(cli);
    cmd.args(args).current_dir(cwd).env("LC_ALL", "C").env("GH_PROMPT_DISABLED", "1");
    let c = sys::run_capture_all(&mut cmd, timeout).map_err(|e| format!("{cli}: {e}"))?;
    if !c.status.success() {
        let err = String::from_utf8_lossy(&c.stderr).to_ascii_lowercase();
        if err.contains("no pull requests found")
            || err.contains("no merge requests found")
            || err.contains("no merge request found")
            || err.contains("no open merge requests")
        {
            return Ok(None);
        }
        // 仅在明确缺少 CI 字段权限时单独取 PR 元数据，空结果和其他错误不重试。
        if cli == "gh"
            && args.get(3) == Some(&GH_CHECKS_FIELDS)
            && (err.contains("statuscheckrollup") || err.contains("resource not accessible by integration"))
        {
            let mut metadata = args.to_vec();
            metadata[3] = GH_METADATA_FIELDS;
            return query_json(cli, &metadata, cwd, deadline);
        }
        return Err(format!("{cli}: {}", c.status));
    }
    let out = String::from_utf8_lossy(&c.stdout);
    let out = out.trim_matches(is_js_space);
    if out.is_empty() || out == "null" {
        return Ok(None);
    }
    serde_json::from_str(out).map(Some).map_err(|e| format!("{cli} JSON 无效: {e}"))
}

fn classify_check(entry: &Value) -> &'static str {
    let upper = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_uppercase).unwrap_or_default();
    if let Some(status) = entry.get("status").and_then(Value::as_str) {
        if status.to_uppercase() != "COMPLETED" {
            return "pending";
        }
        return match upper("conclusion").as_str() {
            "SUCCESS" => "success",
            "NEUTRAL" | "SKIPPED" => "ignored",
            _ => "failed",
        };
    }
    match upper("state").as_str() {
        "SUCCESS" => "success",
        "PENDING" | "EXPECTED" => "pending",
        _ => "failed",
    }
}

/// gh 的 statusCheckRollup 汇总；不是非空数组或没有对象条目时为 None
fn compute_rollup(rollup: Option<&Value>) -> Option<Checks> {
    let entries = rollup?.as_array().filter(|a| !a.is_empty())?;
    let (mut failing, mut pending, mut success, mut seen) = (0u32, 0u32, 0u32, 0u32);
    for entry in entries.iter().filter(|e| e.is_object()) {
        seen += 1;
        match classify_check(entry) {
            "failed" => failing += 1,
            "pending" => pending += 1,
            "success" => success += 1,
            _ => {}
        }
    }
    if seen == 0 {
        return None;
    }
    let state = if failing > 0 {
        "failing"
    } else if pending > 0 {
        "pending"
    } else {
        "passing"
    };
    Some(Checks { state: state.into(), failing: failing.into(), pending: pending.into(), success: success.into() })
}

fn parse_gh(p: Value) -> Result<ReviewData, String> {
    let (Some(number), Some(url)) = (p.get("number").and_then(Value::as_f64), p.get("url").and_then(Value::as_str)) else {
        return Err("gh 缺少 number 或 url".into());
    };
    Ok(ReviewData {
        number,
        url: url.to_string(),
        title: str_field(&p, "title"),
        state: str_field(&p, "state"),
        review_decision: str_field(&p, "reviewDecision"),
        provider: Some("gh".into()),
        checks: compute_rollup(p.get("statusCheckRollup")),
    })
}

fn map_glab_state(state: &str) -> String {
    match state {
        "opened" => "OPEN".into(),
        "closed" => "CLOSED".into(),
        "merged" => "MERGED".into(),
        "locked" => "LOCKED".into(),
        other => other.to_uppercase(),
    }
}

fn parse_glab(p: Value) -> Result<ReviewData, String> {
    let (Some(number), Some(url)) = (p.get("iid").and_then(Value::as_f64), p.get("web_url").and_then(Value::as_str)) else {
        return Err("glab 缺少 iid 或 web_url".into());
    };
    Ok(ReviewData {
        number,
        url: url.to_string(),
        title: str_field(&p, "title"),
        state: p.get("state").and_then(Value::as_str).map(map_glab_state).unwrap_or_default(),
        review_decision: String::new(),
        provider: Some("glab".into()),
        checks: None,
    })
}

/// 使用发起刷新时的分支，保留 CLI 按当前仓库选择默认远程的行为。
fn fetch_from_provider(provider: &str, cwd: &str, branch: Option<&str>, include_checks: bool, deadline: Instant) -> Lookup {
    let mut args = if provider == "gh" {
        vec!["pr", "view", "--json", if include_checks { GH_CHECKS_FIELDS } else { GH_METADATA_FIELDS }]
    } else {
        vec!["mr", "view", "--output", "json"]
    };
    if let Some(branch) = branch {
        args.extend(["--", branch]);
    }
    query_json(provider, &args, cwd, deadline)?.map(if provider == "gh" { parse_gh } else { parse_glab }).transpose()
}

#[derive(Serialize)]
struct StoredChecks<'a> {
    state: &'a str,
    failing: Value,
    pending: Value,
    success: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredData<'a> {
    number: Value,
    url: &'a str,
    title: &'a str,
    state: &'a str,
    review_decision: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<StoredChecks<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored<'a> {
    version: u32,
    data: Option<StoredData<'a>>,
    checks_queried: bool,
}

fn encode(data: Option<&ReviewData>, checks_queried: bool) -> String {
    let data = data.map(|d| StoredData {
        number: number_value(d.number),
        url: &d.url,
        title: &d.title,
        state: &d.state,
        review_decision: &d.review_decision,
        provider: d.provider.as_deref(),
        checks: d.checks.as_ref().map(|c| StoredChecks {
            state: &c.state,
            failing: number_value(c.failing),
            pending: number_value(c.pending),
            success: number_value(c.success),
        }),
    });
    let checks_queried = data.is_none() || checks_queried;
    serde_json::to_string(&Stored { version: 1, data, checks_queried }).expect("缓存数据可以序列化")
}

fn query_review(cwd: &str, reference: &str, include_checks: bool) -> Lookup {
    let origin_url = git_for_cache(&["remote", "get-url", "--", "origin"], cwd)?;
    let host = parse_remote_url(&origin_url).map(|info| effective_host(&origin_url, &info.host));
    let deadline = Instant::now() + CLI_TIMEOUT;
    let branch = reference.strip_prefix("branch:");
    let mut failure = "未找到可用的 PR 查询工具".to_string();
    for provider in provider_candidates(host.as_deref()) {
        match fetch_from_provider(provider, cwd, branch, include_checks, deadline) {
            Ok(data) => return Ok(data),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

fn fetch(cwd: &str, reference: &str, path: &Path, include_checks: bool) -> Result<(), String> {
    if let Some(c) = read_cache(path, sys::now_ms()).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?
        && !c.stale
        && (!include_checks || c.checks_queried)
    {
        return Ok(());
    }
    let result = query_review(cwd, reference, include_checks);
    if let Some(sha) = reference.strip_prefix("head:")
        && (git_for_cache(&["rev-parse", "--short", "HEAD"], cwd)? != sha || !git_for_cache(super::repo::BRANCH_ARGS, cwd)?.is_empty())
    {
        return Err("HEAD 已变化".into());
    }
    let content = match &result {
        Ok(data) => encode(data.as_ref(), include_checks),
        Err(e) => serde_json::json!({"version":2, "error":e}).to_string(),
    };
    cache::write_atomic(path, content.as_bytes()).map_err(|e| format!("写入 {} 失败: {e}", path.display()))?;
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_and_titles() {
        assert_eq!(status_label("MERGED", "APPROVED"), "MERGED");
        assert_eq!(status_label("OPEN", "APPROVED"), "APPROVED");
        assert_eq!(status_label("OPEN", "CHANGES_REQUESTED"), "CHANGES_REQ");
        assert_eq!(status_label("OPEN", ""), "OPEN");
        assert_eq!(status_label("LOCKED", ""), "LOCKED");
        assert_eq!(truncate_title("short"), "short");
        assert_eq!(truncate_title("Refactor the entire rendering pipeline for speed"), "Refactor the entire rendering…");
        assert_eq!(truncate_title("1234567890123456789012345678🎉abc"), "1234567890123456789012345678\u{fffd}…");
    }

    #[test]
    fn decode_formats() {
        let (d, cq) = decode(r#"{"version":1,"data":{"number":42,"url":"u","title":"t","state":"OPEN","reviewDecision":"","provider":"gh","checks":{"state":"failing","failing":1,"pending":2,"success":3}},"checksQueried":true}"#).unwrap();
        let d = d.unwrap();
        assert!(cq);
        assert_eq!((d.number, d.title.as_str(), d.provider.as_deref()), (42.0, "t", Some("gh")));
        assert_eq!(d.checks.unwrap(), Checks { state: "failing".into(), failing: 1.0, pending: 2.0, success: 3.0 });
        assert_eq!(decode(""), Some((None, true)));
        assert_eq!(decode(r#"{"version":1,"data":null,"checksQueried":false}"#), Some((None, true)));
        let (d, cq) = decode(r#"{"number":9,"url":"x","state":"LOCKED"}"#).unwrap();
        assert_eq!((d.unwrap().state.as_str(), cq), ("LOCKED", false));
        assert_eq!(decode(r#"{"version":1,"data":{"number":"1","url":"x"},"checksQueried":true}"#), None);
        assert_eq!(decode("not json"), None);
    }

    #[test]
    fn rollup() {
        let v = json!([
            {"status":"COMPLETED","conclusion":"SUCCESS"},
            {"status":"IN_PROGRESS"},
            {"status":"COMPLETED","conclusion":"NEUTRAL"},
            {"status":"COMPLETED","conclusion":"FAILURE"},
            {"state":"SUCCESS"},
            {"state":"PENDING"},
            {"state":"ERROR"},
            {"status":"completed","conclusion":"skipped"},
            null,
            5
        ]);
        assert_eq!(compute_rollup(Some(&v)), Some(Checks { state: "failing".into(), failing: 2.0, pending: 2.0, success: 2.0 }));
        assert_eq!(compute_rollup(Some(&json!([]))), None);
        assert_eq!(compute_rollup(Some(&json!([null]))), None);
        assert_eq!(compute_rollup(None), None);
    }

    #[test]
    fn encode_round_trip() {
        let d = ReviewData {
            number: 42.0,
            url: "u".into(),
            title: "t".into(),
            state: "OPEN".into(),
            review_decision: String::new(),
            provider: Some("gh".into()),
            checks: None,
        };
        let s = encode(Some(&d), false);
        assert_eq!(
            s,
            r#"{"version":1,"data":{"number":42,"url":"u","title":"t","state":"OPEN","reviewDecision":"","provider":"gh"},"checksQueried":false}"#
        );
        assert_eq!(decode(&s), Some((Some(d), false)));
        assert_eq!(encode(None, false), r#"{"version":1,"data":null,"checksQueried":true}"#);
        assert_eq!(map_glab_state("opened"), "OPEN");
        assert_eq!(map_glab_state("draft"), "DRAFT");
    }

    #[test]
    fn cache_written_atomically_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("statusline-review-{}", std::process::id()));
        let path = dir.join("sub/git-review-x.json");
        cache::write_atomic(&path, encode(None, false).as_bytes()).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir.join("sub")), mode(&path)), (0o700, 0o600));
        assert_eq!(read_cache(&path, sys::now_ms()).unwrap().map(|c| (c.data, c.checks_queried, c.stale)), Some((Ok(None), true, false)));
        assert_eq!(fs::read_dir(dir.join("sub")).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cli_args_incomplete() {
        assert_eq!(refresh_from_cli(&[]), 0);
        assert_eq!(refresh_from_cli(&["/x".into(), "bogus".into(), "/l".into()]), 0);
    }
}
