// PR/MR 与 CI 状态：渲染时只读缓存，缺失或过期时启动后台子进程（自身可执行文件）通过 gh/glab 刷新。
// 成功结果兼容 ccstatusline 的缓存。失败单独记录，退避期间显示不可用。
// 子进程的 stderr 是 `<本程序缓存目录>/git-review.log`，刷新失败的原因写在这里。

use super::REVIEW_REFRESH_FLAG;
use super::remote::parse_remote_url;
use super::repo::{Repo, RepoOptions};
use crate::claude::fmt::{self, is_js_space};
use crate::claude::status::number_value;
use crate::claude::{cache, paths};
use crate::progress::FileStamp;
use crate::sys;
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

/// 缓存超过 30 秒视为过期
const CACHE_TTL_MS: i64 = 30_000;
const CLI_TIMEOUT: Duration = Duration::from_millis(5000);
/// 刷新锁超过 30 秒视为遗留，可以删除重建
const LOCK_STALE_MS: i64 = 30_000;
const TITLE_MAX_UNITS: usize = 30;
const GH_METADATA_FIELDS: &str = "url,number,title,state,reviewDecision";
const GH_CHECKS_FIELDS: &str = "url,number,title,state,reviewDecision,statusCheckRollup";
/// 刷新子进程的日志文件名（在本程序缓存目录下）
const LOG_FILE: &str = "git-review.log";
/// 日志超过此大小时，下次打开先清空
const LOG_MAX_BYTES: u64 = 64 * 1024;

/// 代码托管平台（及其 CLI）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Gh,
    Glab,
}

impl Provider {
    /// 主机名看不出平台时，按此顺序探测已登录的 CLI
    const ALL_ORDERED: [Provider; 2] = [Provider::Glab, Provider::Gh];

    /// CLI 命令名，也是缓存中 `provider` 的取值
    pub fn cli(self) -> &'static str {
        match self {
            Provider::Gh => "gh",
            Provider::Glab => "glab",
        }
    }

    fn from_cli(name: &str) -> Option<Provider> {
        Self::ALL_ORDERED.into_iter().find(|p| p.cli() == name)
    }

    pub fn noun(self) -> &'static str {
        match self {
            Provider::Gh => "PR",
            Provider::Glab => "MR",
        }
    }

    /// 主机名含 github 或 gitlab 时的平台
    fn from_host(host: &str) -> Option<Provider> {
        if host.contains("github") {
            Some(Provider::Gh)
        } else if host.contains("gitlab") {
            Some(Provider::Glab)
        } else {
            None
        }
    }

    /// `pr view` / `mr view` 的参数。指定发起刷新时的分支，保留 CLI 按当前仓库选择默认远程的行为
    fn view_args(self, branch: Option<&str>, include_checks: bool) -> Vec<&str> {
        let mut args = match self {
            Provider::Gh => vec!["pr", "view", "--json", if include_checks { GH_CHECKS_FIELDS } else { GH_METADATA_FIELDS }],
            Provider::Glab => vec!["mr", "view", "--output", "json"],
        };
        if let Some(branch) = branch {
            args.extend(["--", branch]);
        }
        args
    }

    /// CLI 输出的 PR/MR；缺少编号或 URL 时报错。glab 的 state 换成 gh 的写法，没有评审结论与 CI
    fn parse(self, p: &Value) -> Result<ReviewData, String> {
        let (number_key, url_key) = match self {
            Provider::Gh => ("number", "url"),
            Provider::Glab => ("iid", "web_url"),
        };
        let (Some(number), Some(url)) = (p.get(number_key).and_then(Value::as_f64), p.get(url_key).and_then(Value::as_str)) else {
            return Err(format!("{} 缺少 {number_key} 或 {url_key}", self.cli()));
        };
        let (state, review_decision, checks) = match self {
            Provider::Gh => (str_field(p, "state"), str_field(p, "reviewDecision"), compute_rollup(p.get("statusCheckRollup"))),
            Provider::Glab => (p.get("state").and_then(Value::as_str).map(map_glab_state).unwrap_or_default(), String::new(), None),
        };
        Ok(ReviewData { number, url: url.to_string(), title: str_field(p, "title"), state, review_decision, provider: Some(self), checks })
    }
}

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
    /// 旧缓存可能没有，未知的取值也视为没有
    pub provider: Option<Provider>,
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
    if title.encode_utf16().count() <= TITLE_MAX_UNITS {
        return title.to_string();
    }
    format!("{}…", fmt::utf16_truncate(title, (TITLE_MAX_UNITS - 1) as f64))
}

