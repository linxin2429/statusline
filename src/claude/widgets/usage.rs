// usage 组：session/weekly/weekly-sonnet/weekly-opus-usage、extra-usage-*、reset-timer、weekly-reset-timer，
// 以及用量数据：stdin rate_limits 优先，缺少 widget 需要的字段时读用量 API（缓存与锁与原版共用，
// 请求经系统 curl）。功能参考 docs/ccstatusline/06。

mod currency;
mod data;
mod fetch;
mod reset_at;

use crate::claude::context::{RenderContext, RenderError, lazy};
use crate::claude::fmt;
use crate::claude::paths;
use crate::claude::settings::Item;
use crate::claude::widgets::common::{Display, SLIDER_WIDTH, display_mode, floored_bar, raw_or_labeled, rounded_bar, slider_bar};
use crate::claude::widgets::transcript;
use std::cell::OnceCell;

pub use currency::format_usage_currency;

kinds! {
    pub enum Kind {
        SessionUsage = "session-usage", "brightBlue";
        WeeklyUsage = "weekly-usage", "brightBlue";
        ExtraUsageUtilization = "extra-usage-utilization", "green";
        ExtraUsageRemaining = "extra-usage-remaining", "green";
        ExtraUsageUsed = "extra-usage-used", "green";
        WeeklySonnetUsage = "weekly-sonnet-usage", "brightBlue";
        WeeklyOpusUsage = "weekly-opus-usage", "brightBlue";
        ResetTimer = "reset-timer", "brightBlue";
        WeeklyResetTimer = "weekly-reset-timer", "brightBlue";
    }
}

/// 用量 API 失败的原因
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageError {
    NoCredentials,
    Timeout,
    RateLimited,
    ApiError,
    ParseError,
}

/// 订阅用量：stdin 的 rate_limits 与用量 API（及其缓存）合并后的结果。时间点为 Unix 毫秒
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageData {
    pub session_usage: Option<f64>,
    pub session_reset_at: Option<i64>,
    pub weekly_usage: Option<f64>,
    pub weekly_reset_at: Option<i64>,
    pub weekly_sonnet_usage: Option<f64>,
    pub weekly_sonnet_reset_at: Option<i64>,
    pub weekly_opus_usage: Option<f64>,
    pub weekly_opus_reset_at: Option<i64>,
    pub extra_usage_enabled: Option<bool>,
    pub extra_usage_limit: Option<f64>,
    pub extra_usage_used: Option<f64>,
    pub extra_usage_utilization: Option<f64>,
    pub extra_usage_currency: Option<String>,
    pub error: Option<UsageError>,
}

/// 本组在一次渲染内的数据（transcript 组的 block-timer 也通过 [`usage_data`] 读取）
#[derive(Default)]
pub struct State {
    /// [`usage_data`]
    pub(super) data: OnceCell<Option<UsageData>>,
}

const FIVE_HOUR_BLOCK_MS: i64 = 5 * 60 * 60 * 1000;
const SEVEN_DAY_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// 用量数据；没有任何来源时为 None（widget 按空数据处理）
pub fn usage_data<'c>(ctx: &'c RenderContext) -> Result<Option<&'c UsageData>, RenderError> {
    lazy(&ctx.widgets.usage.data, || {
        let rate_limits = ctx.data.rate_limits.as_ref().and_then(Option::as_ref);
        let record = data::resolve(rate_limits, ctx.settings, |required| {
            let token = fetch::read_token(&paths::claude_config_dir().join(".credentials.json"));
            let now_ms = ctx.now_ms;
            fetch::fetch_usage(&fetch::Store::shared(), token.as_deref(), now_ms.div_euclid(1000), required, |t| {
                fetch::request_usage_api(t, now_ms)
            })
        })?;
        Ok(record.map(data::Record::into_usage_data))
    })
    .map(Option::as_ref)
}

/// 用量时间窗口（`buildUsageWindow`）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UsageWindow {
    pub elapsed_ms: i64,
    pub remaining_ms: i64,
    pub elapsed_percent: f64,
    pub remaining_percent: f64,
}

