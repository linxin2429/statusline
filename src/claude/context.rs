// 渲染上下文：一次渲染中所有 widget 共用的只读输入、按需计算的共享数据，以及各组自己的缓存。
//
// 共享数据（token 统计、速度、用量、压缩次数、技能、会话时长、5 小时块）放在 `Shared` 的 OnceCell 中，
// 由所属组的函数在第一次被调用时计算并填入（见各组文件的数据函数），配置里没有相关 widget 时不会计算。
// 单元测试可以先 `set` 这些 OnceCell 注入数据，绕开 transcript、网络等外部输入。

use super::colors::Colors;
use super::settings::Settings;
use super::skills::SkillsMetrics;
use super::status::StatusJson;
use super::widgets;
use std::cell::OnceCell;
use std::fmt;

/// widget 渲染或数据准备中的错误：中止整次渲染，stderr 打印原因，退出码 1（stdout 不输出任何行）
#[derive(Clone, Debug, PartialEq)]
pub struct RenderError(pub String);

impl RenderError {
    pub fn new(msg: impl Into<String>) -> Self {
        RenderError(msg.into())
    }

    /// 尚未实现的 widget 或数据函数
    pub fn unimplemented(what: &str) -> Self {
        RenderError(format!("未实现: {what}"))
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RenderError {}

impl From<std::io::Error> for RenderError {
    fn from(e: std::io::Error) -> Self {
        RenderError(e.to_string())
    }
}

/// widget 的渲染结果；空串表示不显示
pub type WidgetResult = Result<String, RenderError>;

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

/// 按需计算的共享数据。每个字段只由注释中的组写入，其他组通过该组的数据函数读取
#[derive(Default)]
pub struct Shared {
    /// transcript 组 `token_metrics`；None 表示 stdin 没有 transcript_path
    pub token_metrics: OnceCell<Option<TokenMetrics>>,
    /// transcript 组 `session_duration_ms`：transcript 首末时间戳之差
    pub session_duration_ms: OnceCell<Option<i64>>,
    /// transcript 组 `speed_metrics`
    pub speed: OnceCell<Option<SpeedMetricsCollection>>,
    /// transcript 组 `compaction_stats`
    pub compaction: OnceCell<CompactionStats>,
    /// transcript 组 `block_metrics`
    pub block: OnceCell<Option<BlockMetrics>>,
    /// usage 组 `usage_data`
    pub usage: OnceCell<Option<UsageData>>,
    /// misc 组 `skills_metrics`；None 表示 stdin 没有 session_id
    pub skills: OnceCell<Option<SkillsMetrics>>,
}

pub struct RenderContext<'a> {
    pub data: &'a StatusJson,
    pub settings: &'a Settings,
    pub colors: Colors,
    /// 探测到的终端宽度（每次渲染探测一次）
    pub terminal_width: Option<i64>,
    /// 本次渲染的当前时间（Unix 毫秒），所有 widget 共用同一时刻
    pub now_ms: i64,
    pub shared: Shared,
    pub git: widgets::git::State,
    pub context: widgets::context::State,
    pub transcript: widgets::transcript::State,
    pub usage: widgets::usage::State,
    pub misc: widgets::misc::State,
    pub jj: widgets::jj::State,
}

impl<'a> RenderContext<'a> {
    pub fn new(data: &'a StatusJson, settings: &'a Settings, terminal_width: Option<i64>, now_ms: i64) -> Self {
        RenderContext {
            data,
            settings,
            colors: Colors::new(settings.color_level),
            terminal_width,
            now_ms,
            shared: Shared::default(),
            git: Default::default(),
            context: Default::default(),
            transcript: Default::default(),
            usage: Default::default(),
            misc: Default::default(),
            jj: Default::default(),
        }
    }

    pub fn minimalist(&self) -> bool {
        self.settings.minimalist_mode
    }
}

/// OnceCell 的惰性初始化：已有值时直接返回，否则计算、填入并返回；计算失败时不填入
pub fn lazy<T>(cell: &OnceCell<T>, init: impl FnOnce() -> Result<T, RenderError>) -> Result<&T, RenderError> {
    if let Some(v) = cell.get() {
        return Ok(v);
    }
    let v = init()?;
    Ok(cell.get_or_init(|| v))
}
