// widget 注册表与分派。每个组文件导出 `State`（Default）与 `render(item, ctx)`；
// 新增 widget 只改组文件和这里的表。separator、flex-separator 不在表中，由渲染器处理。

pub mod basic;
pub mod common;
pub mod context;
pub mod git;
pub mod jj;
pub mod misc;
pub mod transcript;
pub mod usage;

use super::context::{RenderContext, WidgetResult};
use super::settings::Item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Basic,
    Git,
    Context,
    Transcript,
    Usage,
    Misc,
    Jj,
}

/// 注册表中的 widget：所属组与 `getDefaultColor()`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetInfo {
    pub group: Group,
    pub default_color: &'static str,
}

/// 注册表查询（`git-pr` 在加载配置时已替换为 `git-review`）：未注册的类型（含 `separator`、`flex-separator`）为 None
pub fn lookup(widget_type: &str) -> Option<WidgetInfo> {
    use Group::*;
    let (group, default_color) = match widget_type {
        "model" => (Context, "cyan"),
        "output-style" => (Context, "cyan"),
        "git-branch" => (Git, "magenta"),
        "git-changes" => (Git, "yellow"),
        "git-insertions" => (Git, "green"),
        "git-deletions" => (Git, "red"),
        "git-staged-files" => (Git, "green"),
        "git-unstaged-files" => (Git, "yellow"),
        "git-untracked-files" => (Git, "red"),
        "git-clean-status" => (Git, "green"),
        "git-root-dir" => (Git, "cyan"),
        "git-review" => (Git, "cyan"),
        "git-ci-status" => (Git, "green"),
        "git-worktree" => (Git, "blue"),
        "git-status" => (Git, "yellow"),
        "git-staged" => (Git, "green"),
        "git-unstaged" => (Git, "yellow"),
        "git-untracked" => (Git, "red"),
        "git-ahead-behind" => (Git, "cyan"),
        "git-conflicts" => (Git, "red"),
        "git-sha" => (Git, "gray"),
        "git-origin-owner" => (Git, "cyan"),
        "git-origin-repo" => (Git, "cyan"),
        "git-origin-owner-repo" => (Git, "cyan"),
        "git-upstream-owner" => (Git, "magenta"),
        "git-upstream-repo" => (Git, "magenta"),
        "git-upstream-owner-repo" => (Git, "magenta"),
        "git-is-fork" => (Git, "yellow"),
        "worktree-mode" => (Git, "yellow"),
        "worktree-name" => (Git, "yellow"),
        "worktree-branch" => (Git, "yellow"),
        "worktree-original-branch" => (Git, "yellow"),
        "jj-bookmarks" => (Jj, "magenta"),
        "jj-workspace" => (Jj, "blue"),
        "jj-root-dir" => (Jj, "cyan"),
        "jj-changes" => (Jj, "yellow"),
        "jj-insertions" => (Jj, "green"),
        "jj-deletions" => (Jj, "red"),
        "jj-description" => (Jj, "white"),
        "jj-revision" => (Jj, "green"),
        "current-working-dir" => (Misc, "blue"),
        "tokens-input" => (Context, "blue"),
        "tokens-output" => (Context, "white"),
        "tokens-cached" => (Context, "cyan"),
        "tokens-total" => (Context, "cyan"),
        "cache-hit-rate" => (Context, "green"),
        "cache-read" => (Context, "green"),
        "cache-write" => (Context, "yellow"),
        "input-speed" => (Transcript, "cyan"),
        "output-speed" => (Transcript, "cyan"),
        "total-speed" => (Transcript, "cyan"),
        "context-length" => (Context, "brightBlack"),
        "context-window" => (Context, "brightBlack"),
        "context-percentage" => (Context, "blue"),
        "context-percentage-usable" => (Context, "green"),
        "session-clock" => (Transcript, "yellow"),
        "session-cost" => (Context, "green"),
        "block-timer" => (Transcript, "yellow"),
        "terminal-width" => (Context, "gray"),
        "version" => (Context, "gray"),
        "custom-text" => (Basic, "white"),
        "custom-symbol" => (Basic, "white"),
        "custom-command" => (Misc, "white"),
        "link" => (Misc, "cyan"),
        "claude-session-id" => (Misc, "cyan"),
        "claude-account-email" => (Misc, "blue"),
        "sandbox-status" => (Misc, "green"),
        "session-name" => (Misc, "cyan"),
        "free-memory" => (Misc, "cyan"),
        "session-usage" => (Usage, "brightBlue"),
        "weekly-usage" => (Usage, "brightBlue"),
        "extra-usage-utilization" => (Usage, "green"),
        "extra-usage-remaining" => (Usage, "green"),
        "extra-usage-used" => (Usage, "green"),
        "weekly-sonnet-usage" => (Usage, "brightBlue"),
        "weekly-opus-usage" => (Usage, "brightBlue"),
        "reset-timer" => (Usage, "brightBlue"),
        "weekly-reset-timer" => (Usage, "brightBlue"),
        "context-bar" => (Context, "blue"),
        "skills" => (Misc, "magenta"),
        "thinking-effort" => (Context, "magenta"),
        "vim-mode" => (Misc, "green"),
        "voice-status" => (Misc, "magenta"),
        "remote-control-status" => (Misc, "blue"),
        "compaction-counter" => (Transcript, "yellow"),
        "cache-timer" => (Transcript, "brightCyan"),
        _ => return None,
    };
    Some(WidgetInfo { group, default_color })
}

