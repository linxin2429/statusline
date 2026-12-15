// usage 组：session/weekly/weekly-sonnet/weekly-opus-usage、extra-usage-*、reset-timer、weekly-reset-timer、block-timer，
// 以及用量数据：stdin rate_limits 优先，缺少 widget 需要的字段时读用量 API（缓存与锁与原版共用，
// 请求经系统 curl）。功能参考 docs/ccstatusline/06。
// Codex 模式的用量数据只来自 `codex.limits`（5 小时与每周窗口），不读 Claude 凭据、不请求用量 API、不扫描 5 小时块；
// 缺少数据时不显示（没有“加载中”）。
//
// 四个限额窗口由 [`WINDOWS`] 表描述（各数据源中的键与窗口时长），取数、合并、缓存读写都按表循环。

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
        BlockTimer = "block-timer", "yellow";
    }
}

impl Kind {
    /// 用量百分比 widget 对应的窗口
    fn usage_window(self) -> Option<WindowKind> {
        Some(match self {
            Kind::SessionUsage => WindowKind::Session,
            Kind::WeeklyUsage => WindowKind::Weekly,
            Kind::WeeklySonnetUsage => WindowKind::WeeklySonnet,
            Kind::WeeklyOpusUsage => WindowKind::WeeklyOpus,
            _ => return None,
        })
    }
}

/// 限额窗口；顺序即 [`WINDOWS`] 的顺序与缓存文件中的键顺序
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Session,
    Weekly,
    WeeklySonnet,
    WeeklyOpus,
}

/// 一个限额窗口在各数据源中的键
struct WindowSpec {
    kind: WindowKind,
    /// 缓存文件中的（用量, 重置时刻）键
    cache_keys: (&'static str, &'static str),
    /// 用量 API 响应与 stdin rate_limits 中的窗口键
    source_key: &'static str,
    duration_ms: i64,
}

const SEVEN_DAY_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const WINDOWS: [WindowSpec; 4] = [
    WindowSpec {
        kind: WindowKind::Session,
        cache_keys: ("sessionUsage", "sessionResetAt"),
        source_key: "five_hour",
        duration_ms: transcript::BLOCK_MS,
    },
    WindowSpec {
        kind: WindowKind::Weekly,
        cache_keys: ("weeklyUsage", "weeklyResetAt"),
        source_key: "seven_day",
        duration_ms: SEVEN_DAY_WINDOW_MS,
    },
    WindowSpec {
        kind: WindowKind::WeeklySonnet,
        cache_keys: ("weeklySonnetUsage", "weeklySonnetResetAt"),
        source_key: "seven_day_sonnet",
        duration_ms: SEVEN_DAY_WINDOW_MS,
    },
    WindowSpec {
        kind: WindowKind::WeeklyOpus,
        cache_keys: ("weeklyOpusUsage", "weeklyOpusResetAt"),
        source_key: "seven_day_opus",
        duration_ms: SEVEN_DAY_WINDOW_MS,
    },
];

impl WindowKind {
    fn spec(self) -> &'static WindowSpec {
        &WINDOWS[self as usize]
    }
}

/// 一个窗口的用量与重置时刻（取数阶段为原始字符串，渲染阶段为 Unix 毫秒）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window<R> {
    pub usage: Option<f64>,
    pub reset_at: Option<R>,
}

/// 超额用量（extra_usage）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extra {
    pub enabled: Option<bool>,
    pub limit: Option<f64>,
    pub used: Option<f64>,
    pub utilization: Option<f64>,
    pub currency: Option<String>,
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

impl UsageError {
    const ALL: [UsageError; 5] =
        [UsageError::NoCredentials, UsageError::Timeout, UsageError::RateLimited, UsageError::ApiError, UsageError::ParseError];

    /// 缓存与锁文件中的取值
    pub fn name(self) -> &'static str {
        match self {
            UsageError::NoCredentials => "no-credentials",
            UsageError::Timeout => "timeout",
            UsageError::RateLimited => "rate-limited",
            UsageError::ApiError => "api-error",
            UsageError::ParseError => "parse-error",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.name() == name)
    }

    /// 能否记录在请求锁中（退避原因）
    pub fn lockable(self) -> bool {
        matches!(self, UsageError::Timeout | UsageError::RateLimited | UsageError::ParseError)
    }
}

/// 订阅用量：stdin 的 rate_limits 与用量 API（及其缓存）合并后的结果。时间点为 Unix 毫秒
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageData {
    /// 按 [`WINDOWS`] 顺序
    pub windows: [Window<i64>; 4],
    pub extra: Extra,
    pub error: Option<UsageError>,
}