impl UsageWindow {
    fn new(reset_at_ms: i64, now_ms: i64, duration_ms: i64) -> Self {
        let start = reset_at_ms - duration_ms;
        let elapsed_ms = (now_ms - start).clamp(0, duration_ms);
        let elapsed_percent = elapsed_ms as f64 / duration_ms as f64 * 100.0;
        UsageWindow { elapsed_ms, remaining_ms: duration_ms - elapsed_ms, elapsed_percent, remaining_percent: 100.0 - elapsed_percent }
    }
}

/// 当前 5 小时窗口（`resolveUsageWindowWithFallback`）：优先 sessionResetAt，否则回退到 transcript 组的 5 小时块。
/// block-timer 与本组共用
pub fn session_window(ctx: &RenderContext, data: &UsageData) -> Result<Option<UsageWindow>, RenderError> {
    if let Some(reset_at) = data.session_reset_at {
        return Ok(Some(UsageWindow::new(reset_at, ctx.now_ms, FIVE_HOUR_BLOCK_MS)));
    }
    Ok(transcript::block_metrics(ctx)?.map(|b| UsageWindow::new(b.start_ms + FIVE_HOUR_BLOCK_MS, ctx.now_ms, FIVE_HOUR_BLOCK_MS)))
}

fn weekly_window(reset_at: Option<i64>, now_ms: i64) -> Option<UsageWindow> {
    reset_at.map(|r| UsageWindow::new(r, now_ms, SEVEN_DAY_WINDOW_MS))
}

/// `formatUsageDuration`：`3天 4时 5分`；compact 时不加空格；useDays 为 false 时只用小时；全为 0 时 `0分`
pub fn format_usage_duration(duration_ms: i64, compact: bool, use_days: bool) -> String {
    let ms = duration_ms.max(0);
    let total_hours = ms / 3_600_000;
    let m = ms % 3_600_000 / 60_000;
    let (d, h) = if use_days { (total_hours / 24, total_hours % 24) } else { (0, total_hours) };
    let parts: Vec<String> =
        [(d, "天"), (h, "时"), (m, "分")].iter().filter(|(v, _)| *v > 0).map(|(v, unit)| format!("{v}{unit}")).collect();
    if parts.is_empty() { "0分".to_string() } else { parts.join(if compact { "" } else { " " }) }
}

fn error_message(e: UsageError) -> &'static str {
    match e {
        UsageError::NoCredentials => "[无凭证]",
        UsageError::Timeout => "[超时]",
        UsageError::RateLimited => "[频率限制]",
        UsageError::ApiError => "[API 错误]",
        UsageError::ParseError => "[解析错误]",
    }
}

/// 数据缺失时：有错误显示错误文本（不加标签），否则不显示
fn missing(data: &UsageData) -> Option<String> {
    data.error.map(|e| error_message(e).to_string())
}

fn pct(x: f64) -> String {
    format!("{}%", fmt::to_fixed(x, 1))
}

/// 百分比类 widget 的显示：夹到 0..100、invert 显示剩余；cursor 标出时间窗口已过去的比例
fn render_percent(
    item: &Item,
    label: &str,
    value: f64,
    cursor: impl FnOnce() -> Result<Option<f64>, RenderError>,
) -> Result<String, RenderError> {
    let percent = value.clamp(0.0, 100.0);
    let rendered = if item.metadata_flag("invert") { 100.0 - percent } else { percent };
    let mode = display_mode(item);
    let cursor = if mode != Display::Time && item.metadata_flag("cursor") { cursor()? } else { None };
    let text = match mode {
        Display::Progress | Display::ProgressShort => {
            let width = if mode == Display::Progress { 32 } else { 16 };
            format!("[{}] {}", rounded_bar(rendered, width, cursor), pct(rendered))
        }
        Display::Slider => format!("{} {}", slider_bar(rendered, SLIDER_WIDTH, cursor), pct(rendered)),
        Display::SliderOnly => slider_bar(rendered, SLIDER_WIDTH, cursor),
        Display::Time => pct(rendered),
    };
    Ok(raw_or_labeled(item, label, &text))
}

