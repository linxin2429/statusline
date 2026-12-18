// git 组：所有 git-* 类型与 worktree-mode/name/branch/original-branch。
// 仓库数据与缓存见 git/repo.rs，远程 URL 解析见 git/remote.rs，git-review 的 PR/CI 缓存与后台刷新见 git/review.rs。

mod remote;
mod repo;
mod review;

use super::Widget;
use super::common::{apply_max_width, raw_or_labeled, raw_or_symbol, resolve_cwd, root_dir_name, slot_symbol, symbol, unless_hidden};
use crate::claude::context::{RenderContext, RenderError, lazy};
use crate::claude::fmt;
use crate::claude::hyperlink::{build_ide_file_url, encode_path_segments, render_osc8_link};
use crate::claude::settings::Item;
use repo::{Repo, RepoOptions};
use review::{Provider, ReviewData, ReviewStatus};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

kinds! {
    pub enum Kind {
        Branch = "git-branch", "magenta";
        Changes = "git-changes", "yellow";
        Insertions = "git-insertions", "green";
        Deletions = "git-deletions", "red";
        StagedFiles = "git-staged-files", "green";
        UnstagedFiles = "git-unstaged-files", "yellow";
        UntrackedFiles = "git-untracked-files", "red";
        CleanStatus = "git-clean-status", "green";
        RootDir = "git-root-dir", "cyan";
        Review = "git-review", "cyan";
        CiStatus = "git-ci-status", "green";
        Worktree = "git-worktree", "blue";
        Status = "git-status", "yellow";
        Staged = "git-staged", "green";
        Unstaged = "git-unstaged", "yellow";
        Untracked = "git-untracked", "red";
        AheadBehind = "git-ahead-behind", "cyan";
        Conflicts = "git-conflicts", "red";
        Sha = "git-sha", "gray";
        OriginOwner = "git-origin-owner", "cyan";
        OriginRepo = "git-origin-repo", "cyan";
        OriginOwnerRepo = "git-origin-owner-repo", "cyan";
        UpstreamOwner = "git-upstream-owner", "magenta";
        UpstreamRepo = "git-upstream-repo", "magenta";
        UpstreamOwnerRepo = "git-upstream-owner-repo", "magenta";
        IsFork = "git-is-fork", "yellow";
        WorktreeMode = "worktree-mode", "yellow";
        WorktreeName = "worktree-name", "yellow";
        WorktreeBranch = "worktree-branch", "yellow";
        WorktreeOriginalBranch = "worktree-original-branch", "yellow";
    }
}

impl Kind {
    /// 需要逐文件状态：配置中出现任意一个时改用 `git status` 一次取得分支、领先落后与冲突数
    pub fn needs_status(self) -> bool {
        use Kind::*;
        matches!(self, StagedFiles | UnstagedFiles | UntrackedFiles | CleanStatus | Status | Staged | Unstaged | Untracked)
    }
}

/// 一个工作目录的跨渲染缓存，随 Codex 的 LRU 一起淘汰。
#[derive(Default)]
pub struct Cache {
    repo: Rc<repo::Memory>,
    review: RefCell<review::Memory>,
}

/// 本组在一次渲染内的缓存：仓库访问（含 git 结果）与 PR/MR 数据，惰性填充
#[derive(Default)]
pub struct State {
    repo: OnceCell<Repo>,
    review: OnceCell<ReviewStatus>,
}

impl<'a> RepoOptions<'a> {
    /// 渲染用：TTL 取 gitCacheTtlSeconds（夹到 0..=60 秒，非有限值为 5 秒），持久缓存放在 `ctx.cache_dir`
    pub fn from_ctx(ctx: &'a RenderContext) -> Self {
        let ttl = ctx.settings.git_cache_ttl_seconds;
        RepoOptions {
            ttl_ms: if ttl.is_finite() { ttl.clamp(0.0, 60.0) * 1000.0 } else { 5000.0 },
            status_planned: ctx.settings.items().any(|i| matches!(i.widget(), Some(Widget::Git(k)) if k.needs_status())),
            now_ms: ctx.now_ms,
            cache_dir: Some(&ctx.cache_dir),
            memory: ctx.git_cache.map(|c| Rc::clone(&c.repo)),
        }
    }
}

