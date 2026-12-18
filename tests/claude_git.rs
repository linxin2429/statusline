// git 组 widget（git-*、worktree-*）、git 结果缓存、git-review/git-ci-status 的后台刷新与退避
mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 每行开头的 custom-text 标记，保证 widget 输出为空时该行仍然输出
const MARK: &str = "¦";
const GH_META: &str = "pr view --json url,number,title,state,reviewDecision";
const GH_CHECKS: &str = "pr view --json url,number,title,state,reviewDecision,statusCheckRollup";
const REFRESH_FLAG: &str = "--internal-refresh-git-review-cache";
const REFRESH_WAIT: Duration = Duration::from_secs(10);

// ---------- 渲染与断言 ----------

/// 每个 item 单独一行（避免整行超过终端宽度被截断），行首放标记
fn item_lines(items: &[Value]) -> Vec<Value> {
    let mut lines = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut item = item.clone();
        item["id"] = json!(format!("item{i}"));
        lines.push(json!([{ "id": format!("mark{i}"), "type": "custom-text", "customText": MARK }, item]));
    }
    lines
}

/// 渲染 items，返回各 item 的输出（保留 OSC 8 链接）。`status_mode` 时最后再放一行 git-status，
/// 程序因此改用一次 `git status` 取分支、领先落后与冲突数
fn run_items(sb: &Sandbox, stdin: &Value, items: &[Value], extra: &Value, status_mode: bool) -> (Output, Vec<String>) {
    let mut settings = line_with(json!([]), extra.clone());
    let mut lines = item_lines(items);
    if status_mode {
        lines.push(json!([widget("git-status", json!({}))]));
    }
    settings["lines"] = Value::Array(lines);
    sb.settings(&settings);
    let out = sb.run(stdin);
    let lines = out.lines();
    if lines.is_empty() {
        return (out, Vec::new());
    }
    assert!(lines.len() >= items.len(), "{lines:?}");
    let parts = lines[..items.len()].iter().map(|l| l.strip_prefix(MARK).unwrap_or_else(|| panic!("{l:?}")).to_string()).collect();
    (out, parts)
}

/// 同 run_items，并断言退出码 0、stderr 为空
fn render_items(sb: &Sandbox, stdin: &Value, items: &[Value], extra: &Value, status_mode: bool) -> Vec<String> {
    let (out, parts) = run_items(sb, stdin, items, extra, status_mode);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""), "stdout: {:?}", out.stdout);
    parts
}

/// 逐项比较；`raw` 为 false 时比较去掉 ANSI 后的可见文本
fn check_cases(sb: &Sandbox, stdin: &Value, extra: &Value, status_mode: bool, raw: bool, cases: &[(Value, &str)]) {
    let items: Vec<Value> = cases.iter().map(|(item, _)| item.clone()).collect();
    let parts = render_items(sb, stdin, &items, extra, status_mode);
    let got: Vec<(String, String)> =
        items.iter().zip(parts).map(|(item, p)| (item.to_string(), if raw { p } else { strip_ansi(&p) })).collect();
    let want: Vec<(String, String)> = cases.iter().map(|(item, w)| (item.to_string(), w.to_string())).collect();
    assert_eq!(got, want, "status_mode={status_mode}");
}

fn cwd_stdin(dir: &Path) -> Value {
    json!({ "cwd": dir })
}

/// 可见文本，cwd 为 work
fn expect(sb: &Sandbox, cases: &[(Value, &str)]) {
    check_cases(sb, &cwd_stdin(&sb.work), &json!({}), false, false, cases);
}

/// 可见文本；分别以逐条 git 命令和 `git status` 一次取数两种方式渲染，结果应相同
fn expect_both(sb: &Sandbox, dir: &Path, cases: &[(Value, &str)]) {
    for status_mode in [false, true] {
        check_cases(sb, &cwd_stdin(dir), &json!({}), status_mode, false, cases);
    }
}

/// 含 OSC 8 链接的原始文本（colorLevel 0，没有颜色序列）
fn expect_raw(sb: &Sandbox, dir: &Path, cases: &[(Value, &str)]) {
    check_cases(sb, &cwd_stdin(dir), &json!({}), false, true, cases);
}

fn w(widget_type: &str) -> Value {
    widget(widget_type, json!({}))
}

fn wm(widget_type: &str, metadata: Value) -> Value {
    widget(widget_type, json!({ "metadata": metadata }))
}