fn cache_dir() -> PathBuf {
    paths::ccstatusline_cache_dir().join("git-review")
}

/// 缓存文件：`git-review-<sha256(cwd NUL ref) 前 16 位>.json`
fn cache_path(cwd: &str, reference: &str) -> PathBuf {
    cache_dir().join(format!("git-review-{}.json", cache::sha256_hex16(&[cwd.as_bytes(), b"\0", reference.as_bytes()])))
}

fn lock_path(cache_path: &Path) -> PathBuf {
    let mut s = cache_path.as_os_str().to_owned();
    s.push(".lock");
    PathBuf::from(s)
}

type Lookup = Result<Option<ReviewData>, String>;

#[derive(Debug)]
pub enum ReviewStatus {
    Pending,
    Ready(Option<ReviewData>),
    Unavailable,
}

#[derive(Clone)]
struct Cached {
    data: Lookup,
    checks_queried: bool,
    stamp: FileStamp,
}

impl Cached {
    fn stale(&self, now_ms: i64) -> bool {
        now_ms - self.stamp.mtime_ms() > CACHE_TTL_MS
    }
}

#[derive(Default)]
pub(super) struct Memory {
    last: Option<(PathBuf, Cached)>,
    error: Option<(String, String)>,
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
        provider: v.get("provider").and_then(Value::as_str).and_then(Provider::from_cli),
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
fn read_cache(path: &Path) -> io::Result<Option<Cached>> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let stamp = FileStamp::of(&file.metadata()?);
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let content = content.trim_matches(is_js_space);
    if let Some((data, checks_queried)) = decode(content) {
        return Ok(Some(Cached { data: Ok(data), checks_queried, stamp }));
    }
    if let Ok(failure) = serde_json::from_str::<Value>(content)
        && failure["version"] == 2
        && let Some(reason) = failure["error"].as_str()
    {
        return Ok(Some(Cached { data: Err(reason.to_owned()), checks_queried: true, stamp }));
    }
    Ok(None)
}

fn load(path: &Path, memory: Option<&mut Memory>) -> io::Result<Option<Cached>> {
    let Some(memory) = memory else { return read_cache(path) };
    if let Some((key, cached)) = &memory.last
        && key == path
        && FileStamp::read(path)? == Some(cached.stamp)
    {
        return Ok(Some(cached.clone()));
    }
    let cached = read_cache(path)?;
    memory.last = cached.as_ref().map(|c| (path.to_owned(), c.clone()));
    Ok(cached)
}

/// 缓存缺失、过期或缺少 checks 时安排后台刷新。命中内存也要重新判断有效期和所需字段。
pub(super) fn get_cached(
    cwd: &str,
    reference: &str,
    include_checks: bool,
    now_ms: i64,
    log_dir: &Path,
    mut memory: Option<&mut Memory>,
) -> ReviewStatus {
    let path = cache_path(cwd, reference);
    let result = load(&path, memory.as_deref_mut()).map_err(|e| format!("读取 {} 失败: {e}", path.display())).and_then(|cached| {
        let fresh = cached.filter(|c| !c.stale(now_ms));
        if fresh.as_ref().is_none_or(|c| include_checks && !c.checks_queried) {
            schedule_refresh(cwd, reference, &path, include_checks, now_ms, log_dir)?;
        }
        fresh.map_or(Ok(ReviewStatus::Pending), |c| c.data.map(ReviewStatus::Ready))
    });
    match result {
        Ok(status) => {
            if let Some(m) = memory {
                m.error = None;
            }
            status
        }
        Err(error) => {
            if memory.as_ref().and_then(|m| m.error.as_ref()).is_none_or(|(r, e)| r != reference || e != &error) {
                eprintln!("statusline: PR 查询失败: {error}");
                if let Some(m) = memory {
                    m.error = Some((reference.to_string(), error));
                }
            }
            ReviewStatus::Unavailable
        }
    }
}

