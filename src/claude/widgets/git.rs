// git 组：所有 git-* 类型与 worktree-mode/name/branch/original-branch。
// 仓库数据与缓存见 git/repo.rs，远程 URL 解析见 git/remote.rs，git-review 的 PR/CI 缓存与后台刷新见 git/review.rs。

mod remote;
mod repo;
mod review;

use super::common::{apply_max_width, raw_or_labeled, root_dir_name, slot_symbol, symbol, symbol_prefix};
use crate::claude::context::{RenderContext, RenderError, WidgetResult, lazy};
use crate::claude::fmt;
use crate::claude::hyperlink::{build_ide_file_url, encode_path_segments, render_osc8_link};
use crate::claude::paths;
use crate::claude::settings::Item;
use repo::Repo;
use review::{ReviewData, ReviewStatus};
use std::cell::OnceCell;

/// 本组在一次渲染内的缓存：仓库访问（含 git 结果）与 PR/MR 数据，惰性填充
#[derive(Default)]
pub struct State {
    repo: OnceCell<Repo>,
    review: OnceCell<ReviewStatus>,
}

fn repo<'a>(ctx: &'a RenderContext) -> &'a Repo {
    ctx.git.repo.get_or_init(|| Repo::new(ctx, Some(&paths::cache_dir())))
}

pub fn render(item: &Item, ctx: &RenderContext) -> WidgetResult {
    let t = item.widget_type.as_str();
    let text = match t {
        "worktree-mode" => worktree_mode(item, ctx),
        "worktree-name" | "worktree-branch" | "worktree-original-branch" => worktree_field(t, ctx),
        "git-origin-owner"
        | "git-origin-repo"
        | "git-origin-owner-repo"
        | "git-upstream-owner"
        | "git-upstream-repo"
        | "git-upstream-owner-repo" => remote_widget(t, item, repo(ctx))?,
        "git-is-fork" => is_fork_widget(item, repo(ctx))?,
        "git-review" => review_widget(item, ctx)?,
        _ => {
            let repo = repo(ctx);
            if repo.inside()? { repo_widget(t, item, ctx, repo)? } else { no_git(item, no_git_text(t)) }
        }
    };
    Ok(text.unwrap_or_default())
}

/// git-review 后台刷新子进程的命令行标志：`statusline --internal-refresh-git-review-cache <cwd> <metadata|checks> <reference>`
pub const REVIEW_REFRESH_FLAG: &str = "--internal-refresh-git-review-cache";

/// 后台刷新子进程入口，`args` 是标志之后的参数。返回退出码（参数不全时什么也不做，返回 0）
pub fn refresh_review_cache_from_cli(args: &[String]) -> i32 {
    review::refresh_from_cli(args)
}

/// 不在仓库或取不到数据时的提示；`hideNoGit` 时不显示
fn no_git(item: &Item, text: &str) -> Option<String> {
    (!item.metadata_flag("hideNoGit")).then(|| text.to_string())
}

/// 各 widget 不在 git 仓库时的文本（原版的半角、全角括号不统一，照原样保留）
fn no_git_text(widget_type: &str) -> &'static str {
    match widget_type {
        "git-branch" => "⎇ 无 Git",
        "git-changes" | "git-insertions" | "git-deletions" | "git-ci-status" => "(无 Git)",
        "git-staged-files" | "git-unstaged-files" | "git-untracked-files" | "git-clean-status" => "(no git)",
        "git-root-dir" => "无 Git",
        "git-worktree" => "𖠰 无 Git",
        _ => "（无 Git）",
    }
}