fn osc8(url: &str, text: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

/// JS encodeURIComponent
fn encode_component(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn short_sha(sb: &Sandbox, dir: &Path) -> String {
    sb.sh_in(dir, "git rev-parse --short HEAD").trim().to_string()
}

fn set_mtime(path: &Path, t: SystemTime) {
    fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn ago(secs: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(secs)
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

// ---------- 不在仓库、cwd 与 git 命令 ----------

#[test]
fn no_git_texts_for_every_widget() {
    let sb = Sandbox::new();
    sb.git_repo_in(&sb.root.join("repo"));
    // 不在仓库时不应执行 git，也不应启动 PR 刷新
    for name in ["git", "gh", "glab"] {
        sb.script(name, &format!("echo \"$*\" >> \"$HOME/{name}.log\"\nexit 1"));
    }
    let hide = json!({ "hideNoGit": "true" });
    let mut cases: Vec<(Value, &str)> = vec![
        (w("git-branch"), "⎇ 无 Git"),
        (widget("git-branch", json!({ "character": "B", "rawValue": true })), "⎇ 无 Git"),
        (w("git-changes"), "(无 Git)"),
        (w("git-insertions"), "(无 Git)"),
        (w("git-deletions"), "(无 Git)"),
        (w("git-staged-files"), "(no git)"),
        (w("git-unstaged-files"), "(no git)"),
        (w("git-untracked-files"), "(no git)"),
        (w("git-clean-status"), "(no git)"),
        (w("git-root-dir"), "无 Git"),
        (w("git-review"), "(无 PR)"),
        (w("git-pr"), "(无 PR)"),
        (w("git-ci-status"), "(无 Git)"),
        (w("git-worktree"), "𖠰 无 Git"),
        (widget("git-worktree", json!({ "character": "W" })), "𖠰 无 Git"),
        (w("git-status"), "（无 Git）"),
        (w("git-staged"), "（无 Git）"),
        (w("git-unstaged"), "（无 Git）"),
        (w("git-untracked"), "（无 Git）"),
        (w("git-ahead-behind"), "（无 Git）"),
        (w("git-conflicts"), "（无 Git）"),
        (w("git-sha"), "（无 Git）"),
        (w("git-origin-owner"), "no remote"),
        (w("git-origin-repo"), "no remote"),
        (w("git-origin-owner-repo"), "no remote"),
        (w("git-upstream-owner"), "no upstream"),
        (w("git-upstream-repo"), "no upstream"),
        (w("git-upstream-owner-repo"), "no upstream"),
        (wm("git-origin-owner", json!({ "hideNoRemote": "true" })), ""),
        (wm("git-upstream-repo", json!({ "hideNoRemote": "true" })), ""),
        (w("git-is-fork"), "isFork: false"),
        (widget("git-is-fork", json!({ "rawValue": true })), "false"),
        (wm("git-is-fork", json!({ "hideWhenNotFork": "true" })), ""),
        (widget("worktree-mode", json!({ "rawValue": true })), "false"),
        (w("worktree-mode"), ""),
        (w("worktree-name"), ""),
    ];
    let hidden = [
        "git-branch",
        "git-changes",
        "git-insertions",
        "git-deletions",
        "git-staged-files",
        "git-unstaged-files",
        "git-untracked-files",
        "git-clean-status",
        "git-root-dir",
        "git-review",
        "git-ci-status",
        "git-worktree",
        "git-status",
        "git-staged",
        "git-unstaged",
        "git-untracked",
        "git-ahead-behind",
        "git-conflicts",
        "git-sha",
    ];
    cases.extend(hidden.iter().map(|t| (wm(t, hide.clone()), "")));
    // 普通目录、不存在的目录、仓库内的文件（git 无法以文件为工作目录）
    for dir in [sb.work.clone(), sb.work.join("missing"), sb.root.join("repo/README")] {
        check_cases(&sb, &cwd_stdin(&dir), &json!({}), false, false, &cases);
    }
    for name in ["git", "gh", "glab"] {
        assert!(!sb.home.join(format!("{name}.log")).exists(), "{name} 被调用");
    }
    assert!(!sb.home.join(".cache").exists());
}

#[test]
fn empty_dot_git_directory_is_not_a_repository() {
    let sb = Sandbox::new();
    fs::create_dir(sb.work.join(".git")).unwrap();
    expect(&sb, &[(w("git-branch"), "⎇ 无 Git"), (w("git-sha"), "（无 Git）"), (w("git-origin-repo"), "no remote")]);
}

#[test]
fn cwd_resolution_order_subdirectory_and_symlink() {
    let sb = Sandbox::new();
    let repo = sb.work.join("repo");
    fs::create_dir_all(&repo).unwrap();
    sb.sh_in(&repo, "git init -q -b cur && git commit -q --allow-empty -m init && mkdir -p sub/deep && ln -s repo/sub/deep ../link");
    let cases = [(w("git-branch"), "⎇ cur"), (w("git-root-dir"), "repo")];
    let stdins = [
        json!({ "cwd": repo.join("sub/deep") }),
        json!({ "cwd": sb.work.join("link") }),
        json!({ "cwd": " \t", "workspace": { "current_dir": repo, "project_dir": sb.work } }),
        // JS 的 trim 也去掉 U+FEFF、U+00A0、U+3000
        json!({ "cwd": "\u{feff}\u{a0}\u{3000}", "workspace": { "current_dir": repo } }),
        json!({ "workspace": { "current_dir": "", "project_dir": repo.join("sub") } }),
    ];
    for stdin in stdins {
        check_cases(&sb, &stdin, &json!({}), false, false, &cases);
    }
    // 三个字段都没有时用进程的工作目录
    sb.settings(&line(json!([w("git-branch")])));
    let mut run = sb.command(&[]);
    run.cmd.current_dir(repo.join("sub"));
    assert_eq!(run.run(b"{}").ok(), ["⎇ cur"]);
}

#[test]
fn git_dir_env_points_outside_cwd() {
    let mut sb = Sandbox::new();
    let repo = sb.root.join("repo");
    sb.git_repo_in(&repo);
    let sha = short_sha(&sb, &repo);
    sb.env("GIT_DIR", path_str(&repo.join(".git")));
    expect(&sb, &[(w("git-branch"), "⎇ main"), (w("git-sha"), &sha), (w("git-worktree"), "𖠰 main")]);
    // 从 cwd 向上找不到 gitdir：不使用持久缓存
    assert!(!sb.home.join(".cache/statusline/git").exists());

    sb.env("GIT_DIR", path_str(&sb.root.join("missing")));
    expect(&sb, &[(w("git-branch"), "⎇ 无 Git"), (w("git-sha"), "（无 Git）")]);
}

#[test]
fn git_missing_from_path() {
    let mut sb = Sandbox::new();
    sb.git_repo();
    fs::create_dir(sb.root.join("plain")).unwrap();
    sb.env("PATH", path_str(&sb.bin.clone()));
    sb.settings(&line(json!([w("git-branch")])));
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.starts_with("statusline: git ") && out.stderr.contains("失败"), "{:?}", out.stderr);
    // 不在仓库时不需要 git
    assert_eq!(sb.run(&cwd_stdin(&sb.root.join("plain"))).ok(), ["⎇ 无 Git"]);
}

#[test]
fn git_unexpected_failure_fails_render() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.script("git", "echo 'fatal: something broke' >&2\nexit 128");
    sb.settings(&line(json!([w("git-branch")])));
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.contains("statusline: git rev-parse"), "{:?}", out.stderr);
    assert!(!out.stderr.contains("something broke"), "{:?}", out.stderr);
}

/// 迁移自 regression_test.py 的 test_diff_failure_and_recovery
#[test]
fn diff_failure_and_recovery() {
    let sb = Sandbox::new();
    sb.sh("git init -q -b main && echo line > a && git add a");
    let settings = line_with(json!([w("git-changes")]), json!({ "gitCacheTtlSeconds": 60 }));
    sb.settings(&settings);
    for condition in [r#"[ "$1" = diff ]"#, r#"[ "$2" = --cached ]"#] {
        let fake = sb.script("git", &format!("if {condition}; then exit 77; fi\nexec /usr/bin/git \"$@\""));
        let out = sb.run_cwd();
        assert_ne!(out.code(), 0);
        assert!(out.stderr.contains("git diff"), "{:?}", out.stderr);
        assert_eq!(out.stdout, "");
        fs::remove_file(fake).unwrap();
    }
    assert_eq!(sb.run_cwd().ok(), ["(+1,-0)"]);
}

// ---------- 分支、SHA、文件状态 ----------

#[test]
fn git_branch_options_and_links() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh("git checkout -q -b 'feature/中#1' && git remote add origin git@github.com:acme/widgets.git");
    let url = "https://github.com/acme/widgets/tree/feature/%E4%B8%AD%231";
    let label = "⎇ feature/中#1";
    let link = osc8(url, label);
    let truncated = osc8(url, "⎇ featu...");
    let cases: Vec<(Value, &str)> = vec![
        (w("git-branch"), label),
        (widget("git-branch", json!({ "rawValue": true })), "feature/中#1"),
        (widget("git-branch", json!({ "character": "" })), "feature/中#1"),
        (widget("git-branch", json!({ "character": "B" })), "B feature/中#1"),
        // 宽度：⎇ 1、空格 1、feature/ 8、中 2、#1 2，共 14
        (widget("git-branch", json!({ "maxWidth": 14 })), label),
        (widget("git-branch", json!({ "maxWidth": 13 })), "⎇ feature/..."),
        (widget("git-branch", json!({ "maxWidth": 12 })), "⎇ feature..."),
        (widget("git-branch", json!({ "maxWidth": 10 })), "⎇ featu..."),
        (widget("git-branch", json!({ "maxWidth": 3 })), "..."),
        (widget("git-branch", json!({ "maxWidth": 2 })), ".."),
        (widget("git-branch", json!({ "maxWidth": 0 })), label),
        (widget("git-branch", json!({ "rawValue": true, "maxWidth": 5 })), "fe..."),
        (wm("git-branch", json!({ "linkToRepo": "true" })), &link),
        (wm("git-branch", json!({ "linkToGitHub": "true" })), &link),
        (wm("git-branch", json!({ "linkToRepo": "false", "linkToGitHub": "true" })), label),
        (wm("git-branch", json!({ "linkToRepo": "TRUE" })), label),
        (widget("git-branch", json!({ "maxWidth": 10, "metadata": { "linkToRepo": "true" } })), &truncated),
        (w("git-ahead-behind"), "(no upstream)"),
        (wm("git-ahead-behind", json!({ "hideNoGit": "true" })), ""),
    ];
    for status_mode in [false, true] {
        check_cases(&sb, &cwd_stdin(&sb.work), &json!({}), status_mode, true, &cases);
    }
    // minimalistMode 强制 rawValue
    check_cases(&sb, &cwd_stdin(&sb.work), &json!({ "minimalistMode": true }), false, false, &[(w("git-branch"), "feature/中#1")]);
}

#[test]
fn git_branch_detached_head() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh("git checkout -q --detach");
    let sha = short_sha(&sb, &sb.work);
    assert_eq!(sha.len(), 7);
    expect_both(
        &sb,
        &sb.work,
        &[
            (w("git-branch"), "⎇ 无 Git"),
            (widget("git-branch", json!({ "character": "B" })), "⎇ 无 Git"),
            (wm("git-branch", json!({ "hideNoGit": "true" })), ""),
            (w("git-sha"), &sha),
            (w("git-worktree"), "𖠰 main"),
        ],
    );
}

#[test]
fn repo_without_commits() {
    let sb = Sandbox::new();
    sb.sh("git init -q -b dev && echo a > a.txt && git add a.txt && echo b > b.txt");
    expect_both(
        &sb,
        &sb.work,
        &[
            (w("git-branch"), "⎇ dev"),
            // 没有 origin 时不加链接
            (wm("git-branch", json!({ "linkToRepo": "true" })), "⎇ dev"),
            (w("git-sha"), "(no commit)"),
            (wm("git-sha", json!({ "hideNoGit": "true" })), ""),
            (w("git-ahead-behind"), "(no upstream)"),
            (w("git-staged-files"), "S:1"),
            (w("git-untracked-files"), "?:1"),
            (w("git-changes"), "(+1,-0)"),
            (w("git-status"), "+?"),
            (w("git-conflicts"), "⚠ 0"),
        ],
    );
}

/// 已暂存修改、未暂存修改、两者兼有、暂存的重命名、未暂存的删除、未跟踪文件与未跟踪目录
const MIXED: &str = "for f in a b c d e; do echo $f > $f.txt; done && git add . && git commit -q -m base \
    && echo A >> a.txt && git add a.txt && echo B >> b.txt && echo C >> c.txt && git add c.txt && echo C2 >> c.txt \
    && git mv d.txt 'd renamed.txt' && rm e.txt && echo n > 'new file.txt' && mkdir dir && echo q > dir/q.txt";

#[test]
fn file_status_counts_and_symbols() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh(MIXED);
    // 暂存：a、c、重命名；未暂存：b、c、e；未跟踪：new file.txt、dir/
    // 行数：未暂存 b+1 c+1 e-1，已暂存 a+1 c+1，重命名不计
    let cases: Vec<(Value, &str)> = vec![
        (w("git-staged-files"), "S:3"),
        (widget("git-staged-files", json!({ "rawValue": true })), "3"),
        (w("git-unstaged-files"), "M:3"),
        (widget("git-unstaged-files", json!({ "rawValue": true })), "3"),
        (w("git-untracked-files"), "?:2"),
        (widget("git-untracked-files", json!({ "rawValue": true })), "2"),
        (w("git-clean-status"), "✗"),
        (widget("git-clean-status", json!({ "rawValue": true })), "dirty"),
        (w("git-status"), "+*?"),
        (widget("git-status", json!({ "rawValue": true, "character": "X" })), "+*?"),
        (wm("git-status", json!({ "symbolStaged": "S", "symbolUntracked": "" })), "S*"),
        (w("git-staged"), "+"),
        (widget("git-staged", json!({ "rawValue": true })), "true"),
        (widget("git-staged", json!({ "character": "S" })), "S"),
        (w("git-unstaged"), "*"),
        (widget("git-unstaged", json!({ "character": "" })), ""),
        (w("git-untracked"), "?"),
        (widget("git-untracked", json!({ "rawValue": true })), "true"),
        (w("git-changes"), "(+4,-1)"),
        (widget("git-changes", json!({ "rawValue": true })), "(+4,-1)"),
        (w("git-insertions"), "+4"),
        (w("git-deletions"), "-1"),
        (w("git-conflicts"), "⚠ 0"),
        (w("git-branch"), "⎇ main"),
    ];
    expect_both(&sb, &sb.work, &cases);
    check_cases(
        &sb,
        &cwd_stdin(&sb.work),
        &json!({ "minimalistMode": true }),
        false,
        false,
        &[(w("git-staged-files"), "3"), (w("git-clean-status"), "dirty"), (w("git-staged"), "true"), (w("git-changes"), "(+4,-1)")],
    );
}

