// context 组：tokens-*、cache-hit-rate/read/write、context-*、session-cost、model、output-style、
// thinking-effort、version、terminal-width。token 统计由 transcript 组的 `token_metrics` 提供。
// 功能参考 docs/ccstatusline/04。
// Codex 模式：会话数据来自 stdin 结构的 StatusJson；没有逐条消息的上下文长度，也不按 Claude 模型名推断窗口大小；
// cache-* 只有会话累计，命中率以全部输入为分母；model 附上 service tier；thinking-effort 只看 effort.level。

pub(super) mod effort;
mod window;

use crate::claude::context::{RenderContext, RenderError};
use crate::claude::fmt::{format_tokens, is_js_line_terminator, is_js_space, js_min, round, to_fixed};
use crate::claude::settings::Item;
use crate::claude::widgets::common::{Display, SLIDER_WIDTH, bracketed_bar, display_mode, raw_or_labeled, slider_bar};
use crate::claude::widgets::transcript::{TokenMetrics, token_metrics};
use std::cell::OnceCell;
use window::{CacheTokens, ContextConfig, WindowMetrics, context_config, model_identifier, turn_cache_tokens, window_metrics};

kinds! {
    pub enum Kind {
        Model = "model", "cyan";
        OutputStyle = "output-style", "cyan";
        TokensInput = "tokens-input", "blue";
        TokensOutput = "tokens-output", "white";
        TokensCached = "tokens-cached", "cyan";
        TokensTotal = "tokens-total", "cyan";
        CacheHitRate = "cache-hit-rate", "green";
        CacheRead = "cache-read", "green";
        CacheWrite = "cache-write", "yellow";
        ContextLength = "context-length", "brightBlack";
        ContextWindow = "context-window", "brightBlack";
        ContextPercentage = "context-percentage", "blue";
        ContextPercentageUsable = "context-percentage-usable", "green";
        SessionCost = "session-cost", "green";
        TerminalWidth = "terminal-width", "gray";
        Version = "version", "gray";
        ContextBar = "context-bar", "blue";
        ThinkingEffort = "thinking-effort", "magenta";
    }
}

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {
    window: OnceCell<WindowMetrics>,
    /// 由模型标识与 stdin 窗口大小得到的上下文窗口配置
    config: OnceCell<ContextConfig>,
    effort: OnceCell<Option<effort::Effort>>,
}

fn metrics<'c>(ctx: &'c RenderContext) -> &'c WindowMetrics {
    ctx.widgets.context.window.get_or_init(|| window_metrics(ctx.data))
}

/// 判断哪些 Claude 组件需要会话累计或缺少 stdin 数据，需要与其他组件共用统计。
pub(super) fn needs_transcript(kind: Kind, item: &Item, ctx: &RenderContext) -> bool {
    use Kind::*;
    match kind {
        TokensInput | TokensOutput | TokensCached | TokensTotal => true,
        CacheHitRate | CacheRead | CacheWrite => item.metadata_flag("cacheScopeSession"),
        ContextLength | ContextPercentageUsable => metrics(ctx).context_length_tokens.is_none(),
        ContextPercentage => needs_percentage_fallback(ctx),
        ContextBar => metrics(ctx).context_length_tokens.is_none() || metrics(ctx).window_size.is_none(),
        _ => false,
    }
}

pub(super) fn needs_percentage_fallback(ctx: &RenderContext) -> bool {
    metrics(ctx).used_percentage.is_none()
}

