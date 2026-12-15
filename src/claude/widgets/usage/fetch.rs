// 用量 API 取数：凭据、磁盘缓存（usage.json）、并发锁（usage.lock）与 HTTPS 请求。
// 缓存与锁沿用原版位置（`paths::ccstatusline_cache_dir`）和格式，原版与本程序交替运行时共享同一份缓存和退避状态。
// 请求调用系统 curl：token 与请求头经 stdin 的 `-K -` 配置传入，不出现在命令行参数中。
// 缓存、锁的读写失败按原版降级处理（视为未命中，写日志后忽略），请求失败映射为对应的用量错误并写日志。
// 本程序的进程之间用缓存目录的 flock 串行化“检查锁并占用”，原版进程不参与这一互斥。

use super::data::{Field, Record};
use super::{Extra, UsageError, WINDOWS, Window, WindowKind};
use crate::claude::cache;
use crate::claude::paths;
use crate::claude::status::number_value;
use crate::sys;
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// 缓存新鲜期（秒）
const CACHE_MAX_AGE: i64 = 180;
/// 请求锁与失败后的退避时长（秒）
const LOCK_MAX_AGE: i64 = 30;
/// 429 没有可用的 Retry-After 时的退避时长（秒）
const DEFAULT_RATE_LIMIT_BACKOFF: i64 = 300;
const USAGE_API_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// curl 的总时长上限；空闲超时由 `--speed-limit 1 --speed-time 5` 近似原版的 5 秒 socket 空闲超时
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 用量缓存与锁文件的位置
pub struct Store {
    pub cache_file: PathBuf,
    pub lock_file: PathBuf,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Store { cache_file: dir.join("usage.json"), lock_file: dir.join("usage.lock") }
    }

    /// 与原版共用的缓存目录
    pub fn shared() -> Self {
        Self::new(&paths::ccstatusline_cache_dir())
    }
}

/// 一次用量 API 请求的结果
#[derive(Debug, PartialEq)]
pub enum Response {
    Success(String),
    /// 429，值为退避秒数
    RateLimited(i64),
    Error,
}

// ---------- JSON 读取：字段缺失或为 null 视为 None，类型不符为 Err ----------

type Shape<T> = Result<T, ()>;

fn present<'a>(o: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    o.get(key).filter(|v| !v.is_null())
}

fn opt_num(o: &Map<String, Value>, key: &str) -> Shape<Option<f64>> {
    present(o, key).map(|v| v.as_f64().ok_or(())).transpose()
}

fn opt_str(o: &Map<String, Value>, key: &str) -> Shape<Option<String>> {
    present(o, key).map(|v| v.as_str().map(str::to_string).ok_or(())).transpose()
}

fn opt_bool(o: &Map<String, Value>, key: &str) -> Shape<Option<bool>> {
    present(o, key).map(|v| v.as_bool().ok_or(())).transpose()
}