/// 需要在 git 工作树内的 widget（调用前已确认在仓库内）
fn repo_widget(t: &str, item: &Item, ctx: &RenderContext, repo: &Repo) -> Result<Option<String>, RenderError> {
    let raw = item.raw_value();
    Ok(match t {
        "git-branch" => branch_widget(item, repo)?,
        "git-changes" => {
            let (ins, del) = repo.changes()?;
            Some(format!("(+{ins},-{del})"))
        }
        "git-insertions" => Some(format!("+{}", repo.changes()?.0)),
        "git-deletions" => Some(format!("-{}", repo.changes()?.1)),
        "git-staged-files" | "git-unstaged-files" | "git-untracked-files" => {
            let s = repo.summary()?;
            let (label, n) = match t {
                "git-staged-files" => ("S:", s.staged),
                "git-unstaged-files" => ("M:", s.unstaged),
                _ => ("?:", s.untracked),
            };
            Some(raw_or_labeled(item, label, &n.to_string()))
        }
        "git-clean-status" => {
            let s = repo.summary()?;
            let clean = s.staged == 0 && s.unstaged == 0 && s.untracked == 0 && s.conflicts == 0;
            Some(
                match (raw, clean) {
                    (true, true) => "clean",
                    (true, false) => "dirty",
                    (false, true) => "✓",
                    (false, false) => "✗",
                }
                .to_string(),
            )
        }
        "git-status" => {
            let s = repo.summary()?;
            let slots = [
                (s.conflicts > 0, "symbolConflicts", "!"),
                (s.staged > 0, "symbolStaged", "+"),
                (s.unstaged > 0, "symbolUnstaged", "*"),
                (s.untracked > 0, "symbolUntracked", "?"),
            ];
            if slots.iter().all(|(on, ..)| !on) {
                return Ok(None);
            }
            Some(slots.iter().filter(|(on, ..)| *on).map(|(_, id, default)| slot_symbol(item, id, default)).collect())
        }
        "git-staged" | "git-unstaged" | "git-untracked" => {
            let s = repo.summary()?;
            let (on, default) = match t {
                "git-staged" => (s.staged > 0, "+"),
                "git-unstaged" => (s.unstaged > 0, "*"),
                _ => (s.untracked > 0, "?"),
            };
            on.then(|| if raw { "true".to_string() } else { symbol(item, default).to_string() })
        }
        "git-root-dir" => {
            let Some(root) = repo.probe()?.toplevel else {
                return Ok(no_git(item, "无 Git"));
            };
            let name = apply_max_width(root_dir_name(&root), item);
            let ide = match item.metadata("linkToIDE") {
                Some(mode @ ("vscode" | "cursor")) => Some(mode),
                _ => item.metadata_flag("linkToCursor").then_some("cursor"),
            };
            Some(match ide {
                Some(mode) => render_osc8_link(&build_ide_file_url(&root, mode), &name),
                None => name,
            })
        }
        "git-ci-status" => {
            let ReviewStatus::Ready(Some(ReviewData { checks: Some(checks), .. })) = review_data(ctx)? else {
                return Ok(Some("-".into()));
            };
            if raw {
                return Ok(Some(checks.state.clone()));
            }
            let parts: Vec<String> = [("✗", checks.failing), ("●", checks.pending), ("✓", checks.success)]
                .iter()
                .filter(|(_, n)| *n > 0.0)
                .map(|(sym, n)| format!("{sym}{}", fmt::num(*n)))
                .collect();
            if !parts.is_empty() {
                return Ok(Some(parts.join(" ")));
            }
            let sym = match checks.state.as_str() {
                "success" | "passing" => "✓",
                "failing" => "✗",
                "pending" => "●",
                _ => "undefined",
            };
            Some(format!("{sym}0"))
        }
        "git-worktree" => match repo.probe()?.git_dir.as_deref().and_then(worktree_name) {
            Some(name) => Some(if raw { name } else { format!("{}{name}", symbol_prefix(item, "𖠰")) }),
            None => no_git(item, "𖠰 无 Git"),
        },
        "git-ahead-behind" => {
            let Some((ahead, behind)) = repo.ahead_behind()? else {
                return Ok(no_git(item, "(no upstream)"));
            };
            if ahead == 0 && behind == 0 {
                return Ok(None);
            }
            if raw {
                return Ok(Some(format!("{ahead},{behind}")));
            }
            let mut out = String::new();
            if ahead > 0 {
                out.push_str(&format!("{}{ahead}", slot_symbol(item, "symbolAhead", "↑")));
            }
            if behind > 0 {
                out.push_str(&format!("{}{behind}", slot_symbol(item, "symbolBehind", "↓")));
            }
            Some(out)
        }
        "git-conflicts" => {
            let n = repo.conflicts()?;
            Some(if raw { n.to_string() } else { format!("{}{n}", symbol_prefix(item, "⚠")) })
        }
        "git-sha" => repo.short_sha()?.or_else(|| no_git(item, "(no commit)")),
        _ => None,
    })
}

fn branch_widget(item: &Item, repo: &Repo) -> Result<Option<String>, RenderError> {
    let Some(branch) = repo.branch()? else {
        return Ok(no_git(item, "⎇ 无 Git"));
    };
    let label = if item.raw_value() { branch.clone() } else { format!("{}{branch}", symbol_prefix(item, "⎇")) };
    let text = apply_max_width(&label, item);
    // linkToGitHub 是旧键，只在没有 linkToRepo 时生效
    let link = item.metadata_flag("linkToRepo") || (item.metadata("linkToRepo").is_none() && item.metadata_flag("linkToGitHub"));
    if link && let Some(origin) = repo.remote_info("origin")? {
        return Ok(Some(render_osc8_link(&format!("{}/tree/{}", origin.web_url(), encode_path_segments(&branch)), &text)));
    }
    Ok(Some(text))
}

/// 由 `rev-parse --git-dir` 判断 worktree：主工作树为 `main`，linked worktree 为其名字，其他（如子模块）为 None
fn worktree_name(git_dir: &str) -> Option<String> {
    let dir = git_dir.replace('\\', "/");
    if dir.ends_with("/.git") || dir == ".git" {
        return Some("main".into());
    }
    let marker = [".git/worktrees/", "/worktrees/"].into_iter().find_map(|m| dir.rfind(m).map(|i| i + m.len()))?;
    let name = &dir[marker..];
    (!name.is_empty()).then(|| name.to_string())
}

