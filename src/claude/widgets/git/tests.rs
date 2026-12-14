// git 组 widget 测试：在临时目录中建真实仓库（不读写持久缓存，持久缓存的测试见 repo.rs），PR 数据直接注入 State。

use super::review::{Checks, ReviewData, ReviewStatus};
use crate::claude::widgets::testing::{Fixture, item};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 临时目录，结束时删除；`setup` 是在其中执行的 bash 脚本（固定的提交身份与时间）
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str, setup: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("statusline-git-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = Command::new("bash")
            .args(["-c", setup])
            .current_dir(&dir)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@e"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@e"),
                ("GIT_AUTHOR_DATE", "2024-01-01T00:00:00Z"),
                ("GIT_COMMITTER_DATE", "2024-01-01T00:00:00Z"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "setup 失败: {}", String::from_utf8_lossy(&out.stderr));
        TempDir(dir)
    }

    fn path(&self, sub: &str) -> String {
        let p: &Path = &self.0;
        if sub.is_empty() { p.display().to_string() } else { p.join(sub).display().to_string() }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdin_for(cwd: &str) -> String {
    serde_json::json!({ "cwd": cwd }).to_string()
}

/// settings 中放入给定类型的 widget（决定是否用 git status 一次取数）
fn settings_with(types: &[&str]) -> String {
    let items: Vec<_> = types.iter().enumerate().map(|(i, t)| serde_json::json!({"id": i.to_string(), "type": t})).collect();
    serde_json::json!({ "lines": [items] }).to_string()
}

fn r(ctx: &crate::claude::context::RenderContext, json: &str) -> String {
    ctx.git.repo.get_or_init(|| super::repo::Repo::new(ctx, None));
    crate::claude::widgets::render(&item(json), ctx).unwrap()
}

const INIT: &str = "git init -q -b main . && echo hi > a.txt && git add a.txt && git commit -q -m init";

#[test]
fn no_git_texts() {
    let d = TempDir::new("nogit", "true");
    for cwd in [d.path(""), d.path("missing")] {
        let f = Fixture::new(&stdin_for(&cwd));
        let ctx = f.ctx();
        let cases = [
            ("git-branch", "⎇ 无 Git"),
            ("git-changes", "(无 Git)"),
            ("git-insertions", "(无 Git)"),
            ("git-staged-files", "(no git)"),
            ("git-clean-status", "(no git)"),
            ("git-root-dir", "无 Git"),
            ("git-review", "(无 PR)"),
            ("git-ci-status", "(无 Git)"),
            ("git-worktree", "𖠰 无 Git"),
            ("git-status", "（无 Git）"),
            ("git-ahead-behind", "（无 Git）"),
            ("git-sha", "（无 Git）"),
            ("git-origin-owner", "no remote"),
            ("git-upstream-repo", "no upstream"),
            ("git-is-fork", "isFork: false"),
            ("worktree-mode", ""),
            ("worktree-name", ""),
        ];
        for (t, want) in cases {
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}"}}"#)), want, "{t}");
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}","rawValue":true}}"#)).is_empty(), t.starts_with("worktree-n"), "{t} raw");
        }
        for t in ["git-branch", "git-review", "git-sha", "git-worktree"] {
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}","metadata":{{"hideNoGit":"true"}}}}"#)), "", "{t}");
        }
        assert_eq!(r(&ctx, r#"{"type":"git-origin-repo","metadata":{"hideNoRemote":"true"}}"#), "");
        assert_eq!(r(&ctx, r#"{"type":"git-is-fork","metadata":{"hideWhenNotFork":"true"}}"#), "");
        assert_eq!(r(&ctx, r#"{"type":"git-is-fork","rawValue":true}"#), "false");
        assert_eq!(r(&ctx, r#"{"type":"worktree-mode","rawValue":true}"#), "false");
    }
}

#[test]
fn branch_options_and_links() {
    let d = TempDir::new(
        "branch",
        &format!("{INIT} && git checkout -q -b feature/a#b && git remote add origin git@github.com:acme/widgets.git"),
    );
    let f = Fixture::new(&stdin_for(&d.path("")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ feature/a#b");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","rawValue":true}"#), "feature/a#b");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","character":""}"#), "feature/a#b");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","character":"B"}"#), "B feature/a#b");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","maxWidth":10}"#), "⎇ featu...");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","maxWidth":2}"#), "..");
    let link = "\x1b]8;;https://github.com/acme/widgets/tree/feature/a%23b\x1b\\⎇ feature/a#b\x1b]8;;\x1b\\";
    assert_eq!(r(&ctx, r#"{"type":"git-branch","metadata":{"linkToRepo":"true"}}"#), link);
    assert_eq!(r(&ctx, r#"{"type":"git-branch","metadata":{"linkToGitHub":"true"}}"#), link);
    assert_eq!(r(&ctx, r#"{"type":"git-branch","metadata":{"linkToRepo":"false","linkToGitHub":"true"}}"#), "⎇ feature/a#b");

    let detached = TempDir::new("detached", &format!("{INIT} && git checkout -q --detach"));
    let f = Fixture::new(&stdin_for(&detached.path("")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ 无 Git");
    assert_eq!(r(&ctx, r#"{"type":"git-branch","metadata":{"hideNoGit":"true"}}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"git-sha"}"#).len(), 7);

    let empty = TempDir::new("empty", "git init -q -b dev . && echo a > a.txt");
    let f = Fixture::new(&stdin_for(&empty.path("")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-branch","metadata":{"linkToRepo":"true"}}"#), "⎇ dev");
    assert_eq!(r(&ctx, r#"{"type":"git-sha"}"#), "(no commit)");
    assert_eq!(r(&ctx, r#"{"type":"git-sha","metadata":{"hideNoGit":"true"}}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind"}"#), "(no upstream)");
}

const MIXED: &str = "for f in a b c d e; do echo $f > $f.txt; done && git add . && git commit -q -m init && echo A >> a.txt && git add a.txt \
    && echo B >> b.txt && echo C >> c.txt && git add c.txt && echo C2 >> c.txt && git mv d.txt 'd renamed.txt' && rm e.txt \
    && echo n > 'new file.txt' && mkdir -p dir && echo q > dir/q.txt";

#[test]
fn status_counts_and_symbols() {
    let d = TempDir::new("status", &format!("git init -q -b main . && {MIXED}"));
    // 有文件状态类 widget 时用 git status 一次取数；没有时分别执行命令，两种方式结果相同
    for settings in [settings_with(&["git-status"]), settings_with(&[])] {
        let f = Fixture::with_settings(&stdin_for(&d.path("")), &settings);
        let ctx = f.ctx();
        assert_eq!(r(&ctx, r#"{"type":"git-staged-files"}"#), "S:3");
        assert_eq!(r(&ctx, r#"{"type":"git-unstaged-files"}"#), "M:3");
        assert_eq!(r(&ctx, r#"{"type":"git-untracked-files"}"#), "?:2");
        assert_eq!(r(&ctx, r#"{"type":"git-untracked-files","rawValue":true}"#), "2");
        assert_eq!(r(&ctx, r#"{"type":"git-clean-status"}"#), "✗");
        assert_eq!(r(&ctx, r#"{"type":"git-clean-status","rawValue":true}"#), "dirty");
        assert_eq!(r(&ctx, r#"{"type":"git-status"}"#), "+*?");
        assert_eq!(r(&ctx, r#"{"type":"git-status","metadata":{"symbolStaged":"S","symbolUntracked":""}}"#), "S*");
        assert_eq!(r(&ctx, r#"{"type":"git-staged"}"#), "+");
        assert_eq!(r(&ctx, r#"{"type":"git-unstaged","character":"U"}"#), "U");
        assert_eq!(r(&ctx, r#"{"type":"git-untracked","rawValue":true}"#), "true");
        assert_eq!(r(&ctx, r#"{"type":"git-untracked","character":""}"#), "");
        assert_eq!(r(&ctx, r#"{"type":"git-changes"}"#), "(+4,-1)");
        assert_eq!(r(&ctx, r#"{"type":"git-insertions"}"#), "+4");
        assert_eq!(r(&ctx, r#"{"type":"git-deletions"}"#), "-1");
        assert_eq!(r(&ctx, r#"{"type":"git-conflicts"}"#), "⚠ 0");
        assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ main");
    }

    let clean = TempDir::new("clean", INIT);
    let f = Fixture::with_settings(&stdin_for(&clean.path("")), &settings_with(&["git-status"]));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-status"}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"git-staged"}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"git-clean-status"}"#), "✓");
    assert_eq!(r(&ctx, r#"{"type":"git-clean-status","rawValue":true}"#), "clean");
    assert_eq!(r(&ctx, r#"{"type":"git-changes"}"#), "(+0,-0)");
}

#[test]
fn conflicts() {
    let setup = "git init -q -b main . && for f in a b c; do echo $f > $f.txt; done && git add . && git commit -q -m init \
        && git checkout -q -b other && echo O1 > a.txt && echo O2 > b.txt && echo x > both.txt && git add . && git commit -q -m other \
        && git checkout -q main && echo M1 > a.txt && echo M2 > b.txt && echo y > both.txt && git add . && git commit -q -m main \
        && (git merge other >/dev/null 2>&1 || true) && mkdir sub";
    let d = TempDir::new("conflicts", setup);
    for settings in [settings_with(&["git-status"]), settings_with(&[])] {
        let f = Fixture::with_settings(&stdin_for(&d.path("sub")), &settings);
        let ctx = f.ctx();
        assert_eq!(r(&ctx, r#"{"type":"git-conflicts"}"#), "⚠ 3");
        assert_eq!(r(&ctx, r#"{"type":"git-conflicts","rawValue":true}"#), "3");
        assert_eq!(r(&ctx, r#"{"type":"git-conflicts","character":""}"#), "3");
        assert_eq!(r(&ctx, r#"{"type":"git-status"}"#), "!+*");
        assert_eq!(r(&ctx, r#"{"type":"git-staged-files"}"#), "S:3");
    }
}

#[test]
fn ahead_behind() {
    let setup = "git init -q --bare -b main remote.git && git init -q -b main repo && cd repo && git remote add origin ../remote.git \
        && git commit -q --allow-empty -m c1 && git commit -q --allow-empty -m c2 && git push -q -u origin main 2>/dev/null \
        && git reset -q --hard HEAD~1 && git commit -q --allow-empty -m l1 && git commit -q --allow-empty -m l2 && mkdir -p sub";
    let d = TempDir::new("ab", setup);
    for settings in [settings_with(&["git-status"]), settings_with(&[])] {
        let f = Fixture::with_settings(&stdin_for(&d.path("repo/sub")), &settings);
        let ctx = f.ctx();
        assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind"}"#), "↑2↓1");
        assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind","rawValue":true}"#), "2,1");
        assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind","metadata":{"symbolAhead":"A","symbolBehind":""}}"#), "A21");
    }
    let even = TempDir::new(
        "even",
        "git init -q --bare -b main remote.git && git init -q -b main repo && cd repo \
        && git remote add origin ../remote.git && git commit -q --allow-empty -m c1 && git push -q -u origin main 2>/dev/null",
    );
    let f = Fixture::new(&stdin_for(&even.path("repo")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind","rawValue":true}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"git-ahead-behind","metadata":{"hideNoGit":"true"}}"#), "");
}

#[test]
fn root_dir_worktree_and_sha() {
    let setup = format!("mkdir -p 'my repo#项目' && cd 'my repo#项目' && {INIT} && mkdir src && git worktree add -q -b feat ../wt-feature");
    let d = TempDir::new("root", &setup);
    let f = Fixture::new(&stdin_for(&d.path("my repo#项目/src")));
    let ctx = f.ctx();
    let root = d.path("my repo#项目");
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir"}"#), "my repo#项目");
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir","maxWidth":6}"#), "my ...");
    let url = crate::claude::hyperlink::build_ide_file_url(&root, "vscode");
    assert!(url.contains("my%20repo%23%E9%A1%B9%E7%9B%AE"));
    let link = |u: &str, t: &str| format!("\x1b]8;;{u}\x1b\\{t}\x1b]8;;\x1b\\");
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir","metadata":{"linkToIDE":"vscode"}}"#), link(&url, "my repo#项目"));
    let cursor = crate::claude::hyperlink::build_ide_file_url(&root, "cursor");
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir","metadata":{"linkToCursor":"true"}}"#), link(&cursor, "my repo#项目"));
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir","metadata":{"linkToIDE":"vim"}}"#), "my repo#项目");
    assert_eq!(r(&ctx, r#"{"type":"git-worktree"}"#), "𖠰 main");
    assert_eq!(r(&ctx, r#"{"type":"git-worktree","rawValue":true}"#), "main");
    assert_eq!(r(&ctx, r#"{"type":"git-worktree","character":"W"}"#), "W main");
    assert_eq!(r(&ctx, r#"{"type":"git-sha"}"#).len(), 7);

    let f = Fixture::new(&stdin_for(&d.path("wt-feature")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-worktree"}"#), "𖠰 wt-feature");
    assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ feat");
    assert_eq!(r(&ctx, r#"{"type":"git-root-dir"}"#), "wt-feature");
}

#[test]
fn worktree_name_rules() {
    use super::worktree_name;
    assert_eq!(worktree_name(".git").as_deref(), Some("main"));
    assert_eq!(worktree_name("/r/.git").as_deref(), Some("main"));
    assert_eq!(worktree_name("/r/.git/worktrees/x").as_deref(), Some("x"));
    assert_eq!(worktree_name("/r/bare.git/worktrees/w1").as_deref(), Some("w1"));
    assert_eq!(worktree_name("/r/.git/worktrees/"), None);
    assert_eq!(worktree_name("/s/.git/modules/lib"), None);
    assert_eq!(super::root_dir_name("/a/b/"), "b");
    assert_eq!(super::root_dir_name("/"), "/");
}

#[test]
fn origin_upstream_and_fork() {
    let d = TempDir::new(
        "fork",
        "git init -q -b main . && git remote add origin git@github.com:me/widgets.git \
        && git remote add upstream https://github.com/acme/widgets.git",
    );
    let f = Fixture::new(&stdin_for(&d.path("")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-origin-owner"}"#), "me");
    assert_eq!(r(&ctx, r#"{"type":"git-origin-repo"}"#), "widgets");
    assert_eq!(r(&ctx, r#"{"type":"git-origin-owner-repo"}"#), "me/widgets");
    assert_eq!(
        r(&ctx, r#"{"type":"git-origin-owner-repo","metadata":{"ownerOnlyWhenFork":"true","linkToRepo":"true"}}"#),
        "\x1b]8;;https://github.com/me/widgets\x1b\\me\x1b]8;;\x1b\\"
    );
    assert_eq!(r(&ctx, r#"{"type":"git-upstream-owner-repo"}"#), "acme/widgets");
    assert_eq!(r(&ctx, r#"{"type":"git-is-fork"}"#), "isFork: true");
    assert_eq!(r(&ctx, r#"{"type":"git-is-fork","rawValue":true}"#), "true");

    // 没有名为 upstream 的远程时取跟踪远程，名字长的优先
    let d = TempDir::new(
        "tracking",
        "git init -q -b main . && git commit -q --allow-empty -m c1 && git remote add a git@github.com:x/one.git \
        && git remote add a/b git@github.com:y/two.git && git update-ref refs/remotes/a/b/main HEAD \
        && git config branch.main.remote a/b && git config branch.main.merge refs/heads/main",
    );
    let f = Fixture::new(&stdin_for(&d.path("")));
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-upstream-owner-repo"}"#), "y/two");
    assert_eq!(r(&ctx, r#"{"type":"git-origin-owner"}"#), "no remote");
    assert_eq!(r(&ctx, r#"{"type":"git-is-fork"}"#), "isFork: false");
}

fn pr(provider: Option<&str>, url: &str, state: &str, decision: &str, title: &str, checks: Option<Checks>) -> ReviewStatus {
    ReviewStatus::Ready(Some(ReviewData {
        number: 42.0,
        url: url.into(),
        title: title.into(),
        state: state.into(),
        review_decision: decision.into(),
        provider: provider.map(str::to_string),
        checks,
    }))
}

#[test]
fn review_and_ci() {
    let d = TempDir::new("review", &format!("{INIT} && git remote add origin https://gitlab.com/g/p.git"));
    let f = Fixture::new(&stdin_for(&d.path("")));
    let link = |text: &str| format!("\x1b]8;;https://h/pull/42\x1b\\{text}\x1b]8;;\x1b\\");
    let checks = Checks { state: "failing".into(), failing: 1.0, pending: 2.0, success: 3.0 };

    let ctx = f.ctx();
    ctx.git.review.set(pr(Some("gh"), "https://h/pull/42", "OPEN", "", "Fix login", Some(checks))).unwrap();
    assert_eq!(r(&ctx, r#"{"type":"git-review"}"#), format!("{} OPEN Fix login", link("PR #42")));
    assert_eq!(r(&ctx, r#"{"type":"git-review","rawValue":true}"#), format!("{} OPEN Fix login", link("#42")));
    assert_eq!(r(&ctx, r#"{"type":"git-review","metadata":{"hideStatus":"true","hideTitle":"true"}}"#), link("PR #42"));
    assert_eq!(r(&ctx, r#"{"type":"git-ci-status"}"#), "✗1 ●2 ✓3");
    assert_eq!(r(&ctx, r#"{"type":"git-ci-status","rawValue":true}"#), "failing");

    let ctx = f.ctx();
    let zero = Checks { state: "pending".into(), failing: 0.0, pending: 0.0, success: 0.0 };
    ctx.git
        .review
        .set(pr(
            None,
            "https://h/pull/42",
            "MERGED",
            "APPROVED",
            "修复登录页面在移动端浏览器上的布局错乱问题以及若干样式细节问题",
            Some(zero),
        ))
        .unwrap();
    assert_eq!(
        r(&ctx, r#"{"type":"git-review"}"#),
        format!("{} MERGED 修复登录页面在移动端浏览器上的布局错乱问题以及若干样式细节…", link("PR #42"))
    );
    assert_eq!(r(&ctx, r#"{"type":"git-ci-status"}"#), "●0");

    let ctx = f.ctx();
    ctx.git.review.set(pr(None, "https://code.example.com/g/p/-/merge_requests/9", "", "", "", None)).unwrap();
    let out = r(&ctx, r#"{"type":"git-review"}"#);
    assert!(out.ends_with("MR #42\x1b]8;;\x1b\\"), "{out:?}");
    assert_eq!(r(&ctx, r#"{"type":"git-ci-status"}"#), "-");
    assert_eq!(r(&ctx, r#"{"type":"git-ci-status","metadata":{"hideNoGit":"true"}}"#), "-");

    // 没有 PR 数据时名词由 origin 主机决定
    let ctx = f.ctx();
    ctx.git.review.set(ReviewStatus::Ready(None)).unwrap();
    assert_eq!(r(&ctx, r#"{"type":"git-review"}"#), "(无 MR)");
    assert_eq!(r(&ctx, r#"{"type":"git-review","metadata":{"hideNoGit":"true"}}"#), "");
}

#[test]
fn claude_worktree_fields() {
    let f = Fixture::new(r#"{"worktree":{"name":"my-feature","branch":"wt-b","original_branch":"main"}}"#);
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode"}"#), "⎇");
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode","rawValue":true}"#), "true");
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode","character":""}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"worktree-name"}"#), "my-feature");
    assert_eq!(r(&ctx, r#"{"type":"worktree-branch"}"#), "wt-b");
    assert_eq!(r(&ctx, r#"{"type":"worktree-original-branch"}"#), "main");

    let f = Fixture::new(r#"{"worktree":{}}"#);
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode"}"#), "⎇");
    assert_eq!(r(&ctx, r#"{"type":"worktree-name"}"#), "");

    let f = Fixture::new(r#"{"worktree":null}"#);
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode"}"#), "");
    assert_eq!(r(&ctx, r#"{"type":"worktree-mode","rawValue":true}"#), "false");
}

#[test]
fn cwd_fallback_order() {
    let d = TempDir::new("cwd", "mkdir repo && cd repo && git init -q -b cur .");
    let stdin = serde_json::json!({"cwd": "  ", "workspace": {"current_dir": d.path("repo"), "project_dir": d.path("")}}).to_string();
    let f = Fixture::new(&stdin);
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ cur");
    let stdin = serde_json::json!({"workspace": {"project_dir": d.path("repo")}}).to_string();
    let f = Fixture::new(&stdin);
    let ctx = f.ctx();
    assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ cur");
}

#[test]
fn cwd_through_symlink() {
    // git 在 chdir 后按物理路径查找仓库：符号链接本身、以及 `链接/..` 都要由操作系统解析
    let d =
        TempDir::new("symlink", &format!("mkdir repo other && cd repo && {INIT} && mkdir sub && cd ../other && ln -s ../repo/sub link"));
    for cwd in [d.path("other/link"), d.path("other/link/..")] {
        let f = Fixture::new(&stdin_for(&cwd));
        let ctx = f.ctx();
        assert_eq!(r(&ctx, r#"{"type":"git-branch"}"#), "⎇ main", "{cwd}");
    }
}
