// 用量数据的中间形态与取数决策：stdin rate_limits 的转换、各 widget 的字段需求、
// 与用量 API（及其缓存）结果的合并。重置时刻在这一层保持原始字符串，最后才解析成毫秒，
// 这样“字段是否存在”的判断与原版一致（无法解析的字符串也算存在）。

use super::{Kind, UsageData, UsageError};
use crate::claude::context::RenderError;
use crate::claude::settings::Settings;
use crate::claude::status::{RateLimitPeriod, RateLimits};
use crate::claude::time;
use crate::claude::widgets::{Widget, transcript};

/// 用量数据字段（原版 13 个数据字段，顺序即缓存文件中的键顺序）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    SessionUsage,
    SessionResetAt,
    WeeklyUsage,
    WeeklyResetAt,
    WeeklySonnetUsage,
    WeeklySonnetResetAt,
    WeeklyOpusUsage,
    WeeklyOpusResetAt,
    ExtraUsageEnabled,
    ExtraUsageLimit,
    ExtraUsageUsed,
    ExtraUsageUtilization,
    ExtraUsageCurrency,
}

impl Field {
    pub const ALL: [Field; 13] = {
        use Field::*;
        [
            SessionUsage,
            SessionResetAt,
            WeeklyUsage,
            WeeklyResetAt,
            WeeklySonnetUsage,
            WeeklySonnetResetAt,
            WeeklyOpusUsage,
            WeeklyOpusResetAt,
            ExtraUsageEnabled,
            ExtraUsageLimit,
            ExtraUsageUsed,
            ExtraUsageUtilization,
            ExtraUsageCurrency,
        ]
    };
}

/// 取数与合并阶段的用量数据（字段语义同原版 UsageData，重置时刻为原始字符串）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    pub session_usage: Option<f64>,
    pub session_reset_at: Option<String>,
    pub weekly_usage: Option<f64>,
    pub weekly_reset_at: Option<String>,
    pub weekly_sonnet_usage: Option<f64>,
    pub weekly_sonnet_reset_at: Option<String>,
    pub weekly_opus_usage: Option<f64>,
    pub weekly_opus_reset_at: Option<String>,
    pub extra_usage_enabled: Option<bool>,
    pub extra_usage_limit: Option<f64>,
    pub extra_usage_used: Option<f64>,
    pub extra_usage_utilization: Option<f64>,
    pub extra_usage_currency: Option<String>,
    pub error: Option<UsageError>,
}

impl Record {
    pub fn error(error: UsageError) -> Self {
        Record { error: Some(error), ..Record::default() }
    }

    /// `data[field] !== undefined`
    pub fn has(&self, field: Field) -> bool {
        use Field::*;
        match field {
            SessionUsage => self.session_usage.is_some(),
            SessionResetAt => self.session_reset_at.is_some(),
            WeeklyUsage => self.weekly_usage.is_some(),
            WeeklyResetAt => self.weekly_reset_at.is_some(),
            WeeklySonnetUsage => self.weekly_sonnet_usage.is_some(),
            WeeklySonnetResetAt => self.weekly_sonnet_reset_at.is_some(),
            WeeklyOpusUsage => self.weekly_opus_usage.is_some(),
            WeeklyOpusResetAt => self.weekly_opus_reset_at.is_some(),
            ExtraUsageEnabled => self.extra_usage_enabled.is_some(),
            ExtraUsageLimit => self.extra_usage_limit.is_some(),
            ExtraUsageUsed => self.extra_usage_used.is_some(),
            ExtraUsageUtilization => self.extra_usage_utilization.is_some(),
            ExtraUsageCurrency => self.extra_usage_currency.is_some(),
        }
    }

    /// 是否有任一数据字段
    fn has_any(&self) -> bool {
        Field::ALL.iter().any(|&f| self.has(f))
    }