/// PR/MR 数据（同一次渲染中 git-review 与 git-ci-status 共用一次缓存读取）
fn review_data<'a>(ctx: &'a RenderContext) -> Result<&'a ReviewStatus, RenderError> {
    lazy(&ctx.git.review, || {
        let repo = repo(ctx);
        let cwd = super::common::resolve_cwd(ctx.data)
            .map(str::to_string)
            .unwrap_or_else(|| std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
        let reference = match repo.branch()? {
            Some(branch) => format!("branch:{branch}"),
            None => format!("head:{}", repo.short_sha()?.ok_or_else(|| RenderError::new("无法确定 Git HEAD"))?),
        };
        Ok(review::get_cached(&cwd, &reference, ctx.settings.has_widget("git-ci-status"), ctx.now_ms).unwrap_or_else(|e| {
            eprintln!("statusline: PR 查询失败: {e}");
            ReviewStatus::Unavailable
        }))
    })
}

/// PR（GitHub）还是 MR（GitLab）
fn review_noun(pr: Option<&ReviewData>, repo: &Repo) -> Result<&'static str, RenderError> {
    let is_mr = match pr {
        Some(p) => match p.provider.as_deref() {
            Some("glab") => true,
            Some("gh") => false,
            _ => {
                let url = p.url.to_lowercase();
                url.contains("/-/merge_requests/") || url.contains("gitlab")
            }
        },
        None => repo.remote_info("origin")?.is_some_and(|o| o.host.to_lowercase().contains("gitlab")),
    };
    Ok(if is_mr { "MR" } else { "PR" })
}

fn review_widget(item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    let repo = repo(ctx);
    let pr = if repo.inside()? {
        match review_data(ctx)? {
            ReviewStatus::Ready(data) => data.as_ref(),
            ReviewStatus::Pending => return Ok(no_git(item, &format!("({} 查询中)", review_noun(None, repo)?))),
            ReviewStatus::Unavailable => return Ok(Some(format!("({} 不可用)", review_noun(None, repo)?))),
        }
    } else {
        None
    };
    let Some(pr) = pr else {
        return Ok(no_git(item, &format!("(无 {})", review_noun(None, repo)?)));
    };
    let number = fmt::num(pr.number);
    let link_text = if item.raw_value() { format!("#{number}") } else { format!("{} #{number}", review_noun(Some(pr), repo)?) };
    let mut parts = vec![render_osc8_link(&pr.url, &link_text)];
    if !item.metadata_flag("hideStatus") {
        let status = review::status_label(&pr.state, &pr.review_decision);
        if !status.is_empty() {
            parts.push(status.to_string());
        }
    }
    if !item.metadata_flag("hideTitle") && !pr.title.is_empty() {
        parts.push(review::truncate_title(&pr.title));
    }
    Ok(Some(parts.join(" ")))
}

/// origin 与名为 upstream 的远程都存在且 owner 或 repo 不同
fn is_fork(repo: &Repo) -> Result<bool, RenderError> {
    Ok(match (repo.remote_info("origin")?, repo.remote_info("upstream")?) {
        (Some(o), Some(u)) => o.owner != u.owner || o.repo != u.repo,
        _ => false,
    })
}

fn remote_widget(t: &str, item: &Item, repo: &Repo) -> Result<Option<String>, RenderError> {
    let origin = t.starts_with("git-origin");
    let remote = if origin { repo.remote_info("origin")? } else { repo.upstream_info()? };
    let Some(r) = remote else {
        let text = if origin { "no remote" } else { "no upstream" };
        return Ok((!item.metadata_flag("hideNoRemote")).then(|| text.to_string()));
    };
    let text = match t {
        "git-origin-owner" | "git-upstream-owner" => r.owner.clone(),
        "git-origin-repo" | "git-upstream-repo" => r.repo.clone(),
        "git-origin-owner-repo" if item.metadata_flag("ownerOnlyWhenFork") && is_fork(repo)? => r.owner.clone(),
        _ => format!("{}/{}", r.owner, r.repo),
    };
    Ok(Some(if item.metadata_flag("linkToRepo") { render_osc8_link(&r.web_url(), &text) } else { text }))
}

fn is_fork_widget(item: &Item, repo: &Repo) -> Result<Option<String>, RenderError> {
    let raw = item.raw_value();
    if is_fork(repo)? {
        return Ok(Some(if raw { "true" } else { "isFork: true" }.into()));
    }
    if item.metadata_flag("hideWhenNotFork") {
        return Ok(None);
    }
    Ok(Some(if raw { "false" } else { "isFork: false" }.into()))
}

/// Claude Code 的 worktree 会话（stdin.worktree 为对象，空对象也算）
fn worktree_mode(item: &Item, ctx: &RenderContext) -> Option<String> {
    let in_worktree = matches!(ctx.data.worktree, Some(Some(_)));
    if item.raw_value() {
        return Some(in_worktree.to_string());
    }
    let sym = symbol(item, "⎇");
    (in_worktree && !sym.is_empty()).then(|| sym.to_string())
}

fn worktree_field(t: &str, ctx: &RenderContext) -> Option<String> {
    let Some(Some(w)) = &ctx.data.worktree else {
        return None;
    };
    match t {
        "worktree-name" => w.name.clone(),
        "worktree-branch" => w.branch.clone(),
        _ => w.original_branch.clone(),
    }
}

#[cfg(test)]
mod tests;
