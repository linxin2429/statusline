// transcript 组：input/output/total-speed、session-clock、compaction-counter、cache-timer、block-timer，
// 以及 transcript 统计（token、会话时长、速度、压缩次数、5 小时块）。功能参考 docs/ccstatusline/05。
//
// 主 transcript 一次流式扫描同时得到 token、首末时间戳、速度、压缩次数和子代理引用，扫描状态按文件增量缓存
// （见 transcript/scan.rs），每次只解析新增的行。cache-timer 从文件末尾向前读到决定性的记录为止。

mod blocks;
mod entry;
mod jsonl;
mod scan;

use crate::claude::context::{RenderContext, RenderError, lazy};
use crate::claude::fmt;
use crate::claude::paths;
use crate::claude::settings::Item;
use crate::claude::widgets::Widget;
use crate::claude::widgets::common::{Display, display_mode, floored_bar, raw_or_labeled, slot_symbol, with_symbol};
use crate::claude::widgets::usage::{UsageData, usage_data};
use scan::{MainState, SpeedState, SubagentState};
use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

kinds! {
    pub enum Kind {
        InputSpeed = "input-speed", "cyan";
        OutputSpeed = "output-speed", "cyan";
        TotalSpeed = "total-speed", "cyan";
        SessionClock = "session-clock", "yellow";
        BlockTimer = "block-timer", "yellow";
        CompactionCounter = "compaction-counter", "yellow";
        CacheTimer = "cache-timer", "brightCyan";
    }
}

impl Kind {
    /// 速度 widget：其 `metadata.windowSeconds` 决定需要统计的滑动窗口
    pub fn is_speed(self) -> bool {
        matches!(self, Kind::InputSpeed | Kind::OutputSpeed | Kind::TotalSpeed)
    }
}

/// transcript 中的 token 统计（主会话）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TokenMetrics {
    pub input_tokens: f64,
    pub output_tokens: f64,
    /// cache_read + cache_creation
    pub cached_tokens: f64,
    pub cache_read_tokens: f64,
    pub cache_creation_tokens: f64,
    /// input + output + cached
    pub total_tokens: f64,
    /// 最近一条主链消息的 input + cache_read + cache_creation
    pub context_length: f64,
}

/// 一段时间内的生成速度统计
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeedMetrics {
    /// 请求区间合并后的总时长
    pub total_duration_ms: f64,
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub total_tokens: f64,
    pub request_count: u64,
}

/// 会话平均速度，以及各 widget `metadata.windowSeconds` 对应的滑动窗口速度
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeedMetricsCollection {
    pub session_average: SpeedMetrics,
    /// (窗口秒数 1..=120, 统计)
    pub windowed: Vec<(u32, SpeedMetrics)>,
}

/// 上下文压缩次数
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompactionStats {
    pub count: u64,
    pub auto: u64,
    pub manual: u64,
    pub unknown: u64,
    pub tokens_reclaimed: f64,
}

/// 当前 5 小时计费块
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockMetrics {
    pub start_ms: i64,
    pub last_activity_ms: i64,
}

/// 本组在一次渲染内的缓存与统计数据（其他组通过本组的数据函数读取）
#[derive(Default)]
pub struct State {
    /// 主 transcript 的扫描结果；无 transcript_path 或文件无法读取时为 None
    main: OnceCell<Option<MainState>>,
    /// cache-timer 的尾部状态
    tail: OnceCell<TailState>,
    /// [`token_metrics`]；None 表示 stdin 没有 transcript_path
    pub(super) token_metrics: OnceCell<Option<TokenMetrics>>,
    /// [`session_duration_ms`]
    pub(super) session_duration_ms: OnceCell<Option<i64>>,
    /// [`speed_metrics`]
    pub(super) speed: OnceCell<Option<SpeedMetricsCollection>>,
    /// [`compaction_stats`]
    pub(super) compaction: OnceCell<CompactionStats>,
    /// [`block_metrics`]
    pub(super) block: OnceCell<Option<BlockMetrics>>,
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    Ok(match kind {
        Kind::InputSpeed => speed_widget(item, ctx, "输入: ", |m| m.input_tokens),
        Kind::OutputSpeed => speed_widget(item, ctx, "输出: ", |m| m.output_tokens),
        Kind::TotalSpeed => speed_widget(item, ctx, "合计: ", |m| m.total_tokens),
        Kind::SessionClock => Some(session_clock(item, ctx)),
        Kind::CompactionCounter => compaction_counter(item, ctx),
        Kind::CacheTimer => cache_timer(item, ctx),
        Kind::BlockTimer => Some(block_timer(item, ctx)?),
    })
}

