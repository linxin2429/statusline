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
            widgets: widgets::State::default(),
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