    /// 缓存或 API 结果能否满足需求（`hasRequiredUsageField`）：重置时刻在对应用量存在时视为满足
    /// （窗口无用量时 API 的 resets_at 可能为 null）；extraUsageEnabled 存在时超额明细视为满足
    pub fn satisfies(&self, field: Field) -> bool {
        use Field::*;
        if self.has(field) {
            return true;
        }
        let sentinel = match field {
            SessionResetAt => Some(SessionUsage),
            WeeklyResetAt => Some(WeeklyUsage),
            WeeklySonnetResetAt => Some(WeeklySonnetUsage),
            WeeklyOpusResetAt => Some(WeeklyOpusUsage),
            _ => None,
        };
        if sentinel.is_some_and(|s| self.has(s)) {
            return true;
        }
        self.extra_usage_enabled.is_some() && matches!(field, ExtraUsageLimit | ExtraUsageUsed | ExtraUsageUtilization)
    }

    pub fn satisfies_all(&self, fields: &[Field]) -> bool {
        fields.iter().all(|&f| self.satisfies(f))
    }

    /// `mergeUsageData`：API 数据打底，rate_limits 中存在的字段覆盖，保留 API 的 error
    fn merge(rate_limits: Option<Record>, api: Record) -> Record {
        let Some(rl) = rate_limits else {
            return api;
        };
        Record {
            session_usage: rl.session_usage.or(api.session_usage),
            session_reset_at: rl.session_reset_at.or(api.session_reset_at),
            weekly_usage: rl.weekly_usage.or(api.weekly_usage),
            weekly_reset_at: rl.weekly_reset_at.or(api.weekly_reset_at),
            weekly_sonnet_usage: rl.weekly_sonnet_usage.or(api.weekly_sonnet_usage),
            weekly_sonnet_reset_at: rl.weekly_sonnet_reset_at.or(api.weekly_sonnet_reset_at),
            weekly_opus_usage: rl.weekly_opus_usage.or(api.weekly_opus_usage),
            weekly_opus_reset_at: rl.weekly_opus_reset_at.or(api.weekly_opus_reset_at),
            extra_usage_enabled: rl.extra_usage_enabled.or(api.extra_usage_enabled),
            extra_usage_limit: rl.extra_usage_limit.or(api.extra_usage_limit),
            extra_usage_used: rl.extra_usage_used.or(api.extra_usage_used),
            extra_usage_utilization: rl.extra_usage_utilization.or(api.extra_usage_utilization),
            extra_usage_currency: rl.extra_usage_currency.or(api.extra_usage_currency),
            error: api.error,
        }
    }

    /// 转成渲染用的 UsageData：重置时刻按 `Date.parse` 的规则解析，空串与无法解析的值为 None
    pub fn into_usage_data(self) -> UsageData {
        UsageData {
            session_usage: self.session_usage,
            session_reset_at: self.session_reset_at.as_deref().and_then(parse_date),
            weekly_usage: self.weekly_usage,
            weekly_reset_at: self.weekly_reset_at.as_deref().and_then(parse_date),
            weekly_sonnet_usage: self.weekly_sonnet_usage,
            weekly_sonnet_reset_at: self.weekly_sonnet_reset_at.as_deref().and_then(parse_date),
            weekly_opus_usage: self.weekly_opus_usage,
            weekly_opus_reset_at: self.weekly_opus_reset_at.as_deref().and_then(parse_date),
            extra_usage_enabled: self.extra_usage_enabled,
            extra_usage_limit: self.extra_usage_limit,
            extra_usage_used: self.extra_usage_used,
            extra_usage_utilization: self.extra_usage_utilization,
            extra_usage_currency: self.extra_usage_currency,
            error: self.error,
        }
    }
}

/// `Date.parse` 的常见形式：ISO 8601（含空格分隔、无冒号偏移）与 RFC 1123（HTTP 日期）
pub fn parse_date(s: &str) -> Option<i64> {
    time::parse_iso(s).or_else(|| parse_http_date(s))
}

