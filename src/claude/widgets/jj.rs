// jj 组：所有 jj-* 类型（Jujutsu 仓库信息）。功能参考 docs/ccstatusline/08。当前为桩。

use crate::claude::context::{RenderContext, RenderError, WidgetResult};
use crate::claude::settings::Item;

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}
