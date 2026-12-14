// transcript 组：input/output/total-speed、compaction-counter、cache-timer、block-timer、session-clock，
// 以及 transcript 统计（token、速度、压缩、会话时长、5 小时块）。transcript 增量缓存放在 cache 目录。
// 功能参考 docs/ccstatusline/05。当前为桩：数据函数只返回测试注入的值。

use crate::claude::context::{
    BlockMetrics, CompactionStats, RenderContext, RenderError, SpeedMetricsCollection, TokenMetrics, WidgetResult, lazy,
};
use crate::claude::settings::Item;

/// 本组在一次渲染内的缓存
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}

/// 主会话 token 统计；stdin 没有 transcript_path 时为 None
pub fn token_metrics<'c>(ctx: &'c RenderContext) -> Result<Option<&'c TokenMetrics>, RenderError> {
    lazy(&ctx.shared.token_metrics, || Err(RenderError::unimplemented("token_metrics"))).map(Option::as_ref)
}

/// 会话时长（transcript 首末时间戳之差，毫秒）；无法得到时为 None
pub fn session_duration_ms(ctx: &RenderContext) -> Result<Option<i64>, RenderError> {
    lazy(&ctx.shared.session_duration_ms, || Err(RenderError::unimplemented("session_duration_ms"))).copied()
}

/// 速度统计（含子代理 transcript），窗口取所有速度 widget 的 `metadata.windowSeconds`；无 transcript_path 时为 None
pub fn speed_metrics<'c>(ctx: &'c RenderContext) -> Result<Option<&'c SpeedMetricsCollection>, RenderError> {
    lazy(&ctx.shared.speed, || Err(RenderError::unimplemented("speed_metrics"))).map(Option::as_ref)
}

/// 上下文压缩统计；无 transcript_path 时为全 0
pub fn compaction_stats<'c>(ctx: &'c RenderContext) -> Result<&'c CompactionStats, RenderError> {
    lazy(&ctx.shared.compaction, || Err(RenderError::unimplemented("compaction_stats")))
}

/// 当前 5 小时块（扫描 Claude 项目目录下的 transcript，结果缓存）；没有活动块时为 None
pub fn block_metrics<'c>(ctx: &'c RenderContext) -> Result<Option<&'c BlockMetrics>, RenderError> {
    lazy(&ctx.shared.block, || Err(RenderError::unimplemented("block_metrics"))).map(Option::as_ref)
}