/// RFC 1123 / IMF-fixdate：`Sun, 06 Nov 1994 08:49:37 GMT`（星期可省略，时区只接受 GMT/UTC/Z）
pub fn parse_http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let s = s.trim();
    let s = match s.split_once(',') {
        Some((_, rest)) => rest,
        None => s,
    };
    let mut it = s.split_ascii_whitespace();
    let day: i64 = it.next()?.parse().ok()?;
    let month_name = it.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == month_name)? as u32 + 1;
    let year: i64 = it.next()?.parse().ok()?;
    let mut hms = it.next()?.split(':');
    let (h, m, sec): (i64, i64, i64) = (hms.next()?.parse().ok()?, hms.next()?.parse().ok()?, hms.next().unwrap_or("0").parse().ok()?);
    if hms.next().is_some() || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    match it.next() {
        None => {}
        Some(z) if z.eq_ignore_ascii_case("gmt") || z.eq_ignore_ascii_case("utc") || z.eq_ignore_ascii_case("z") => {}
        Some(_) => return None,
    }
    if it.next().is_some() {
        return None;
    }
    let date = time::parse_iso(&format!("{year:04}-{month:02}-{day:02}"))?;
    Some(date + ((h * 60 + m) * 60 + sec) * 1000)
}

/// `epochSecondsToIsoString`：`new Date(s * 1000).toISOString()`；超出 Date 范围时原版抛 RangeError 中止整个进程
fn epoch_seconds_to_iso(seconds: Option<Option<f64>>, path: &str) -> Result<Option<String>, RenderError> {
    let Some(Some(s)) = seconds else {
        return Ok(None);
    };
    let ms = s * 1000.0;
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err(RenderError::new(format!("rate_limits.{path}.resets_at 超出时间范围: {s}")));
    }
    Ok(Some(time::to_iso(ms.trunc() as i64)))
}

fn period_usage(p: Option<&RateLimitPeriod>) -> Option<f64> {
    p.and_then(|p| p.used_percentage.flatten())
}

/// 可为 null 的周期（sonnet/opus）：null 表示用量 0
fn nullable_period_usage(p: &Option<Option<RateLimitPeriod>>) -> Option<f64> {
    match p {
        Some(None) => Some(0.0),
        Some(Some(p)) => p.used_percentage.flatten(),
        None => None,
    }
}

/// `extractUsageDataFromRateLimits`：没有任何字段时为 None
pub fn from_rate_limits(rate_limits: Option<&RateLimits>) -> Result<Option<Record>, RenderError> {
    let Some(rl) = rate_limits else {
        return Ok(None);
    };
    let resets = |p: Option<&RateLimitPeriod>, path: &str| epoch_seconds_to_iso(p.and_then(|p| p.resets_at), path);
    let record = Record {
        session_usage: period_usage(rl.five_hour.as_ref()),
        session_reset_at: resets(rl.five_hour.as_ref(), "five_hour")?,
        weekly_usage: period_usage(rl.seven_day.as_ref()),
        weekly_reset_at: resets(rl.seven_day.as_ref(), "seven_day")?,
        weekly_sonnet_usage: nullable_period_usage(&rl.seven_day_sonnet),
        weekly_sonnet_reset_at: resets(rl.seven_day_sonnet.as_ref().and_then(Option::as_ref), "seven_day_sonnet")?,
        weekly_opus_usage: nullable_period_usage(&rl.seven_day_opus),
        weekly_opus_reset_at: resets(rl.seven_day_opus.as_ref().and_then(Option::as_ref), "seven_day_opus")?,
        ..Record::default()
    };
    Ok(record.has_any().then_some(record))
}

/// 一条字段需求：`alternative` 存在时也算满足；`suppress` 表示取数失败时不显示错误（计时器有回退）
#[derive(Clone, Copy, Debug, PartialEq)]
struct Requirement {
    field: Field,
    alternative: Option<Field>,
    suppress: bool,
}

const fn req(field: Field) -> Requirement {
    Requirement { field, alternative: None, suppress: false }
}

/// 参与用量预取的 widget：本组全部与 transcript 组的 block-timer
fn uses_usage(widget: Widget) -> bool {
    matches!(widget, Widget::Usage(_) | Widget::Transcript(transcript::Kind::BlockTimer))
}

