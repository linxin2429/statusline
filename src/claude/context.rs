// 渲染上下文：一次渲染中所有 widget 共用的只读输入，以及各组的缓存与按需计算的数据（`widgets::State`）。

use super::colors::Colors;
use super::settings::Settings;
use super::status::StatusJson;
use super::widgets;
use std::cell::OnceCell;
use std::fmt;
use std::path::PathBuf;

/// widget 渲染或数据准备中的错误：中止整次渲染，stderr 打印原因，退出码 1（stdout 不输出任何行）
#[derive(Clone, Debug, PartialEq)]
pub struct RenderError(pub String);

impl RenderError {
    pub fn new(msg: impl Into<String>) -> Self {
        RenderError(msg.into())
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RenderError {}

/// widget 的渲染结果；空串表示不显示
pub type WidgetResult = Result<String, RenderError>;

/// 状态数据的来源。Codex 模式的 `StatusJson` 由 MCP 快照转换而来，没有 transcript，
/// 也不读取 Claude 的 hook 记录、设置文件、凭据和用量 API；快照中 `StatusJson` 没有对应字段的数据在 [`Codex`] 中
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Claude,
    Codex(&'a Codex),
}

/// Codex 快照中由 widget 直接使用的数据
#[derive(Clone, Debug, PartialEq)]
pub struct Codex {
    /// `thread.agent.state` 原文：starting、ready、working、waiting、thinking
    pub run_state: String,
    /// 输出速率；Err 为显示给用户的不可用说明（如「实时速率不可用」「计时不可用」）
    pub rate: Result<Option<CodexRate>, String>,
    /// `thread.name`
    pub thread_name: Option<String>,
    /// `thread.model.service_tier_display_name`
    pub service_tier: Option<String>,
    /// `thread.permissions.display_name`
    pub permissions: Option<String>,
    /// `thread.usage.total`
    pub tokens: Option<CodexTokens>,
    /// `account.rate_limits` 中所有非空的 primary、secondary 窗口，按快照顺序
    pub limits: Vec<CodexLimit>,
}

/// 输出速率（token/秒）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CodexRate {
    pub tokens_per_sec: f64,
    /// true：生成中，最近 5 秒窗口的实时速率；false：本轮已完成消息的平均速率
    pub live: bool,
}

/// Codex 会话累计 token（`thread.usage.total`）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodexTokens {
    /// 全部输入，含缓存读写
    pub total_input: f64,
    pub cache_read_input: f64,
    pub cache_write_input: f64,
    pub output: f64,
}

/// 一个用量限额窗口
#[derive(Clone, Debug, PartialEq)]
pub struct CodexLimit {
    /// `limit_id`，如 `codex`
    pub limit_id: String,
    /// 窗口长度（分钟）；300 是 5 小时窗口，10080 是每周窗口
    pub window_minutes: Option<f64>,
    /// 已用百分比，可能超过 100
    pub used_percent: f64,
    /// 重置时刻（Unix 秒）
    pub resets_at: Option<f64>,
}

pub struct RenderContext<'a> {
    pub data: &'a StatusJson,
    pub settings: &'a Settings,
    pub colors: Colors,
    /// 探测到的终端宽度（每次渲染探测一次）
    pub terminal_width: Option<i64>,
    /// 本次渲染的当前时间（Unix 毫秒），所有 widget 共用同一时刻
    pub now_ms: i64,
    /// 本程序的缓存目录（git、transcript 扫描、5 小时块、思考强度、会话名、账户邮箱）
    pub cache_dir: PathBuf,
    /// 状态数据的来源，`new` 设为 Claude
    pub source: Source<'a>,
    /// 仅常驻的 Codex 进程提供，按工作目录隔离。
    pub git_cache: Option<&'a widgets::git::Cache>,
    pub widgets: widgets::State,
}

impl<'a> RenderContext<'a> {
    pub fn new(data: &'a StatusJson, settings: &'a Settings, terminal_width: Option<i64>, now_ms: i64, cache_dir: PathBuf) -> Self {
        RenderContext {
            data,
            settings,
            colors: Colors::new(settings.color_level),
            terminal_width,
            now_ms,
            cache_dir,
            source: Source::Claude,
            git_cache: None,
            widgets: widgets::State::default(),
        }
    }

    /// Codex 模式的数据；Claude 模式为 None
    pub fn codex(&self) -> Option<&'a Codex> {
        match self.source {
            Source::Codex(codex) => Some(codex),
            Source::Claude => None,
        }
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