impl UsageData {
    pub fn window(&self, kind: WindowKind) -> &Window<i64> {
        &self.windows[kind as usize]
    }
}

/// 本组在一次渲染内的数据
#[derive(Default)]
pub struct State {
    /// [`usage_data`]
    pub(super) data: OnceCell<Option<UsageData>>,
}

/// 用量数据；没有任何来源时为 None（widget 按空数据处理）
fn usage_data<'c>(ctx: &'c RenderContext) -> Result<Option<&'c UsageData>, RenderError> {
    lazy(&ctx.widgets.usage.data, || {
        if let Some(codex) = ctx.codex() {
            return data::from_codex_limits(&codex.limits).map(Some);
        }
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
struct UsageWindow {
    elapsed_ms: i64,
    remaining_ms: i64,
    elapsed_percent: f64,
    remaining_percent: f64,
}

impl UsageWindow {
    fn new(reset_at_ms: i64, now_ms: i64, duration_ms: i64) -> Self {
        let start = reset_at_ms - duration_ms;
        let elapsed_ms = (now_ms - start).clamp(0, duration_ms);
        let elapsed_percent = elapsed_ms as f64 / duration_ms as f64 * 100.0;
        UsageWindow { elapsed_ms, remaining_ms: duration_ms - elapsed_ms, elapsed_percent, remaining_percent: 100.0 - elapsed_percent }
    }
}

/// 当前 5 小时窗口（`resolveUsageWindowWithFallback`）：优先 sessionResetAt，否则回退到 transcript 组的 5 小时块
fn session_window(ctx: &RenderContext, data: &UsageData) -> Result<Option<UsageWindow>, RenderError> {
    let duration = WindowKind::Session.spec().duration_ms;
    if let Some(reset_at) = data.window(WindowKind::Session).reset_at {
        return Ok(Some(UsageWindow::new(reset_at, ctx.now_ms, duration)));
    }
    Ok(transcript::block_metrics(ctx)?.map(|b| UsageWindow::new(b.start_ms + duration, ctx.now_ms, duration)))
}

/// 周窗口：sonnet/opus 没有自己的重置时刻时用 weeklyResetAt，无回退
fn weekly_window(kind: WindowKind, data: &UsageData, now_ms: i64) -> Option<UsageWindow> {
    let reset_at = data.window(kind).reset_at.or(data.window(WindowKind::Weekly).reset_at)?;
    Some(UsageWindow::new(reset_at, now_ms, kind.spec().duration_ms))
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
fn usage_percent(window: WindowKind, item: &Item, ctx: &RenderContext, data: &UsageData) -> Result<Option<String>, RenderError> {
    let label = match window {
        WindowKind::Session => "会话: ",
        WindowKind::Weekly => "周用量: ",
        WindowKind::WeeklySonnet => "周 Sonnet: ",
        WindowKind::WeeklyOpus => "周 Opus: ",
    };
    let Some(value) = data.window(window).usage else {
        return Ok(missing(data));
    };
    let text = render_percent(item, label, value, || {
        let w = match window {
            WindowKind::Session => session_window(ctx, data)?,
            _ => weekly_window(window, data, ctx.now_ms),
        };
        Ok(w.map(|w| w.elapsed_percent))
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
    let extra = &data.extra;
    match extra.enabled {
        Some(false) if item.metadata_flag("hideIfDisabled") => return Ok(None),
        Some(false) => return Ok(Some(raw_or_labeled(item, label, "n/a"))),
        Some(true) => {}
        None => return Ok(missing(data)),
    }
    let currency = extra.currency.as_deref();
    Ok(match (kind, extra.utilization, extra.limit, extra.used) {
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
fn reset_timer(kind: Kind, item: &Item, ctx: &RenderContext, data: &UsageData) -> Result<Option<String>, RenderError> {
    let weekly = kind == Kind::WeeklyResetTimer;
    let (label, bar_label) = if weekly { ("周重置: ", "周重置 ") } else { ("重置: ", "重置 ") };
    let (window, reset_at) = if weekly {
        (weekly_window(WindowKind::Weekly, data, ctx.now_ms), data.window(WindowKind::Weekly).reset_at)
    } else {
        (session_window(ctx, data)?, data.window(WindowKind::Session).reset_at)
    };
    let Some(window) = window else {
        if let Some(e) = data.error {
            return Ok(Some(error_message(e).to_string()));
        }
        // Codex 的限额随快照一起到达，没有窗口就是没有数据
        if ctx.codex().is_some() {
            return Ok(None);
        }
        return Ok(Some(raw_or_labeled(item, label, if item.raw_value() { "[Loading]" } else { "[加载中]" })));
    };
    let mode = display_mode(item);
    if matches!(mode, Display::Progress | Display::ProgressShort) {
        let percent = if item.metadata_flag("invert") { window.remaining_percent } else { window.elapsed_percent };
        let width = if mode == Display::Progress { 32 } else { 16 };
        return Ok(Some(raw_or_labeled(item, bar_label, &format!("[{}] {}", floored_bar(percent, width), pct(percent)))));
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
        return Ok(Some(raw_or_labeled(item, label, &text)));
    }
    let use_days = !(weekly && item.metadata_flag("hours"));
    Ok(Some(raw_or_labeled(item, label, &format_usage_duration(window.remaining_ms, compact, use_days))))
}

/// block-timer：当前 5 小时窗口已过去的时长或比例。Codex 模式没有 5 小时窗口时不显示
fn block_timer(item: &Item, ctx: &RenderContext, data: &UsageData) -> Result<Option<String>, RenderError> {
    let bar_width = match display_mode(item) {
        Display::Progress => Some(32),
        Display::ProgressShort => Some(16),
        Display::Time | Display::Slider | Display::SliderOnly => None,
    };
    let compact = item.metadata_flag("compact");
    let window = session_window(ctx, data)?;
    if window.is_none() && ctx.codex().is_some() {
        return Ok(None);
    }
    Ok(Some(match (window, bar_width) {
        (None, Some(width)) => raw_or_labeled(item, "时段 ", &format!("[{}] 0.0%", "░".repeat(width))),
        (None, None) => raw_or_labeled(item, "时段: ", if compact { "0时" } else { "0时 0分" }),
        (Some(w), Some(width)) => {
            let percent = if item.metadata_flag("invert") { w.remaining_percent } else { w.elapsed_percent };
            raw_or_labeled(item, "时段 ", &format!("[{}] {}", floored_bar(percent, width), pct(percent)))
        }
        (Some(w), None) => raw_or_labeled(item, "时段: ", &format_usage_duration(w.elapsed_ms, compact, true)),
    }))
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    use Kind::*;
    let empty = UsageData::default();
    let data = usage_data(ctx)?.unwrap_or(&empty);
    match kind {
        SessionUsage | WeeklyUsage | WeeklySonnetUsage | WeeklyOpusUsage => {
            usage_percent(kind.usage_window().expect("用量百分比 widget 有对应窗口"), item, ctx, data)
        }
        ExtraUsageUtilization | ExtraUsageRemaining | ExtraUsageUsed => extra_usage(kind, item, data),
        ResetTimer | WeeklyResetTimer => reset_timer(kind, item, ctx, data),
        BlockTimer => block_timer(item, ctx, data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::context::CodexLimit;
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

    /// 按 [`WINDOWS`] 顺序的 (用量, 重置时刻)
    fn windows(w: [(Option<f64>, Option<i64>); 4]) -> UsageData {
        UsageData { windows: w.map(|(usage, reset_at)| Window { usage, reset_at }), ..UsageData::default() }
    }

    fn usage(session: f64, weekly: f64) -> UsageData {
        windows([(Some(session), Some(NOW_MS + 3 * HOUR)), (Some(weekly), Some(NOW_MS - HOUR)), (None, None), (None, None)])
    }

    #[test]
    fn window_table_order() {
        for (i, spec) in WINDOWS.iter().enumerate() {
            assert_eq!(spec.kind as usize, i);
        }
        for e in UsageError::ALL {
            assert_eq!(UsageError::from_name(e.name()), Some(e));
        }
        assert_eq!(UsageError::from_name("bogus"), None);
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
        let d = windows([(None, None), (None, Some(NOW_MS + 7 * 24 * HOUR)), (Some(0.0), None), (Some(99.95), None)]);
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
        let extra = |enabled, limit, used, utilization, currency: Option<&str>| UsageData {
            extra: Extra { enabled, limit, used, utilization, currency: currency.map(str::to_string) },
            ..UsageData::default()
        };
        let d = extra(Some(true), Some(1_000_000.0), Some(100.5), Some(0.25), Some("EUR"));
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
        let over = extra(Some(true), Some(100.0), Some(250.0), Some(0.25), None);
        assert_eq!(render_with(over, r#"{"type":"extra-usage-remaining"}"#), "超额剩余: $0.00");
        let off = extra(Some(false), None, None, None, None);
        assert_eq!(render_with(off.clone(), r#"{"type":"extra-usage-remaining","rawValue":true}"#), "n/a");
        assert_eq!(render_with(off, r#"{"type":"extra-usage-used","metadata":{"hideIfDisabled":"true"}}"#), "");
        let partial = extra(Some(true), None, Some(300.0), None, None);
        assert_eq!(render_with(partial.clone(), r#"{"type":"extra-usage-utilization"}"#), "");
        assert_eq!(render_with(partial, r#"{"type":"extra-usage-used"}"#), "超额已用: $3.00");
    }

    #[test]
    fn reset_timers() {
        let d = windows([
            (None, Some(NOW_MS + 2 * HOUR + 30 * 60_000 + 30_000)),
            (None, Some(NOW_MS + 76 * HOUR + 5 * 60_000 + 30_000)),
            (None, None),
            (None, None),
        ]);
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
    fn block_timer_modes() {
        let timer = |reset_at: Option<i64>, block: Option<i64>, json: &str| {
            let f = Fixture::new("{}");
            let ctx = f.ctx();
            ctx.widgets.usage.data.set(reset_at.map(|r| windows([(None, Some(r)), (None, None), (None, None), (None, None)]))).unwrap();
            ctx.widgets.transcript.block.set(block.map(|s| BlockMetrics { start_ms: s, last_activity_ms: NOW_MS })).unwrap();
            crate::claude::widgets::render(&item(json), &ctx).unwrap()
        };
        // 重置时间已过去：已用时间钳制为 5 小时
        let past = Some(1_700_000_000_000);
        assert_eq!(timer(past, None, r#"{"type":"block-timer"}"#), "时段: 5时");
        assert_eq!(
            timer(past, None, r#"{"type":"block-timer","metadata":{"display":"progress"}}"#),
            format!("时段 [{}] 100.0%", "█".repeat(32))
        );
        assert_eq!(
            timer(past, None, r#"{"type":"block-timer","metadata":{"display":"progress-short","invert":"true"}}"#),
            format!("时段 [{}] 0.0%", "░".repeat(16))
        );
        assert_eq!(timer(past, None, r#"{"type":"block-timer","rawValue":true,"metadata":{"compact":"true"}}"#), "5时");
        // 重置时间在 5 小时以后：已用 0
        let future = Some(NOW_MS + 6 * 3_600_000);
        assert_eq!(timer(future, None, r#"{"type":"block-timer","metadata":{"display":"slider","compact":"true"}}"#), "时段: 0分");
        // 没有用量数据时用 5 小时块：块开始于 90.5 分钟前
        let start = Some(NOW_MS - 5_430_000);
        assert_eq!(timer(None, start, r#"{"type":"block-timer"}"#), "时段: 1时 30分");
        assert_eq!(timer(None, start, r#"{"type":"block-timer","metadata":{"compact":"true"}}"#), "时段: 1时30分");
        assert_eq!(
            timer(None, start, r#"{"type":"block-timer","metadata":{"display":"progress-short"}}"#),
            format!("时段 [{}{}] 30.2%", "█".repeat(4), "░".repeat(12))
        );
        // 都没有
        assert_eq!(timer(None, None, r#"{"type":"block-timer"}"#), "时段: 0时 0分");
        assert_eq!(timer(None, None, r#"{"type":"block-timer","metadata":{"compact":"true"}}"#), "时段: 0时");
        assert_eq!(
            timer(None, None, r#"{"type":"block-timer","rawValue":true,"metadata":{"display":"progress"}}"#),
            format!("[{}] 0.0%", "░".repeat(32))
        );
        assert_eq!(format_usage_duration(90_061_000, false, true), "1天 1时 1分");
    }

    #[test]
    fn data_from_stdin_rate_limits() {
        // rate_limits 满足全部需求时不读缓存、不发请求
        let stdin = r#"{"rate_limits":{"five_hour":{"used_percentage":"12.5","resets_at":4102444800},"seven_day":{"used_percentage":1,"resets_at":4102444800}}}"#;
        let f = Fixture::with_settings(stdin, r#"{"lines":[[{"id":"1","type":"session-usage"},{"id":"2","type":"weekly-reset-timer"}]]}"#);
        let ctx = f.ctx();
        let d = usage_data(&ctx).unwrap().unwrap();
        assert_eq!(d.window(WindowKind::Session), &Window { usage: Some(12.5), reset_at: Some(4_102_444_800_000) });
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"weekly-reset-timer"}"#), &ctx).unwrap(), "周重置: 7天");
    }

    fn codex_limit(minutes: f64, used_percent: f64, resets_at_ms: Option<i64>) -> CodexLimit {
        CodexLimit {
            limit_id: "codex".into(),
            window_minutes: Some(minutes),
            used_percent,
            resets_at: resets_at_ms.map(|ms| (ms / 1000) as f64),
        }
    }

    #[test]
    fn codex_limits_windows() {
        let mut c = crate::claude::widgets::testing::codex();
        c.limits = vec![
            codex_limit(60.0, 90.0, None),
            codex_limit(300.0, 42.5, Some(NOW_MS + 2 * HOUR + 30 * 60_000)),
            codex_limit(10080.0, 120.0, Some(NOW_MS + 76 * HOUR + 5 * 60_000 + 30_000)),
            // 同一时长的后续窗口不使用
            codex_limit(300.0, 1.0, None),
        ];
        // stdin 的 rate_limits 在 Codex 模式不使用
        let f = Fixture::new(r#"{"rate_limits":{"five_hour":{"used_percentage":7,"resets_at":4102444800}}}"#);
        let ctx = f.codex_ctx(&c);
        let r = |json: &str| crate::claude::widgets::render(&item(json), &ctx).unwrap();
        assert_eq!(r(r#"{"type":"session-usage"}"#), "会话: 42.5%");
        assert_eq!(r(r#"{"type":"weekly-usage","rawValue":true}"#), "100.0%");
        assert_eq!(r(r#"{"type":"reset-timer"}"#), "重置: 2时 30分");
        assert_eq!(r(r#"{"type":"weekly-reset-timer"}"#), "周重置: 3天 4时 5分");
        assert_eq!(r(r#"{"type":"block-timer"}"#), "时段: 2时 30分");
        assert_eq!(r(r#"{"type":"session-usage","metadata":{"display":"slider","cursor":"true"}}"#), "会话: ▓▓▓▓░│░░░░ 42.5%");
        for ty in ["weekly-sonnet-usage", "weekly-opus-usage", "extra-usage-utilization", "extra-usage-remaining", "extra-usage-used"] {
            assert_eq!(r(&format!(r#"{{"type":"{ty}"}}"#)), "", "{ty}");
        }
        // 5 小时窗口没有重置时刻：不回退到 Claude 的 5 小时块
        c.limits = vec![codex_limit(300.0, 5.0, None)];
        let ctx = f.codex_ctx(&c);
        let r = |json: &str| crate::claude::widgets::render(&item(json), &ctx).unwrap();
        assert_eq!(r(r#"{"type":"session-usage"}"#), "会话: 5.0%");
        assert_eq!(r(r#"{"type":"reset-timer"}"#), "");
        assert_eq!(r(r#"{"type":"block-timer"}"#), "");
        assert_eq!(ctx.widgets.transcript.block.get(), Some(&None));
    }

    #[test]
    fn codex_without_limits() {
        // 配置了需要用量 API 的 widget：Codex 模式直接用快照数据，不读凭据、不请求
        let f = Fixture::with_settings("{}", r#"{"lines":[[{"id":"1","type":"session-usage"},{"id":"2","type":"extra-usage-used"}]]}"#);
        let c = crate::claude::widgets::testing::codex();
        let ctx = f.codex_ctx(&c);
        for ty in ["session-usage", "weekly-usage", "reset-timer", "weekly-reset-timer", "block-timer", "extra-usage-used"] {
            assert_eq!(crate::claude::widgets::render(&item(&format!(r#"{{"type":"{ty}"}}"#)), &ctx).unwrap(), "", "{ty}");
        }
        assert_eq!(ctx.widgets.usage.data.get(), Some(&Some(UsageData::default())));
        assert_eq!(ctx.widgets.transcript.block.get(), Some(&None));
        // 同样的情况在 Claude 模式显示“加载中”与 0 时长
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.usage.data.set(None).unwrap();
        ctx.widgets.transcript.block.set(None).unwrap();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"block-timer"}"#), &ctx).unwrap(), "时段: 0时 0分");
    }

    #[test]
    fn codex_reset_out_of_range_aborts_render() {
        let mut c = crate::claude::widgets::testing::codex();
        c.limits = vec![CodexLimit { resets_at: Some(1e20), ..codex_limit(10080.0, 1.0, None) }];
        let f = Fixture::new("{}");
        let err = crate::claude::widgets::render(&item(r#"{"type":"weekly-usage"}"#), &f.codex_ctx(&c)).unwrap_err();
        assert_eq!(err.0, "Codex 限额 codex 的 resets_at 超出时间范围: 100000000000000000000");
    }

    #[test]
    fn out_of_range_reset_aborts_render() {
        let stdin = r#"{"rate_limits":{"five_hour":{"used_percentage":1,"resets_at":1e20}}}"#;
        let f = Fixture::with_settings(stdin, r#"{"lines":[[{"id":"1","type":"session-usage"}]]}"#);
        assert!(crate::claude::render::render_lines(&f.ctx()).is_err());
    }
}