/// 建刷新锁（O_EXCL），只有他人持锁时才跳过刷新。
fn create_lock(cache_path: &Path, now_ms: i64) -> io::Result<Option<PathBuf>> {
    cache::ensure_private_dir(&cache_dir())?;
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
        if now_ms - cache::mtime_ms(&meta) <= LOCK_STALE_MS {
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
/// 子进程的 stderr 由这里打开的日志文件承接，不继承 Claude Code 的 stderr 管道
fn schedule_refresh(
    cwd: &str,
    reference: &str,
    cache_path: &Path,
    include_checks: bool,
    now_ms: i64,
    log_dir: &Path,
) -> Result<(), String> {
    let Some(lock) = create_lock(cache_path, now_ms).map_err(|e| format!("创建刷新锁失败: {e}"))? else {
        return Ok(());
    };
    let mode = if include_checks { "checks" } else { "metadata" };
    let spawned = open_log(log_dir).map_err(|e| format!("打开刷新日志失败: {e}")).and_then(|log| {
        std::env::current_exe()
            .and_then(|exe| sys::spawn_detached(Command::new(exe).arg(REVIEW_REFRESH_FLAG).arg(cwd).arg(mode).arg(reference), log.into()))
            .map_err(|e| format!("无法启动刷新进程: {e}"))
    });
    if let Err(e) = spawned {
        let _ = fs::remove_file(&lock);
        return Err(e);
    }
    Ok(())
}

/// 刷新日志 `<dir>/git-review.log`：0600、追加写；已超过 [`LOG_MAX_BYTES`] 时先清空
fn open_log(dir: &Path) -> io::Result<fs::File> {
    cache::ensure_private_dir(dir)?;
    let path = dir.join(LOG_FILE);
    let file = fs::OpenOptions::new().append(true).create(true).mode(0o600).open(&path)?;
    if file.metadata()?.len() > LOG_MAX_BYTES {
        file.set_len(0)?;
    }
    Ok(file)
}

// ---------- 后台刷新子进程 ----------

/// 刷新子进程入口，`args` 是标志之后的参数：`<cwd> <metadata|checks> <branch:名字|head:短sha>`。
/// 返回退出码：成功 0，刷新失败 1；参数格式不对时与原版一样什么也不做、退出码 0。失败原因写在 stderr（即刷新日志）
pub(crate) fn refresh_from_cli(args: &[String]) -> ExitCode {
    let parsed = match args {
        [cwd, mode, reference, ..]
            if !cwd.is_empty()
                && (mode == "metadata" || mode == "checks")
                && (reference.starts_with("branch:") || reference.starts_with("head:")) =>
        {
            Some((cwd, mode == "checks", reference))
        }
        _ => None,
    };
    let Some((cwd, include_checks, reference)) = parsed else {
        eprintln!("statusline: PR 刷新参数无效: {args:?}");
        return ExitCode::SUCCESS;
    };
    let path = cache_path(cwd, reference);
    // 刷新不读写 git 的持久缓存，每个 git 命令都现查
    let repo = Repo::open(
        Some(cwd.clone()),
        RepoOptions { ttl_ms: 0.0, status_planned: false, now_ms: sys::now_ms(), cache_dir: None, memory: None },
    );
    let result = fetch(&repo, reference, &path, include_checks);
    if let Err(e) = fs::remove_file(lock_path(&path))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("statusline: 删除 PR 刷新锁失败: {e}");
    }
    if let Err(e) = result {
        eprintln!("statusline: 刷新 PR 失败: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `ssh -G -- <host>` 中的 hostname（SSH 别名解析），失败时用原主机名。
/// `--` 使以 `-` 开头的主机名（来自 remote URL）不会被当作 ssh 选项
fn resolve_ssh_alias(host: &str) -> String {
    if let Ok(c) = sys::capture(Command::new("ssh").args(["-G", "--", host]), &sys::Options::timeout(CLI_TIMEOUT))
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
    if !is_ssh || Provider::from_host(&host).is_some() { host } else { resolve_ssh_alias(&host) }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
    Some(left.clamp(Duration::from_millis(1), CLI_TIMEOUT))
}

fn cli_authed(provider: Provider, host: &str) -> bool {
    sys::capture(Command::new(provider.cli()).args(["auth", "status", "--hostname", host]), &sys::Options::timeout(CLI_TIMEOUT))
        .is_ok_and(|c| c.status.success())
}

/// 依次尝试的平台：没有 origin 时 gh、glab；主机名能看出平台时只用它；否则只用已登录该主机的 CLI
fn provider_candidates(host: Option<&str>) -> Vec<Provider> {
    let Some(host) = host else {
        return vec![Provider::Gh, Provider::Glab];
    };
    if let Some(p) = Provider::from_host(host) {
        return vec![p];
    }
    Provider::ALL_ORDERED.into_iter().filter(|&p| cli_authed(p, host)).collect()
}

/// 只有明确的无结果响应才清空旧 PR。错误信息只保留退出状态，不复制可能带有凭据的 CLI 输出。
fn query_json(
    provider: Provider,
    cwd: &str,
    branch: Option<&str>,
    include_checks: bool,
    deadline: Instant,
) -> Result<Option<Value>, String> {
    let cli = provider.cli();
    let timeout = remaining(deadline).ok_or_else(|| format!("{cli} 超时"))?;
    let mut cmd = Command::new(cli);
    cmd.args(provider.view_args(branch, include_checks)).current_dir(cwd).env("LC_ALL", "C").env("GH_PROMPT_DISABLED", "1");
    let c = sys::capture(&mut cmd, &sys::Options { stderr: true, ..sys::Options::timeout(timeout) }).map_err(|e| format!("{cli}: {e}"))?;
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
        if provider == Provider::Gh
            && include_checks
            && (err.contains("statuscheckrollup") || err.contains("resource not accessible by integration"))
        {
            return query_json(provider, cwd, branch, false, deadline);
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

fn map_glab_state(state: &str) -> String {
    match state {
        "opened" => "OPEN".into(),
        "closed" => "CLOSED".into(),
        "merged" => "MERGED".into(),
        "locked" => "LOCKED".into(),
        other => other.to_uppercase(),
    }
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
        provider: d.provider.map(Provider::cli),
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

/// 依次询问候选平台，第一个给出结果（含“没有 PR”）的为准；查询或解析都失败时返回最后一个失败原因
fn query_review(repo: &Repo, reference: &str, include_checks: bool) -> Lookup {
    // 远程 URL 可能含凭据，只用来取主机名
    let origin_url = repo.remote_url("origin").map_err(|e| e.to_string())?;
    let host = origin_url.as_deref().and_then(|url| parse_remote_url(url).map(|info| effective_host(url, &info.host)));
    let deadline = Instant::now() + CLI_TIMEOUT;
    let cwd = repo.cwd();
    let branch = reference.strip_prefix("branch:");
    let mut failure = "未找到可用的 PR 查询工具".to_string();
    for provider in provider_candidates(host.as_deref()) {
        match query_json(provider, &cwd, branch, include_checks, deadline).and_then(|v| v.map(|v| provider.parse(&v)).transpose()) {
            Ok(data) => return Ok(data),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

fn fetch(repo: &Repo, reference: &str, path: &Path, include_checks: bool) -> Result<(), String> {
    if let Some(c) = read_cache(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?
        && !c.stale(sys::now_ms())
        && (!include_checks || c.checks_queried)
    {
        return Ok(());
    }
    let result = query_review(repo, reference, include_checks);
    // detached HEAD 的结果只对发起时的提交有效：查询期间 HEAD 变了（换了提交或切到分支）就不写缓存
    if reference.starts_with("head:") && repo.review_ref().map_err(|e| e.to_string())? != reference {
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
        assert_eq!((d.number, d.title.as_str(), d.provider), (42.0, "t", Some(Provider::Gh)));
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
            provider: Some(Provider::Gh),
            checks: None,
        };
        let s = encode(Some(&d), false);
        assert_eq!(
            s,
            r#"{"version":1,"data":{"number":42,"url":"u","title":"t","state":"OPEN","reviewDecision":"","provider":"gh"},"checksQueried":false}"#
        );
        assert_eq!(decode(&s), Some((Some(d.clone()), false)));
        let glab = ReviewData { provider: Some(Provider::Glab), ..d.clone() };
        assert!(encode(Some(&glab), true).contains(r#""provider":"glab""#));
        assert_eq!(decode(&encode(Some(&glab), true)), Some((Some(glab), true)));
        // 未知的 provider 按没有处理（名词改由 URL 判断）；没有 provider 时不写这个键
        let (unknown, _) = decode(r#"{"number":42,"url":"u","title":"t","state":"OPEN","provider":"bitbucket"}"#).unwrap();
        assert_eq!(unknown.unwrap().provider, None);
        let none = ReviewData { provider: None, ..d };
        assert!(!encode(Some(&none), false).contains("provider"));
        assert_eq!(encode(None, false), r#"{"version":1,"data":null,"checksQueried":true}"#);
        assert_eq!(map_glab_state("opened"), "OPEN");
        assert_eq!(map_glab_state("draft"), "DRAFT");
    }

    #[test]
    fn providers() {
        assert_eq!(Provider::from_host("github.example.com"), Some(Provider::Gh));
        assert_eq!(Provider::from_host("gitlab.com"), Some(Provider::Glab));
        assert_eq!(Provider::from_host("code.example.com"), None);
        assert_eq!(provider_candidates(None), [Provider::Gh, Provider::Glab]);
        assert_eq!(provider_candidates(Some("gitlab.example.com")), [Provider::Glab]);
        assert_eq!((Provider::Gh.noun(), Provider::Glab.noun()), ("PR", "MR"));
        assert_eq!(Provider::Gh.view_args(Some("main"), true), ["pr", "view", "--json", GH_CHECKS_FIELDS, "--", "main"]);
        assert_eq!(Provider::Gh.view_args(None, false), ["pr", "view", "--json", GH_METADATA_FIELDS]);
        assert_eq!(Provider::Glab.view_args(Some("-x"), true), ["mr", "view", "--output", "json", "--", "-x"]);

        let gh = Provider::Gh
            .parse(&json!({"number":7,"url":"u","state":"OPEN","reviewDecision":"APPROVED","statusCheckRollup":[{"state":"SUCCESS"}]}));
        let gh = gh.unwrap();
        assert_eq!((gh.state.as_str(), gh.review_decision.as_str(), gh.provider), ("OPEN", "APPROVED", Some(Provider::Gh)));
        assert_eq!(gh.checks.unwrap().state, "passing");
        let mr = Provider::Glab.parse(&json!({"iid":3,"web_url":"w","title":"t","state":"merged","reviewDecision":"APPROVED"})).unwrap();
        assert_eq!((mr.number, mr.url.as_str(), mr.state.as_str(), mr.review_decision.as_str()), (3.0, "w", "MERGED", ""));
        assert_eq!(Provider::Glab.parse(&json!({"number":3,"url":"u"})), Err("glab 缺少 iid 或 web_url".into()));
        assert_eq!(Provider::Gh.parse(&json!({"number":"3","url":"u"})), Err("gh 缺少 number 或 url".into()));
    }

    #[test]
    fn refresh_log_private_and_bounded() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::TempDir::new("review-log");
        let logs = dir.join("statusline");
        let path = logs.join(LOG_FILE);
        open_log(&logs).unwrap().write_all(b"one\n").unwrap();
        open_log(&logs).unwrap().write_all(b"two\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&logs), mode(&path)), (0o700, 0o600));
        // 超过上限的旧日志在打开时清空
        fs::write(&path, vec![b'x'; LOG_MAX_BYTES as usize + 1]).unwrap();
        open_log(&logs).unwrap().write_all(b"new\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[test]
    fn memory_cache_keeps_file_expiry_and_observes_deletion() {
        let dir = crate::testing::TempDir::new("review-memory");
        let path = dir.write("review.json", r#"{"number":9,"url":"x"}"#);
        let mut memory = Memory::default();
        let mut read = || load(&path, Some(&mut memory)).unwrap();
        let written = cache::mtime_ms(&path.metadata().unwrap());
        let first = read().unwrap();
        assert!(!first.checks_queried);
        assert!(!first.stale(written + 30_000));
        assert!(read().unwrap().stale(written + 30_001));
        fs::remove_file(&path).unwrap();
        assert!(read().is_none());
        cache::write_atomic(&path, encode(None, true).as_bytes()).unwrap();
        let next = read().unwrap();
        assert_eq!((next.data, next.checks_queried), (Ok(None), true));
    }

    #[test]
    fn cache_written_atomically_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testing::TempDir::new("review");
        let path = dir.join("sub/git-review-x.json");
        cache::write_atomic(&path, encode(None, false).as_bytes()).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir.join("sub")), mode(&path)), (0o700, 0o600));
        assert_eq!(read_cache(&path).unwrap().map(|c| (c.stale(sys::now_ms()), c.data, c.checks_queried)), Some((false, Ok(None), true)));
        assert_eq!(fs::read_dir(dir.join("sub")).unwrap().count(), 1);
    }

    #[test]
    fn cli_args_malformed() {
        // 参数不对时什么也不做（不查询、不写缓存），退出码 0 与原版一致
        assert_eq!(refresh_from_cli(&[]), ExitCode::SUCCESS);
        assert_eq!(refresh_from_cli(&["/x".into(), "bogus".into(), "branch:main".into()]), ExitCode::SUCCESS);
        assert_eq!(refresh_from_cli(&["/x".into(), "checks".into(), "/l".into()]), ExitCode::SUCCESS);
        assert_eq!(refresh_from_cli(&["".into(), "checks".into(), "branch:main".into()]), ExitCode::SUCCESS);
    }
}