fn widget_requirements(widget: Widget, cursor: bool, out: &mut Vec<Requirement>) {
    use Field::*;
    let timer = |field| Requirement { field, alternative: None, suppress: true };
    let kind = match widget {
        Widget::Usage(kind) => kind,
        Widget::Transcript(transcript::Kind::BlockTimer) => {
            out.push(timer(SessionResetAt));
            return;
        }
        _ => return,
    };
    match kind {
        Kind::SessionUsage => out.push(req(SessionUsage)),
        Kind::WeeklyUsage => out.push(req(WeeklyUsage)),
        Kind::WeeklySonnetUsage => out.push(req(WeeklySonnetUsage)),
        Kind::WeeklyOpusUsage => out.push(req(WeeklyOpusUsage)),
        Kind::ResetTimer => out.push(timer(SessionResetAt)),
        Kind::WeeklyResetTimer => out.push(timer(WeeklyResetAt)),
        Kind::ExtraUsageUtilization => out.extend([req(ExtraUsageEnabled), req(ExtraUsageUtilization)]),
        Kind::ExtraUsageRemaining => out.extend([req(ExtraUsageEnabled), req(ExtraUsageLimit), req(ExtraUsageUsed)]),
        Kind::ExtraUsageUsed => out.extend([req(ExtraUsageEnabled), req(ExtraUsageUsed)]),
    }
    // cursor 需求不看 display 模式
    if cursor {
        let cursor_req = match kind {
            Kind::SessionUsage => Some(req(SessionResetAt)),
            Kind::WeeklyUsage => Some(req(WeeklyResetAt)),
            Kind::WeeklySonnetUsage => Some(Requirement { alternative: Some(WeeklyResetAt), ..req(WeeklySonnetResetAt) }),
            Kind::WeeklyOpusUsage => Some(Requirement { alternative: Some(WeeklyResetAt), ..req(WeeklyOpusResetAt) }),
            _ => None,
        };
        out.extend(cursor_req);
    }
}

/// rate_limits 不能满足的字段（去重、保持首次出现顺序），以及是否所有未满足的需求都可抑制错误
fn missing_fields(rate_limits: Option<&Record>, settings: &Settings) -> (Vec<Field>, bool) {
    let mut reqs = Vec::new();
    for item in settings.items() {
        if let Some(widget) = item.widget() {
            widget_requirements(widget, item.metadata_flag("cursor"), &mut reqs);
        }
    }
    let has = |f: Field| rate_limits.is_some_and(|r| r.has(f));
    let mut missing: Vec<Field> = Vec::new();
    let mut unsuppressed = false;
    for r in reqs {
        if has(r.field) || r.alternative.is_some_and(has) {
            continue;
        }
        if !missing.contains(&r.field) {
            missing.push(r.field);
        }
        unsuppressed |= !r.suppress;
    }
    let suppress = !missing.is_empty() && !unsuppressed;
    (missing, suppress)
}

