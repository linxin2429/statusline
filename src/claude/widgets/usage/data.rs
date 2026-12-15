// 用量数据的中间形态与取数决策：stdin rate_limits 的转换、各 widget 的字段需求、
// 与用量 API（及其缓存）结果的合并。重置时刻在这一层保持原始字符串，最后才解析成毫秒，
// 这样“字段是否存在”的判断与原版一致（无法解析的字符串也算存在）。

use super::{Extra, Kind, UsageData, UsageError, WINDOWS, Window, WindowKind};
use crate::claude::context::{CodexLimit, RenderError};
use crate::claude::settings::Settings;
use crate::claude::status::{RateLimitPeriod, RateLimits};
use crate::claude::time;
use crate::claude::widgets::Widget;

/// widget 需要的超额用量字段（货币只用于显示，不参与取数决策）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtraField {
    Enabled,
    Limit,
    Used,
    Utilization,
}

/// widget 需要的用量数据字段
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Usage(WindowKind),
    ResetAt(WindowKind),
    Extra(ExtraField),
}

impl<R> Window<R> {
    /// 本窗口存在的值优先，缺失的取 `fallback`
    fn or(self, fallback: Self) -> Self {
        Window { usage: self.usage.or(fallback.usage), reset_at: self.reset_at.or(fallback.reset_at) }
    }
}

impl Extra {
    fn has(&self, field: ExtraField) -> bool {
        match field {
            ExtraField::Enabled => self.enabled.is_some(),
            ExtraField::Limit => self.limit.is_some(),
            ExtraField::Used => self.used.is_some(),
            ExtraField::Utilization => self.utilization.is_some(),
        }
    }

    /// 本对象存在的值优先，缺失的取 `fallback`
    fn or(self, fallback: Self) -> Self {
        Extra {
            enabled: self.enabled.or(fallback.enabled),
            limit: self.limit.or(fallback.limit),
            used: self.used.or(fallback.used),
            utilization: self.utilization.or(fallback.utilization),
            currency: self.currency.or(fallback.currency),
        }
    }
}

/// 取数与合并阶段的用量数据（字段语义同原版 UsageData，重置时刻为原始字符串）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// 按 [`WINDOWS`] 顺序
    pub windows: [Window<String>; 4],
    pub extra: Extra,
    pub error: Option<UsageError>,
}

impl Record {
    pub fn error(error: UsageError) -> Self {
        Record { error: Some(error), ..Record::default() }
    }

    pub fn window(&self, kind: WindowKind) -> &Window<String> {
        &self.windows[kind as usize]
    }

    /// `data[field] !== undefined`
    pub fn has(&self, field: Field) -> bool {
        match field {
            Field::Usage(k) => self.window(k).usage.is_some(),
            Field::ResetAt(k) => self.window(k).reset_at.is_some(),
            Field::Extra(f) => self.extra.has(f),
        }
    }

    /// 缓存或 API 结果能否满足需求（`hasRequiredUsageField`）：重置时刻在对应用量存在时视为满足
    /// （窗口无用量时 API 的 resets_at 可能为 null）；extraUsageEnabled 存在时超额明细视为满足
    pub fn satisfies(&self, field: Field) -> bool {
        use ExtraField::*;
        self.has(field)
            || matches!(field, Field::ResetAt(k) if self.window(k).usage.is_some())
            || (self.extra.enabled.is_some() && matches!(field, Field::Extra(Limit | Used | Utilization)))
    }

    pub fn satisfies_all(&self, fields: &[Field]) -> bool {
        fields.iter().all(|&f| self.satisfies(f))
    }

    /// `mergeUsageData`：API 数据打底，rate_limits 中存在的字段覆盖，保留 API 的 error
    fn merge(rate_limits: Option<Record>, api: Record) -> Record {
        let Some(rl) = rate_limits else {
            return api;
        };
        let mut merged = api;
        for (m, r) in merged.windows.iter_mut().zip(rl.windows) {
            *m = r.or(std::mem::take(m));
        }
        merged.extra = rl.extra.or(merged.extra);
        merged
    }