fn config<'c>(ctx: &'c RenderContext) -> &'c ContextConfig {
    ctx.widgets
        .context
        .config
        .get_or_init(|| context_config(model_identifier(ctx.data.model.as_ref()).as_deref(), metrics(ctx).window_size))
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    use Kind::*;
    Ok(match kind {
        TokensInput => tokens(item, ctx, "输入: ", |t| t.input_tokens, |m| m.total_input_tokens),
        TokensOutput => tokens(item, ctx, "输出: ", |t| t.output_tokens, |m| m.total_output_tokens),
        TokensCached => tokens(item, ctx, "缓存: ", |t| t.cached_tokens, |_| None),
        TokensTotal => tokens(item, ctx, "合计: ", |t| t.total_tokens, |_| None),
        CacheHitRate | CacheRead | CacheWrite => cache(kind, item, ctx),
        ContextLength => context_length(ctx).map(|n| raw_or_labeled(item, "上下文: ", &format_tokens(n, 1))),
        ContextWindow => context_window(item, ctx),
        ContextPercentage => used_percentage(ctx).map(|used| percentage_text(item, used)),
        ContextPercentageUsable => context_percentage_usable(item, ctx),
        ContextBar => context_bar(item, ctx),
        SessionCost => {
            ctx.data.cost.as_ref().and_then(|c| c.total_cost_usd).map(|c| raw_or_labeled(item, "费用: ", &format!("${}", to_fixed(c, 2))))
        }
        Model => model(item, ctx),
        OutputStyle => ctx
            .data
            .output_style
            .as_ref()
            .and_then(|o| o.name.as_deref())
            .filter(|n| !n.is_empty())
            .map(|n| raw_or_labeled(item, "风格: ", n)),
        ThinkingEffort => {
            let e = ctx.widgets.context.effort.get_or_init(|| match ctx.codex() {
                Some(_) => effort::resolve_codex(ctx.data),
                None => effort::resolve(ctx),
            });
            Some(raw_or_labeled(item, "思考: ", &effort::format(e.as_ref())))
        }
        Version => ctx.data.version.as_deref().filter(|v| !v.is_empty()).map(|v| raw_or_labeled(item, "v", v)),
        // Codex 不提供状态栏宽度
        TerminalWidth if ctx.codex().is_some() => None,
        TerminalWidth => ctx.terminal_width.filter(|w| *w != 0).map(|w| raw_or_labeled(item, "终端: ", &w.to_string())),
    })
}

/// 上下文已用百分比（0–100）。渲染器在 flexMode `full-until-compact` 时用它和 compactThreshold 比较
pub fn context_percentage(ctx: &RenderContext) -> f64 {
    used_percentage(ctx).unwrap_or(0.0)
}

/// `calculateContextPercentageMetrics(..).usedPercentage`：stdin 百分比 > current_usage 总量 / 窗口 > transcript
fn used_percentage(ctx: &RenderContext) -> Option<f64> {
    if let Some(p) = metrics(ctx).used_percentage {
        return Some(p);
    }
    let length = transcript_context_length(ctx)?;
    Some(js_min(100.0, length / config(ctx).max_tokens * 100.0))
}

/// transcript 中最近一条主链消息的上下文长度；Codex 没有逐条消息的记录，为 None
fn transcript_context_length(ctx: &RenderContext) -> Option<f64> {
    if ctx.codex().is_some() {
        return None;
    }
    token_metrics(ctx).map(|t| t.context_length)
}

/// transcript 统计优先（有 transcript_path 时总有值），否则用 stdin context_window 的总量
fn tokens(
    item: &Item,
    ctx: &RenderContext,
    label: &str,
    from_transcript: fn(&TokenMetrics) -> f64,
    from_stdin: fn(&WindowMetrics) -> Option<f64>,
) -> Option<String> {
    let value = match token_metrics(ctx) {
        Some(t) => Some(from_transcript(t)),
        None => from_stdin(metrics(ctx)),
    };
    value.map(|v| raw_or_labeled(item, label, &format_tokens(v, 1)))
}

fn percent_of(part: f64, whole: f64) -> Option<f64> {
    (whole > 0.0).then(|| part / whole * 100.0)
}

fn with_percentage(tokens: f64, pct: Option<f64>) -> String {
    match pct {
        None => format_tokens(tokens, 1),
        Some(p) => format!("{} ({}%)", format_tokens(tokens, 1), to_fixed(p, 1)),
    }
}

