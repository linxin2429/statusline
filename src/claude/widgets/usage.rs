// usage 组：session-usage、weekly-*、extra-usage-*、reset-timer（block-reset-timer）、weekly-reset-timer，
// 以及用量数据（stdin rate_limits 优先，不足时调用用量 API：系统 curl，凭据经 stdin 以 `-K -` 传入，结果缓存）。
// 功能参考 docs/ccstatusline/06。当前为桩：数据函数只返回测试注入的值。

use crate::claude::context::{RenderContext, RenderError, UsageData, WidgetResult, lazy};
use crate::claude::settings::Item;

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}

/// 用量数据；没有任何来源时为 None
pub fn usage_data<'c>(ctx: &'c RenderContext) -> Result<Option<&'c UsageData>, RenderError> {
    lazy(&ctx.shared.usage, || Err(RenderError::unimplemented("usage_data"))).map(Option::as_ref)
}