    /// 转成渲染用的 UsageData：重置时刻按 `Date.parse` 的规则解析，空串与无法解析的值为 None
    pub fn into_usage_data(self) -> UsageData {
        UsageData {
            windows: self.windows.map(|w| Window { usage: w.usage, reset_at: w.reset_at.as_deref().and_then(parse_date) }),
            extra: self.extra,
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
    let day: u32 = it.next()?.parse().ok()?;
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
    Some(time::utc_ms(year, month, day) + ((h * 60 + m) * 60 + sec) * 1000)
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

/// Codex 模式的用量数据：`account.rate_limits` 中 300 分钟的窗口为 5 小时窗口、10080 分钟的为每周窗口，
/// 各取快照顺序中的第一个；没有超额用量。resets_at 超出 Date 范围时与 stdin rate_limits 一样中止渲染
pub fn from_codex_limits(limits: &[CodexLimit]) -> Result<UsageData, RenderError> {
    let mut data = UsageData::default();
    for (kind, minutes) in [(WindowKind::Session, 300.0), (WindowKind::Weekly, 10080.0)] {
        let Some(limit) = limits.iter().find(|l| l.window_minutes == Some(minutes)) else {
            continue;
        };
        let reset_at = match limit.resets_at {
            None => None,
            Some(s) => {
                let ms = s * 1000.0;
                if !ms.is_finite() || ms.abs() > 8.64e15 {
                    return Err(RenderError::new(format!("Codex 限额 {} 的 resets_at 超出时间范围: {s}", limit.limit_id)));
                }
                Some(ms.trunc() as i64)
            }
        };
        data.windows[kind as usize] = Window { usage: Some(limit.used_percent), reset_at };
    }
    Ok(data)
}

/// stdin rate_limits 中的窗口：外层 None 为缺失，`Some(None)` 为 null（只有 sonnet/opus 可为 null）
fn rate_limit_period(rl: &RateLimits, kind: WindowKind) -> Option<Option<&RateLimitPeriod>> {
    match kind {
        WindowKind::Session => rl.five_hour.as_ref().map(Some),
        WindowKind::Weekly => rl.seven_day.as_ref().map(Some),
        WindowKind::WeeklySonnet => rl.seven_day_sonnet.as_ref().map(Option::as_ref),
        WindowKind::WeeklyOpus => rl.seven_day_opus.as_ref().map(Option::as_ref),
    }
}

/// `extractUsageDataFromRateLimits`：没有任何字段时为 None
pub fn from_rate_limits(rate_limits: Option<&RateLimits>) -> Result<Option<Record>, RenderError> {
    let Some(rl) = rate_limits else {
        return Ok(None);
    };
    let mut record = Record::default();
    for (w, spec) in record.windows.iter_mut().zip(&WINDOWS) {
        let period = rate_limit_period(rl, spec.kind);
        w.usage = match period {
            // null 的周期表示用量 0
            Some(None) => Some(0.0),
            Some(Some(p)) => p.used_percentage.flatten(),
            None => None,
        };
        w.reset_at = epoch_seconds_to_iso(period.flatten().and_then(|p| p.resets_at), spec.source_key)?;
    }
    let any = record.windows.iter().any(|w| w.usage.is_some() || w.reset_at.is_some());
    Ok(any.then_some(record))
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

fn widget_requirements(kind: Kind, cursor: bool, out: &mut Vec<Requirement>) {
    use ExtraField::*;
    let timer = |field| Requirement { field, alternative: None, suppress: true };
    let extra = |field| req(Field::Extra(field));
    match kind {
        Kind::SessionUsage | Kind::WeeklyUsage | Kind::WeeklySonnetUsage | Kind::WeeklyOpusUsage => {
            let window = kind.usage_window().expect("用量百分比 widget 有对应窗口");
            out.push(req(Field::Usage(window)));
            // cursor 需求不看 display 模式；sonnet/opus 的 cursor 也可以用 weeklyResetAt
            if cursor {
                let alternative =
                    matches!(window, WindowKind::WeeklySonnet | WindowKind::WeeklyOpus).then_some(Field::ResetAt(WindowKind::Weekly));
                out.push(Requirement { alternative, ..req(Field::ResetAt(window)) });
            }
        }
        Kind::ResetTimer | Kind::BlockTimer => out.push(timer(Field::ResetAt(WindowKind::Session))),
        Kind::WeeklyResetTimer => out.push(timer(Field::ResetAt(WindowKind::Weekly))),
        Kind::ExtraUsageUtilization => out.extend([extra(Enabled), extra(Utilization)]),
        Kind::ExtraUsageRemaining => out.extend([extra(Enabled), extra(Limit), extra(Used)]),
        Kind::ExtraUsageUsed => out.extend([extra(Enabled), extra(Used)]),
    }
}

/// 配置中所有 usage widget 的字段需求（每个 widget 至少一条）
fn requirements(settings: &Settings) -> Vec<Requirement> {
    let mut reqs = Vec::new();
    for item in settings.items() {
        if let Some(Widget::Usage(kind)) = item.widget() {
            widget_requirements(kind, item.metadata_flag("cursor"), &mut reqs);
        }
    }
    reqs
}

/// rate_limits 不能满足的字段（去重、保持首次出现顺序），以及是否所有未满足的需求都可抑制错误
fn missing_fields(rate_limits: Option<&Record>, reqs: &[Requirement]) -> (Vec<Field>, bool) {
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

/// `prefetchUsageDataIfNeeded`：没有 usage widget 时没有数据；rate_limits 能满足全部需求时不取数，
/// 否则用 `fetch(缺失字段)` 补齐。取数出错且所有缺失需求都可抑制时只用 rate_limits
pub fn resolve(
    rate_limits: Option<&RateLimits>,
    settings: &Settings,
    fetch: impl FnOnce(&[Field]) -> Record,
) -> Result<Option<Record>, RenderError> {
    let reqs = requirements(settings);
    if reqs.is_empty() {
        return Ok(None);
    }
    let rl = from_rate_limits(rate_limits)?;
    let (missing, suppress) = missing_fields(rl.as_ref(), &reqs);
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
    use Field::{ResetAt, Usage};
    use WindowKind::*;

    fn settings(items: &str) -> Settings {
        settings::parse_settings(&serde_json::from_str(&format!(r#"{{"lines":[{items}]}}"#)).unwrap()).unwrap()
    }

    fn rate_limits(json: &str) -> RateLimits {
        let v = serde_json::from_str(&format!(r#"{{"rate_limits":{json}}}"#)).unwrap();
        status::parse_status(&v).unwrap().rate_limits.flatten().unwrap()
    }

    fn missing(rl: Option<&Record>, s: &Settings) -> (Vec<Field>, bool) {
        missing_fields(rl, &requirements(s))
    }

    /// 只设置一个窗口的记录
    fn with_window(kind: WindowKind, usage: Option<f64>, reset_at: Option<&str>) -> Record {
        let mut r = Record::default();
        r.windows[kind as usize] = Window { usage, reset_at: reset_at.map(str::to_string) };
        r
    }

    #[test]
    fn rate_limits_conversion() {
        let rl = rate_limits(r#"{"five_hour":{"used_percentage":12,"resets_at":4102444800},"seven_day_sonnet":null}"#);
        let r = from_rate_limits(Some(&rl)).unwrap().unwrap();
        assert_eq!(r.window(Session), &Window { usage: Some(12.0), reset_at: Some("2100-01-01T00:00:00.000Z".into()) });
        assert_eq!(r.window(WeeklySonnet).usage, Some(0.0));
        assert_eq!(r.window(Weekly).usage, None);
        assert_eq!(from_rate_limits(Some(&rate_limits("{}"))).unwrap(), None);
        let err = from_rate_limits(Some(&rate_limits(r#"{"five_hour":{"resets_at":1e20}}"#)));
        assert!(err.unwrap_err().0.contains("rate_limits.five_hour.resets_at"));
        let err = from_rate_limits(Some(&rate_limits(r#"{"seven_day_opus":{"resets_at":1e20}}"#)));
        assert!(err.unwrap_err().0.contains("rate_limits.seven_day_opus.resets_at"));
    }

    #[test]
    fn requirements_and_suppression() {
        let s = settings(r#"[{"id":"1","type":"reset-timer"},{"id":"2","type":"weekly-reset-timer"}]"#);
        assert_eq!(missing(None, &s), (vec![ResetAt(Session), ResetAt(Weekly)], true));
        let s = settings(r#"[{"id":"1","type":"block-timer"},{"id":"2","type":"session-usage"}]"#);
        assert_eq!(missing(None, &s), (vec![ResetAt(Session), Usage(Session)], false));
        // cursor 需求与备选字段
        let s = settings(r#"[{"id":"1","type":"weekly-sonnet-usage","metadata":{"cursor":"true"}}]"#);
        let mut rl = with_window(WeeklySonnet, Some(1.0), None);
        assert_eq!(missing(Some(&rl), &s), (vec![ResetAt(WeeklySonnet)], false));
        rl.windows[Weekly as usize].reset_at = Some("x".into());
        assert_eq!(missing(Some(&rl), &s), (vec![], false));
        let s = settings(r#"[{"id":"1","type":"extra-usage-remaining"}]"#);
        let all = [ExtraField::Enabled, ExtraField::Limit, ExtraField::Used].map(Field::Extra).to_vec();
        assert_eq!(missing(None, &s), (all, false));
    }

    #[test]
    fn resolve_merges_and_suppresses() {
        let s = settings(r#"[{"id":"1","type":"session-usage"},{"id":"2","type":"weekly-usage"}]"#);
        let rl = rate_limits(r#"{"five_hour":{"used_percentage":77}}"#);
        let mut api = with_window(Session, Some(1.0), Some("a"));
        api.windows[Weekly as usize].usage = Some(2.0);
        api.extra.currency = Some("EUR".into());
        let r = resolve(Some(&rl), &s, |f| {
            assert_eq!(f, [Usage(Weekly)]);
            api.clone()
        })
        .unwrap()
        .unwrap();
        assert_eq!(r.window(Session), &Window { usage: Some(77.0), reset_at: Some("a".into()) });
        assert_eq!((r.window(Weekly).usage, r.extra.currency.as_deref()), (Some(2.0), Some("EUR")));
        // 只有计时器时错误被抑制
        let s = settings(r#"[{"id":"1","type":"reset-timer"}]"#);
        assert_eq!(resolve(None, &s, |_| Record::error(UsageError::NoCredentials)).unwrap(), None);
        // 没有用量类 widget 时不取数，也不检查 rate_limits
        let s = settings(r#"[{"id":"1","type":"model"}]"#);
        let bad = rate_limits(r#"{"five_hour":{"resets_at":1e20}}"#);
        assert_eq!(resolve(Some(&bad), &s, |_| unreachable!()).unwrap(), None);
    }

    #[test]
    fn satisfies_sentinels() {
        let mut r = with_window(Session, Some(1.0), None);
        assert!(r.satisfies(ResetAt(Session)));
        assert!(!r.satisfies(ResetAt(Weekly)));
        assert!(!r.satisfies(Field::Extra(ExtraField::Used)));
        r.extra.enabled = Some(false);
        assert!(r.satisfies(Field::Extra(ExtraField::Used)));
        assert!(!r.satisfies(Usage(Weekly)));
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("Mon, 14 Dec 2026 15:00:00 GMT"), parse_date("2026-12-14T15:00:00Z"));
        assert_eq!(parse_http_date("14 Dec 2026 15:00:00 GMT"), parse_date("2026-12-14T15:00:00Z"));
        assert_eq!(parse_date("garbage"), None);
        assert_eq!(parse_date(""), None);
    }
}