fn main_state<'c>(ctx: &'c RenderContext) -> Option<&'c MainState> {
    ctx.widgets.transcript.main.get_or_init(|| scan::scan(Path::new(ctx.data.transcript_path()?), &ctx.cache_dir)).as_ref()
}

/// 主会话 token 统计；stdin 没有 transcript_path 时为 None，文件不存在或无法读取时全为 0
pub fn token_metrics<'c>(ctx: &'c RenderContext) -> Option<&'c TokenMetrics> {
    ctx.widgets
        .transcript
        .token_metrics
        .get_or_init(|| ctx.data.transcript_path().map(|_| main_state(ctx).map(MainState::token_metrics).unwrap_or_default()))
        .as_ref()
}

/// 会话时长（transcript 首末时间戳之差，毫秒）；无法得到时为 None
pub fn session_duration_ms(ctx: &RenderContext) -> Option<i64> {
    *ctx.widgets.transcript.session_duration_ms.get_or_init(|| main_state(ctx).and_then(MainState::duration_ms))
}

/// 速度统计（含子代理 transcript），窗口取所有速度 widget 的 `metadata.windowSeconds`；无 transcript_path 时为 None
pub fn speed_metrics<'c>(ctx: &'c RenderContext) -> Option<&'c SpeedMetricsCollection> {
    ctx.widgets
        .transcript
        .speed
        .get_or_init(|| {
            let path = ctx.data.transcript_path()?;
            let mut windows: Vec<u32> = ctx
                .settings
                .items()
                .filter(|i| matches!(i.widget(), Some(Widget::Transcript(k)) if k.is_speed()))
                .map(window_seconds)
                .filter(|&w| w > 0)
                .collect();
            windows.sort_unstable();
            windows.dedup();
            Some(collect_speed(Path::new(path), main_state(ctx), &windows, &ctx.cache_dir))
        })
        .as_ref()
}

/// 上下文压缩统计；无 transcript_path 时为全 0
pub fn compaction_stats<'c>(ctx: &'c RenderContext) -> &'c CompactionStats {
    ctx.widgets.transcript.compaction.get_or_init(|| main_state(ctx).map(MainState::compaction).unwrap_or_default())
}

/// 当前 5 小时块（扫描 Claude 项目目录下的 transcript，结果缓存）；没有活动块时为 None，读取失败时报错
pub fn block_metrics<'c>(ctx: &'c RenderContext) -> Result<Option<&'c BlockMetrics>, RenderError> {
    lazy(&ctx.widgets.transcript.block, || {
        blocks::cached_block_metrics(ctx.now_ms, &ctx.cache_dir).map_err(|e| RenderError::new(e.to_string()))
    })
    .map(Option::as_ref)
}

// ---------- 速度 ----------

/// speed-window.ts `getWidgetSpeedWindowSeconds`：0 表示全会话平均，否则 1..=120 秒
fn window_seconds(item: &Item) -> u32 {
    match item.metadata("windowSeconds") {
        None | Some("") => 0,
        Some(v) => fmt::parse_int(v).map_or(0, |n| n.clamp(0, 120) as u32),
    }
}