fn parse_object(raw: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice(raw).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

// ---------- 凭据 ----------

/// `.credentials.json` 中的 `claudeAiOauth.accessToken`；文件不存在、格式不符或为空串时为 None
pub fn read_token(path: &Path) -> Option<String> {
    let o = parse_object(&fs::read(path).ok()?)?;
    let oauth = match o.get("claudeAiOauth")? {
        Value::Object(m) => m,
        _ => return None,
    };
    match oauth.get("accessToken") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// 缓存中记录的 token 指纹：sha256 十六进制前 16 位
pub fn token_hash(token: &str) -> String {
    cache::sha256_hex16(&[token.as_bytes()])
}

// ---------- 缓存文件 ----------

/// 缓存文件中超额字段的键，按写入顺序：(enabled, limit, used, utilization, currency)
const EXTRA_KEYS: [&str; 5] = ["extraUsageEnabled", "extraUsageLimit", "extraUsageUsed", "extraUsageUtilization", "extraUsageCurrency"];

/// 磁盘上的用量缓存：数据、所属凭据的指纹与修改时间（Unix 秒，向下取整）
#[derive(Debug, PartialEq)]
struct CachedUsage {
    record: Record,
    token_hash: Option<String>,
    mtime_s: i64,
}

impl CachedUsage {
    /// 读取并解析一次；文件不存在、无法读取或内容无效时为 None（与原版一样按未命中处理）
    fn load(store: &Store) -> Option<CachedUsage> {
        let mut file = fs::File::open(&store.cache_file).ok()?;
        let mtime_s = cache::mtime_ms(&file.metadata().ok()?).div_euclid(1000);
        let mut raw = Vec::new();
        file.read_to_end(&mut raw).ok()?;
        Self::parse(&raw, mtime_s)
    }

    /// `parseCachedUsageData`：13 个字段可为 null，类型不符时整个文件无效；error 只保留已知取值。
    /// tokenHash 不是字符串时视为没有
    fn parse(raw: &[u8], mtime_s: i64) -> Option<CachedUsage> {
        let o = parse_object(raw)?;
        let record = (|| -> Shape<Record> {
            let mut windows: [Window<String>; 4] = Default::default();
            for (w, spec) in windows.iter_mut().zip(&WINDOWS) {
                *w = Window { usage: opt_num(&o, spec.cache_keys.0)?, reset_at: opt_str(&o, spec.cache_keys.1)? };
            }
            let [enabled, limit, used, utilization, currency] = EXTRA_KEYS;
            let extra = Extra {
                enabled: opt_bool(&o, enabled)?,
                limit: opt_num(&o, limit)?,
                used: opt_num(&o, used)?,
                utilization: opt_num(&o, utilization)?,
                currency: opt_str(&o, currency)?,
            };
            Ok(Record { windows, extra, error: opt_str(&o, "error")?.as_deref().and_then(UsageError::from_name) })
        })()
        .ok()?;
        let token_hash = o.get("tokenHash").and_then(Value::as_str).map(str::to_string);
        Some(CachedUsage { record, token_hash, mtime_s })
    }

    /// 可以直接使用：属于当前凭据、没有 error 且满足需求
    fn usable(&self, current_hash: &str, required: &[Field]) -> bool {
        self.token_hash.as_deref() == Some(current_hash) && self.record.error.is_none() && self.record.satisfies_all(required)
    }
}

/// 写入缓存的 JSON：按原版字段顺序（逐个窗口的用量、重置时刻，然后是超额字段），省略缺失字段，最后是 tokenHash
fn serialize_cache(r: &Record, token_hash: &str) -> String {
    let mut body: Vec<String> = Vec::new();
    let mut put = |key: &str, v: Option<Value>| {
        if let Some(v) = v {
            body.push(format!("\"{key}\":{v}"));
        }
    };
    let num = |v: Option<f64>| v.map(number_value);
    let string = |v: &Option<String>| v.clone().map(Value::String);
    for (w, spec) in r.windows.iter().zip(&WINDOWS) {
        put(spec.cache_keys.0, num(w.usage));
        put(spec.cache_keys.1, string(&w.reset_at));
    }
    let e = &r.extra;
    let [enabled, limit, used, utilization, currency] = EXTRA_KEYS;
    put(enabled, e.enabled.map(Value::Bool));
    put(limit, num(e.limit));
    put(used, num(e.used));
    put(utilization, num(e.utilization));
    put(currency, string(&e.currency));
    put("tokenHash", Some(Value::String(token_hash.to_string())));
    format!("{{{}}}", body.join(","))
}

// ---------- 锁文件 ----------

/// 写锁失败时与原版一样不影响结果，只写日志：锁只用于减少并发请求
fn write_lock(store: &Store, blocked_until: i64, error: UsageError) {
    debug_assert!(error.lockable(), "{error:?} 不能记录在锁中");
    let body = format!("{{\"blockedUntil\":{blocked_until},\"error\":\"{}\"}}", error.name());
    cache::store_bytes(&store.lock_file, body.as_bytes());
}

/// 检查并占用请求锁：已有有效锁时返回它的错误，否则写入 `now+30 / timeout` 锁。
/// 检查与写入都在缓存目录的 flock 内完成，多个会话不会同时判定锁无效（包括接管过期锁）后各自请求。
/// 拿不到 flock 时与写锁失败一样只写日志，照常检查和写锁
fn acquire_lock(store: &Store, now: i64) -> Option<UsageError> {
    let _guard = lock_dir(store).inspect_err(|e| eprintln!("statusline: 锁定 {} 失败: {e}", store.lock_file.display())).ok();
    if let Some(error) = read_active_lock(store, now) {
        return Some(error);
    }
    write_lock(store, now + LOCK_MAX_AGE, UsageError::Timeout);
    None
}

/// 对锁文件所在目录加排他 flock（不存在时按 0700 创建），返回的文件关闭时释放
fn lock_dir(store: &Store) -> io::Result<fs::File> {
    let dir = store.lock_file.parent().ok_or_else(|| io::Error::other("锁文件路径没有上级目录"))?;
    cache::ensure_private_dir(dir)?;
    let guard = fs::File::open(dir)?;
    guard.lock()?;
    Ok(guard)
}

/// `readActiveUsageLock`：合法的 JSON 锁按 blockedUntil 判断（error 缺省为 timeout）；
/// 其他内容（旧格式、未知 error）按 mtime + 30 秒判断，有效时为 timeout
fn read_active_lock(store: &Store, now: i64) -> Option<UsageError> {
    if let Ok(raw) = fs::read(&store.lock_file) {
        let parsed = parse_object(&raw).and_then(|o| {
            let blocked_until = o.get("blockedUntil")?.as_f64()?;
            let error = match o.get("error") {
                None => UsageError::Timeout,
                Some(Value::String(s)) => UsageError::from_name(s).filter(|e| e.lockable())?,
                Some(_) => return None,
            };
            Some((blocked_until, error))
        });
        if let Some((blocked_until, error)) = parsed {
            return (blocked_until > now as f64).then_some(error);
        }
    }
    let mtime = fs::metadata(&store.lock_file).ok().map(|m| cache::mtime_ms(&m).div_euclid(1000))?;
    (mtime + LOCK_MAX_AGE > now).then_some(UsageError::Timeout)
}

// ---------- 取数流程 ----------

/// 不看新鲜度读取缓存（其他会话可能刚刷新过，所以重新读取）：可用时返回缓存，否则返回该错误
fn stale_or_error(store: &Store, error: UsageError, current_hash: &str, required: &[Field]) -> Record {
    match CachedUsage::load(store) {
        Some(c) if c.usable(current_hash, required) => c.record,
        _ => Record::error(error),
    }
}

/// 新鲜和过期缓存都必须先确认属于当前凭据。
pub fn fetch_usage(store: &Store, token: Option<&str>, now: i64, required: &[Field], request: impl FnOnce(&str) -> Response) -> Record {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Record::error(UsageError::NoCredentials);
    };
    let current_hash = &token_hash(token);
    if let Some(c) = CachedUsage::load(store)
        && now - c.mtime_s < CACHE_MAX_AGE
        && c.usable(current_hash, required)
    {
        return c.record;
    }
    if let Some(error) = acquire_lock(store, now) {
        return stale_or_error(store, error, current_hash, required);
    }
    let body = match request(token) {
        Response::Success(body) => body,
        Response::RateLimited(retry_after) => {
            // Retry-After 可以是任意大的数字，饱和到 i64::MAX（与原版一样长期退避）
            write_lock(store, now.saturating_add(retry_after), UsageError::RateLimited);
            return stale_or_error(store, UsageError::RateLimited, current_hash, required);
        }
        // 保留请求前写入的 timeout 锁
        Response::Error => return stale_or_error(store, UsageError::ApiError, current_hash, required),
    };
    let data = match parse_api_response(body.as_bytes()) {
        Some(d) if d.window(WindowKind::Session).usage.is_some() || d.window(WindowKind::Weekly).usage.is_some() => d,
        _ => {
            write_lock(store, now + LOCK_MAX_AGE, UsageError::ParseError);
            return stale_or_error(store, UsageError::ParseError, current_hash, required);
        }
    };
    // 与原版一样，缓存写入失败不影响本次结果
    cache::store_bytes(&store.cache_file, serialize_cache(&data, current_hash).as_bytes());
    if data.satisfies_all(required)
        && let Err(e) = fs::remove_file(&store.lock_file)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("statusline: 删除 {} 失败: {e}", store.lock_file.display());
    }
    data
}