/// cache-hit-rate / cache-read / cache-write：metadata cacheScopeSession 取会话累计，否则取本轮。
/// Codex 快照只有会话累计，总是取会话累计；OpenAI 不报告缓存写入（恒为 0），
/// 所以 Codex 的命中率以全部输入为分母，否则只要有缓存读取就恒为 100%
fn cache(kind: Kind, item: &Item, ctx: &RenderContext) -> Option<String> {
    let hide = item.metadata_flag("hideWhenEmpty");
    let tokens = if item.metadata_flag("cacheScopeSession") || ctx.codex().is_some() {
        token_metrics(ctx).map(|t| CacheTokens { read: t.cache_read_tokens, creation: t.cache_creation_tokens, input: t.input_tokens })
    } else {
        turn_cache_tokens(ctx.data)
    };
    let label = match kind {
        Kind::CacheHitRate => "缓存命中: ",
        Kind::CacheRead => "缓存读取: ",
        _ => "缓存写入: ",
    };
    let Some(t) = tokens else {
        return (!hide).then(|| raw_or_labeled(item, label, "n/a"));
    };
    let all = t.input + t.read + t.creation;
    let value = match kind {
        Kind::CacheHitRate => match percent_of(t.read, if ctx.codex().is_some() { all } else { t.read + t.creation }) {
            None => (!hide).then(|| "0.0%".to_string()),
            Some(r) if r == 0.0 && hide => None,
            Some(r) => Some(format!("{}%", to_fixed(r, 1))),
        },
        Kind::CacheRead => (!(t.read == 0.0 && hide)).then(|| with_percentage(t.read, percent_of(t.read, all))),
        _ => (!(t.creation == 0.0 && hide)).then(|| with_percentage(t.creation, percent_of(t.creation, all))),
    };
    value.map(|v| raw_or_labeled(item, label, &v))
}

/// stdin 上下文长度，否则 transcript 中最近一条主链消息的上下文长度
fn context_length(ctx: &RenderContext) -> Option<f64> {
    metrics(ctx).context_length_tokens.or_else(|| transcript_context_length(ctx))
}

/// Codex 模式只用 stdin 的窗口大小：模型名推断、环境变量与 200000 默认值都针对 Claude 模型
fn codex_without_window(ctx: &RenderContext) -> bool {
    ctx.codex().is_some() && metrics(ctx).window_size.is_none()
}

fn context_window(item: &Item, ctx: &RenderContext) -> Option<String> {
    if codex_without_window(ctx) {
        return None;
    }
    let total = metrics(ctx).window_size.unwrap_or_else(|| config(ctx).max_tokens);
    (total > 0.0).then(|| raw_or_labeled(item, "窗口: ", &format_tokens(total, 1)))
}

/// 已用百分比的显示：metadata.inverse 显示剩余；metadata.display 为 slider / slider-only 时带滑块，否则为百分比文本
fn percentage_text(item: &Item, used: f64) -> String {
    let inverse = item.metadata_flag("inverse");
    let p = if inverse { 100.0 - used } else { used };
    let label = if inverse { "剩余: " } else { "已用: " };
    let value = match display_mode(item) {
        Display::Slider => format!("{} {}%", slider_bar(p, SLIDER_WIDTH, None), to_fixed(p, 1)),
        Display::SliderOnly => slider_bar(p, SLIDER_WIDTH, None),
        Display::Time | Display::Progress | Display::ProgressShort => format!("{}%", to_fixed(p, 1)),
    };
    raw_or_labeled(item, label, &value)
}

/// 相对于可用窗口（最大窗口的 80%）的百分比，分子不含 output
fn context_percentage_usable(item: &Item, ctx: &RenderContext) -> Option<String> {
    if codex_without_window(ctx) {
        return None;
    }
    let length = context_length(ctx)?;
    Some(percentage_text(item, js_min(100.0, length / config(ctx).usable_tokens * 100.0)))
}

fn context_bar(item: &Item, ctx: &RenderContext) -> Option<String> {
    let m = metrics(ctx);
    let tm_length = if m.context_length_tokens.is_none() || m.window_size.is_none() { transcript_context_length(ctx) } else { None };
    let used = m.context_length_tokens.or(tm_length)?;
    let total = m.window_size.or_else(|| tm_length.map(|_| config(ctx).max_tokens))?;
    if total <= 0.0 {
        return None;
    }
    let pct = (used / total * 100.0).clamp(0.0, 100.0);
    let amounts = format!("{}/{} ({}%)", format_tokens(used, 0), format_tokens(total, 0), round(pct));
    let display = match display_mode(item) {
        Display::Slider => format!("{} {amounts}", slider_bar(pct, SLIDER_WIDTH, None)),
        Display::SliderOnly => slider_bar(pct, SLIDER_WIDTH, None),
        Display::Progress => format!("{} {amounts}", bracketed_bar(pct, 32)),
        Display::Time | Display::ProgressShort => format!("{} {amounts}", bracketed_bar(pct, 16)),
    };
    Some(raw_or_labeled(item, "上下文: ", &display))
}