#[test]
fn clean_repository() {
    let sb = Sandbox::new();
    sb.git_repo();
    expect_both(
        &sb,
        &sb.work,
        &[
            (w("git-status"), ""),
            (w("git-staged"), ""),
            (widget("git-unstaged", json!({ "rawValue": true })), ""),
            (w("git-untracked"), ""),
            (w("git-clean-status"), "✓"),
            (widget("git-clean-status", json!({ "rawValue": true })), "clean"),
            (w("git-staged-files"), "S:0"),
            (w("git-changes"), "(+0,-0)"),
            (w("git-insertions"), "+0"),
            (w("git-deletions"), "-0"),
            (w("git-conflicts"), "⚠ 0"),
        ],
    );
}

#[test]
fn merge_conflicts_counted_from_subdirectory() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh("for f in a b c; do echo $f > $f.txt; done && git add . && git commit -q -m base \
        && git checkout -q -b other && echo O1 > a.txt && echo O2 > b.txt && echo x > both.txt && git rm -q c.txt \
        && git add . && git commit -q -m other \
        && git checkout -q main && echo M1 > a.txt && echo M2 > b.txt && echo y > both.txt && echo M3 > c.txt \
        && git add . && git commit -q -m main && (git merge other >/dev/null 2>&1 || true) && mkdir sub");
    // 冲突：a、b（UU）、both.txt（AA）、c.txt（UD），每个冲突同时计入暂存与未暂存。
    // 从子目录统计整个仓库的冲突（与 git-status 的范围一致）。
    // 两种取数方式：只有 git-conflicts 时用 ls-files，另有文件状态类 widget 时用 git status
    let sub = sb.work.join("sub");
    expect_both(
        &sb,
        &sub,
        &[
            (w("git-conflicts"), "⚠ 4"),
            (widget("git-conflicts", json!({ "rawValue": true })), "4"),
            (widget("git-conflicts", json!({ "character": "" })), "4"),
            (widget("git-conflicts", json!({ "character": "C" })), "C 4"),
        ],
    );
    check_cases(
        &sb,
        &cwd_stdin(&sub),
        &json!({}),
        false,
        false,
        &[
            (w("git-conflicts"), "⚠ 4"),
            (w("git-status"), "!+*"),
            (wm("git-status", json!({ "symbolConflicts": "C" })), "C+*"),
            (w("git-staged-files"), "S:4"),
            (w("git-unstaged-files"), "M:4"),
            (w("git-untracked-files"), "?:0"),
            (w("git-clean-status"), "✗"),
        ],
    );
}

#[test]
fn ahead_behind_against_bare_upstream() {
    let sb = Sandbox::new();
    sb.sh_in(&sb.root, "git init -q --bare -b main remote.git");
    sb.git_repo();
    sb.sh("git remote add origin ../remote.git && git commit -q --allow-empty -m c2 && git push -q -u origin main 2>/dev/null \
        && git reset -q --hard HEAD~1 && git commit -q --allow-empty -m l1 && git commit -q --allow-empty -m l2 && mkdir sub");
    // even：与 upstream 一致；gone：配置了 upstream 但远程跟踪分支已不存在
    sb.sh_in(
        &sb.root,
        "git clone -q remote.git even 2>/dev/null && git clone -q remote.git gone 2>/dev/null \
        && git -C gone update-ref -d refs/remotes/origin/main",
    );
    expect_both(
        &sb,
        &sb.work.join("sub"),
        &[
            (w("git-ahead-behind"), "↑2↓1"),
            (widget("git-ahead-behind", json!({ "rawValue": true })), "2,1"),
            (wm("git-ahead-behind", json!({ "symbolAhead": "A", "symbolBehind": "" })), "A21"),
            (wm("git-ahead-behind", json!({ "hideNoGit": "true" })), "↑2↓1"),
            // 本地路径远程无法解析为 owner/repo
            (w("git-origin-repo"), "no remote"),
            (w("git-upstream-repo"), "no upstream"),
        ],
    );
    expect_both(&sb, &sb.root.join("even"), &[(w("git-ahead-behind"), ""), (widget("git-ahead-behind", json!({ "rawValue": true })), "")]);
    expect_both(
        &sb,
        &sb.root.join("gone"),
        &[(w("git-ahead-behind"), "(no upstream)"), (wm("git-ahead-behind", json!({ "hideNoGit": "true" })), "")],
    );
}

#[test]
fn inside_git_dir_and_bare_repository() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh("git remote add origin https://github.com/acme/widgets.git");
    sb.sh_in(&sb.root, "git clone -q --bare work bare.git && git -C bare.git remote set-url origin https://github.com/acme/widgets.git");
    // gitdir 中不是工作树：仓库类 widget 显示无 Git，远程类 widget 不检查工作树
    for dir in [sb.work.join(".git"), sb.root.join("bare.git")] {
        expect_both(
            &sb,
            &dir,
            &[
                (w("git-branch"), "⎇ 无 Git"),
                (w("git-sha"), "（无 Git）"),
                (w("git-staged-files"), "(no git)"),
                (w("git-origin-owner-repo"), "acme/widgets"),
                (w("git-is-fork"), "isFork: false"),
            ],
        );
    }
}

// ---------- 根目录、worktree ----------

#[test]
fn root_dir_name_width_and_ide_links() {
    let sb = Sandbox::new();
    let repo = sb.root.join("my repo#项目");
    sb.git_repo_in(&repo);
    fs::create_dir(repo.join("src")).unwrap();
    let top = fs::canonicalize(&repo).unwrap();
    let encoded: Vec<String> = path_str(&top).split('/').map(encode_component).collect();
    let encoded = encoded.join("/");
    assert!(encoded.ends_with("/my%20repo%23%E9%A1%B9%E7%9B%AE"), "{encoded}");
    let name = "my repo#项目";
    let vscode = osc8(&format!("vscode://file{encoded}"), name);
    let cursor = osc8(&format!("cursor://file{encoded}"), name);
    let vscode_short = osc8(&format!("vscode://file{encoded}"), "my ...");
    expect_raw(
        &sb,
        &repo.join("src"),
        &[
            (w("git-root-dir"), name),
            (widget("git-root-dir", json!({ "rawValue": true })), name),
            // 宽度 12（项目各占 2）
            (widget("git-root-dir", json!({ "maxWidth": 12 })), name),
            (widget("git-root-dir", json!({ "maxWidth": 9 })), "my rep..."),
            (widget("git-root-dir", json!({ "maxWidth": 6 })), "my ..."),
            (wm("git-root-dir", json!({ "linkToIDE": "vscode" })), &vscode),
            (wm("git-root-dir", json!({ "linkToIDE": "cursor" })), &cursor),
            (wm("git-root-dir", json!({ "linkToCursor": "true" })), &cursor),
            (wm("git-root-dir", json!({ "linkToIDE": "vim" })), name),
            (wm("git-root-dir", json!({ "linkToIDE": "vim", "linkToCursor": "true" })), &cursor),
            (widget("git-root-dir", json!({ "maxWidth": 6, "metadata": { "linkToIDE": "vscode" } })), &vscode_short),
        ],
    );
}

#[test]
fn worktree_main_linked_bare_and_submodule() {
    let sb = Sandbox::new();
    sb.git_repo_in(&sb.root.join("lib"));
    sb.git_repo();
    let lib = sb.root.join("lib");
    sb.sh(&format!(
        "mkdir sub && git -c protocol.file.allow=always submodule add -q '{}' lib && git commit -q -m sub \
        && git worktree add -q -b feat ../wt-feature",
        path_str(&lib)
    ));
    sb.sh_in(&sb.root, "git clone -q --bare work barerepo && git -C barerepo worktree add -q -b wb ../wt-bare");
    let main_cases: &[(Value, &str)] = &[
        (w("git-worktree"), "𖠰 main"),
        (widget("git-worktree", json!({ "rawValue": true })), "main"),
        (widget("git-worktree", json!({ "character": "W" })), "W main"),
        (widget("git-worktree", json!({ "character": "" })), "main"),
    ];
    // 仓库根目录 git-dir 为相对的 .git，子目录为绝对路径
    expect(&sb, main_cases);
    check_cases(&sb, &cwd_stdin(&sb.work.join("sub")), &json!({}), false, false, main_cases);
    // linked worktree 的名字来自 git，worktree-* 只读 stdin
    expect_both(
        &sb,
        &sb.root.join("wt-feature"),
        &[
            (w("git-worktree"), "𖠰 wt-feature"),
            (w("git-branch"), "⎇ feat"),
            (w("git-root-dir"), "wt-feature"),
            (widget("worktree-mode", json!({ "rawValue": true })), "false"),
            (w("worktree-name"), ""),
        ],
    );
    expect_both(&sb, &sb.root.join("wt-bare"), &[(w("git-worktree"), "𖠰 wt-bare"), (w("git-branch"), "⎇ wb")]);
    // 子模块的 git-dir 在 .git/modules 下，不是 worktree
    expect_both(
        &sb,
        &sb.work.join("lib"),
        &[
            (w("git-worktree"), "𖠰 无 Git"),
            (wm("git-worktree", json!({ "hideNoGit": "true" })), ""),
            (w("git-branch"), "⎇ main"),
            (w("git-root-dir"), "lib"),
        ],
    );
}