/// 子代理 transcript：`<dir>/subagents` 与 `<dir>/<stem>/subagents` 下被主文件引用的 `agent-<id>.jsonl`。
/// 目录与原版的 `path.join` 一样按字面规范化（`..` 消去前一段）
fn subagent_paths(transcript: &Path, ids: &BTreeSet<String>) -> Vec<PathBuf> {
    if ids.is_empty() {
        return Vec::new();
    }
    let dir = transcript.parent().unwrap_or(Path::new(""));
    let mut candidates = vec![paths::absolute(&dir.join("subagents"))];
    if let Some(stem) = transcript.file_stem() {
        candidates.push(paths::absolute(&dir.join(stem).join("subagents")));
    }
    let mut out = Vec::new();
    // 当前目录不可用时相对目录无法定位，与目录不可读一样跳过
    for sub in candidates.into_iter().flatten() {
        let Ok(entries) = fs::read_dir(&sub) else { continue };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_prefix("agent-")).and_then(|n| n.strip_suffix(".jsonl")) else {
                continue;
            };
            // 正则 `.+` 不匹配换行
            if !id.is_empty() && !id.contains(fmt::is_js_line_terminator) && ids.contains(id) {
                let path = entry.path();
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// getSpeedMetricsCollection：主文件（跳过 sidechain）与被引用的子代理文件合并统计。
/// 主文件无法读取时全会话与各窗口都是空指标；单个子代理文件无法读取时跳过
fn collect_speed(transcript: &Path, main: Option<&MainState>, windows: &[u32], cache_root: &Path) -> SpeedMetricsCollection {
    let Some(main) = main else {
        return scan::speed_collection(&[&SpeedState::default()], windows);
    };
    let subs: Vec<SubagentState> =
        subagent_paths(transcript, &main.agents).iter().filter_map(|p| scan::scan::<SubagentState>(p, cache_root)).collect();
    let parts: Vec<&SpeedState> = std::iter::once(&main.speed).chain(subs.iter().map(|s| &s.0)).collect();
    scan::speed_collection(&parts, windows)
}

/// speed-metrics.ts `formatSpeed`：判断 k 用的是 toFixed 之前的值
fn format_speed(tokens_per_sec: Option<f64>) -> String {
    match tokens_per_sec {
        None => "—".into(),
        Some(v) if v >= 1000.0 => format!("{}k t/s", fmt::to_fixed(v / 1000.0, 1)),
        Some(v) => format!("{} t/s", fmt::to_fixed(v, 1)),
    }
}

fn speed_widget(item: &Item, ctx: &RenderContext, label: &str, tokens: fn(&SpeedMetrics) -> f64) -> Option<String> {
    let collection = speed_metrics(ctx)?;
    let m = match window_seconds(item) {
        0 => &collection.session_average,
        w => collection.windowed.iter().find(|(s, _)| *s == w).map(|(_, m)| m)?,
    };
    let speed = (m.total_duration_ms != 0.0).then(|| tokens(m) / (m.total_duration_ms / 1000.0));
    Some(raw_or_labeled(item, label, &format_speed(speed)))
}

// ---------- 会话时钟 ----------

/// SessionClock.ts `formatDurationFromMs`（中文）
fn format_duration_cn(ms: f64) -> String {
    let total = (ms / 60_000.0).floor() as i64;
    if total < 1 {
        return "<1分".into();
    }
    match (total / 60, total % 60) {
        (0, m) => format!("{m}分"),
        (h, 0) => format!("{h}时"),
        (h, m) => format!("{h}时 {m}分"),
    }
}

/// jsonl-metrics.ts `getSessionDuration` 的格式（原版即为英文）
fn format_duration_en(ms: i64) -> String {
    let total = ms.div_euclid(60_000);
    if total < 1 {
        return "<1m".into();
    }
    match (total / 60, total % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}hr"),
        (h, m) => format!("{h}hr {m}m"),
    }
}

fn session_clock(item: &Item, ctx: &RenderContext) -> String {
    let from_status = ctx.data.cost.as_ref().and_then(|c| c.total_duration_ms).filter(|ms| ms.is_finite() && *ms >= 0.0);
    let value = match from_status {
        Some(ms) => format_duration_cn(ms),
        None => session_duration_ms(ctx).map_or_else(|| "0分".into(), format_duration_en),
    };
    raw_or_labeled(item, "会话: ", &value)
}

// ---------- 压缩计数 ----------

fn compaction_counter(item: &Item, ctx: &RenderContext) -> Option<String> {
    let data = compaction_stats(ctx);
    let hide_zero = item.metadata_flag("hideZero");
    let metric = item.metadata("metric").filter(|m| ["auto", "manual", "unknown", "reclaimed"].contains(m));
    if let Some(metric) = metric {
        let value = match metric {
            "auto" => data.auto as f64,
            "manual" => data.manual as f64,
            "unknown" => data.unknown as f64,
            _ => data.tokens_reclaimed,
        };
        if value == 0.0 && hide_zero {
            return None;
        }
        return Some(if metric == "reclaimed" { fmt::format_tokens(value, 1) } else { fmt::num(value) });
    }
    if data.count == 0 && hide_zero {
        return None;
    }
    let format = item.metadata("format").filter(|f| ["text-and-number", "number"].contains(f)).unwrap_or("icon-space-number");
    let mut out = match format {
        "text-and-number" => format!("压缩次数: {}", data.count),
        "number" => data.count.to_string(),
        _ => format!("{} {}", if item.metadata_flag("nerdFont") { "\u{f021}" } else { "↻" }, data.count),
    };
    if item.metadata_flag("showTriggers") {
        let parts: Vec<String> = [(data.auto, "auto"), (data.manual, "manual"), (data.unknown, "unknown")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, name)| format!("{n} {name}"))
            .collect();
        if !parts.is_empty() {
            out.push_str(&format!(" ({})", parts.join(", ")));
        }
    }
    if item.metadata_flag("showReclaimed") && data.tokens_reclaimed > 0.0 {
        let symbol = slot_symbol(item, "symbolReclaimed", "↓");
        out.push(' ');
        out.push_str(symbol);
        out.push_str(&fmt::format_tokens(data.tokens_reclaimed, 1));
    }
    Some(out)
}