/// widget 未配置 color 时的颜色：注册表中的 widget 用其默认色，否则为 `"white"`
pub fn default_color(widget_type: &str) -> &'static str {
    lookup(widget_type).map_or("white", |w| w.default_color)
}

/// 渲染一个 widget 的文本（不含颜色，颜色由渲染器加）；未注册的类型渲染为空
pub fn render(item: &Item, ctx: &RenderContext) -> WidgetResult {
    let Some(info) = lookup(&item.widget_type) else {
        return Ok(String::new());
    };
    match info.group {
        Group::Basic => basic::render(item, ctx),
        Group::Git => git::render(item, ctx),
        Group::Context => context::render(item, ctx),
        Group::Transcript => transcript::render(item, ctx),
        Group::Usage => usage::render(item, ctx),
        Group::Misc => misc::render(item, ctx),
        Group::Jj => jj::render(item, ctx),
    }
}

/// widget 单元测试的固定输入：stdin JSON 与配置 JSON 解析后的数据，构造 RenderContext
#[cfg(test)]
pub mod testing {
    use crate::claude::context::RenderContext;
    use crate::claude::settings::{self, Item, Settings};
    use crate::claude::status::{self, StatusJson};

    /// 测试用的固定时刻：2026-01-01T00:00:00Z
    pub const NOW_MS: i64 = 1_767_225_600_000;

    pub struct Fixture {
        pub data: StatusJson,
        pub settings: Settings,
        pub terminal_width: Option<i64>,
    }

    impl Fixture {
        /// stdin JSON，默认配置，终端宽 120
        pub fn new(stdin: &str) -> Self {
            Self::with_settings(stdin, "{}")
        }

        /// stdin JSON 与 v3 配置 JSON
        pub fn with_settings(stdin: &str, settings_json: &str) -> Self {
            let data = status::parse_status(&serde_json::from_str(stdin).expect("stdin JSON")).expect("stdin 校验");
            let settings = settings::parse_settings(&serde_json::from_str(settings_json).expect("配置 JSON")).expect("配置校验");
            Fixture { data, settings, terminal_width: Some(120) }
        }

        /// 新的渲染上下文（共享数据为空，可先 `ctx.shared.xxx.set(..)` 注入）
        pub fn ctx(&self) -> RenderContext<'_> {
            RenderContext::new(&self.data, &self.settings, self.terminal_width, NOW_MS)
        }
    }

    /// 从 JSON 构造一个 item（`id` 可省略）
    pub fn item(json: &str) -> Item {
        let mut v: serde_json::Value = serde_json::from_str(json).expect("item JSON");
        v.as_object_mut().expect("item 是对象").entry("id").or_insert_with(|| "t".into());
        let wrapped = serde_json::json!({ "lines": [[v]] });
        settings::parse_settings(&wrapped).expect("item 校验").lines.remove(0).remove(0)
    }
}
