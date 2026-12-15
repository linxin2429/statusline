// widget 注册表与分派。每个组文件用 `kinds!` 声明本组的 `Kind`（类型字符串与默认色），导出 `State`（Default）
// 与 `render(kind, item, ctx)`；新增 widget 只需在组文件的表里加一行，并在该组的 `render` 中加一个分支。
// separator、flex-separator 不是 widget，由渲染器处理。

/// 由 `变体 = "类型", "默认色";` 表生成组内的 widget 枚举，带 `parse`（类型字符串）与 `default_color`
macro_rules! kinds {
    (pub enum $name:ident { $($variant:ident = $ty:literal, $color:literal;)+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant,)+
        }

        impl $name {
            pub fn parse(s: &str) -> Option<Self> {
                match s {
                    $($ty => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub fn default_color(self) -> &'static str {
                match self {
                    $(Self::$variant => $color,)+
                }
            }
        }
    };
}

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

/// 已注册的 widget：所属组与组内类型
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Widget {
    Basic(basic::Kind),
    Git(git::Kind),
    Context(context::Kind),
    Transcript(transcript::Kind),
    Usage(usage::Kind),
    Misc(misc::Kind),
    Jj(jj::Kind),
}

impl Widget {
    /// 按 `type` 字符串查注册表（`git-pr` 是 `git-review` 的旧名）；未注册的类型为 None
    pub fn parse(s: &str) -> Option<Self> {
        if s == "git-pr" {
            return Some(Widget::Git(git::Kind::Review));
        }
        basic::Kind::parse(s)
            .map(Widget::Basic)
            .or_else(|| git::Kind::parse(s).map(Widget::Git))
            .or_else(|| context::Kind::parse(s).map(Widget::Context))
            .or_else(|| transcript::Kind::parse(s).map(Widget::Transcript))
            .or_else(|| usage::Kind::parse(s).map(Widget::Usage))
            .or_else(|| misc::Kind::parse(s).map(Widget::Misc))
            .or_else(|| jj::Kind::parse(s).map(Widget::Jj))
    }

    /// `getDefaultColor()`
    pub fn default_color(self) -> &'static str {
        match self {
            Widget::Basic(k) => k.default_color(),
            Widget::Git(k) => k.default_color(),
            Widget::Context(k) => k.default_color(),
            Widget::Transcript(k) => k.default_color(),
            Widget::Usage(k) => k.default_color(),
            Widget::Misc(k) => k.default_color(),
            Widget::Jj(k) => k.default_color(),
        }
    }
}

/// 各组在一次渲染内的缓存与按需计算的数据，由所属组的函数惰性填充。
/// 单元测试可以先 `set` 其中的 OnceCell 注入数据，绕开 transcript、网络等外部输入
#[derive(Default)]
pub struct State {
    pub(in crate::claude) git: git::State,
    pub(in crate::claude) context: context::State,
    pub(in crate::claude) transcript: transcript::State,
    pub(in crate::claude) usage: usage::State,
    pub(in crate::claude) misc: misc::State,
    pub(in crate::claude) jj: jj::State,
}

/// 渲染一个 widget 的文本（不含颜色，颜色由渲染器加）；未注册的类型与布局项渲染为空
pub fn render(item: &Item, ctx: &RenderContext) -> WidgetResult {
    let Some(widget) = item.widget() else {
        return Ok(String::new());
    };
    let text = match widget {
        Widget::Basic(k) => basic::render(k, item, ctx),
        Widget::Git(k) => git::render(k, item, ctx),
        Widget::Context(k) => context::render(k, item, ctx),
        Widget::Transcript(k) => transcript::render(k, item, ctx),
        Widget::Usage(k) => usage::render(k, item, ctx),
        Widget::Misc(k) => misc::render(k, item, ctx),
        Widget::Jj(k) => jj::render(k, item, ctx),
    }?;
    Ok(text.unwrap_or_default())
}

/// widget 单元测试的固定输入：stdin JSON 与配置 JSON 解析后的数据，构造 RenderContext
#[cfg(test)]
pub mod testing {
    use crate::claude::context::{Codex, RenderContext, Source};
    use crate::claude::settings::{self, Item, Settings};
    use crate::claude::status::{self, StatusJson};
    use crate::testing::TempDir;

    /// 测试用的固定时刻：2026-01-01T00:00:00Z
    pub const NOW_MS: i64 = 1_767_225_600_000;

    pub struct Fixture {
        pub data: StatusJson,
        pub settings: Settings,
        pub terminal_width: Option<i64>,
        /// 渲染上下文的缓存目录，测试不读写真实的 ~/.cache
        pub cache_dir: TempDir,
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
            Fixture { data, settings, terminal_width: Some(120), cache_dir: TempDir::new("widget-cache") }
        }