// ---------- 缓存计时器 ----------

/// transcript 尾部的状态（CacheTimer.ts `getTranscriptState`）
#[derive(Clone, Copy, Debug, PartialEq)]
enum TailState {
    /// 最后的主链记录是 user（回合进行中）
    Working,
    /// 最近一条有缓存活动的 assistant 的时间；没有时为 None
    Idle(Option<i64>),
}

/// 从文件末尾向前：跳过 sidechain；遇到 assistant 即回合结束，其中第一条非 API 错误、有缓存活动（无 usage 也算）
/// 且时间戳有效的就是结果；回合结束前遇到 user 为工作中。文件打不开、为空或读取出错时为 Idle(None)
fn tail_state(path: &Path) -> TailState {
    let Ok(file) = File::open(path) else { return TailState::Idle(None) };
    let Ok(meta) = file.metadata() else { return TailState::Idle(None) };
    if !meta.is_file() || meta.len() == 0 {
        return TailState::Idle(None);
    }
    let mut turn_finished = false;
    let mut state = TailState::Idle(None);
    let read = jsonl::for_each_line_rev(&file, meta.len(), |e| {
        let Some(e) = e.filter(|e| !e.sidechain) else { return ControlFlow::Continue(()) };
        match e.kind {
            entry::Kind::Assistant => {
                turn_finished = true;
                let cache_activity = e.usage().is_none_or(|u| u.cache_read.unwrap_or(0.0) + u.cache_creation.unwrap_or(0.0) > 0.0);
                if !e.api_error_true
                    && cache_activity
                    && let Some(ts) = e.ts.valid()
                {
                    state = TailState::Idle(Some(ts));
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
            entry::Kind::User if !turn_finished => {
                state = TailState::Working;
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        }
    });
    if read.is_err() { TailState::Idle(None) } else { state }
}

/// TTL：`parseInt` 后大于 5 秒的安全余量才采用，否则 300
fn ttl_seconds(item: &Item) -> i64 {
    item.metadata("ttlSeconds").and_then(fmt::parse_int).filter(|&n| n > 5).unwrap_or(300)
}

fn cache_timer(item: &Item, ctx: &RenderContext) -> Option<String> {
    const LABEL: &str = "缓存: ";
    let localize = |v: &str| -> String {
        if item.raw_value() {
            return v.to_string();
        }
        match v {
            "HOT" => "工作中",
            "COLD" => "已过期",
            "n/a" => "无数据",
            other => other,
        }
        .to_string()
    };
    let no_data = || (!item.metadata_flag("hideWhenEmpty")).then(|| raw_or_labeled(item, LABEL, &localize("n/a")));
    let Some(path) = ctx.data.transcript_path() else { return no_data() };
    let text = match *ctx.widgets.transcript.tail.get_or_init(|| tail_state(Path::new(path))) {
        TailState::Working => with_symbol(slot_symbol(item, "symbolHot", "🔥"), &localize("HOT")),
        TailState::Idle(None) => return no_data(),
        TailState::Idle(Some(last)) => {
            let usable = (ttl_seconds(item) - 5) as f64;
            let remaining = usable - (ctx.now_ms - last) as f64 / 1000.0;
            let glyph = if remaining <= 0.0 {
                slot_symbol(item, "symbolCold", "❄\u{fe0f}")
            } else if remaining / usable > 0.5 {
                slot_symbol(item, "symbolFresh", "🟢")
            } else if remaining / usable > 0.2 {
                slot_symbol(item, "symbolDraining", "🟡")
            } else {
                slot_symbol(item, "symbolUrgent", "🔴")
            };
            let text = if remaining <= 0.0 {
                "COLD".to_string()
            } else {
                format!("{}:{:02}", (remaining / 60.0).floor() as i64, (remaining % 60.0).floor() as i64)
            };
            with_symbol(glyph, &localize(&text))
        }
    };
    Some(raw_or_labeled(item, LABEL, &text))
}

// ---------- 时段计时器 ----------

/// usage-windows.ts `buildUsageWindow` 的结果
struct UsageWindow {
    elapsed_ms: f64,
    elapsed_percent: f64,
}

fn build_window(reset_at_ms: i64, now: i64) -> UsageWindow {
    let duration = blocks::BLOCK_MS as f64;
    let elapsed = ((now - (reset_at_ms - blocks::BLOCK_MS)) as f64).clamp(0.0, duration);
    UsageWindow { elapsed_ms: elapsed, elapsed_percent: elapsed / duration * 100.0 }
}

/// `resolveUsageWindowWithFallback`：用量数据中的 5 小时重置时间优先，其次是推算的 5 小时块
fn five_hour_window(ctx: &RenderContext, usage: Option<&UsageData>) -> Result<Option<UsageWindow>, RenderError> {
    if let Some(reset) = usage.and_then(|u| u.session_reset_at) {
        return Ok(Some(build_window(reset, ctx.now_ms)));
    }
    Ok(block_metrics(ctx)?.map(|b| build_window(b.start_ms + blocks::BLOCK_MS, ctx.now_ms)))
}

/// usage-windows.ts `formatUsageDuration(ms, compact)`（按天拆分）
fn format_usage_duration(ms: f64, compact: bool) -> String {
    let ms = ms.max(0.0);
    let total_hours = (ms / 3_600_000.0).floor() as i64;
    let m = (ms % 3_600_000.0 / 60_000.0).floor() as i64;
    let parts: Vec<String> = [(total_hours / 24, "天"), (total_hours % 24, "时"), (m, "分")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect();
    if parts.is_empty() { "0分".into() } else { parts.join(if compact { "" } else { " " }) }
}

fn block_timer(item: &Item, ctx: &RenderContext) -> Result<String, RenderError> {
    let bar_width = match display_mode(item) {
        Display::Progress => Some(32),
        Display::ProgressShort => Some(16),
        Display::Time | Display::Slider | Display::SliderOnly => None,
    };
    let compact = item.metadata_flag("compact");
    let window = five_hour_window(ctx, usage_data(ctx)?)?;
    Ok(match (window, bar_width) {
        (None, Some(width)) => raw_or_labeled(item, "时段 ", &format!("[{}] 0.0%", "░".repeat(width))),
        (None, None) => raw_or_labeled(item, "时段: ", if compact { "0时" } else { "0时 0分" }),
        (Some(w), Some(width)) => {
            let percent = if item.metadata_flag("invert") { 100.0 - w.elapsed_percent } else { w.elapsed_percent };
            raw_or_labeled(item, "时段 ", &format!("[{}] {}%", floored_bar(percent, width), fmt::to_fixed(percent, 1)))
        }
        (Some(w), None) => raw_or_labeled(item, "时段: ", &format_usage_duration(w.elapsed_ms, compact)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::{Fixture, NOW_MS, item};
    use crate::testing::TempDir;

    fn render_one(ctx: &RenderContext, json: &str) -> String {
        crate::claude::widgets::render(&item(json), ctx).unwrap()
    }

    fn with_path(path: &Path) -> String {
        format!(r#"{{"transcript_path":{}}}"#, serde_json::to_string(&path.to_string_lossy()).unwrap())
    }

    fn speed(duration_ms: f64, input: f64, output: f64) -> SpeedMetrics {
        SpeedMetrics {
            total_duration_ms: duration_ms,
            input_tokens: input,
            output_tokens: output,
            total_tokens: input + output,
            request_count: 1,
        }
    }

    #[test]
    fn speed_widgets() {
        let f = Fixture::new(r#"{"transcript_path":"/t.jsonl"}"#);
        let ctx = f.ctx();
        let windowed = vec![(30, speed(4000.0, 4801.0, 1.0)), (7, SpeedMetrics::default())];
        ctx.widgets
            .transcript
            .speed
            .set(Some(SpeedMetricsCollection { session_average: speed(10_000.0, 100.0, 525.0), windowed }))
            .unwrap();
        assert_eq!(render_one(&ctx, r#"{"type":"output-speed"}"#), "输出: 52.5 t/s");
        assert_eq!(render_one(&ctx, r#"{"type":"input-speed","rawValue":true}"#), "10.0 t/s");
        assert_eq!(render_one(&ctx, r#"{"type":"total-speed"}"#), "合计: 62.5 t/s");
        assert_eq!(render_one(&ctx, r#"{"type":"input-speed","metadata":{"windowSeconds":"30"}}"#), "输入: 1.2k t/s");
        assert_eq!(render_one(&ctx, r#"{"type":"output-speed","metadata":{"windowSeconds":"30"}}"#), "输出: 0.3 t/s");
        assert_eq!(render_one(&ctx, r#"{"type":"output-speed","metadata":{"windowSeconds":" 7x"}}"#), "输出: —");
        assert_eq!(format_speed(Some(999.95)), "1000.0 t/s");
        // 无 transcript_path：不显示
        let f = Fixture::new("{}");
        assert_eq!(render_one(&f.ctx(), r#"{"type":"output-speed"}"#), "");
    }

    #[test]
    fn window_seconds_parsing() {
        let w = |v: &str| window_seconds(&item(&format!(r#"{{"type":"output-speed","metadata":{{"windowSeconds":{v}}}}}"#)));
        assert_eq!((w(r#""500""#), w(r#""abc""#), w(r#""-5""#), w(r#""""#), w(r#"" 7x""#), w(r#""1e3""#)), (120, 0, 0, 0, 7, 1));
        assert_eq!(window_seconds(&item(r#"{"type":"output-speed"}"#)), 0);
    }

    #[test]
    fn speed_metrics_reads_transcript_and_subagents() {
        let dir = TempDir::new("speed");
        let main = dir.write(
            "proj/sess.jsonl",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:00:10.000Z","message":{"usage":{"input_tokens":0,"output_tokens":100}}}
{"type":"user","timestamp":"2026-01-01T00:00:11.000Z","toolUseResult":{"status":"completed","agentId":"aaa"}}
{"type":"progress","data":{"nested":[{"agentId":"bbb"}]}}
{"type":"progress","agentId":"   "}
"#,
        );
        dir.write(
            "proj/sess/subagents/agent-aaa.jsonl",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:12.000Z","isSidechain":true}
{"type":"assistant","timestamp":"2026-01-01T00:00:22.000Z","message":{"usage":{"input_tokens":50,"output_tokens":200}},"isSidechain":true}
"#,
        );
        dir.write(
            "proj/subagents/agent-bbb.jsonl",
            r#"{"type":"user","timestamp":"2026-01-01T00:02:00.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:02:05.000Z","message":{"usage":{"input_tokens":10,"output_tokens":100}}}
"#,
        );
        // 未被引用的子代理文件不计
        dir.write(
            "proj/sess/subagents/agent-ccc.jsonl",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:09:00.000Z","message":{"usage":{"input_tokens":1,"output_tokens":1}}}
"#,
        );
        let root = dir.join("cache");
        let state: MainState = scan::scan(&main, &root).unwrap();
        assert_eq!(state.agents.iter().map(String::as_str).collect::<Vec<_>>(), ["aaa", "bbb"]);
        let c = collect_speed(&main, Some(&state), &[60], &root);
        assert_eq!(
            (c.session_average.total_duration_ms, c.session_average.output_tokens, c.session_average.request_count),
            (25_000.0, 400.0, 3)
        );
        // 窗口终点是子代理文件中的 00:02:05
        assert_eq!((c.windowed[0].1.total_duration_ms, c.windowed[0].1.input_tokens), (5000.0, 10.0));
        // 主文件不存在：空指标
        let empty = collect_speed(&dir.join("missing.jsonl"), None, &[30], &root);
        assert_eq!(
            empty,
            SpeedMetricsCollection { session_average: SpeedMetrics::default(), windowed: vec![(30, SpeedMetrics::default())] }
        );
    }

    #[test]
    fn session_clock_widget() {
        let clock = |stdin: &str, raw: bool, duration: Option<i64>| {
            let f = Fixture::new(stdin);
            let ctx = f.ctx();
            ctx.widgets.transcript.session_duration_ms.set(duration).unwrap();
            render_one(&ctx, &format!(r#"{{"type":"session-clock","rawValue":{raw}}}"#))
        };
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":0}}"#, false, None), "会话: <1分");
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":3600000}}"#, false, None), "会话: 1时");
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":5430000}}"#, false, None), "会话: 1时 30分");
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":2700000}}"#, true, None), "45分");
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":90061000}}"#, true, None), "25时 1分");
        // stdin 没有有效时长时用 transcript 首末时间差（英文格式）
        assert_eq!(clock(r#"{"cost":{"total_duration_ms":-1}}"#, true, Some(3_659_999)), "1hr");
        assert_eq!(clock("{}", false, Some(7_529_000)), "会话: 2hr 5m");
        assert_eq!(clock("{}", false, Some(2_700_000)), "会话: 45m");
        assert_eq!(clock("{}", false, Some(-100)), "会话: <1m");
        assert_eq!(clock("{}", false, None), "会话: 0分");
    }

    #[test]
    fn compaction_counter_widget() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets
            .transcript
            .compaction
            .set(CompactionStats { count: 5, auto: 2, manual: 1, unknown: 2, tokens_reclaimed: 1_130_000.0 })
            .unwrap();
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter"}"#), "↻ 5");
        assert_eq!(
            render_one(
                &ctx,
                r#"{"type":"compaction-counter","metadata":{"nerdFont":"true","showTriggers":"true","showReclaimed":"true"}}"#
            ),
            "\u{f021} 5 (2 auto, 1 manual, 2 unknown) ↓1.1M"
        );
        assert_eq!(
            render_one(
                &ctx,
                r#"{"type":"compaction-counter","metadata":{"format":"text-and-number","nerdFont":"true","showReclaimed":"true","symbolReclaimed":""}}"#
            ),
            "压缩次数: 5 1.1M"
        );
        assert_eq!(
            render_one(
                &ctx,
                r#"{"type":"compaction-counter","rawValue":true,"metadata":{"format":"number","symbolReclaimed":"R","showReclaimed":"true"}}"#
            ),
            "5 R1.1M"
        );
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"format":"bogus"}}"#), "↻ 5");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"metric":"auto","showTriggers":"true"}}"#), "2");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"metric":"reclaimed"}}"#), "1.1M");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"metric":"nope","format":"number"}}"#), "5");

        let f = Fixture::new("{}");
        let ctx = f.ctx();
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"showTriggers":"true","showReclaimed":"true"}}"#), "↻ 0");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"hideZero":"true"}}"#), "");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"metric":"reclaimed"}}"#), "0");
        assert_eq!(render_one(&ctx, r#"{"type":"compaction-counter","metadata":{"metric":"manual","hideZero":"true"}}"#), "");
    }

    #[test]
    fn cache_timer_states() {
        let dir = TempDir::new("cache-timer");
        let ts = |ms: i64| crate::claude::time::to_iso(ms);
        let timer = |content: Option<&str>, json: &str| {
            let stdin = match content {
                Some(c) => with_path(&dir.write("t.jsonl", c)),
                None => "{}".to_string(),
            };
            let f = Fixture::new(&stdin);
            render_one(&f.ctx(), json)
        };
        // 无 transcript_path
        assert_eq!(timer(None, r#"{"type":"cache-timer"}"#), "缓存: 无数据");
        assert_eq!(timer(None, r#"{"type":"cache-timer","rawValue":true}"#), "n/a");
        assert_eq!(timer(None, r#"{"type":"cache-timer","metadata":{"hideWhenEmpty":"true"}}"#), "");
        // 最后的主链记录是 user
        let working = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"cache_read_input_tokens":10}}}
{"type":"user","timestamp":"2026-01-01T00:00:02.000Z"}
{"type":"assistant","timestamp":"2026-01-01T00:00:03.000Z","message":{"usage":{"cache_read_input_tokens":10}},"isSidechain":true}
{"type":"system","timestamp":"2026-01-01T00:00:04.000Z"}
"#;
        assert_eq!(timer(Some(working), r#"{"type":"cache-timer"}"#), "缓存: 🔥 工作中");
        assert_eq!(timer(Some(working), r#"{"type":"cache-timer","rawValue":true,"metadata":{"symbolHot":"*"}}"#), "* HOT");
        // 最新 assistant 无缓存活动只标记回合结束，其前的 user 不算工作中；API 错误跳过
        let older = format!(
            r#"{{"type":"assistant","timestamp":"{}","message":{{"usage":{{"cache_read_input_tokens":3}}}}}}
{{"type":"assistant","timestamp":"{}","message":{{"usage":{{"cache_read_input_tokens":3}}}},"isApiErrorMessage":true}}
{{"type":"user","timestamp":"2026-01-01T00:00:03.000Z"}}
{{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{{"usage":{{"cache_read_input_tokens":0}}}}}}
"#,
            ts(NOW_MS - 10_000),
            ts(NOW_MS - 1_000)
        );
        assert_eq!(timer(Some(&older), r#"{"type":"cache-timer"}"#), "缓存: 🟢 4:45");
        assert_eq!(timer(Some(&older), r#"{"type":"cache-timer","rawValue":true,"metadata":{"ttlSeconds":"3600"}}"#), "🟢 59:45");
        assert_eq!(timer(Some(&older), r#"{"type":"cache-timer","metadata":{"ttlSeconds":"5"}}"#), "缓存: 🟢 4:45");
        let at = |ago_ms: i64| {
            format!(
                r#"{{"type":"assistant","timestamp":"{}","message":{{"usage":{{"cache_creation_input_tokens":5}}}}}}"#,
                ts(NOW_MS - ago_ms)
            )
        };
        assert_eq!(timer(Some(&at(200_000)), r#"{"type":"cache-timer","metadata":{"symbolDraining":"D"}}"#), "缓存: D 1:35");
        assert_eq!(timer(Some(&at(260_000)), r#"{"type":"cache-timer"}"#), "缓存: 🔴 0:35");
        assert_eq!(timer(Some(&at(400_000)), r#"{"type":"cache-timer"}"#), "缓存: ❄\u{fe0f} 已过期");
        assert_eq!(timer(Some(&at(400_000)), r#"{"type":"cache-timer","rawValue":true,"metadata":{"symbolCold":""}}"#), "COLD");
        // 只有 sidechain 与无关记录；无 usage 的 assistant 算有缓存活动但没有时间戳
        let none = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"cache_read_input_tokens":3}},"isSidechain":true}
{"type":"assistant","message":{"content":"x"}}
{"type":"summary","summary":"s"}
"#;
        assert_eq!(timer(Some(none), r#"{"type":"cache-timer"}"#), "缓存: 无数据");
        assert_eq!(timer(Some(""), r#"{"type":"cache-timer","rawValue":true}"#), "n/a");
    }

    #[test]
    fn block_timer_modes() {
        let timer = |reset_at: Option<i64>, block: Option<i64>, json: &str| {
            let f = Fixture::new("{}");
            let ctx = f.ctx();
            ctx.widgets.usage.data.set(reset_at.map(|r| UsageData { session_reset_at: Some(r), ..Default::default() })).unwrap();
            ctx.widgets.transcript.block.set(block.map(|s| BlockMetrics { start_ms: s, last_activity_ms: NOW_MS })).unwrap();
            render_one(&ctx, json)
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
        assert_eq!(format_usage_duration(90_061_000.0, false), "1天 1时 1分");
    }

    #[test]
    fn data_functions_without_transcript() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        assert_eq!(token_metrics(&ctx), None);
        assert_eq!(session_duration_ms(&ctx), None);
        assert_eq!(speed_metrics(&ctx), None);
        assert_eq!(compaction_stats(&ctx), &CompactionStats::default());
    }
}