#[test]
fn worktree_widgets_read_stdin_only() {
    let sb = Sandbox::new();
    let full = json!({ "name": "my-feature", "branch": "wt-b", "original_branch": "main", "path": "/x", "original_cwd": "/y" });
    let items = |mode: &str, mode_raw: &str, name: &str, branch: &str, original: &str| -> Vec<(Value, String)> {
        vec![
            (w("worktree-mode"), mode.into()),
            (widget("worktree-mode", json!({ "rawValue": true })), mode_raw.into()),
            (widget("worktree-mode", json!({ "character": "W" })), if mode.is_empty() { String::new() } else { "W".into() }),
            (widget("worktree-mode", json!({ "character": "" })), String::new()),
            (wm("worktree-mode", json!({ "hideNoGit": "true" })), mode.into()),
            (w("worktree-name"), name.into()),
            (widget("worktree-name", json!({ "rawValue": true })), name.into()),
            (w("worktree-branch"), branch.into()),
            (w("worktree-original-branch"), original.into()),
        ]
    };
    let table = [
        (json!({ "cwd": sb.work, "worktree": full }), items("⎇", "true", "my-feature", "wt-b", "main")),
        (json!({ "cwd": sb.work, "worktree": {} }), items("⎇", "true", "", "", "")),
        (json!({ "cwd": sb.work, "worktree": { "name": "" } }), items("⎇", "true", "", "", "")),
        (json!({ "cwd": sb.work, "worktree": null }), items("", "false", "", "", "")),
        (json!({ "cwd": sb.work }), items("", "false", "", "", "")),
    ];
    for (stdin, cases) in table {
        let cases: Vec<(Value, &str)> = cases.iter().map(|(i, s)| (i.clone(), s.as_str())).collect();
        check_cases(&sb, &stdin, &json!({}), false, false, &cases);
    }
}

// ---------- 远程 ----------

#[test]
fn remote_url_forms() {
    let sb = Sandbox::new();
    sb.git_repo();
    /// 期望的 (host, owner, repo)；None 表示无法解析
    type Parsed = Option<(&'static str, &'static str, &'static str)>;
    let table: &[(&str, Parsed)] = &[
        ("https://github.com/acme/widgets.git", Some(("github.com", "acme", "widgets"))),
        ("git@github.com:acme/widgets.git", Some(("github.com", "acme", "widgets"))),
        ("github.com:acme/widgets/", Some(("github.com", "acme", "widgets"))),
        ("ssh://git@gitlab.example.com:2222/group/sub/proj.git", Some(("gitlab.example.com", "group/sub", "proj"))),
        ("ssh://Git@GitLab.Ex.com:22/a/b", Some(("GitLab.Ex.com", "a", "b"))),
        ("https://user:s3cret@git.example.com:8443/team/app.git", Some(("git.example.com:8443", "team", "app"))),
        ("https://oauth2:s3cret@GitHub.COM:443/Acme/Widgets/", Some(("github.com", "Acme", "Widgets"))),
        ("https://github.com/org/repo.git?token=s3cret", Some(("github.com", "org", "repo"))),
        ("http://example.org:80/a/b", Some(("example.org", "a", "b"))),
        ("git://example.org/a/b.git", Some(("example.org", "a", "b"))),
        ("https://h.example/o x/r%41", Some(("h.example", "o%20x", "r%41"))),
        ("file:///srv/git/proj.git", None),
        ("ftp://example.org/a/b", None),
        ("../remote.git", None),
        ("github.com:acme", None),
    ];
    for (url, expected) in table {
        sb.sh(&format!(
            "git remote remove origin 2>/dev/null; git remote remove upstream 2>/dev/null; \
            git remote add origin '{url}' && git remote add upstream '{url}'"
        ));
        let (link_full, link_repo);
        let owner_repo;
        let cases: Vec<(Value, &str)> = match expected {
            Some((host, owner, repo)) => {
                let web = format!("https://{host}/{owner}/{repo}");
                owner_repo = format!("{owner}/{repo}");
                link_full = osc8(&web, &owner_repo);
                link_repo = osc8(&web, repo);
                vec![
                    (w("git-origin-owner"), owner),
                    (w("git-origin-repo"), repo),
                    (w("git-origin-owner-repo"), &owner_repo),
                    (w("git-upstream-owner"), owner),
                    (w("git-upstream-repo"), repo),
                    (w("git-upstream-owner-repo"), &owner_repo),
                    (w("git-is-fork"), "isFork: false"),
                    (wm("git-origin-owner-repo", json!({ "linkToRepo": "true" })), &link_full),
                    (wm("git-upstream-repo", json!({ "linkToRepo": "true" })), &link_repo),
                    (wm("git-origin-owner", json!({ "hideNoRemote": "true" })), owner),
                ]
            }
            None => vec![
                (w("git-origin-owner"), "no remote"),
                (w("git-origin-repo"), "no remote"),
                (w("git-origin-owner-repo"), "no remote"),
                (w("git-upstream-owner"), "no upstream"),
                (w("git-upstream-repo"), "no upstream"),
                (w("git-upstream-owner-repo"), "no upstream"),
                (w("git-is-fork"), "isFork: false"),
                (wm("git-origin-owner-repo", json!({ "linkToRepo": "true" })), "no remote"),
                (wm("git-upstream-repo", json!({ "linkToRepo": "true" })), "no upstream"),
                (wm("git-origin-owner", json!({ "hideNoRemote": "true" })), ""),
            ],
        };
        expect_raw(&sb, &sb.work, &cases);
    }
}

/// 远程 URL 取 git 改写（insteadOf）之后的抓取地址，与 `git remote get-url` 一致
#[test]
fn remote_url_rewrites_apply() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.sh("git remote add origin gh:acme/widgets && git config url.https://github.com/.insteadOf gh: \
        && git config url.git@push.example.com:.pushInsteadOf https://github.com/");
    let link = osc8("https://github.com/acme/widgets", "acme/widgets");
    expect_raw(&sb, &sb.work, &[(wm("git-origin-owner-repo", json!({ "linkToRepo": "true" })), &link)]);
}

#[test]
fn upstream_resolution_and_fork_status() {
    struct Case {
        setup: &'static str,
        cases: &'static [(&'static str, &'static str, &'static str)],
    }
    // (widget 类型, metadata 中设为 "true" 的键（逗号分隔，可为空）, 期望)
    let table = [
        Case {
            setup: "git remote add origin git@github.com:me/widgets.git && git remote add upstream https://github.com/acme/widgets.git",
            cases: &[
                ("git-upstream-owner", "", "acme"),
                ("git-upstream-repo", "", "widgets"),
                ("git-upstream-owner-repo", "", "acme/widgets"),
                ("git-upstream-owner-repo", "linkToRepo", "\x1b]8;;https://github.com/acme/widgets\x1b\\acme/widgets\x1b]8;;\x1b\\"),
                ("git-origin-owner-repo", "", "me/widgets"),
                ("git-origin-owner-repo", "ownerOnlyWhenFork", "me"),
                // 只显示 owner 时链接仍指向 origin 仓库
                ("git-origin-owner-repo", "ownerOnlyWhenFork,linkToRepo", "\x1b]8;;https://github.com/me/widgets\x1b\\me\x1b]8;;\x1b\\"),
                ("git-is-fork", "", "isFork: true"),
                ("git-is-fork", "hideWhenNotFork", "isFork: true"),
            ],
        },
        // 只比较 owner 与 repo，不比较 host
        Case {
            setup: "git remote add origin https://github.com/acme/w && git remote add upstream https://gitlab.com/acme/w.git",
            cases: &[
                ("git-is-fork", "", "isFork: false"),
                ("git-is-fork", "hideWhenNotFork", ""),
                ("git-origin-owner-repo", "ownerOnlyWhenFork", "acme/w"),
                ("git-upstream-owner-repo", "", "acme/w"),
            ],
        },
        // 区分大小写
        Case {
            setup: "git remote add origin https://github.com/Acme/w && git remote add upstream https://github.com/acme/w",
            cases: &[("git-is-fork", "", "isFork: true")],
        },
        Case {
            setup: "git remote add origin https://github.com/x/a && git remote add upstream https://github.com/x/b",
            cases: &[("git-is-fork", "", "isFork: true"), ("git-origin-owner-repo", "ownerOnlyWhenFork", "x")],
        },
        // 没有名为 upstream 的远程：取当前分支跟踪的远程，名字最长的前缀优先；fork 只看 origin 与 upstream
        Case {
            setup: "git remote add a git@github.com:x/one.git && git remote add a/b git@github.com:y/two.git \
                && git update-ref refs/remotes/a/b/main HEAD && git config branch.main.remote a/b \
                && git config branch.main.merge refs/heads/main",
            cases: &[("git-upstream-owner-repo", "", "y/two"), ("git-origin-owner", "", "no remote"), ("git-is-fork", "", "isFork: false")],
        },
        // upstream 远程无法解析时回退到跟踪远程
        Case {
            setup: "git remote add origin https://github.com/me/w && git remote add upstream file:///srv/x/y.git \
                && git update-ref refs/remotes/origin/main HEAD && git config branch.main.remote origin \
                && git config branch.main.merge refs/heads/main",
            cases: &[("git-upstream-owner-repo", "", "me/w"), ("git-is-fork", "", "isFork: false")],
        },
        Case {
            setup: "git remote add origin https://github.com/me/w",
            cases: &[
                ("git-upstream-owner-repo", "", "no upstream"),
                ("git-upstream-owner", "hideNoRemote", ""),
                ("git-is-fork", "", "isFork: false"),
                ("git-origin-owner-repo", "ownerOnlyWhenFork", "me/w"),
            ],
        },
    ];
    for case in table {
        let sb = Sandbox::new();
        sb.git_repo();
        sb.sh(case.setup);
        let cases: Vec<(Value, &str)> = case
            .cases
            .iter()
            .map(|(t, flags, want)| {
                let mut metadata = json!({});
                for flag in flags.split(',').filter(|f| !f.is_empty()) {
                    metadata[flag] = json!("true");
                }
                (wm(t, metadata), *want)
            })
            .collect();
        expect_raw(&sb, &sb.work, &cases);
    }
}

