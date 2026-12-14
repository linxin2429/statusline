// context 组：tokens-*、cache-hit-rate/read/write、context-*、session-cost、model、output-style、
// thinking-effort、version、terminal-width。token 统计由 transcript 组的 `token_metrics` 提供。
// 功能参考 docs/ccstatusline/04。当前为桩。

use crate::claude::context::{RenderContext, RenderError, WidgetResult};
use crate::claude::settings::Item;

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}

/// 上下文已用百分比（0–100）。渲染器在 flexMode `full-until-compact` 时用它和 compactThreshold 比较
pub fn context_percentage(_ctx: &RenderContext) -> Result<f64, RenderError> {
    Err(RenderError::unimplemented("context_percentage"))
}
