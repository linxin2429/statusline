// misc 组：session-name、claude-session-id、claude-account-email、skills、vim-mode、sandbox-status、
// remote-control-status、voice-status、free-memory、current-working-dir、link、custom-command。
// 功能参考 docs/ccstatusline/07。当前 widget 为桩。

use crate::claude::context::{RenderContext, RenderError, WidgetResult, lazy};
use crate::claude::settings::Item;
use crate::claude::skills::{self, SkillsMetrics};

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}

/// 本会话的技能使用统计（`--hook` 写入的记录）；stdin 没有 session_id 时为 None
pub fn skills_metrics<'c>(ctx: &'c RenderContext) -> Result<Option<&'c SkillsMetrics>, RenderError> {
    lazy(&ctx.shared.skills, || match ctx.data.session_id() {
        Some(id) => Ok(Some(skills::get_skills_metrics(id)?)),
        None => Ok(None),
    })
    .map(Option::as_ref)
}