// ---------- git 缓存 ----------

fn git_cache(sb: &Sandbox, cwd: &str) -> PathBuf {
    sb.home.join(".cache/statusline/git").join(format!("{}.json", hash16(&[cwd.as_bytes()])))
}

fn edit_json(path: &Path, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    f(&mut v);
    fs::write(path, v.to_string()).unwrap();
}

/// 把缓存中所有条目的记录时间设为 secs 秒前
fn age_entries(path: &Path, secs: i64) {
    edit_json(path, |v| {
        for entry in v["entries"].as_object_mut().expect("缓存没有 entries").values_mut() {
            if let Some(at) = entry.get_mut("at") {
                *at = json!(now_ms() - secs * 1000);
            }
        }
    });
}

fn render_with_ttl(sb: &Sandbox, items: Value, ttl: Option<f64>) -> Vec<String> {
    let extra = ttl.map_or(json!({}), |t| json!({ "gitCacheTtlSeconds": t }));
    sb.settings(&line_with(items, extra));
    sb.run_cwd().ok()
}

#[test]
fn git_cache_location_and_permissions() {
    let sb = Sandbox::new();
    sb.git_repo();
    sb.settings(&line(json!([w("git-branch")])));
    assert_eq!(sb.run_cwd().ok(), ["⎇ main"]);
    let path = git_cache(&sb, path_str(&sb.work));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["cwd"], json!(path_str(&sb.work)));
    // cwd 按原字符串区分：多一个结尾 `/` 是另一份缓存
    let slash = format!("{}/", path_str(&sb.work));
    assert_eq!(sb.run(&json!({ "cwd": slash })).ok(), ["⎇ main"]);
    assert!(git_cache(&sb, &slash).exists());
}

#[test]
fn git_cache_ttl_expiry() {
    let sb = Sandbox::new();
    sb.git_repo();
    let path = git_cache(&sb, path_str(&sb.work));
    let changes = json!([w("git-changes")]);
    assert_eq!(render_with_ttl(&sb, changes.clone(), Some(60.0)), ["(+0,-0)"]);
    // 只改工作区文件不会改变 HEAD 与 index，TTL 内沿用缓存
    sb.sh("echo more >> README");
    assert_eq!(render_with_ttl(&sb, changes.clone(), Some(60.0)), ["(+0,-0)"]);
    // TTL 为 0 时不按时间过期
    age_entries(&path, 3600);
    assert_eq!(render_with_ttl(&sb, changes.clone(), Some(0.0)), ["(+0,-0)"]);
    assert_eq!(render_with_ttl(&sb, changes.clone(), Some(60.0)), ["(+1,-0)"]);
    // 默认 5 秒
    sb.sh("echo more >> README");
    age_entries(&path, 2);
    assert_eq!(render_with_ttl(&sb, changes.clone(), None), ["(+1,-0)"]);
    age_entries(&path, 10);
    assert_eq!(render_with_ttl(&sb, changes.clone(), None), ["(+2,-0)"]);
    // 小数秒
    sb.sh("echo more >> README");
    age_entries(&path, 1);
    assert_eq!(render_with_ttl(&sb, changes.clone(), Some(2.5)), ["(+2,-0)"]);
    age_entries(&path, 4);
    assert_eq!(render_with_ttl(&sb, changes, Some(2.5)), ["(+3,-0)"]);
}

#[test]
fn git_cache_invalidated_by_head_and_index() {
    let sb = Sandbox::new();
    sb.git_repo();
    let items = json!([w("git-branch"), w("git-changes")]);
    assert_eq!(render_with_ttl(&sb, items.clone(), Some(0.0)), ["⎇ main(+0,-0)"]);
    sb.sh("echo more >> README");
    assert_eq!(render_with_ttl(&sb, items.clone(), Some(0.0)), ["⎇ main(+0,-0)"]);
    // git add 改写 index
    sb.sh("git add README");
    assert_eq!(render_with_ttl(&sb, items.clone(), Some(0.0)), ["⎇ main(+1,-0)"]);
    // 切换分支改写 HEAD
    sb.sh("git checkout -q -b other");
    assert_eq!(render_with_ttl(&sb, items, Some(0.0)), ["⎇ other(+1,-0)"]);
}

#[test]
fn git_cache_bound_to_cwd() {
    let sb = Sandbox::new();
    sb.git_repo();
    let path = git_cache(&sb, path_str(&sb.work));
    let branch = json!([w("git-branch")]);
    assert_eq!(render_with_ttl(&sb, branch.clone(), Some(60.0)), ["⎇ main"]);
    // 改写缓存中的分支名：读到标记说明命中缓存
    let mark = |v: &mut Value| {
        let entry = v["entries"].as_object_mut().unwrap().values_mut().find(|e| e["v"] == "main").expect("缓存中没有分支名");
        entry["v"] = json!("marker");
    };
    edit_json(&path, mark);
    assert_eq!(render_with_ttl(&sb, branch.clone(), Some(60.0)), ["⎇ marker"]);
    edit_json(&path, |v| v["cwd"] = json!("/elsewhere"));
    assert_eq!(render_with_ttl(&sb, branch, Some(60.0)), ["⎇ main"]);
    let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["cwd"], json!(path_str(&sb.work)));
}

#[test]
fn git_cache_corrupt_files_are_replaced() {
    let sb = Sandbox::new();
    sb.git_repo();
    let path = git_cache(&sb, path_str(&sb.work));
    let contents: [&[u8]; 7] =
        [b"", b"not json", b"{\"version\":2", b"[]", b"{\"version\":2,\"cwd\":5}", b"{\"version\":2,\"entries\":7}", b"\xff\xfe\0"];
    for content in contents {
        sb.write(&path, content);
        assert_eq!(render_with_ttl(&sb, json!([w("git-branch")]), Some(60.0)), ["⎇ main"], "{content:?}");
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["cwd"], json!(path_str(&sb.work)), "{content:?}");
    }
    // 缓存路径被目录占用：照常渲染，在 stderr 报告读写失败
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    sb.settings(&line(json!([w("git-branch")])));
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.visible()), (0, vec!["⎇ main".to_string()]));
    assert!(out.stderr.contains("缓存"), "{:?}", out.stderr);
}

/// 迁移自 regression_test.py 的 test_git_cache_contains_no_remote_credentials
#[test]
fn git_cache_contains_no_remote_credentials() {
    let sb = Sandbox::new();
    sb.sh("git init -q -b main && git remote add origin 'https://user:secret1@github.com/org/repo.git?token=secret2' \
        && git remote add other https://secret3@github.com/foo/bar \
        && git config remote.origin.partialclonefilter blob:none && git config remote.origin.promisor true");
    sb.settings(&line_with(json!([w("git-origin-repo"), w("git-branch")]), json!({ "gitCacheTtlSeconds": 60 })));
    let out = sb.run_cwd();
    assert_eq!(out.ok(), ["repo⎇ main"]);
    let path = git_cache(&sb, path_str(&sb.work));
    let all = fs::read_to_string(&path).unwrap() + &out.stdout + &out.stderr;
    assert!(!all.contains("secret"), "{all}");
    // 旧版缓存（没有 version，含远程 URL）即使本次只查询远程也会被重写
    edit_json(&path, |v| {
        v.as_object_mut().unwrap().remove("version");
        v["entries"]["remotes"] = json!({ "at": 0, "v": [{ "name": "origin", "url": "secret4" }] });
    });
    sb.settings(&line_with(json!([w("git-origin-repo")]), json!({ "gitCacheTtlSeconds": 60 })));
    assert_eq!(sb.run_cwd().ok(), ["repo"]);
    assert!(!fs::read_to_string(&path).unwrap().contains("secret"));
}

// ---------- git-review 与 git-ci-status ----------

fn review_cache(sb: &Sandbox, cwd: &Path, reference: &str) -> PathBuf {
    let hash = hash16(&[path_str(cwd).as_bytes(), b"\0", reference.as_bytes()]);
    sb.home.join(format!(".cache/ccstatusline/git-review/git-review-{hash}.json"))
}

fn lock_of(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.lock", path.display()))
}

/// 伪造 gh、glab、ssh：每次调用先把参数追加到 `$HOME/<名字>.log`，再执行 body
fn fake_clis(sb: &Sandbox, gh: &str, glab: &str, ssh: &str) {
    for (name, body) in [("gh", gh), ("glab", glab), ("ssh", ssh)] {
        sb.script(name, &format!("echo \"$*\" >> \"$HOME/{name}.log\"\n{body}\n"));
    }
}

fn calls(sb: &Sandbox, name: &str) -> Vec<String> {
    fs::read_to_string(sb.home.join(format!("{name}.log"))).map(|s| s.lines().map(str::to_string).collect()).unwrap_or_default()
}

/// 等待后台刷新写完缓存并删除锁（锁在渲染进程返回前已建好）
fn wait_refresh(path: &Path) {
    wait_until("后台刷新 PR 缓存", REFRESH_WAIT, || path.exists() && !lock_of(path).exists());
}

fn write_review(path: &Path, data: Value, checks_queried: bool) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, json!({ "version": 1, "data": data, "checksQueried": checks_queried }).to_string()).unwrap();
}

/// 在 work 建仓库并设置 origin
fn review_repo(sb: &Sandbox, origin: Option<&str>) {
    sb.git_repo();
    if let Some(url) = origin {
        sb.sh(&format!("git remote add origin '{url}'"));
    }
}

fn gh_reply(json: &str) -> String {
    format!("echo '{json}'")
}