/// 用量 API 的一个窗口：null 表示该窗口用量为 0，缺失表示未知
fn bucket(o: &Map<String, Value>, key: &str) -> Shape<Window<String>> {
    match o.get(key) {
        None => Ok(Window::default()),
        Some(Value::Null) => Ok(Window { usage: Some(0.0), reset_at: None }),
        Some(Value::Object(b)) => Ok(Window { usage: opt_num(b, "utilization")?, reset_at: opt_str(b, "resets_at")? }),
        Some(_) => Err(()),
    }
}

/// 用量 API 响应体；JSON 或结构不符时为 None
pub fn parse_api_response(body: &[u8]) -> Option<Record> {
    let o = parse_object(body)?;
    let r = (|| -> Shape<Record> {
        let mut windows: [Window<String>; 4] = Default::default();
        for (w, spec) in windows.iter_mut().zip(&WINDOWS) {
            *w = bucket(&o, spec.source_key)?;
        }
        let empty = Map::new();
        let extra = match o.get("extra_usage") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(e)) => e,
            Some(_) => return Err(()),
        };
        let extra = Extra {
            enabled: opt_bool(extra, "is_enabled")?,
            limit: opt_num(extra, "monthly_limit")?,
            used: opt_num(extra, "used_credits")?,
            utilization: opt_num(extra, "utilization")?,
            currency: opt_str(extra, "currency")?,
        };
        Ok(Record { windows, extra, error: None })
    })();
    r.ok()
}

