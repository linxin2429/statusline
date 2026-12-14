// git 组：所有 git-* 类型与 worktree-mode/name/branch/original-branch，含 git-review（gh/glab）缓存与后台刷新。
// 功能参考 docs/ccstatusline/03。当前为桩。

use crate::claude::context::{RenderContext, RenderError, WidgetResult};
use crate::claude::settings::Item;

/// 本组在一次渲染内的缓存（如 git status 的结果），惰性填充
#[derive(Default)]
pub struct State {}

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Err(RenderError::unimplemented(&item.widget_type))
}

/// git-review 后台刷新子进程的命令行标志：`statusline --internal-refresh-git-review-cache <cwd> <metadata|checks> <lock>`
pub const REVIEW_REFRESH_FLAG: &str = "--internal-refresh-git-review-cache";

/// 后台刷新子进程入口，`args` 是标志之后的参数。返回退出码
pub fn refresh_review_cache_from_cli(_args: &[String]) -> i32 {
    eprintln!("statusline: 未实现 git-review 后台刷新");
    1
}