#[test]
fn review_first_render_queries_in_background() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/widgets.git"));
    let pr = r#"{"number":12,"url":"https://github.com/acme/widgets/pull/12","title":"Fix login","state":"OPEN","reviewDecision":""}"#;
    fake_clis(&sb, &gh_reply(pr), "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    let items = [
        w("git-review"),
        widget("git-review", json!({ "rawValue": true })),
        wm("git-review", json!({ "hideNoGit": "true" })),
        wm("git-review", json!({ "hideStatus": "true" })),
        wm("git-review", json!({ "hideTitle": "true" })),
        wm("git-review", json!({ "hideStatus": "true", "hideTitle": "true" })),
    ];
    let stdin = cwd_stdin(&sb.work);
    let first = render_items(&sb, &stdin, &items, &json!({}), false);
    assert_eq!(first, ["(PR 查询中)", "(PR 查询中)", "", "(PR 查询中)", "(PR 查询中)", "(PR 查询中)"]);
    wait_refresh(&path);
    let url = "https://github.com/acme/widgets/pull/12";
    let link = osc8(url, "PR #12");
    let shown = render_items(&sb, &stdin, &items, &json!({}), false);
    assert_eq!(
        shown,
        [
            format!("{link} OPEN Fix login"),
            format!("{} OPEN Fix login", osc8(url, "#12")),
            format!("{link} OPEN Fix login"),
            format!("{link} Fix login"),
            format!("{link} OPEN"),
            link.clone(),
        ]
    );
    // 只按分支查询一次；github 主机不询问 glab
    assert_eq!(calls(&sb, "gh"), [format!("{GH_META} -- main")]);
    assert_eq!((calls(&sb, "glab"), calls(&sb, "ssh")), (vec![], vec![]));
    let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        stored,
        json!({ "version": 1, "data": { "number": 12, "url": url, "title": "Fix login", "state": "OPEN", "reviewDecision": "", "provider": "gh" }, "checksQueried": false })
    );
    assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    assert!(!lock_of(&path).exists());
}

#[test]
fn review_cache_expires_after_30_seconds() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/w.git"));
    fake_clis(&sb, &gh_reply(r#"{"number":2,"url":"u","title":"new","state":"MERGED"}"#), "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    write_review(&path, json!({ "number": 1, "url": "u", "title": "old", "state": "OPEN", "reviewDecision": "" }), false);
    sb.settings(&line(json!([w("git-review")])));
    set_mtime(&path, ago(20));
    assert_eq!(sb.run_cwd().ok(), ["PR #1 OPEN old"]);
    assert!(!lock_of(&path).exists());
    // 过期后不再显示旧数据
    set_mtime(&path, ago(40));
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
    wait_until("后台刷新 PR 缓存", REFRESH_WAIT, || !lock_of(&path).exists());
    assert_eq!(sb.run_cwd().ok(), ["PR #2 MERGED new"]);
}

/// 缓存缺少 checks 时照常显示 PR，同时在后台补查 checks
#[test]
fn review_cache_without_checks_is_upgraded() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/w.git"));
    let pr = json!({ "number": 6, "url": "u", "title": "t", "state": "OPEN", "statusCheckRollup": [{ "state": "SUCCESS" }] });
    fake_clis(&sb, &gh_reply(&pr.to_string()), "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // 旧版格式（直接存放 data、没有 checks）视为未查询 checks
    fs::write(&path, r#"{"number":6,"url":"u","title":"t","state":"OPEN"}"#).unwrap();
    sb.settings(&line(json!([w("git-review")])));
    assert_eq!(sb.run_cwd().ok(), ["PR #6 OPEN t"]);
    assert!(!lock_of(&path).exists());
    sb.settings(&line(json!([w("git-review"), w("git-ci-status")])));
    assert_eq!(sb.run_cwd().ok(), ["PR #6 OPEN t-"]);
    wait_until("后台补查 checks", REFRESH_WAIT, || !lock_of(&path).exists());
    assert_eq!(sb.run_cwd().ok(), ["PR #6 OPEN t✓1"]);
    assert_eq!(calls(&sb, "gh"), [format!("{GH_CHECKS} -- main")]);
}

/// 无法识别的输出按查询失败处理，不当作“没有 PR”
#[test]
fn review_malformed_cli_output_is_a_failure() {
    for gh in ["echo 'not json'", r#"echo '{"url":"u"}'"#, r#"echo '{"number":"5","url":"u"}'"#] {
        let sb = Sandbox::new();
        review_repo(&sb, Some("https://github.com/acme/w.git"));
        fake_clis(&sb, gh, "exit 1", "exit 1");
        let path = review_cache(&sb, &sb.work, "branch:main");
        sb.settings(&line(json!([w("git-review")])));
        assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
        wait_refresh(&path);
        let out = sb.run_cwd();
        assert_eq!((out.code(), out.visible()), (0, vec!["(PR 不可用)".to_string()]), "{gh}");
        assert!(out.stderr.contains("PR 查询失败"), "{:?}", out.stderr);
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["version"], json!(2), "{gh}");
    }
}

#[test]
fn ci_status_rollup_from_gh() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("git@github.com:acme/widgets.git"));
    // 规格 5.5 的实测样例：成功 2、等待 2、失败 2，NEUTRAL/SKIPPED 与非对象条目不计
    let pr = json!({
        "number": 5, "url": "https://github.com/acme/widgets/pull/5", "title": "t", "state": "OPEN", "reviewDecision": "APPROVED",
        "statusCheckRollup": [
            { "status": "COMPLETED", "conclusion": "SUCCESS" }, { "status": "IN_PROGRESS" },
            { "status": "COMPLETED", "conclusion": "NEUTRAL" }, { "status": "COMPLETED", "conclusion": "FAILURE" },
            { "state": "SUCCESS" }, { "state": "PENDING" }, { "state": "ERROR" },
            { "status": "completed", "conclusion": "skipped" }, null, 5
        ]
    });
    fake_clis(&sb, &gh_reply(&pr.to_string()), "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    let items = [w("git-review"), w("git-ci-status"), widget("git-ci-status", json!({ "rawValue": true }))];
    let stdin = cwd_stdin(&sb.work);
    assert_eq!(render_items(&sb, &stdin, &items, &json!({}), false), ["(PR 查询中)", "-", "-"]);
    wait_refresh(&path);
    let shown: Vec<String> = render_items(&sb, &stdin, &items, &json!({}), false).iter().map(|s| strip_ansi(s)).collect();
    assert_eq!(shown, ["PR #5 APPROVED t", "✗2 ●2 ✓2", "failing"]);
    assert_eq!(calls(&sb, "gh"), [format!("{GH_CHECKS} -- main")]);
    let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored["checksQueried"], json!(true));
    assert_eq!(stored["data"]["checks"], json!({ "state": "failing", "failing": 2, "pending": 2, "success": 2 }));
}

#[test]
fn review_provider_detection() {
    struct Case {
        origin: Option<&'static str>,
        gh: &'static str,
        glab: &'static str,
        ssh: &'static str,
        want: &'static str,
        gh_calls: &'static [&'static str],
        glab_calls: &'static [&'static str],
        ssh_calls: &'static [&'static str],
    }
    const GH_PR: &str =
        r#"case "$1" in pr) echo '{"number":4,"url":"https://example.com/pull/4","title":"T","state":"OPEN"}';; *) exit 1;; esac"#;
    const GH_AUTHED: &str =
        r#"case "$1" in auth) exit 0;; pr) echo '{"number":4,"url":"https://example.com/pull/4","title":"T","state":"OPEN"}';; esac"#;
    const GLAB_MR: &str = r#"case "$1" in mr) echo '{"iid":3,"web_url":"https://example.com/g/p/-/merge_requests/3","title":"M","state":"opened"}';; *) exit 1;; esac"#;
    const GLAB_AUTHED: &str = r#"case "$1" in auth) exit 0;; mr) echo '{"iid":3,"web_url":"https://example.com/g/p/-/merge_requests/3","title":"M","state":"merged"}';; esac"#;
    let table = [
        // 主机名含 gitlab：只用 glab
        Case {
            origin: Some("https://gitlab.com/g/p.git"),
            gh: GH_PR,
            glab: GLAB_MR,
            ssh: "exit 1",
            want: "MR #3 OPEN M",
            gh_calls: &[],
            glab_calls: &["mr view --output json -- main"],
            ssh_calls: &[],
        },
        // 自建主机：按 glab、gh 的顺序检查登录状态
        Case {
            origin: Some("https://git.example.com/g/p.git"),
            gh: GH_AUTHED,
            glab: "exit 1",
            ssh: "exit 1",
            want: "PR #4 OPEN T",
            gh_calls: &["auth status --hostname git.example.com", "pr view --json url,number,title,state,reviewDecision -- main"],
            glab_calls: &["auth status --hostname git.example.com"],
            ssh_calls: &[],
        },
        Case {
            origin: Some("https://git.example.com/g/p.git"),
            gh: GH_AUTHED,
            glab: GLAB_AUTHED,
            ssh: "exit 1",
            want: "MR #3 MERGED M",
            gh_calls: &["auth status --hostname git.example.com"],
            glab_calls: &["auth status --hostname git.example.com", "mr view --output json -- main"],
            ssh_calls: &[],
        },
        // SSH 别名：ssh -G 解析出真实主机名
        Case {
            origin: Some("git@work:acme/app.git"),
            gh: GH_PR,
            glab: GLAB_MR,
            ssh: r#"[ "$1" = -G ] && printf 'user git\nhostname GitHub.com\nport 22\n'"#,
            want: "PR #4 OPEN T",
            gh_calls: &["pr view --json url,number,title,state,reviewDecision -- main"],
            glab_calls: &[],
            ssh_calls: &["-G -- work"],
        },
        // 主机名已含 github 时不解析别名
        Case {
            origin: Some("git@github.com:acme/app.git"),
            gh: GH_PR,
            glab: GLAB_MR,
            ssh: "exit 1",
            want: "PR #4 OPEN T",
            gh_calls: &["pr view --json url,number,title,state,reviewDecision -- main"],
            glab_calls: &[],
            ssh_calls: &[],
        },
        // 没有 origin：依次尝试 gh、glab
        Case {
            origin: None,
            gh: "echo 'HTTP 500' >&2; exit 1",
            glab: GLAB_MR,
            ssh: "exit 1",
            want: "MR #3 OPEN M",
            gh_calls: &["pr view --json url,number,title,state,reviewDecision -- main"],
            glab_calls: &["mr view --output json -- main"],
            ssh_calls: &[],
        },
    ];
    for case in table {
        let sb = Sandbox::new();
        review_repo(&sb, case.origin);
        fake_clis(&sb, case.gh, case.glab, case.ssh);
        let path = review_cache(&sb, &sb.work, "branch:main");
        let stdin = cwd_stdin(&sb.work);
        let items = [w("git-review")];
        let first = render_items(&sb, &stdin, &items, &json!({}), false);
        assert!(first[0].ends_with(" 查询中)"), "{first:?}");
        wait_refresh(&path);
        let shown = strip_ansi(&render_items(&sb, &stdin, &items, &json!({}), false)[0]);
        let got = (shown.as_str(), calls(&sb, "gh"), calls(&sb, "glab"), calls(&sb, "ssh"));
        let want = (
            case.want,
            case.gh_calls.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            case.glab_calls.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            case.ssh_calls.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        );
        assert_eq!(got, want, "origin {:?}", case.origin);
    }
}