fn repo<'a>(ctx: &'a RenderContext) -> &'a Repo {
    ctx.widgets.git.repo.get_or_init(|| Repo::open(resolve_cwd(ctx.data).map(str::to_string), RepoOptions::from_ctx(ctx)))
}

pub fn render(kind: Kind, item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    use Kind::*;
    let raw = item.raw_value();
    Ok(match kind {
        WorktreeMode => worktree_mode(item, ctx),
        WorktreeName | WorktreeBranch | WorktreeOriginalBranch => worktree_field(kind, ctx),
        OriginOwner | OriginRepo | OriginOwnerRepo | UpstreamOwner | UpstreamRepo | UpstreamOwnerRepo => {
            remote_widget(kind, item, repo(ctx))?
        }
        IsFork => is_fork_widget(item, repo(ctx))?,
        Review => review_widget(item, ctx)?,
        // 以下 widget 都需要在 git 工作树内
        _ if !repo(ctx).inside()? => no_git(item, no_git_text(kind)),
        Branch => branch_widget(item, repo(ctx))?,
        Changes => {
            let (ins, del) = repo(ctx).changes()?;
            Some(format!("(+{ins},-{del})"))
        }
        Insertions => Some(format!("+{}", repo(ctx).changes()?.0)),
        Deletions => Some(format!("-{}", repo(ctx).changes()?.1)),
        StagedFiles => Some(raw_or_labeled(item, "S:", &repo(ctx).summary()?.staged.to_string())),
        UnstagedFiles => Some(raw_or_labeled(item, "M:", &repo(ctx).summary()?.unstaged.to_string())),
        UntrackedFiles => Some(raw_or_labeled(item, "?:", &repo(ctx).summary()?.untracked.to_string())),
        CleanStatus => {
            let s = repo(ctx).summary()?;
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
        Status => {
            let s = repo(ctx).summary()?;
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
        Staged => presence(item, repo(ctx).summary()?.staged > 0, "+"),
        Unstaged => presence(item, repo(ctx).summary()?.unstaged > 0, "*"),
        Untracked => presence(item, repo(ctx).summary()?.untracked > 0, "?"),
        RootDir => {
            let Some(root) = repo(ctx).probe()?.toplevel else {
                return Ok(no_git(item, no_git_text(kind)));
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
        CiStatus => ci_status_widget(item, ctx)?,
        Worktree => match repo(ctx).probe()?.git_dir.as_deref().and_then(worktree_name) {
            Some(name) => Some(raw_or_symbol(item, "𖠰", &name)),
            None => no_git(item, no_git_text(kind)),
        },
        AheadBehind => {
            let Some((ahead, behind)) = repo(ctx).ahead_behind()? else {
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
        Conflicts => Some(raw_or_symbol(item, "⚠", &repo(ctx).conflicts()?.to_string())),
        Sha => repo(ctx).short_sha()?.or_else(|| no_git(item, "(no commit)")),
    })
}

/// git-review 后台刷新子进程的命令行标志：`statusline --internal-refresh-git-review-cache <cwd> <metadata|checks> <reference>`
pub const REVIEW_REFRESH_FLAG: &str = "--internal-refresh-git-review-cache";

pub(crate) use review::refresh_from_cli;

/// 不在仓库或取不到数据时的提示；`hideNoGit` 时不显示
fn no_git(item: &Item, text: &str) -> Option<String> {
    unless_hidden(item, "hideNoGit", text)
}

/// 各 widget 不在 git 仓库时的文本（原版的半角、全角括号不统一，照原样保留）
fn no_git_text(kind: Kind) -> &'static str {
    use Kind::*;
    match kind {
        Branch => "⎇ 无 Git",
        Changes | Insertions | Deletions | CiStatus => "(无 Git)",
        StagedFiles | UnstagedFiles | UntrackedFiles | CleanStatus => "(no git)",
        RootDir => "无 Git",
        Worktree => "𖠰 无 Git",
        _ => "（无 Git）",
    }
}

/// git-staged / git-unstaged / git-untracked：有对应文件时显示符号（rawValue 时为 `true`）
fn presence(item: &Item, on: bool, default_symbol: &str) -> Option<String> {
    on.then(|| if item.raw_value() { "true".to_string() } else { symbol(item, default_symbol).to_string() })
}

fn ci_status_widget(item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    let ReviewStatus::Ready(Some(ReviewData { checks: Some(checks), .. })) = review_data(ctx)? else {
        return Ok(Some("-".into()));
    };
    if item.raw_value() {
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
    Ok(Some(format!("{sym}0")))
}

fn branch_widget(item: &Item, repo: &Repo) -> Result<Option<String>, RenderError> {
    let Some(branch) = repo.branch()? else {
        return Ok(no_git(item, no_git_text(Kind::Branch)));
    };
    let text = apply_max_width(&raw_or_symbol(item, "⎇", &branch), item);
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
    lazy(&ctx.widgets.git.review, || {
        let repo = repo(ctx);
        let reference = repo.review_ref()?;
        let include_checks = ctx.settings.has(Widget::Git(Kind::CiStatus));
        let mut memory = ctx.git_cache.map(|c| c.review.borrow_mut());
        Ok(review::get_cached(&repo.cwd(), &reference, include_checks, ctx.now_ms, &ctx.cache_dir, memory.as_deref_mut()))
    })
}

/// PR（GitHub）还是 MR（GitLab）：PR 数据记录的平台优先，旧缓存没有时看 URL，没有 PR 时看 origin 主机
fn review_noun(pr: Option<&ReviewData>, repo: &Repo) -> Result<&'static str, RenderError> {
    let is_mr = match pr {
        Some(ReviewData { provider: Some(p), .. }) => return Ok(p.noun()),
        Some(p) => {
            let url = p.url.to_lowercase();
            url.contains("/-/merge_requests/") || url.contains("gitlab")
        }
        None => repo.remote_info("origin")?.is_some_and(|o| o.host.to_lowercase().contains("gitlab")),
    };
    Ok(if is_mr { Provider::Glab.noun() } else { Provider::Gh.noun() })
}

fn review_widget(item: &Item, ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    let repo = repo(ctx);
    let pr = if repo.inside()? {
        match review_data(ctx)? {
            ReviewStatus::Ready(data) => data.as_ref(),
            // 先安排后台刷新，仅当提示可见时才需要查远程仓库来区分 PR/MR。
            ReviewStatus::Pending if item.metadata_flag("hideNoGit") => return Ok(None),
            ReviewStatus::Pending => return Ok(Some(format!("({} 查询中)", review_noun(None, repo)?))),
            ReviewStatus::Unavailable => return Ok(Some(format!("({} 不可用)", review_noun(None, repo)?))),
        }
    } else {
        None
    };
    let Some(pr) = pr else {
        if item.metadata_flag("hideNoGit") {
            return Ok(None);
        }
        return Ok(Some(format!("(无 {})", review_noun(None, repo)?)));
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

/// git-origin-* 与 git-upstream-*
fn remote_widget(kind: Kind, item: &Item, repo: &Repo) -> Result<Option<String>, RenderError> {
    use Kind::*;
    let origin = matches!(kind, OriginOwner | OriginRepo | OriginOwnerRepo);
    let remote = if origin { repo.remote_info("origin")? } else { repo.upstream_info()? };
    let Some(r) = remote else {
        return Ok(unless_hidden(item, "hideNoRemote", if origin { "no remote" } else { "no upstream" }));
    };
    let text = match kind {
        OriginOwner | UpstreamOwner => r.owner.clone(),
        OriginRepo | UpstreamRepo => r.repo.clone(),
        OriginOwnerRepo if item.metadata_flag("ownerOnlyWhenFork") && is_fork(repo)? => r.owner.clone(),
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

/// worktree-name / worktree-branch / worktree-original-branch
fn worktree_field(kind: Kind, ctx: &RenderContext) -> Option<String> {
    let Some(Some(w)) = &ctx.data.worktree else {
        return None;
    };
    match kind {
        Kind::WorktreeName => w.name.clone(),
        Kind::WorktreeBranch => w.branch.clone(),
        _ => w.original_branch.clone(),
    }
}

#[cfg(test)]
mod tests;