/// 模型显示名去掉末尾的括号说明：`/\s*\(.*\)$/` 的第一个匹配
fn strip_paren_suffix(name: &str) -> &str {
    if !name.ends_with(')') {
        return name;
    }
    // `.` 不匹配行终止符，左括号必须在最后一个行终止符之后
    let after_break = name.rfind(is_js_line_terminator).map_or(0, |i| i + name[i..].chars().next().map_or(1, char::len_utf8));
    let Some(open) = name[after_break..].find('(').map(|i| i + after_break) else { return name };
    let start = name[..open].trim_end_matches(is_js_space).len();
    &name[..start]
}

fn model(item: &Item, ctx: &RenderContext) -> Option<String> {
    use crate::claude::status::ModelField;
    let name = match ctx.data.model.as_ref()? {
        ModelField::Name(s) => s.as_str(),
        ModelField::Info { id, display_name } => display_name.as_deref().or(id.as_deref())?,
    };
    if name.is_empty() {
        return None;
    }
    let name = strip_paren_suffix(name);
    // Codex：模型名后附上 service tier，与原 Codex 状态栏一致
    Some(match ctx.codex().and_then(|c| c.service_tier.as_deref()).filter(|t| !t.is_empty()) {
        Some(tier) => raw_or_labeled(item, "模型: ", &format!("{name} {tier}")),
        None => raw_or_labeled(item, "模型: ", name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::context::{Codex, CodexTokens};
    use crate::claude::widgets::testing::{Fixture, codex, item};

    fn r(stdin: &str, it: &str) -> String {
        let f = Fixture::new(stdin);
        crate::claude::widgets::render(&item(it), &f.ctx()).unwrap()
    }

    fn with_tm(stdin: &str, tm: Option<TokenMetrics>, it: &str) -> String {
        let f = Fixture::new(stdin);
        let ctx = f.ctx();
        ctx.widgets.transcript.token_metrics.set(tm).unwrap();
        crate::claude::widgets::render(&item(it), &ctx).unwrap()
    }

    fn tm(context_length: f64) -> Option<TokenMetrics> {
        Some(TokenMetrics {
            input_tokens: 1200.0,
            output_tokens: 3400.0,
            cached_tokens: 50_000.0,
            cache_read_tokens: 48_000.0,
            cache_creation_tokens: 2000.0,
            total_tokens: 54_600.0,
            context_length,
        })
    }

    const CW: &str = r#"{"context_window":{"context_window_size":200000,"total_input_tokens":-5,"total_output_tokens":1250,
        "current_usage":{"input_tokens":1000,"output_tokens":500,"cache_read_input_tokens":48000,"cache_creation_input_tokens":2000}}}"#;

    #[test]
    fn token_widgets() {
        assert_eq!(with_tm(CW, None, r#"{"type":"tokens-input"}"#), "输入: 0");
        assert_eq!(with_tm(CW, None, r#"{"type":"tokens-output","rawValue":true}"#), "1.3k");
        assert_eq!(with_tm(CW, None, r#"{"type":"tokens-cached"}"#), "");
        assert_eq!(with_tm(CW, None, r#"{"type":"tokens-total"}"#), "");
        assert_eq!(with_tm(CW, tm(0.0), r#"{"type":"tokens-input"}"#), "输入: 1.2k");
        assert_eq!(with_tm(CW, tm(0.0), r#"{"type":"tokens-output"}"#), "输出: 3.4k");
        assert_eq!(with_tm(CW, tm(0.0), r#"{"type":"tokens-cached"}"#), "缓存: 50.0k");
        assert_eq!(with_tm(CW, tm(0.0), r#"{"type":"tokens-total"}"#), "合计: 54.6k");
        assert_eq!(with_tm("{}", None, r#"{"type":"tokens-input"}"#), "");
    }

    #[test]
    fn cache_widgets() {
        assert_eq!(r(CW, r#"{"type":"cache-hit-rate"}"#), "缓存命中: 96.0%");
        assert_eq!(r(CW, r#"{"type":"cache-read"}"#), "缓存读取: 48.0k (94.1%)");
        assert_eq!(r(CW, r#"{"type":"cache-write","rawValue":true}"#), "2.0k (3.9%)");
        let zero = r#"{"context_window":{"current_usage":{}}}"#;
        assert_eq!(r(zero, r#"{"type":"cache-hit-rate"}"#), "缓存命中: 0.0%");
        assert_eq!(r(zero, r#"{"type":"cache-read"}"#), "缓存读取: 0");
        assert_eq!(r(zero, r#"{"type":"cache-hit-rate","metadata":{"hideWhenEmpty":"true"}}"#), "");
        assert_eq!(r(zero, r#"{"type":"cache-write","metadata":{"hideWhenEmpty":"true"}}"#), "");
        let read_only = r#"{"context_window":{"current_usage":{"cache_read_input_tokens":10}}}"#;
        assert_eq!(r(read_only, r#"{"type":"cache-write","metadata":{"hideWhenEmpty":"TRUE"}}"#), "缓存写入: 0 (0.0%)");
        let creation_only = r#"{"context_window":{"current_usage":{"cache_creation_input_tokens":10}}}"#;
        assert_eq!(r(creation_only, r#"{"type":"cache-hit-rate","metadata":{"hideWhenEmpty":"true"}}"#), "");
        assert_eq!(r(creation_only, r#"{"type":"cache-hit-rate"}"#), "缓存命中: 0.0%");
        assert_eq!(r(r#"{"context_window":{"current_usage":5}}"#, r#"{"type":"cache-read"}"#), "缓存读取: n/a");
        assert_eq!(r("{}", r#"{"type":"cache-read","metadata":{"hideWhenEmpty":"true"}}"#), "");
        let session = r#"{"type":"cache-hit-rate","metadata":{"cacheScopeSession":"true"}}"#;
        assert_eq!(with_tm("{}", tm(0.0), session), "缓存命中: 96.0%");
        assert_eq!(with_tm(CW, None, session), "缓存命中: n/a");
        assert_eq!(with_tm("{}", tm(0.0), r#"{"type":"cache-read","metadata":{"cacheScopeSession":"true"}}"#), "缓存读取: 48.0k (93.8%)");
    }

    #[test]
    fn length_and_window() {
        assert_eq!(r(CW, r#"{"type":"context-length"}"#), "上下文: 51.0k");
        assert_eq!(
            r(r#"{"context_window":{"current_usage":"140.00000000000003"}}"#, r#"{"type":"context-length"}"#),
            "上下文: 140.00000000000003"
        );
        let pct = r#"{"context_window":{"context_window_size":1000000,"used_percentage":12.5}}"#;
        assert_eq!(r(pct, r#"{"type":"context-length","rawValue":true}"#), "125.0k");
        assert_eq!(with_tm("{}", tm(18_600.0), r#"{"type":"context-length"}"#), "上下文: 18.6k");
        assert_eq!(with_tm("{}", None, r#"{"type":"context-length"}"#), "");
        assert_eq!(r(CW, r#"{"type":"context-window"}"#), "窗口: 200.0k");
        assert_eq!(r(r#"{"model":{"id":"claude-opus-4-6[1m]"}}"#, r#"{"type":"context-window"}"#), "窗口: 1.0M");
        assert_eq!(r("{}", r#"{"type":"context-window","rawValue":true}"#), "200.0k");
    }

    #[test]
    fn percentages() {
        assert_eq!(r(CW, r#"{"type":"context-percentage"}"#), "已用: 25.8%");
        assert_eq!(r(CW, r#"{"type":"context-percentage","metadata":{"inverse":"true"}}"#), "剩余: 74.3%");
        let over = r#"{"context_window":{"used_percentage":130}}"#;
        assert_eq!(r(over, r#"{"type":"context-percentage","metadata":{"display":"slider"}}"#), "已用: ▓▓▓▓▓▓▓▓▓▓ 100.0%");
        assert_eq!(r(over, r#"{"type":"context-percentage","metadata":{"display":"slider-only","inverse":"true"}}"#), "剩余: ░░░░░░░░░░");
        assert_eq!(with_tm("{}", tm(50_000.0), r#"{"type":"context-percentage"}"#), "已用: 25.0%");
        assert_eq!(with_tm("{}", None, r#"{"type":"context-percentage"}"#), "");
        assert_eq!(r(CW, r#"{"type":"context-percentage-usable"}"#), "已用: 31.9%");
        let tiny = r#"{"context_window":{"context_window_size":1,"current_usage":0}}"#;
        assert_eq!(r(tiny, r#"{"type":"context-percentage-usable","metadata":{"display":"slider"}}"#), "已用: ░░░░░░░░░░ NaN%");
        let huge = r#"{"context_window":{"context_window_size":1,"current_usage":5}}"#;
        assert_eq!(r(huge, r#"{"type":"context-percentage-usable","metadata":{"inverse":"true"}}"#), "剩余: 0.0%");
        assert_eq!(with_tm(r#"{"model":"x (1m)"}"#, tm(80_000.0), r#"{"type":"context-percentage-usable"}"#), "已用: 10.0%");
        assert_eq!(with_tm("{}", None, r#"{"type":"context-percentage-usable"}"#), "");
    }

    #[test]
    fn flex_percentage() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        ctx.widgets.transcript.token_metrics.set(None).unwrap();
        assert_eq!(context_percentage(&ctx), 0.0);
        assert_eq!(context_percentage(&Fixture::new(CW).ctx()), 25.75);
    }

    #[test]
    fn bar() {
        let half = r#"{"context_window":{"context_window_size":200000,"current_usage":50000}}"#;
        assert_eq!(r(half, r#"{"type":"context-bar"}"#), "上下文: [████░░░░░░░░░░░░] 50k/200k (25%)");
        assert_eq!(
            r(half, r#"{"type":"context-bar","metadata":{"display":"progress"}}"#),
            format!("上下文: [{}{}] 50k/200k (25%)", "█".repeat(8), "░".repeat(24))
        );
        assert_eq!(r(half, r#"{"type":"context-bar","rawValue":true,"metadata":{"display":"slider"}}"#), "▓▓▓░░░░░░░ 50k/200k (25%)");
        assert_eq!(r(half, r#"{"type":"context-bar","metadata":{"display":"slider-only"}}"#), "上下文: ▓▓▓░░░░░░░");
        let over = r#"{"context_window":{"context_window_size":1000,"current_usage":18500}}"#;
        assert_eq!(r(over, r#"{"type":"context-bar","rawValue":true}"#), "[████████████████] 19k/1k (100%)");
        assert_eq!(
            with_tm(r#"{"model":"m [1m]"}"#, tm(250_000.0), r#"{"type":"context-bar","rawValue":true}"#),
            "[████░░░░░░░░░░░░] 250k/1.0M (25%)"
        );
        assert_eq!(with_tm(r#"{"context_window":{"current_usage":5}}"#, None, r#"{"type":"context-bar"}"#), "");
        assert_eq!(with_tm(r#"{"context_window":{"context_window_size":10}}"#, None, r#"{"type":"context-bar"}"#), "");
    }

    #[test]
    fn simple_fields() {
        assert_eq!(r(r#"{"cost":{"total_cost_usd":0.125}}"#, r#"{"type":"session-cost"}"#), "费用: $0.13");
        assert_eq!(r(r#"{"cost":{"total_cost_usd":-0.001}}"#, r#"{"type":"session-cost","rawValue":true}"#), "$-0.00");
        assert_eq!(r(r#"{"cost":{}}"#, r#"{"type":"session-cost"}"#), "");
        assert_eq!(r(r#"{"model":{"id":"x","display_name":"Opus 4.6 (1M context)"}}"#, r#"{"type":"model"}"#), "模型: Opus 4.6");
        assert_eq!(r(r#"{"model":{"id":"claude-x"}}"#, r#"{"type":"model","rawValue":true}"#), "claude-x");
        assert_eq!(r(r#"{"model":{"id":"claude-x","display_name":""}}"#, r#"{"type":"model"}"#), "");
        assert_eq!(r(r#"{"model":"a (b) c (d)"}"#, r#"{"type":"model"}"#), "模型: a");
        assert_eq!(r(r#"{"model":"Sonnet (beta) 4"}"#, r#"{"type":"model"}"#), "模型: Sonnet (beta) 4");
        assert_eq!(r(r#"{"output_style":{"name":"Explanatory"}}"#, r#"{"type":"output-style"}"#), "风格: Explanatory");
        assert_eq!(r(r#"{"output_style":{"name":""}}"#, r#"{"type":"output-style"}"#), "");
        assert_eq!(r(r#"{"version":"2.1.0"}"#, r#"{"type":"version"}"#), "v2.1.0");
        assert_eq!(r(r#"{"version":"2.1.0"}"#, r#"{"type":"version","rawValue":true}"#), "2.1.0");
        assert_eq!(r("{}", r#"{"type":"terminal-width"}"#), "终端: 120");
        let mut f = Fixture::new("{}");
        f.terminal_width = None;
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"terminal-width"}"#), &f.ctx()).unwrap(), "");
    }

    fn codex_r(stdin: &str, codex: &Codex, it: &str) -> String {
        let f = Fixture::new(stdin);
        crate::claude::widgets::render(&item(it), &f.codex_ctx(codex)).unwrap()
    }

    #[test]
    fn codex_model_and_effort() {
        let gpt = r#"{"model":{"id":"gpt-5.5","display_name":"GPT-5.5"},"effort":{"level":"high"}}"#;
        let mut c = codex();
        assert_eq!(codex_r(gpt, &c, r#"{"type":"model"}"#), "模型: GPT-5.5");
        c.service_tier = Some(String::new());
        assert_eq!(codex_r(gpt, &c, r#"{"type":"model","rawValue":true}"#), "GPT-5.5");
        c.service_tier = Some("Fast".into());
        assert_eq!(codex_r(gpt, &c, r#"{"type":"model"}"#), "模型: GPT-5.5 Fast");
        assert_eq!(codex_r(gpt, &c, r#"{"type":"model","rawValue":true}"#), "GPT-5.5 Fast");
        assert_eq!(codex_r(r#"{"model":{"display_name":""}}"#, &c, r#"{"type":"model"}"#), "");
        assert_eq!(codex_r(gpt, &c, r#"{"type":"thinking-effort"}"#), "思考: high");
        // Codex 的级别不按 Claude 的已知级别表加 `?`
        assert_eq!(codex_r(r#"{"effort":{"level":"Minimal"}}"#, &c, r#"{"type":"thinking-effort","rawValue":true}"#), "minimal");
        assert_eq!(codex_r(r#"{"effort":{"level":null}}"#, &c, r#"{"type":"thinking-effort","rawValue":true}"#), "default");
        // 没有 effort.level 时不读 transcript（Claude 模式会读到 low）
        let dir = crate::testing::TempDir::new("codex-effort");
        let line = serde_json::json!({"message": {"content": "<local-command-stdout>Set effort level to low</local-command-stdout>"}});
        let t = dir.write("t.jsonl", format!("{line}\n"));
        let stdin = format!(r#"{{"effort":{{}},"transcript_path":{}}}"#, serde_json::to_string(&t).unwrap());
        assert_eq!(r(&stdin, r#"{"type":"thinking-effort","rawValue":true}"#), "low");
        assert_eq!(codex_r(&stdin, &c, r#"{"type":"thinking-effort","rawValue":true}"#), "default");
    }

    #[test]
    fn codex_tokens_and_cache() {
        let mut c = codex();
        c.tokens = Some(CodexTokens { total_input: 100_000.0, cache_read_input: 80_000.0, cache_write_input: 1000.0, output: 5000.0 });
        // stdin 的本轮 current_usage 在 Codex 模式不用于 cache-*
        let stdin = r#"{"context_window":{"total_input_tokens":7,"current_usage":{"input_tokens":1,"cache_read_input_tokens":9}}}"#;
        let r = |it: &str| codex_r(stdin, &c, it);
        assert_eq!(r(r#"{"type":"tokens-input"}"#), "输入: 19.0k");
        assert_eq!(r(r#"{"type":"tokens-output"}"#), "输出: 5.0k");
        assert_eq!(r(r#"{"type":"tokens-cached"}"#), "缓存: 81.0k");
        assert_eq!(r(r#"{"type":"tokens-total","rawValue":true}"#), "25.0k");
        assert_eq!(r(r#"{"type":"cache-read"}"#), "缓存读取: 80.0k (80.0%)");
        assert_eq!(r(r#"{"type":"cache-write"}"#), "缓存写入: 1.0k (1.0%)");
        assert_eq!(r(r#"{"type":"cache-hit-rate","metadata":{"cacheScopeSession":"true"}}"#), "缓存命中: 80.0%");
        // 快照没有 thread.usage.total：tokens-input/output 取 stdin context_window 的累计值，cache-* 无数据
        let c = codex();
        assert_eq!(codex_r(stdin, &c, r#"{"type":"tokens-input"}"#), "输入: 7");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"tokens-total"}"#), "");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"cache-read"}"#), "缓存读取: n/a");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"cache-read","metadata":{"hideWhenEmpty":"true"}}"#), "");
    }

    #[test]
    fn codex_context_window() {
        let c = codex();
        let cw =
            r#"{"context_window":{"context_window_size":272000,"used_percentage":25,"remaining_percentage":75,"current_usage":68000}}"#;
        assert_eq!(codex_r(cw, &c, r#"{"type":"context-percentage","metadata":{"inverse":"true"}}"#), "剩余: 75.0%");
        assert_eq!(codex_r(cw, &c, r#"{"type":"context-length"}"#), "上下文: 68.0k");
        assert_eq!(codex_r(cw, &c, r#"{"type":"context-window"}"#), "窗口: 272.0k");
        assert_eq!(codex_r(cw, &c, r#"{"type":"context-percentage-usable"}"#), "已用: 31.3%");
        assert_eq!(codex_r(cw, &c, r#"{"type":"context-bar","rawValue":true}"#), "[████░░░░░░░░░░░░] 68k/272k (25%)");
        let f = Fixture::new(cw);
        assert_eq!(context_percentage(&f.codex_ctx(&c)), 25.0);
        // 没有窗口大小：不按模型名或默认值推断，也不用 transcript 的上下文长度
        let f = Fixture::new(r#"{"model":"x [1m]"}"#);
        let ctx = f.codex_ctx(&c);
        ctx.widgets.transcript.token_metrics.set(tm(50_000.0)).unwrap();
        for ty in ["context-window", "context-percentage", "context-percentage-usable", "context-length", "context-bar"] {
            assert_eq!(crate::claude::widgets::render(&item(&format!(r#"{{"type":"{ty}"}}"#)), &ctx).unwrap(), "", "{ty}");
        }
        assert_eq!(context_percentage(&ctx), 0.0);
        // 有长度没有窗口
        assert_eq!(codex_r(r#"{"context_window":{"current_usage":5}}"#, &c, r#"{"type":"context-percentage-usable"}"#), "");
    }

    #[test]
    fn codex_stdin_fields_and_width() {
        let c = codex();
        let stdin = r#"{"version":"0.177.4","cost":{"total_cost_usd":1.5}}"#;
        assert_eq!(codex_r(stdin, &c, r#"{"type":"version"}"#), "v0.177.4");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"session-cost"}"#), "费用: $1.50");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"output-style"}"#), "");
        assert_eq!(codex_r(stdin, &c, r#"{"type":"terminal-width"}"#), "");
    }

    #[test]
    fn paren_suffix() {
        assert_eq!(strip_paren_suffix("x \n (y)"), "x");
        assert_eq!(strip_paren_suffix("x (a\n b)"), "x (a\n b)");
        assert_eq!(strip_paren_suffix("(a)"), "");
        assert_eq!(strip_paren_suffix("a)"), "a)");
    }

    #[test]
    fn effort_from_stdin() {
        assert_eq!(r(r#"{"effort":{"level":"HIGH"}}"#, r#"{"type":"thinking-effort"}"#), "思考: high");
        assert_eq!(r(r#"{"effort":{"level":"super-max"}}"#, r#"{"type":"thinking-effort","rawValue":true}"#), "super-max?");
        assert_eq!(r(r#"{"effort":{"level":null},"transcript_path":"/nonexistent"}"#, r#"{"type":"thinking-effort"}"#), "思考: default");
    }
}