#[test]
fn review_unavailable_when_no_provider_is_authenticated() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("git@work:acme/app.git"));
    // 别名无法解析时按原主机名检查登录状态
    fake_clis(&sb, "exit 1", "exit 1", "exit 255");
    let path = review_cache(&sb, &sb.work, "branch:main");
    sb.settings(&line(json!([w("git-review"), wm("git-review", json!({ "hideNoGit": "true" })), w("git-ci-status")])));
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)-"]);
    wait_refresh(&path);
    let out = sb.run_cwd();
    // 查询失败不受 hideNoGit 影响
    assert_eq!((out.code(), out.visible()), (0, vec!["(PR 不可用)(PR 不可用)-".to_string()]));
    assert!(out.stderr.contains("PR 查询失败"), "{:?}", out.stderr);
    assert_eq!(calls(&sb, "ssh"), ["-G -- work"]);
    assert_eq!(
        (calls(&sb, "glab"), calls(&sb, "gh")),
        (vec!["auth status --hostname work".to_string()], vec!["auth status --hostname work".to_string()])
    );
}

#[test]
fn hidden_review_still_refreshes_without_listing_remotes() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://gitlab.com/acme/w.git"));
    fake_clis(&sb, "exit 1", "echo 'no merge requests found' >&2; exit 1", "exit 1");
    sb.script(
        "git",
        r#"if [ "$*" = "remote -v" ]; then echo "$*" >> "$HOME/git.log"; fi
exec /usr/bin/git "$@""#,
    );
    let path = review_cache(&sb, &sb.work, "branch:main");
    let hidden = [wm("git-review", json!({ "hideNoGit": "true" }))];
    let render = |items: &[Value]| render_items(&sb, &cwd_stdin(&sb.work), items, &json!({}), false);
    assert_eq!(render(&hidden), [""]);
    wait_refresh(&path);
    assert_eq!(render(&hidden), [""]);
    assert_eq!(calls(&sb, "glab").len(), 1);
    assert!(calls(&sb, "git").is_empty());
    assert_eq!(render(&[w("git-review")]), ["(无 MR)"]);
    assert_eq!(calls(&sb, "git"), ["remote -v"]);
}

#[test]
fn review_no_pull_request() {
    let table = [
        ("https://github.com/acme/w.git", "echo 'no pull requests found for branch \"main\"' >&2; exit 1", "exit 1", "(无 PR)"),
        ("https://github.com/acme/w.git", "exit 0", "exit 1", "(无 PR)"),
        ("https://github.com/acme/w.git", "echo null", "exit 1", "(无 PR)"),
        ("https://gitlab.com/acme/w.git", "exit 1", "echo 'no merge requests found' >&2; exit 1", "(无 MR)"),
    ];
    for (origin, gh, glab, want) in table {
        let sb = Sandbox::new();
        review_repo(&sb, Some(origin));
        fake_clis(&sb, gh, glab, "exit 1");
        let path = review_cache(&sb, &sb.work, "branch:main");
        let items = [w("git-review"), wm("git-review", json!({ "hideNoGit": "true" })), w("git-ci-status")];
        let stdin = cwd_stdin(&sb.work);
        render_items(&sb, &stdin, &items, &json!({}), false);
        wait_refresh(&path);
        assert_eq!(render_items(&sb, &stdin, &items, &json!({}), false), [want, "", "-"], "{origin}");
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored, json!({ "version": 1, "data": null, "checksQueried": true }));
        assert!(!lock_of(&path).exists());
    }
}

#[test]
fn review_render_from_cache() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/widgets.git"));
    fake_clis(&sb, "exit 1", "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    let gh_url = "https://github.com/acme/widgets/pull/42";
    let data = |state: &str, decision: &str, title: &str| json!({ "number": 42, "url": gh_url, "title": title, "state": state, "reviewDecision": decision, "provider": "gh" });
    let with = |mut d: Value, key: &str, v: Value| {
        if v.is_null() {
            d.as_object_mut().unwrap().remove(key);
        } else {
            d[key] = v;
        }
        d
    };
    let checks = |state: &str, f: u32, p: u32, s: u32| json!({ "state": state, "failing": f, "pending": p, "success": s });
    let ascii30 = "a".repeat(30);
    let ascii31 = format!("{}b", "a".repeat(30));
    let ascii29 = format!("{}…", "a".repeat(29));
    let cjk = "修复登录页面在移动端浏览器上的布局错乱问题以及若干样式细节问题";
    let cjk_cut = format!("{}…", cjk.chars().take(29).collect::<String>());
    let emoji_split = format!("{}🎉abc", "1".repeat(28));
    let emoji_cut = format!("{}\u{fffd}…", "1".repeat(28));
    let emoji_after = format!("{}🎉", "1".repeat(29));
    let emoji_after_cut = format!("{}…", "1".repeat(29));
    let emoji30 = "🎉".repeat(15);
    // (缓存数据, git-review, git-review rawValue, git-ci-status, git-ci-status rawValue)
    let table: Vec<(Value, String, String, &str, &str)> = vec![
        (data("OPEN", "", "T"), "PR #42 OPEN T".into(), "#42 OPEN T".into(), "-", "-"),
        (data("OPEN", "APPROVED", "T"), "PR #42 APPROVED T".into(), "#42 APPROVED T".into(), "-", "-"),
        (data("OPEN", "CHANGES_REQUESTED", "T"), "PR #42 CHANGES_REQ T".into(), "#42 CHANGES_REQ T".into(), "-", "-"),
        (data("MERGED", "APPROVED", "T"), "PR #42 MERGED T".into(), "#42 MERGED T".into(), "-", "-"),
        (data("CLOSED", "CHANGES_REQUESTED", "T"), "PR #42 CLOSED T".into(), "#42 CLOSED T".into(), "-", "-"),
        (data("DRAFT", "REVIEW_REQUIRED", "T"), "PR #42 DRAFT T".into(), "#42 DRAFT T".into(), "-", "-"),
        (data("", "", "T"), "PR #42 T".into(), "#42 T".into(), "-", "-"),
        (data("OPEN", "", ""), "PR #42 OPEN".into(), "#42 OPEN".into(), "-", "-"),
        (with(data("OPEN", "", "T"), "provider", json!("glab")), "MR #42 OPEN T".into(), "#42 OPEN T".into(), "-", "-"),
        // 没有 provider 的旧缓存按 URL 判断名词
        (
            with(with(data("OPEN", "", "T"), "provider", Value::Null), "url", json!("https://code.example.com/g/p/-/merge_requests/42")),
            "MR #42 OPEN T".into(),
            "#42 OPEN T".into(),
            "-",
            "-",
        ),
        (
            with(with(data("OPEN", "", "T"), "provider", Value::Null), "url", json!("https://gitlab.example.com/g/p/pull/42")),
            "MR #42 OPEN T".into(),
            "#42 OPEN T".into(),
            "-",
            "-",
        ),
        (with(data("OPEN", "", "T"), "provider", Value::Null), "PR #42 OPEN T".into(), "#42 OPEN T".into(), "-", "-"),
        (
            with(data("OPEN", "", "T"), "checks", checks("failing", 1, 2, 3)),
            "PR #42 OPEN T".into(),
            "#42 OPEN T".into(),
            "✗1 ●2 ✓3",
            "failing",
        ),
        (with(data("OPEN", "", "T"), "checks", checks("passing", 0, 0, 3)), "PR #42 OPEN T".into(), "#42 OPEN T".into(), "✓3", "passing"),
        (
            with(data("OPEN", "", "T"), "checks", checks("pending", 0, 4, 1)),
            "PR #42 OPEN T".into(),
            "#42 OPEN T".into(),
            "●4 ✓1",
            "pending",
        ),
        (with(data("OPEN", "", "T"), "checks", checks("pending", 0, 0, 0)), "PR #42 OPEN T".into(), "#42 OPEN T".into(), "●0", "pending"),
        (with(data("OPEN", "", "T"), "checks", checks("passing", 0, 0, 0)), "PR #42 OPEN T".into(), "#42 OPEN T".into(), "✓0", "passing"),
        // 标题按 UTF-16 码元截断为 29 个加省略号
        (data("OPEN", "", &ascii30), format!("PR #42 OPEN {ascii30}"), format!("#42 OPEN {ascii30}"), "-", "-"),
        (data("OPEN", "", &ascii31), format!("PR #42 OPEN {ascii29}"), format!("#42 OPEN {ascii29}"), "-", "-"),
        (data("OPEN", "", cjk), format!("PR #42 OPEN {cjk_cut}"), format!("#42 OPEN {cjk_cut}"), "-", "-"),
        (data("OPEN", "", &emoji_split), format!("PR #42 OPEN {emoji_cut}"), format!("#42 OPEN {emoji_cut}"), "-", "-"),
        (data("OPEN", "", &emoji_after), format!("PR #42 OPEN {emoji_after_cut}"), format!("#42 OPEN {emoji_after_cut}"), "-", "-"),
        (data("OPEN", "", &emoji30), format!("PR #42 OPEN {emoji30}"), format!("#42 OPEN {emoji30}"), "-", "-"),
    ];
    let items = [
        w("git-review"),
        widget("git-review", json!({ "rawValue": true })),
        w("git-ci-status"),
        widget("git-ci-status", json!({ "rawValue": true })),
        wm("git-ci-status", json!({ "hideNoGit": "true" })),
    ];
    let stdin = cwd_stdin(&sb.work);
    for (data, review, review_raw, ci, ci_raw) in table {
        write_review(&path, data.clone(), true);
        let got: Vec<String> = render_items(&sb, &stdin, &items, &json!({}), false).iter().map(|s| strip_ansi(s)).collect();
        assert_eq!(got, [review.as_str(), review_raw.as_str(), ci, ci_raw, ci], "{data}");
        // 新鲜且已查询过 checks 的缓存不触发刷新
        assert!(!lock_of(&path).exists(), "{data}");
    }
    assert_eq!(calls(&sb, "gh"), Vec::<String>::new());
}