        /// 新的渲染上下文（各组数据为空，可先 `ctx.widgets.<组>.<字段>.set(..)` 注入）
        pub fn ctx(&self) -> RenderContext<'_> {
            RenderContext::new(&self.data, &self.settings, self.terminal_width, NOW_MS, self.cache_dir.to_path_buf())
        }

        /// Codex 模式的渲染上下文
        pub fn codex_ctx<'a>(&'a self, codex: &'a Codex) -> RenderContext<'a> {
            let mut ctx = self.ctx();
            ctx.source = Source::Codex(codex);
            ctx
        }
    }

    /// Codex 模式的数据：运行状态 ready，其余为空
    pub fn codex() -> Codex {
        Codex {
            run_state: "ready".into(),
            rate: Ok(None),
            thread_name: None,
            service_tier: None,
            permissions: None,
            tokens: None,
            limits: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Codex 默认行在 Codex 数据上的完整渲染（工作目录不在 git 仓库中，分支与 PR 不显示）
    #[test]
    fn codex_default_line_renders() {
        use crate::claude::context::{CodexRate, CodexTokens};
        let dir = crate::testing::TempDir::new("codex-default");
        let stdin = serde_json::json!({
            "session_id": "t1",
            "cwd": dir.to_path_buf(),
            "model": {"id": "gpt-5.5", "display_name": "GPT-5.5"},
            "effort": {"level": "high"},
            "context_window": {"context_window_size": 272000, "used_percentage": 25, "current_usage": 68000},
        });
        let mut f = testing::Fixture::new(&stdin.to_string());
        f.settings = std::mem::take(&mut f.settings).into_codex();
        let mut c = testing::codex();
        c.run_state = "working".into();
        c.service_tier = Some("Fast".into());
        c.rate = Ok(Some(CodexRate { tokens_per_sec: 40.0, live: true }));
        c.tokens = Some(CodexTokens { total_input: 100_000.0, cache_read_input: 80_000.0, cache_write_input: 0.0, output: 5000.0 });
        let lines = crate::claude::render::render_lines(&f.codex_ctx(&c)).unwrap();
        let text: Vec<_> = lines.iter().map(|l| crate::claude::ansi::visible_text(l).into_owned()).collect();
        assert_eq!(text, ["GPT-5.5 Fast high · 剩余: 75.0% · 合计: 25.0k · working · ~40.0 t/s"]);
    }

    /// 注册表：每个类型解析到的 widget 与默认色不变
    #[test]
    fn registry_types_and_colors() {
        const TABLE: [(&str, &str); 87] = [
            ("model", "cyan"),
            ("output-style", "cyan"),
            ("git-branch", "magenta"),
            ("git-changes", "yellow"),
            ("git-insertions", "green"),
            ("git-deletions", "red"),
            ("git-staged-files", "green"),
            ("git-unstaged-files", "yellow"),
            ("git-untracked-files", "red"),
            ("git-clean-status", "green"),
            ("git-root-dir", "cyan"),
            ("git-review", "cyan"),
            ("git-ci-status", "green"),
            ("git-worktree", "blue"),
            ("git-status", "yellow"),
            ("git-staged", "green"),
            ("git-unstaged", "yellow"),
            ("git-untracked", "red"),
            ("git-ahead-behind", "cyan"),
            ("git-conflicts", "red"),
            ("git-sha", "gray"),
            ("git-origin-owner", "cyan"),
            ("git-origin-repo", "cyan"),
            ("git-origin-owner-repo", "cyan"),
            ("git-upstream-owner", "magenta"),
            ("git-upstream-repo", "magenta"),
            ("git-upstream-owner-repo", "magenta"),
            ("git-is-fork", "yellow"),
            ("worktree-mode", "yellow"),
            ("worktree-name", "yellow"),
            ("worktree-branch", "yellow"),
            ("worktree-original-branch", "yellow"),
            ("jj-bookmarks", "magenta"),
            ("jj-workspace", "blue"),
            ("jj-root-dir", "cyan"),
            ("jj-changes", "yellow"),
            ("jj-insertions", "green"),
            ("jj-deletions", "red"),
            ("jj-description", "white"),
            ("jj-revision", "green"),
            ("current-working-dir", "blue"),
            ("tokens-input", "blue"),
            ("tokens-output", "white"),
            ("tokens-cached", "cyan"),
            ("tokens-total", "cyan"),
            ("cache-hit-rate", "green"),
            ("cache-read", "green"),
            ("cache-write", "yellow"),
            ("input-speed", "cyan"),
            ("output-speed", "cyan"),
            ("total-speed", "cyan"),
            ("context-length", "brightBlack"),
            ("context-window", "brightBlack"),
            ("context-percentage", "blue"),
            ("context-percentage-usable", "green"),
            ("session-clock", "yellow"),
            ("session-cost", "green"),
            ("block-timer", "yellow"),
            ("terminal-width", "gray"),
            ("version", "gray"),
            ("custom-text", "white"),
            ("custom-symbol", "white"),
            ("custom-command", "white"),
            ("link", "cyan"),
            ("claude-session-id", "cyan"),
            ("claude-account-email", "blue"),
            ("sandbox-status", "green"),
            ("session-name", "cyan"),
            ("free-memory", "cyan"),
            ("session-usage", "brightBlue"),
            ("weekly-usage", "brightBlue"),
            ("extra-usage-utilization", "green"),
            ("extra-usage-remaining", "green"),
            ("extra-usage-used", "green"),
            ("weekly-sonnet-usage", "brightBlue"),
            ("weekly-opus-usage", "brightBlue"),
            ("reset-timer", "brightBlue"),
            ("weekly-reset-timer", "brightBlue"),
            ("context-bar", "blue"),
            ("skills", "magenta"),
            ("thinking-effort", "magenta"),
            ("vim-mode", "green"),
            ("voice-status", "magenta"),
            ("remote-control-status", "blue"),
            ("compaction-counter", "yellow"),
            ("cache-timer", "brightCyan"),
            ("run-state", "brightCyan"),
        ];
        let mut seen = Vec::new();
        for (ty, color) in TABLE {
            let w = Widget::parse(ty).unwrap_or_else(|| panic!("{ty} 未注册"));
            assert_eq!(w.default_color(), color, "{ty}");
            assert!(!seen.contains(&w), "{ty} 与其他类型解析到同一个 widget");
            seen.push(w);
        }
        assert_eq!(Widget::parse("git-pr"), Widget::parse("git-review"));
        for ty in ["separator", "flex-separator", "git-pr ", "unknown", ""] {
            assert_eq!(Widget::parse(ty), None, "{ty}");
        }
    }
}