// ---------- HTTPS 请求（系统 curl） ----------

/// `parseRetryAfterSeconds`：纯数字为秒数，否则按 HTTP 日期计算；不为正时为 None
pub fn parse_retry_after(value: &str, now_ms: i64) -> Option<i64> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        // 全是数字时只有溢出会解析失败，饱和到 i64::MAX
        let seconds = v.parse::<i64>().unwrap_or(i64::MAX);
        return (seconds > 0).then_some(seconds);
    }
    let at = super::data::parse_date(v)?;
    let seconds = (at - now_ms + 999).div_euclid(1000);
    (seconds > 0).then_some(seconds)
}

/// WHATWG URL 能解析的最低要求：以合法的 scheme 开头（原版 `new URL()` 抛错时按请求失败处理）
fn looks_like_url(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic()) && bytes.all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
}

/// curl 配置文件中的双引号字符串
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 传给 `curl -K -` 的配置：请求头与原版一致（去掉 curl 默认的 User-Agent、Accept），
/// 代理只取 `HTTPS_PROXY`；响应体之后追加状态码与 Retry-After 两行
fn curl_config(url: &str, token: &str, proxy: Option<&str>) -> String {
    let mut cfg = String::new();
    let mut line = |k: &str, v: &str| {
        cfg.push_str(k);
        cfg.push_str(" = ");
        cfg.push_str(&quote(v));
        cfg.push('\n');
    };
    line("url", url);
    line("header", &format!("Authorization: Bearer {token}"));
    line("header", "anthropic-beta: oauth-2025-04-20");
    line("header", "User-Agent:");
    line("header", "Accept:");
    line("connect-timeout", "5");
    line("speed-limit", "1");
    line("speed-time", "5");
    if let Some(p) = proxy {
        line("proxy", p);
    }
    cfg.push_str("silent\nhttp1.1\nwrite-out = \"\\n%{http_code}\\n%header{retry-after}\"\n");
    cfg
}

/// 从 curl 输出（响应体 + 状态码行 + Retry-After 行）得到请求结果
fn classify_output(stdout: &[u8], now_ms: i64) -> Response {
    let text = String::from_utf8_lossy(stdout);
    let mut tail = text.rsplitn(3, '\n');
    let (Some(retry_after), Some(code), Some(body)) = (tail.next(), tail.next(), tail.next()) else {
        return Response::Error;
    };
    match code {
        "200" if !body.is_empty() => Response::Success(body.to_string()),
        "429" => Response::RateLimited(parse_retry_after(retry_after, now_ms).unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF)),
        _ => {
            eprintln!("statusline: 用量 API 请求失败: HTTP {code}，响应体 {} 字节", body.len());
            Response::Error
        }
    }
}