/// 迁移自 regression_test.py 的 test_review_refresh_and_backoff：过期缓存显示查询中，
/// 无 PR、查询失败（退避期间不再查询）、成功三个阶段各只调用一次 gh
#[test]
fn review_refresh_and_backoff() {
    let sb = Sandbox::new();
    sb.sh("git init -q -b main && git commit -q --allow-empty -m init && git tag main && git remote add origin https://github.com/org/repo.git");
    let path = review_cache(&sb, &sb.work, "branch:main");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // 旧版格式：直接存放 data
    fs::write(&path, r#"{"number":7,"url":"u","state":"OPEN"}"#).unwrap();
    let responses = [
        ("echo 'no pull requests found for branch main' >&2; exit 1", "(无 PR)"),
        ("echo 'HTTP 502 token=secret9' >&2; exit 1", "(PR 不可用)"),
        (r#"echo '{"number":8,"url":"v","state":"OPEN"}'"#, "PR #8 OPEN"),
    ];
    let old = UNIX_EPOCH + Duration::from_secs(1);
    for (count, (response, want)) in responses.into_iter().enumerate() {
        fake_clis(&sb, response, "exit 1", "exit 1");
        set_mtime(&path, old);
        sb.settings(&line(json!([w("git-status"), w("git-review"), w("git-ci-status")])));
        let out = sb.run_cwd();
        assert_eq!(out.ok(), ["(PR 查询中)-"]);
        wait_until("后台刷新 PR 缓存", REFRESH_WAIT, || {
            fs::metadata(&path).unwrap().modified().unwrap() != old && !lock_of(&path).exists()
        });
        sb.settings(&line(json!([w("git-review")])));
        for _ in 0..3 {
            let out = sb.run_cwd();
            assert_eq!((out.code(), out.visible()), (0, vec![want.to_string()]), "stderr: {}", out.stderr);
            assert_eq!(out.stderr.is_empty(), want != "(PR 不可用)", "{:?}", out.stderr);
        }
        let log = calls(&sb, "gh");
        assert_eq!(log.len(), count + 1, "{log:?}");
        assert_eq!(log.last().unwrap(), &format!("{GH_CHECKS} -- main"));
        // 失败记录不保存 CLI 输出
        assert!(!fs::read_to_string(&path).unwrap().contains("secret"));
    }
    // 后台刷新的 stderr 是私有日志：只有 502 那次算失败（无 PR 不算），且不含 CLI 输出
    let log = sb.home.join(".cache/statusline/git-review.log");
    assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
    let text = fs::read_to_string(&log).unwrap();
    assert_eq!(text.matches("刷新 PR 失败").count(), 1, "{text}");
    assert!(text.contains("gh: exit status: 1") && !text.contains("secret"), "{text}");
}

/// 迁移自 regression_test.py 的 test_review_metadata_survives_denied_checks
#[test]
fn review_metadata_survives_denied_checks() {
    for denial in ["statusCheckRollup permission denied", "GraphQL: Resource not accessible by integration"] {
        let sb = Sandbox::new();
        sb.sh("git init -q -b main && git remote add origin https://github.com/org/repo.git");
        let gh = format!(
            r#"case "$4" in
            *statusCheckRollup*) echo '{denial}' >&2; exit 1;;
            *) echo '{{"number":12,"url":"u","state":"OPEN"}}';;
            esac"#
        );
        fake_clis(&sb, &gh, "exit 1", "exit 1");
        let out = sb.run_raw(&[REFRESH_FLAG, path_str(&sb.work), "checks", "branch:main"], b"");
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
        assert_eq!(calls(&sb, "gh"), [format!("{GH_CHECKS} -- main"), format!("{GH_META} -- main")]);
        sb.settings(&line(json!([w("git-review"), w("git-ci-status")])));
        assert_eq!(sb.run_cwd().ok(), ["PR #12 OPEN-"]);
        // 已按 checks 查询过：不再刷新
        assert!(!lock_of(&review_cache(&sb, &sb.work, "branch:main")).exists());
    }
}

#[test]
fn review_cache_bound_to_branch_and_head() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/w.git"));
    let gh = r#"[ "$5" = -- ] && b=$6 || b=detached
echo "{\"number\":9,\"url\":\"u\",\"title\":\"$b\",\"state\":\"OPEN\"}""#;
    fake_clis(&sb, gh, "exit 1", "exit 1");
    let main = review_cache(&sb, &sb.work, "branch:main");
    write_review(&main, json!({ "number": 7, "url": "u", "title": "main", "state": "OPEN", "reviewDecision": "", "provider": "gh" }), true);
    sb.settings(&line(json!([w("git-review")])));
    assert_eq!(sb.run_cwd().ok(), ["PR #7 OPEN main"]);

    sb.sh("git checkout -q -b feature");
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
    wait_refresh(&review_cache(&sb, &sb.work, "branch:feature"));
    assert_eq!(sb.run_cwd().ok(), ["PR #9 OPEN feature"]);
    // 切回原分支仍用该分支自己的缓存
    sb.sh("git checkout -q main");
    assert_eq!(sb.run_cwd().ok(), ["PR #7 OPEN main"]);

    // detached HEAD 按 SHA 缓存，查询时不指定分支
    sb.sh("git checkout -q --detach");
    let sha = short_sha(&sb, &sb.work);
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
    wait_refresh(&review_cache(&sb, &sb.work, &format!("head:{sha}")));
    assert_eq!(sb.run_cwd().ok(), ["PR #9 OPEN detached"]);
    assert_eq!(calls(&sb, "gh"), [format!("{GH_META} -- feature"), GH_META.to_string()]);
}

#[test]
fn review_refresh_lock() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/w.git"));
    fake_clis(&sb, &gh_reply(r#"{"number":3,"url":"u","state":"OPEN"}"#), "exit 1", "exit 1");
    let path = review_cache(&sb, &sb.work, "branch:main");
    let lock = lock_of(&path);
    sb.write(&lock, "");
    sb.settings(&line(json!([w("git-review")])));
    // 他人持有的新锁：不启动刷新
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
    assert!(lock.exists() && !path.exists());
    assert_eq!(calls(&sb, "gh"), Vec::<String>::new());
    // 超过 30 秒的锁视为遗留
    set_mtime(&lock, ago(60));
    assert_eq!(sb.run_cwd().ok(), ["(PR 查询中)"]);
    wait_refresh(&path);
    assert_eq!(sb.run_cwd().ok(), ["PR #3 OPEN"]);
    assert_eq!(calls(&sb, "gh"), [format!("{GH_META} -- main")]);
}

#[test]
fn review_refresh_flag_with_invalid_arguments_does_nothing() {
    let sb = Sandbox::new();
    review_repo(&sb, Some("https://github.com/acme/w.git"));
    fake_clis(&sb, "exit 1", "exit 1", "exit 1");
    let work = path_str(&sb.work);
    let cases: [&[&str]; 5] = [
        &[REFRESH_FLAG],
        &[REFRESH_FLAG, work, "checks"],
        &[REFRESH_FLAG, work, "bogus", "branch:main"],
        &[REFRESH_FLAG, work, "checks", "/tmp/x.lock"],
        &[REFRESH_FLAG, "", "checks", "branch:main"],
    ];
    for args in cases {
        let out = sb.run_raw(args, b"");
        assert_eq!((out.code(), out.stdout.as_str()), (0, ""), "{args:?}");
        assert!(out.stderr.starts_with("statusline: PR 刷新参数无效: "), "{args:?}: {}", out.stderr);
    }
    assert!(!sb.home.join(".cache").exists());
    assert_eq!(calls(&sb, "gh"), Vec::<String>::new());
}