/// `prefetchUsageDataIfNeeded`：rate_limits 能满足全部需求时不取数；否则用 `fetch(缺失字段)` 补齐。
/// 取数出错且所有缺失需求都可抑制时只用 rate_limits
pub fn resolve(
    rate_limits: Option<&RateLimits>,
    settings: &Settings,
    fetch: impl FnOnce(&[Field]) -> Record,
) -> Result<Option<Record>, RenderError> {
    if !settings.items().any(|i| i.widget().is_some_and(uses_usage)) {
        return Ok(None);
    }
    let rl = from_rate_limits(rate_limits)?;
    let (missing, suppress) = missing_fields(rl.as_ref(), settings);
    if missing.is_empty() {
        return Ok(rl);
    }
    let api = fetch(&missing);
    if api.error.is_some() && suppress {
        return Ok(rl);
    }
    Ok(Some(Record::merge(rl, api)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::settings;
    use crate::claude::status;

    fn settings(items: &str) -> Settings {
        settings::parse_settings(&serde_json::from_str(&format!(r#"{{"lines":[{items}]}}"#)).unwrap()).unwrap()
    }

    fn rate_limits(json: &str) -> RateLimits {
        let v = serde_json::from_str(&format!(r#"{{"rate_limits":{json}}}"#)).unwrap();
        status::parse_status(&v).unwrap().rate_limits.flatten().unwrap()
    }

    #[test]
    fn rate_limits_conversion() {
        let rl = rate_limits(r#"{"five_hour":{"used_percentage":12,"resets_at":4102444800},"seven_day_sonnet":null}"#);
        let r = from_rate_limits(Some(&rl)).unwrap().unwrap();
        assert_eq!(r.session_usage, Some(12.0));
        assert_eq!(r.session_reset_at.as_deref(), Some("2100-01-01T00:00:00.000Z"));
        assert_eq!(r.weekly_sonnet_usage, Some(0.0));
        assert_eq!(r.weekly_usage, None);
        assert_eq!(from_rate_limits(Some(&rate_limits("{}"))).unwrap(), None);
        let err = from_rate_limits(Some(&rate_limits(r#"{"five_hour":{"resets_at":1e20}}"#)));
        assert!(err.is_err());
    }

    #[test]
    fn requirements_and_suppression() {
        let s = settings(r#"[{"id":"1","type":"reset-timer"},{"id":"2","type":"weekly-reset-timer"}]"#);
        assert_eq!(missing_fields(None, &s), (vec![Field::SessionResetAt, Field::WeeklyResetAt], true));
        let s = settings(r#"[{"id":"1","type":"reset-timer"},{"id":"2","type":"session-usage"}]"#);
        assert_eq!(missing_fields(None, &s), (vec![Field::SessionResetAt, Field::SessionUsage], false));
        // cursor 需求与备选字段
        let s = settings(r#"[{"id":"1","type":"weekly-sonnet-usage","metadata":{"cursor":"true"}}]"#);
        let rl = Record { weekly_sonnet_usage: Some(1.0), weekly_reset_at: Some("x".into()), ..Record::default() };
        assert_eq!(missing_fields(Some(&rl), &s), (vec![], false));
        let rl = Record { weekly_sonnet_usage: Some(1.0), ..Record::default() };
        assert_eq!(missing_fields(Some(&rl), &s), (vec![Field::WeeklySonnetResetAt], false));
    }

    #[test]
    fn resolve_merges_and_suppresses() {
        let s = settings(r#"[{"id":"1","type":"session-usage"},{"id":"2","type":"weekly-usage"}]"#);
        let rl = rate_limits(r#"{"five_hour":{"used_percentage":77}}"#);
        let api = Record { session_usage: Some(1.0), weekly_usage: Some(2.0), ..Record::default() };
        let r = resolve(Some(&rl), &s, |f| {
            assert_eq!(f, [Field::WeeklyUsage]);
            api.clone()
        })
        .unwrap()
        .unwrap();
        assert_eq!((r.session_usage, r.weekly_usage), (Some(77.0), Some(2.0)));
        // 只有计时器时错误被抑制
        let s = settings(r#"[{"id":"1","type":"reset-timer"}]"#);
        assert_eq!(resolve(None, &s, |_| Record::error(UsageError::NoCredentials)).unwrap(), None);
        // 没有用量类 widget 时不取数
        let s = settings(r#"[{"id":"1","type":"model"}]"#);
        assert_eq!(resolve(None, &s, |_| unreachable!()).unwrap(), None);
    }

    #[test]
    fn satisfies_sentinels() {
        let r = Record { session_usage: Some(1.0), extra_usage_enabled: Some(false), ..Record::default() };
        assert!(r.satisfies(Field::SessionResetAt));
        assert!(!r.satisfies(Field::WeeklyResetAt));
        assert!(r.satisfies(Field::ExtraUsageUsed));
        assert!(!r.satisfies(Field::ExtraUsageCurrency));
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("Mon, 14 Dec 2026 15:00:00 GMT"), parse_date("2026-12-14T15:00:00Z"));
        assert_eq!(parse_http_date("14 Dec 2026 15:00:00 GMT"), parse_date("2026-12-14T15:00:00Z"));
        assert_eq!(parse_date("garbage"), None);
        assert_eq!(parse_date(""), None);
    }
}