/// session-usage、weekly-usage、weekly-sonnet-usage、weekly-opus-usage
fn usage_percent(kind: Kind, item: &Item, ctx: &RenderContext, data: &UsageData) -> Result<Option<String>, RenderError> {
    let (label, value, reset_at) = match kind {
        Kind::SessionUsage => ("会话: ", data.session_usage, None),
        Kind::WeeklyUsage => ("周用量: ", data.weekly_usage, data.weekly_reset_at),
        Kind::WeeklySonnetUsage => ("周 Sonnet: ", data.weekly_sonnet_usage, data.weekly_sonnet_reset_at.or(data.weekly_reset_at)),
        _ => ("周 Opus: ", data.weekly_opus_usage, data.weekly_opus_reset_at.or(data.weekly_reset_at)),
    };
    let Some(value) = value else {
        return Ok(missing(data));
    };
    let text = render_percent(item, label, value, || {
        let window = if kind == Kind::SessionUsage { session_window(ctx, data)? } else { weekly_window(reset_at, ctx.now_ms) };
        Ok(window.map(|w| w.elapsed_percent))
    })?;
    Ok(Some(text))
}

/// 三个超额 widget：extraUsageEnabled 为 false 时显示 n/a（hideIfDisabled 时隐藏）
fn extra_usage(kind: Kind, item: &Item, data: &UsageData) -> Result<Option<String>, RenderError> {
    let label = match kind {
        Kind::ExtraUsageUtilization => "超额: ",
        Kind::ExtraUsageRemaining => "超额剩余: ",
        _ => "超额已用: ",
    };
    match data.extra_usage_enabled {
        Some(false) if item.metadata_flag("hideIfDisabled") => return Ok(None),
        Some(false) => return Ok(Some(raw_or_labeled(item, label, "n/a"))),
        Some(true) => {}
        None => return Ok(missing(data)),
    }
    let currency = data.extra_usage_currency.as_deref();
    Ok(match (kind, data.extra_usage_utilization, data.extra_usage_limit, data.extra_usage_used) {
        (Kind::ExtraUsageUtilization, Some(u), _, _) => Some(render_percent(item, label, u, || Ok(None))?),
        (Kind::ExtraUsageRemaining, _, Some(limit), Some(used)) => {
            // 先各自换算成元再相减，与原版的浮点结果一致
            let remaining = limit / 100.0 - used / 100.0;
            let remaining = if remaining > 0.0 { remaining } else { 0.0 };
            Some(raw_or_labeled(item, label, &format_usage_currency(remaining, currency)))
        }
        (Kind::ExtraUsageUsed, _, _, Some(used)) => Some(raw_or_labeled(item, label, &format_usage_currency(used / 100.0, currency))),
        _ => missing(data),
    })
}