/// 请求用量 API。curl 不可用、连接失败、超时、非 200/429 或 200 空响应体都算请求失败，原因写入日志
pub fn request_usage_api(token: &str, now_ms: i64) -> Response {
    let proxy = std::env::var("HTTPS_PROXY").ok().map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    // 代理地址可能含账号密码，日志不输出它的值
    if proxy.as_deref().is_some_and(|p| !looks_like_url(p)) {
        eprintln!("statusline: 用量 API 请求失败: HTTPS_PROXY 不是合法 URL");
        return Response::Error;
    }
    run_curl(&curl_config(USAGE_API_URL, token, proxy.as_deref()), now_ms)
}

fn run_curl(config: &str, now_ms: i64) -> Response {
    let mut cmd = Command::new("curl");
    // -q 必须是第一个参数：不读 ~/.curlrc
    cmd.args(["-q", "-K", "-"]);
    // 代理只由上面显式传入的 HTTPS_PROXY 决定
    for var in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"] {
        cmd.env_remove(var);
    }
    match sys::capture(&mut cmd, &sys::Options { input: Some(config.as_bytes()), ..sys::Options::timeout(REQUEST_TIMEOUT) }) {
        Ok(out) if out.status.success() => classify_output(&out.stdout, now_ms),
        // curl 的退出码说明失败原因（如 6 解析域名失败、7 连接失败、28 超时）
        Ok(out) => {
            eprintln!("statusline: 用量 API 请求失败: curl {}", out.status);
            Response::Error
        }
        Err(e) => {
            eprintln!("statusline: 用量 API 请求失败: 无法运行 curl: {e}");
            Response::Error
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::data::ExtraField;
    use super::*;
    use crate::testing::TempDir;

    fn now() -> i64 {
        sys::now_ms() / 1000
    }

    const FULL: &str = r#"{"sessionUsage":41.25,"sessionResetAt":"2100-01-01T00:00:00.000Z","weeklyUsage":9.95}"#;

    fn set_mtime(path: &Path, secs_ago: u64) {
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
    }

    #[test]
    fn token_and_hash() {
        let dir = TempDir::new("token");
        let p = dir.join(".credentials.json");
        fs::write(&p, r#"{"claudeAiOauth":{"accessToken":"fake-test-token"}}"#).unwrap();
        assert_eq!(read_token(&p).as_deref(), Some("fake-test-token"));
        assert_eq!(token_hash("fake-test-token"), "f107256e2eaaa3db");
        fs::write(&p, r#"{"claudeAiOauth":{"accessToken":""}}"#).unwrap();
        assert_eq!(read_token(&p), None);
        fs::write(&p, r#"{"claudeAiOauth":null}"#).unwrap();
        assert_eq!(read_token(&p), None);
        assert_eq!(read_token(&dir.join("missing")), None);
    }

    const SESSION: Field = Field::Usage(WindowKind::Session);
    const EXTRA_USED: Field = Field::Extra(ExtraField::Used);

    fn session(r: &Record) -> Option<f64> {
        r.window(WindowKind::Session).usage
    }

    fn parse_cached(raw: &[u8]) -> Option<Record> {
        CachedUsage::parse(raw, 0).map(|c| c.record)
    }

    #[test]
    fn cache_parsing() {
        let r = parse_cached(br#"{"sessionUsage":10,"error":"timeout","extraUsageEnabled":null}"#).unwrap();
        assert_eq!((r.window(WindowKind::Session).usage, r.error, r.extra.enabled), (Some(10.0), Some(UsageError::Timeout), None));
        assert_eq!(parse_cached(br#"{"error":"bogus"}"#).unwrap().error, None);
        assert_eq!(parse_cached(br#"{"sessionUsage":"10"}"#), None);
        assert_eq!(parse_cached(br#"{"weeklyOpusResetAt":1}"#), None);
        assert_eq!(parse_cached(br#"{"extraUsageCurrency":true}"#), None);
        assert_eq!(parse_cached(b"[1]"), None);
        assert_eq!(CachedUsage::parse(b"{}", 0).unwrap().token_hash, None);
        assert_eq!(CachedUsage::parse(br#"{"tokenHash":1}"#, 0).unwrap().token_hash, None);
        let c = CachedUsage::parse(br#"{"tokenHash":"ab","sessionUsage":1}"#, 0).unwrap();
        assert!(c.usable("ab", &[Field::Usage(WindowKind::Session)]));
        assert!(!c.usable("cd", &[Field::Usage(WindowKind::Session)]));
        assert!(!c.usable("ab", &[Field::Usage(WindowKind::Weekly)]));
        assert!(!CachedUsage::parse(br#"{"tokenHash":"ab","error":"timeout"}"#, 0).unwrap().usable("ab", &[]));
    }

    #[test]
    fn cache_serialization_round_trip() {
        let mut r = Record::default();
        r.windows[0] = Window { usage: Some(37.0), reset_at: Some("2026-12-14T15:00:00.512345+00:00".into()) };
        r.windows[1].usage = Some(12.5);
        r.extra = Extra { enabled: Some(true), currency: Some("EUR".into()), ..Extra::default() };
        let s = serialize_cache(&r, "f107256e2eaaa3db");
        assert_eq!(
            s,
            r#"{"sessionUsage":37,"sessionResetAt":"2026-12-14T15:00:00.512345+00:00","weeklyUsage":12.5,"extraUsageEnabled":true,"extraUsageCurrency":"EUR","tokenHash":"f107256e2eaaa3db"}"#
        );
        assert_eq!(parse_cached(s.as_bytes()), Some(r));
        // 全部字段：键顺序与原版写出的文件逐字节一致
        let full = r#"{"sessionUsage":41.25,"sessionResetAt":"2026-12-14T15:00:00.512345+00:00","weeklyUsage":9,"weeklyResetAt":"2026-12-20T00:00:00Z","weeklySonnetUsage":0,"weeklySonnetResetAt":"s","weeklyOpusUsage":100,"weeklyOpusResetAt":"o","extraUsageEnabled":false,"extraUsageLimit":5000,"extraUsageUsed":12.5,"extraUsageUtilization":0.25,"extraUsageCurrency":"EUR","tokenHash":"f107256e2eaaa3db"}"#;
        let parsed = CachedUsage::parse(full.as_bytes(), 0).unwrap();
        assert_eq!(parsed.token_hash.as_deref(), Some("f107256e2eaaa3db"));
        assert_eq!(serialize_cache(&parsed.record, "f107256e2eaaa3db"), full);
    }

    #[test]
    fn api_response_parsing() {
        let r = parse_api_response(
            br#"{"five_hour":{"utilization":37,"resets_at":"2026-12-14T15:00:00+00:00"},"seven_day":null,
                 "seven_day_opus":{"utilization":null},"extra_usage":{"is_enabled":true,"monthly_limit":5000,"currency":"EUR"},"x":1}"#,
        )
        .unwrap();
        assert_eq!(r.window(WindowKind::Session).usage, Some(37.0));
        assert_eq!(r.window(WindowKind::Weekly), &Window { usage: Some(0.0), reset_at: None });
        assert_eq!(r.window(WindowKind::WeeklyOpus).usage, None);
        assert_eq!(r.window(WindowKind::WeeklySonnet).usage, None);
        assert_eq!((r.extra.enabled, r.extra.limit), (Some(true), Some(5000.0)));
        assert_eq!(parse_api_response(br#"{"five_hour":{"utilization":"37"}}"#), None);
        assert_eq!(parse_api_response(b"[]"), None);
        assert_eq!(parse_api_response(b"not json"), None);
    }

    #[test]
    fn fresh_cache_skips_request() {
        let dir = TempDir::new("fresh");
        let store = Store::new(&dir);
        fs::write(&store.cache_file, serialize_cache(&parse_cached(FULL.as_bytes()).unwrap(), &token_hash("t"))).unwrap();
        let r = fetch_usage(&store, Some("t"), now(), &[SESSION], |_| unreachable!());
        assert_eq!(session(&r), Some(41.25));
        for age in [0, 86400] {
            let r = fetch_usage(&store, None, now() + age, &[SESSION], |_| unreachable!());
            assert_eq!(r, Record::error(UsageError::NoCredentials));
        }
        // 有 token 但缓存没有指纹：不使用缓存，发出请求
        fs::write(&store.cache_file, FULL).unwrap();
        let r = fetch_usage(&store, Some("t"), now(), &[SESSION], |_| Response::Error);
        assert_eq!(r, Record::error(UsageError::ApiError));
        // 请求失败后保留请求前写入的 timeout 锁
        assert_eq!(read_active_lock(&store, now()), Some(UsageError::Timeout));
    }

    #[test]
    fn stale_cache_and_locks() {
        let dir = TempDir::new("stale");
        let store = Store::new(&dir);
        let hash = token_hash("t");
        fs::write(&store.cache_file, FULL.replace('}', &format!(",\"tokenHash\":\"{hash}\"}}"))).unwrap();
        set_mtime(&store.cache_file, 1000);
        fs::write(&store.lock_file, format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, now() + 600)).unwrap();
        let other = fetch_usage(&store, Some("other"), now(), &[SESSION], |_| unreachable!());
        assert_eq!(other, Record::error(UsageError::RateLimited));
        let r = fetch_usage(&store, Some("t"), now(), &[SESSION], |_| unreachable!());
        assert_eq!(session(&r), Some(41.25));
        let r = fetch_usage(&store, Some("t"), now(), &[EXTRA_USED], |_| unreachable!());
        assert_eq!(r, Record::error(UsageError::RateLimited));
        // 旧格式锁按 mtime 计算
        fs::write(&store.lock_file, "locked").unwrap();
        assert_eq!(read_active_lock(&store, now()), Some(UsageError::Timeout));
        set_mtime(&store.lock_file, 60);
        assert_eq!(read_active_lock(&store, now()), None);
        // error 不在锁枚举内也按 mtime
        fs::write(&store.lock_file, format!(r#"{{"blockedUntil":{},"error":"api-error"}}"#, now() + 600)).unwrap();
        set_mtime(&store.lock_file, 60);
        assert_eq!(read_active_lock(&store, now()), None);
        // 过期的 JSON 锁
        fs::write(&store.lock_file, format!(r#"{{"blockedUntil":{}}}"#, now() - 5)).unwrap();
        assert_eq!(read_active_lock(&store, now()), None);
    }

    #[test]
    fn request_outcomes() {
        let dir = TempDir::new("request");
        let store = Store::new(&dir);
        let n = now();
        let r = fetch_usage(&store, Some("t"), n, &[SESSION], |_| Response::RateLimited(120));
        assert_eq!(r, Record::error(UsageError::RateLimited));
        assert_eq!(fs::read_to_string(&store.lock_file).unwrap(), format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, n + 120));
        fs::remove_file(&store.lock_file).unwrap();
        let r = fetch_usage(&store, Some("t"), n, &[SESSION], |_| Response::Success(r#"{"seven_day_opus":{"utilization":1}}"#.into()));
        assert_eq!(r, Record::error(UsageError::ParseError));
        assert_eq!(read_active_lock(&store, n), Some(UsageError::ParseError));
        fs::remove_file(&store.lock_file).unwrap();
        let body = r#"{"five_hour":{"utilization":5,"resets_at":"2100-01-01T00:00:00Z"},"seven_day":{"utilization":6}}"#;
        let r = fetch_usage(&store, Some("t"), n, &[SESSION], |token| {
            assert_eq!(token, "t");
            Response::Success(body.into())
        });
        assert_eq!((session(&r), r.window(WindowKind::Weekly).usage), (Some(5.0), Some(6.0)));
        assert!(!store.lock_file.exists());
        assert_eq!(CachedUsage::load(&store).unwrap().token_hash, Some(token_hash("t")));
        // 成功但不满足需求时保留锁
        let r = fetch_usage(&store, Some("u"), n, &[EXTRA_USED], |_| Response::Success(body.into()));
        assert_eq!(session(&r), Some(5.0));
        assert!(store.lock_file.exists());
    }

    #[test]
    fn huge_retry_after_saturates() {
        let dir = TempDir::new("retry-max");
        let store = Store::new(&dir);
        let n = now();
        assert_eq!(parse_retry_after("99999999999999999999999", n * 1000), Some(i64::MAX));
        let r = fetch_usage(&store, Some("t"), n, &[SESSION], |_| Response::RateLimited(i64::MAX));
        assert_eq!(r, Record::error(UsageError::RateLimited));
        assert_eq!(fs::read_to_string(&store.lock_file).unwrap(), format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, i64::MAX));
        assert_eq!(read_active_lock(&store, n + 1_000_000), Some(UsageError::RateLimited));
    }

    #[test]
    fn concurrent_sessions_take_expired_lock_once() {
        let dir = TempDir::new("race");
        let store = Store::new(&dir);
        let n = now();
        // 过期锁：每个会话都会尝试接管
        fs::write(&store.lock_file, format!(r#"{{"blockedUntil":{}}}"#, n - 5)).unwrap();
        let barrier = std::sync::Barrier::new(16);
        let acquired: usize = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        acquire_lock(&store, n).is_none()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap() as usize).sum()
        });
        assert_eq!(acquired, 1);
        assert_eq!(read_active_lock(&store, n), Some(UsageError::Timeout));
        // 锁目录不存在时自动创建
        let missing = Store::new(&dir.join("new"));
        assert_eq!(acquire_lock(&missing, n), None);
        assert_eq!(acquire_lock(&missing, n), Some(UsageError::Timeout));
    }

    #[test]
    fn curl_output_classification() {
        let now_ms = 1_767_225_600_000;
        assert_eq!(classify_output(b"{\"a\":1}\n200\n", now_ms), Response::Success("{\"a\":1}".into()));
        assert_eq!(classify_output(b"\n200\n", now_ms), Response::Error);
        assert_eq!(classify_output(b"x\n429\n120", now_ms), Response::RateLimited(120));
        assert_eq!(classify_output(b"x\n429\n", now_ms), Response::RateLimited(300));
        assert_eq!(classify_output(b"x\n429\nThu, 01 Jan 2026 00:01:00 GMT", now_ms), Response::RateLimited(60));
        assert_eq!(classify_output(b"x\n500\n", now_ms), Response::Error);
        assert_eq!(classify_output(b"", now_ms), Response::Error);
        assert_eq!(parse_retry_after(" 0 ", now_ms), None);
        assert_eq!(parse_retry_after("Thu, 01 Jan 2026 00:00:00 GMT", now_ms), None);
    }

    #[test]
    fn curl_config_quoting() {
        let cfg = curl_config(USAGE_API_URL, "a\"b", Some("http://127.0.0.1:9"));
        assert!(cfg.contains("header = \"Authorization: Bearer a\\\"b\"\n"));
        assert!(cfg.contains("proxy = \"http://127.0.0.1:9\"\n"));
        assert!(looks_like_url("http://127.0.0.1:9"));
        assert!(!looks_like_url("::not a url::"));
    }

    /// 本机 HTTP 服务：回应一次请求并返回收到的请求头
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/oauth/usage", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                head.push_str(&line);
            }
            (&stream).write_all(response.as_bytes()).unwrap();
            head
        });
        (url, handle)
    }

    #[test]
    fn curl_round_trip() {
        let now_ms = 1_767_225_600_000;
        let (url, server) =
            serve_once("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert_eq!(run_curl(&curl_config(&url, "fake-test-token", None), now_ms), Response::RateLimited(120));
        let head = server.join().unwrap();
        assert!(head.starts_with("GET /api/oauth/usage HTTP/1.1\r\n"));
        assert!(head.contains("Authorization: Bearer fake-test-token\r\n"));
        assert!(head.contains("anthropic-beta: oauth-2025-04-20\r\n"));
        assert!(!head.contains("User-Agent") && !head.contains("Accept"));

        let (url, server) = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"five_hour\":null}");
        assert_eq!(run_curl(&curl_config(&url, "t", None), now_ms), Response::Success("{\"five_hour\":null}".into()));
        server.join().unwrap();

        let (url, server) = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert_eq!(run_curl(&curl_config(&url, "t", None), now_ms), Response::Error);
        server.join().unwrap();

        // 连接被拒绝：curl 非零退出
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(run_curl(&curl_config(&format!("http://127.0.0.1:{port}/"), "t", None), now_ms), Response::Error);
    }
}