/// reset-timer 与 weekly-reset-timer
fn reset_timer(kind: Kind, item: &Item, ctx: &RenderContext, data: &UsageData) -> Result<String, RenderError> {
    let weekly = kind == Kind::WeeklyResetTimer;
    let (label, bar_label) = if weekly { ("周重置: ", "周重置 ") } else { ("重置: ", "重置 ") };
    let (window, reset_at) = if weekly {
        (weekly_window(data.weekly_reset_at, ctx.now_ms), data.weekly_reset_at)
    } else {
        (session_window(ctx, data)?, data.session_reset_at)
    };
    let Some(window) = window else {
        if let Some(e) = data.error {
            return Ok(error_message(e).to_string());
        }
        return Ok(raw_or_labeled(item, label, if item.raw_value() { "[Loading]" } else { "[加载中]" }));
    };
    let mode = display_mode(item);
    if matches!(mode, Display::Progress | Display::ProgressShort) {
        let percent = if item.metadata_flag("invert") { window.remaining_percent } else { window.elapsed_percent };
        let width = if mode == Display::Progress { 32 } else { 16 };
        return Ok(raw_or_labeled(item, bar_label, &format!("[{}] {}", floored_bar(percent, width), pct(percent))));
    }
    let compact = item.metadata_flag("compact");
    // 窗口来自 5 小时块回退时没有重置时刻，退回剩余时长
    if item.metadata_flag("absolute")
        && let Some(reset_at) = reset_at
    {
        let text = reset_at::format_reset_at(
            reset_at,
            compact,
            item.metadata("timezone").filter(|s| !s.is_empty()),
            item.metadata("locale").filter(|s| !s.is_empty()),
            item.metadata_flag("hour12"),
            weekly && item.metadata_flag("weekday"),
        );
        return Ok(raw_or_labeled(item, label, &text));
    }
    let use_days = !(weekly && item.metadata_flag("hours"));
    Ok(raw_or_labeled(item, label, &format_usage_duration(window.remaining_ms, compact, use_days)))
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    use Kind::*;
    let empty = UsageData::default();
    let data = usage_data(ctx)?.unwrap_or(&empty);
    match kind {
        SessionUsage | WeeklyUsage | WeeklySonnetUsage | WeeklyOpusUsage => usage_percent(kind, item, ctx, data),
        ExtraUsageUtilization | ExtraUsageRemaining | ExtraUsageUsed => extra_usage(kind, item, data),
        ResetTimer | WeeklyResetTimer => reset_timer(kind, item, ctx, data).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::{Fixture, NOW_MS, item};
    use crate::claude::widgets::transcript::BlockMetrics;

    const HOUR: i64 = 3_600_000;

    fn render_with(data: UsageData, json: &str) -> String {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.usage.data.set(Some(data)).unwrap();
        ctx.widgets.transcript.block.set(None).unwrap();
        crate::claude::widgets::render(&item(json), &ctx).unwrap()
    }

    fn usage(session: f64, weekly: f64) -> UsageData {
        UsageData {
            session_usage: Some(session),
            session_reset_at: Some(NOW_MS + 3 * HOUR),
            weekly_usage: Some(weekly),
            weekly_reset_at: Some(NOW_MS - HOUR),
            ..UsageData::default()
        }
    }

    #[test]
    fn percent_modes() {
        let d = usage(23.45, 0.25);
        assert_eq!(render_with(d.clone(), r#"{"type":"session-usage"}"#), "会话: 23.4%");
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-usage"}"#), "周用量: 0.3%");
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-usage","rawValue":true,"metadata":{"invert":"true"}}"#), "99.8%");
        let d = usage(50.0, 71.9);
        // 5 小时窗口已过去 40%：cursor 在 floor(0.4*32)=12
        assert_eq!(
            render_with(d.clone(), r#"{"type":"session-usage","metadata":{"display":"progress","cursor":"true"}}"#),
            format!("会话: [{}│{}{}] 50.0%", "█".repeat(12), "█".repeat(3), "░".repeat(16))
        );
        // 周窗口已结束：cursor 在最后一格
        assert_eq!(
            render_with(d.clone(), r#"{"type":"weekly-usage","metadata":{"display":"progress-short","cursor":"true"}}"#),
            format!("周用量: [{}{}│] 71.9%", "█".repeat(12), "░".repeat(3))
        );
        assert_eq!(render_with(d.clone(), r#"{"type":"session-usage","metadata":{"display":"slider"}}"#), "会话: ▓▓▓▓▓░░░░░ 50.0%");
        assert_eq!(
            render_with(d.clone(), r#"{"type":"session-usage","metadata":{"display":"slider-only","invert":"true"}}"#),
            "会话: ▓▓▓▓▓░░░░░"
        );
        // time 模式不画 cursor
        assert_eq!(render_with(d, r#"{"type":"session-usage","metadata":{"cursor":"true"}}"#), "会话: 50.0%");
        assert_eq!(render_with(usage(150.0, -5.0), r#"{"type":"session-usage"}"#), "会话: 100.0%");
        assert_eq!(render_with(usage(150.0, -5.0), r#"{"type":"weekly-usage"}"#), "周用量: 0.0%");
    }

    #[test]
    fn sonnet_opus_and_errors() {
        let d = UsageData {
            weekly_sonnet_usage: Some(0.0),
            weekly_opus_usage: Some(99.95),
            weekly_reset_at: Some(NOW_MS + 7 * 24 * HOUR),
            ..UsageData::default()
        };
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-sonnet-usage"}"#), "周 Sonnet: 0.0%");
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-opus-usage","rawValue":true}"#), "100.0%");
        // sonnet cursor 回退 weeklyResetAt：窗口未开始，cursor 在第 0 格
        assert_eq!(
            render_with(d.clone(), r#"{"type":"weekly-sonnet-usage","metadata":{"display":"slider","cursor":"true"}}"#),
            "周 Sonnet: │░░░░░░░░░ 0.0%"
        );
        assert_eq!(render_with(d, r#"{"type":"session-usage"}"#), "");
        let e = UsageData { error: Some(UsageError::ApiError), ..UsageData::default() };
        assert_eq!(render_with(e.clone(), r#"{"type":"weekly-usage","rawValue":true}"#), "[API 错误]");
        assert_eq!(render_with(e.clone(), r#"{"type":"reset-timer"}"#), "[API 错误]");
        assert_eq!(render_with(e, r#"{"type":"extra-usage-used"}"#), "[API 错误]");
    }

    #[test]
    fn extra_usage_widgets() {
        let d = UsageData {
            extra_usage_enabled: Some(true),
            extra_usage_limit: Some(1_000_000.0),
            extra_usage_used: Some(100.5),
            extra_usage_utilization: Some(0.25),
            extra_usage_currency: Some("EUR".into()),
            ..UsageData::default()
        };
        assert_eq!(render_with(d.clone(), r#"{"type":"extra-usage-used"}"#), "超额已用: €1.01");
        assert_eq!(render_with(d.clone(), r#"{"type":"extra-usage-remaining"}"#), "超额剩余: €9,999.00");
        assert_eq!(render_with(d.clone(), r#"{"type":"extra-usage-utilization"}"#), "超额: 0.3%");
        assert_eq!(
            render_with(
                d.clone(),
                r#"{"type":"extra-usage-utilization","rawValue":true,"metadata":{"display":"slider","invert":"true","cursor":"true"}}"#
            ),
            "▓▓▓▓▓▓▓▓▓▓ 99.8%"
        );
        let over = UsageData { extra_usage_limit: Some(100.0), extra_usage_used: Some(250.0), extra_usage_currency: None, ..d.clone() };
        assert_eq!(render_with(over, r#"{"type":"extra-usage-remaining"}"#), "超额剩余: $0.00");
        let off = UsageData { extra_usage_enabled: Some(false), ..UsageData::default() };
        assert_eq!(render_with(off.clone(), r#"{"type":"extra-usage-remaining","rawValue":true}"#), "n/a");
        assert_eq!(render_with(off, r#"{"type":"extra-usage-used","metadata":{"hideIfDisabled":"true"}}"#), "");
        let partial = UsageData { extra_usage_enabled: Some(true), extra_usage_used: Some(300.0), ..UsageData::default() };
        assert_eq!(render_with(partial.clone(), r#"{"type":"extra-usage-utilization"}"#), "");
        assert_eq!(render_with(partial, r#"{"type":"extra-usage-used"}"#), "超额已用: $3.00");
    }

    #[test]
    fn reset_timers() {
        let d = UsageData {
            session_reset_at: Some(NOW_MS + 2 * HOUR + 30 * 60_000 + 30_000),
            weekly_reset_at: Some(NOW_MS + 76 * HOUR + 5 * 60_000 + 30_000),
            ..UsageData::default()
        };
        assert_eq!(render_with(d.clone(), r#"{"type":"reset-timer"}"#), "重置: 2时 30分");
        assert_eq!(render_with(d.clone(), r#"{"type":"reset-timer","metadata":{"compact":"true"}}"#), "重置: 2时30分");
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-reset-timer"}"#), "周重置: 3天 4时 5分");
        assert_eq!(render_with(d.clone(), r#"{"type":"weekly-reset-timer","metadata":{"hours":"true"}}"#), "周重置: 76时 5分");
        assert_eq!(render_with(d.clone(), r#"{"type":"reset-timer","metadata":{"display":"slider"}}"#), "重置: 2时 30分");
        // 已过去 2时29分30秒 ≈ 49.8%
        assert_eq!(
            render_with(d.clone(), r#"{"type":"reset-timer","metadata":{"display":"progress-short"}}"#),
            format!("重置 [{}{}] 49.8%", "█".repeat(7), "░".repeat(9))
        );
        assert_eq!(
            render_with(d.clone(), r#"{"type":"weekly-reset-timer","rawValue":true,"metadata":{"display":"progress","invert":"true"}}"#),
            format!("[{}{}] 45.3%", "█".repeat(14), "░".repeat(18))
        );
        // progress 优先于 absolute；absolute 时 hours 无效
        assert_eq!(
            render_with(d.clone(), r#"{"type":"weekly-reset-timer","metadata":{"absolute":"true","hours":"true"}}"#),
            "周重置: 2026-01-04 04:05 UTC"
        );
        assert_eq!(
            render_with(d.clone(), r#"{"type":"weekly-reset-timer","metadata":{"absolute":"true","weekday":"true","compact":"true"}}"#),
            "周重置: Sun 04:05Z"
        );
        // reset-timer 不使用 weekday
        assert_eq!(
            render_with(d, r#"{"type":"reset-timer","metadata":{"absolute":"true","weekday":"true"}}"#),
            "重置: 2026-01-01 02:30 UTC"
        );
        assert_eq!(format_usage_duration(0, false, true), "0分");
        assert_eq!(format_usage_duration(7 * 24 * HOUR, false, true), "7天");
        assert_eq!(format_usage_duration(7 * 24 * HOUR, true, false), "168时");
    }

    #[test]
    fn reset_timer_block_fallback_and_loading() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.usage.data.set(None).unwrap();
        ctx.widgets.transcript.block.set(Some(BlockMetrics { start_ms: NOW_MS - HOUR - 30_000, last_activity_ms: NOW_MS })).unwrap();
        let r = |json: &str| crate::claude::widgets::render(&item(json), &ctx).unwrap();
        assert_eq!(r(r#"{"type":"reset-timer"}"#), "重置: 3时 59分");
        // 没有 sessionResetAt：absolute 退回剩余时长
        assert_eq!(r(r#"{"type":"reset-timer","metadata":{"absolute":"true","compact":"true"}}"#), "重置: 3时59分");
        assert_eq!(r(r#"{"type":"weekly-reset-timer"}"#), "周重置: [加载中]");
        assert_eq!(r(r#"{"type":"weekly-reset-timer","rawValue":true}"#), "[Loading]");

        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.usage.data.set(None).unwrap();
        ctx.widgets.transcript.block.set(None).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"reset-timer"}"#), &ctx).unwrap(), "重置: [加载中]");
    }

    #[test]
    fn data_from_stdin_rate_limits() {
        // rate_limits 满足全部需求时不读缓存、不发请求
        let stdin = r#"{"rate_limits":{"five_hour":{"used_percentage":"12.5","resets_at":4102444800},"seven_day":{"used_percentage":1,"resets_at":4102444800}}}"#;
        let f = Fixture::with_settings(stdin, r#"{"lines":[[{"id":"1","type":"session-usage"},{"id":"2","type":"weekly-reset-timer"}]]}"#);
        let ctx = f.ctx();
        let d = usage_data(&ctx).unwrap().unwrap();
        assert_eq!(d.session_usage, Some(12.5));
        assert_eq!(d.session_reset_at, Some(4_102_444_800_000));
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"weekly-reset-timer"}"#), &ctx).unwrap(), "周重置: 7天");
    }

    #[test]
    fn out_of_range_reset_aborts_render() {
        let stdin = r#"{"rate_limits":{"five_hour":{"used_percentage":1,"resets_at":1e20}}}"#;
        let f = Fixture::with_settings(stdin, r#"{"lines":[[{"id":"1","type":"session-usage"}]]}"#);
        assert!(crate::claude::render::render_lines(&f.ctx()).is_err());
    }
}
