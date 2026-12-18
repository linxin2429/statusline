// 仓库数据：在指定目录执行 git，解析出各 widget 需要的结果，按 TTL 缓存。渲染与 git-review 后台刷新共用。
//
// 持久缓存放在 `<cache_dir>/git/<sha256(cwd) 前 16 位>.json`，只保存解析后的小结果；没有 cache_dir 时不读写磁盘。
// 仓库、HEAD 或 index 变化即全部失效；TTL 为 0 时不按时间过期。Codex 跨渲染复用结果，仅在值变化后落盘。
// 有文件状态类 widget 时（status_planned），分支、领先落后和冲突数都从同一次 `git status --porcelain=v2 --branch -z` 取得。

use super::remote::{RemoteInfo, parse_remote_url};
use crate::claude::cache;
use crate::claude::context::RenderError;
use crate::claude::fmt::{is_js_line_terminator, is_js_space};
use crate::claude::paths;
use crate::claude::widgets::common::{Sep, count_before_word};
use crate::progress::FileStamp;
use crate::sys;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;
use std::{fs, io};

/// 单个 git 命令的期限（原版不设超时），超时按失败处理
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const CACHE_VERSION: u8 = 3;
type Query<T> = Result<T, RenderError>;

/// `git status --porcelain=v2 --branch -z` 的汇总
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusSummary {
    /// 当前分支；detached HEAD 时为 None
    pub branch: Option<String>,
    /// 相对 upstream 的 (领先, 落后)；没有 upstream 时为 None
    pub ahead_behind: Option<(i64, i64)>,
    pub staged: u64,
    pub unstaged: u64,
    pub untracked: u64,
    /// 未合并（冲突）的路径数
    pub conflicts: u64,
}

/// `git rev-parse --is-inside-work-tree --show-toplevel --git-dir`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub inside: bool,
    pub toplevel: Option<String>,
    pub git_dir: Option<String>,
}

/// 仅在内存中使用解析结果，原始 URL 可能含凭据
#[derive(Clone, Debug, PartialEq)]
struct Remote {
    name: String,
    info: Option<RemoteInfo>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Timed<T> {
    at: i64,
    v: T,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Entries {
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<Timed<Probe>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Timed<Option<StatusSummary>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<Timed<Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha: Option<Timed<Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Timed<(u64, u64)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ahead_behind: Option<Timed<Option<(i64, i64)>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflicts: Option<Timed<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tracking: Option<Timed<Option<String>>>,
}

struct GitDir {
    path: PathBuf,
    /// 普通仓库在发现 .git 目录时已取得，避免每次渲染重复 stat。
    identity: Option<(u64, u64)>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct RepoStamp {
    git_dir: (u64, u64),
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<FileStamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<FileStamp>,
}

impl RepoStamp {
    fn read(dir: &GitDir) -> io::Result<Self> {
        let git_dir = match dir.identity {
            Some(id) => id,
            None => {
                let meta = fs::metadata(&dir.path)?;
                (meta.dev(), meta.ino())
            }
        };
        Ok(Self { git_dir, head: FileStamp::read(&dir.path.join("HEAD"))?, index: FileStamp::read(&dir.path.join("index"))? })
    }
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    version: u8,
    cwd: String,
    #[serde(default)]
    repo: Option<RepoStamp>,
    entries: Entries,
}

struct Persist {
    path: PathBuf,
    key: String,
    git_dir: PathBuf,
    repo: RepoStamp,
    disk: Option<FileStamp>,
}

/// Git 缓存按工作目录隔离。进入一次渲染时取出 entries，结束时交还。
#[derive(Default)]
pub(super) struct Memory {
    entries: RefCell<Option<(Persist, Entries)>>,
    location: RefCell<Option<Location>>,
    remotes: RefCell<Option<RemoteCache>>,
}

struct Location {
    cwd: PathBuf,
    marker: FileStamp,
    git_dir: PathBuf,
}

struct RemoteCache {
    repo: RepoStamp,
    config: RemoteConfig,
    remotes: Timed<Vec<Remote>>,
}

/// 关联工作树的 config 位于 commondir 指向的目录，config.worktree 属于各自的 gitdir。
#[derive(PartialEq)]
struct RemoteConfig {
    link: Option<FileStamp>,
    path: PathBuf,
    shared: Option<FileStamp>,
    local: Option<FileStamp>,
}

impl RemoteConfig {
    fn read(dir: &Path, previous: Option<&Self>) -> io::Result<Self> {
        let pointer = dir.join("commondir");
        let link = FileStamp::read(&pointer)?;
        let path = match link {
            None => dir.join("config"),
            Some(_) => match previous.filter(|c| c.link == link) {
                Some(c) => c.path.clone(),
                None => dir.join(fs::read_to_string(pointer)?.trim_end_matches(['\r', '\n'])).join("config"),
            },
        };
        Ok(Self { link, shared: FileStamp::read(&path)?, path, local: FileStamp::read(&dir.join("config.worktree"))? })
    }
}

/// `.git` 文件中的 `gitdir: <path>`（整个内容 trim 后必须是单行），相对路径按 `.git` 所在目录解析
fn read_git_file(path: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(path).ok()?;
    let content = content.trim_matches(is_js_space);
    if !content.get(..7)?.eq_ignore_ascii_case("gitdir:") {
        return None;
    }
    // `/^gitdir:\s*(.+)$/i`：冒号后的空白可以换行，路径本身必须在同一行
    let target = content[7..].trim_start_matches(is_js_space);
    if target.is_empty() || target.contains(is_js_line_terminator) {
        return None;
    }
    paths::absolute(&path.parent()?.join(target)).ok()
}

fn looks_like_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// 从目录向上查找 gitdir：第一个存在的 `.git`（目录直接用，文件读 `gitdir:` 指针且不再向上），或本身就是 gitdir 的目录（bare 仓库）
fn discover_git_dir(start: &Path, memory: Option<&Memory>) -> Option<GitDir> {
    let mut current = start.to_path_buf();
    let mut physical = false;
    loop {
        let dot_git = current.join(".git");
        let meta = fs::metadata(&dot_git).ok();
        if let Some(m) = meta.as_ref().filter(|m| m.is_dir()) {
            return Some(GitDir { path: dot_git, identity: Some((m.dev(), m.ino())) });
        }
        // 在普通仓库根目录直接使用 .git。解析相对指针或向上查找前才需要逐级解析符号链接。
        if !physical {
            current = fs::canonicalize(start).ok()?;
            physical = true;
        }
        if let Some(m) = meta.filter(|m| m.is_file()) {
            let marker = FileStamp::of(&m);
            if let Some(memory) = memory
                && let Some(loc) = &*memory.location.borrow()
                && loc.cwd == current
                && loc.marker == marker
            {
                return Some(GitDir { path: loc.git_dir.clone(), identity: None });
            }
            let git_dir = read_git_file(&current.join(".git"))?;
            if let Some(memory) = memory {
                memory.location.replace(Some(Location { cwd: current, marker, git_dir: git_dir.clone() }));
            }
            return Some(GitDir { path: git_dir, identity: None });
        }
        if looks_like_git_dir(&current) {
            return Some(GitDir { path: current, identity: None });
        }
        if !current.pop() {
            return None;
        }
    }
}

/// [`Repo::open`] 的选项
pub struct RepoOptions<'a> {
    /// 缓存结果的有效期；0 表示只按仓库和 HEAD/index 的变化失效
    pub ttl_ms: f64,
    /// 用一次 `git status` 取分支、领先落后与冲突数
    pub status_planned: bool,
    pub now_ms: i64,
    /// 持久缓存的根目录；None 时不读写持久缓存
    pub cache_dir: Option<&'a Path>,
    pub(super) memory: Option<Rc<Memory>>,
}

/// 一次渲染（或一次后台刷新）内的仓库访问：每个查询最多执行一次 git，结果写回持久缓存（结束前统一写一次）
pub struct Repo {
    /// git 子进程的工作目录（原字符串）；None 时用本进程的当前目录
    cwd: Option<String>,
    /// 找不到 gitdir 且没有 GIT_DIR 时不执行 git，所有查询按失败处理
    runnable: bool,
    status_planned: bool,
    ttl_ms: f64,
    now_ms: i64,
    persist: Option<Persist>,
    memory: Option<Rc<Memory>>,
    entries: RefCell<Entries>,
    remotes: OnceCell<Query<Vec<Remote>>>,
    dirty: Cell<bool>,
}

impl Repo {
    pub fn open(cwd: Option<String>, opts: RepoOptions) -> Repo {
        let dir = match &cwd {
            Some(c) => Some(PathBuf::from(c)),
            None => std::env::current_dir().ok(),
        };
        // cwd 不存在或不是目录时 git 无法启动，与原版一样按失败处理
        let dir = dir.filter(|d| d.is_dir());
        let git_dir = dir.as_deref().and_then(|d| discover_git_dir(d, opts.memory.as_deref()));
        let runnable = dir.is_some() && (git_dir.is_some() || std::env::var_os("GIT_DIR").is_some());
        let (persist, entries, dirty) = match (dir, git_dir, opts.cache_dir) {
            (Some(d), Some(g), Some(cache_dir)) => {
                let key = cwd.as_deref().map(Cow::Borrowed).unwrap_or_else(|| d.to_string_lossy());
                load_entries(&key, g, cache_dir, opts.memory.as_deref())
            }
            _ => Default::default(),
        };
        Repo {
            cwd,
            runnable,
            status_planned: opts.status_planned,
            ttl_ms: opts.ttl_ms,
            now_ms: opts.now_ms,
            persist,
            memory: opts.memory,
            entries: RefCell::new(entries),
            remotes: OnceCell::new(),
            dirty: Cell::new(dirty),
        }
    }

    /// git 的工作目录：打开时给出的原字符串，否则本进程的当前目录（不可用时为空串）
    pub fn cwd(&self) -> Cow<'_, str> {
        match &self.cwd {
            Some(c) => Cow::Borrowed(c),
            None => Cow::Owned(std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()),
        }
    }

    /// git-review 缓存的引用：当前分支 `branch:<名字>`，detached HEAD 时为 `head:<短 sha>`
    pub fn review_ref(&self) -> Query<String> {
        Ok(match self.branch()? {
            Some(branch) => format!("branch:{branch}"),
            None => format!("head:{}", self.short_sha()?.ok_or_else(|| RenderError::new("无法确定 Git HEAD"))?),
        })
    }

    /// `git remote get-url -- <name>`（含凭据的原始 URL，不缓存）；没有该远程时为 None
    pub fn remote_url(&self, name: &str) -> Query<Option<String>> {
        self.git_text(&["remote", "get-url", "--", name]).map(nonempty)
    }

    fn cached<T: Clone + PartialEq>(
        &self,
        slot: fn(&mut Entries) -> &mut Option<Timed<T>>,
        compute: impl FnOnce() -> Query<T>,
    ) -> Query<T> {
        if let Some(t) = slot(&mut self.entries.borrow_mut())
            && (self.ttl_ms == 0.0 || (self.now_ms - t.at) as f64 <= self.ttl_ms)
        {
            return Ok(t.v.clone());
        }
        let v = compute()?;
        let mut entries = self.entries.borrow_mut();
        let entry = slot(&mut entries);
        // Claude 的下一次渲染是新进程，仍需写入新时刻。Codex 可以仅更新内存中的时刻。
        if self.memory.is_none() || entry.as_ref().is_none_or(|old| old.v != v) {
            self.dirty.set(true);
        }
        *entry = Some(Timed { at: self.now_ms, v: v.clone() });
        Ok(v)
    }

    /// 返回 false 仅表示已知的缺失状态。stderr 可能含凭据，只用于分类。
    fn run_git(&self, args: &[&str], sink: &mut dyn FnMut(&[u8])) -> Query<bool> {
        let mut cmd = Command::new("git");
        // GIT_OPTIONAL_LOCKS=0：git status 不刷新 index，避免 index mtime 变化让缓存失效
        cmd.args(args).env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C");
        if let Some(c) = &self.cwd {
            cmd.current_dir(c);
        }
        let opts = sys::Options { stderr: true, ..sys::Options::timeout(GIT_TIMEOUT) };
        let failure = |reason: String| RenderError::new(format!("git {} 失败: {reason}", args.join(" ")));
        let exit = sys::run(&mut cmd, &opts, sink).map_err(|e| failure(e.to_string()))?;
        if exit.status.success() {
            return Ok(true);
        }
        let err = String::from_utf8_lossy(&exit.stderr);
        let absent = match args {
            ["remote", "get-url", ..] => err.contains("No such remote"),
            ["status" | "remote", ..] | ["rev-parse", "--is-inside-work-tree", ..] => {
                err.contains("not a git repository") || err.contains("must be run in a work tree")
            }
            ["rev-parse", "--short", "HEAD"] => err.contains("Needed a single revision"),
            ["rev-list", ..] | ["rev-parse", .., "@{upstream}"] => {
                err.contains("no upstream configured")
                    || err.contains("HEAD does not point to a branch")
                    || err.contains("no such branch")
                    || err.contains("unknown revision or path")
                    || err.contains("not stored as a remote-tracking branch")
            }
            _ => false,
        };
        if absent { Ok(false) } else { Err(failure(exit.status.to_string())) }
    }

    /// 去掉结尾空白的 stdout；已知的缺失状态为空串
    fn git_text(&self, args: &[&str]) -> Query<String> {
        let mut bytes = Vec::new();
        if !self.run_git(args, &mut |chunk| bytes.extend_from_slice(chunk))? {
            return Ok(String::new());
        }
        let mut text = sys::lossy_text(bytes);
        text.truncate(text.trim_end_matches(is_js_space).len());
        Ok(text)
    }

    /// cwd 是否在 git 工作树内
    pub fn inside(&self) -> Query<bool> {
        if !self.runnable {
            return Ok(false);
        }
        Ok(if self.status_planned { self.status()?.is_some() } else { self.probe()?.inside })
    }

    pub fn probe(&self) -> Query<Probe> {
        self.cached(
            |e| &mut e.probe,
            || {
                let text = self.git_text(&["rev-parse", "--is-inside-work-tree", "--show-toplevel", "--git-dir"])?;
                Ok(parse_probe(Some(&text)))
            },
        )
    }

    pub fn status(&self) -> Query<Option<StatusSummary>> {
        self.cached(
            |e| &mut e.status,
            || {
                let mut parser = StatusParser::default();
                let ok = self.run_git(&["status", "--porcelain=v2", "--branch", "-z"], &mut |chunk| parser.feed(chunk))?;
                Ok(ok.then(|| parser.finish()))
            },
        )
    }

    pub fn branch(&self) -> Query<Option<String>> {
        if self.status_planned {
            return Ok(self.status()?.and_then(|s| s.branch));
        }
        self.cached(|e| &mut e.branch, || self.git_text(BRANCH_ARGS).map(nonempty))
    }

    pub fn short_sha(&self) -> Query<Option<String>> {
        self.cached(|e| &mut e.sha, || self.git_text(&["rev-parse", "--short", "HEAD"]).map(nonempty))
    }

    /// 未暂存与已暂存的 (新增行, 删除行) 之和
    pub fn changes(&self) -> Query<(u64, u64)> {
        self.cached(
            |e| &mut e.changes,
            || {
                // diff 摘要会随 locale 翻译，固定为 C 以便解析
                let unstaged = parse_shortstat(&self.git_text(&["diff", "--shortstat"])?);
                let staged = parse_shortstat(&self.git_text(&["diff", "--cached", "--shortstat"])?);
                Ok((unstaged.0 + staged.0, unstaged.1 + staged.1))
            },
        )
    }

    pub fn ahead_behind(&self) -> Query<Option<(i64, i64)>> {
        if self.status_planned {
            return Ok(self.status()?.and_then(|s| s.ahead_behind));
        }
        self.cached(
            |e| &mut e.ahead_behind,
            || Ok(parse_ahead_behind(&self.git_text(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])?)),
        )
    }

    pub fn conflicts(&self) -> Query<u64> {
        if self.status_planned {
            return Ok(self.summary()?.conflicts);
        }
        self.cached(
            |e| &mut e.conflicts,
            || {
                let mut bytes = Vec::new();
                self.run_git(&["ls-files", "--unmerged", "-z", "--", ":/"], &mut |chunk| bytes.extend_from_slice(chunk))?;
                Ok(count_unmerged(&bytes))
            },
        )
    }

    pub fn summary(&self) -> Query<StatusSummary> {
        self.status()?.ok_or_else(|| RenderError::new("无法获取 Git 工作树状态"))
    }

    fn remotes(&self) -> Query<&[Remote]> {
        if !self.runnable {
            return Ok(&[]);
        }
        self.remotes.get_or_init(|| self.load_remotes()).as_deref().map_err(Clone::clone)
    }

    fn load_remotes(&self) -> Query<Vec<Remote>> {
        let query = || self.git_text(&["remote", "-v"]).map(|s| parse_remotes(&s));
        let (Some(memory), Some(p)) = (&self.memory, &self.persist) else { return query() };
        // 远程还可能来自全局配置或 include，最多保留 5 秒，不沿用 TTL=0 的永久缓存。
        let ttl = if self.ttl_ms > 0.0 { self.ttl_ms.min(5000.0) } else { 5000.0 };
        let config = {
            let stored = memory.remotes.borrow();
            let previous = stored.as_ref().filter(|c| c.repo == p.repo);
            let Ok(config) = RemoteConfig::read(&p.git_dir, previous.map(|c| &c.config)) else { return query() };
            if let Some(c) = previous
                && c.config == config
                && (0.0..=ttl).contains(&((self.now_ms - c.remotes.at) as f64))
            {
                return Ok(c.remotes.v.clone());
            }
            config
        };
        let result = query()?;
        memory.remotes.replace(Some(RemoteCache { repo: p.repo, config, remotes: Timed { at: self.now_ms, v: result.clone() } }));
        Ok(result)
    }

    /// 当前分支 upstream 的简写（如 `origin/main`）
    fn tracking_ref(&self) -> Query<Option<String>> {
        self.cached(
            |e| &mut e.tracking,
            || self.git_text(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).map(nonempty),
        )
    }

    /// 指定远程的 URL 解析结果
    pub fn remote_info(&self, name: &str) -> Query<Option<&RemoteInfo>> {
        Ok(self.remotes()?.iter().find(|r| r.name == name).and_then(|r| r.info.as_ref()))
    }

    /// 上游仓库：名为 upstream 的远程（URL 可解析时），否则当前分支跟踪的远程
    pub fn upstream_info(&self) -> Query<Option<&RemoteInfo>> {
        if let Some(info) = self.remote_info("upstream")? {
            return Ok(Some(info));
        }
        let remotes = self.remotes()?;
        if remotes.is_empty() {
            return Ok(None);
        }
        let Some(upstream_ref) = self.tracking_ref()? else { return Ok(None) };
        Ok(remotes
            .iter()
            .filter(|r| upstream_ref == r.name || upstream_ref.starts_with(&format!("{}/", r.name)))
            .max_by_key(|r| r.name.len())
            .and_then(|r| r.info.as_ref()))
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let Some(mut p) = self.persist.take() else { return };
        let mut entries = self.entries.take();
        if self.dirty.get() {
            let file = CacheFile { version: CACHE_VERSION, cwd: p.key.clone(), repo: Some(p.repo), entries };
            match cache::store_if_current(&p.path, p.disk, &file) {
                Ok(Some(stamp)) => p.disk = Some(stamp),
                Ok(None) => return,
                Err(e) => {
                    eprintln!("statusline: 写入缓存 {} 失败: {e}", p.path.display());
                    return;
                }
            }
            entries = file.entries;
        }
        if let Some(memory) = &self.memory {
            memory.entries.replace(Some((p, entries)));
        }
    }
}

/// 内存条目也校验共享文件的身份。其他进程更新或删除缓存时，下次渲染即生效。
fn load_entries(key: &str, dir: GitDir, cache_dir: &Path, memory: Option<&Memory>) -> (Option<Persist>, Entries, bool) {
    let repo = match RepoStamp::read(&dir) {
        Ok(stamp) => stamp,
        Err(e) => {
            eprintln!("statusline: 无法校验 Git 仓库 {}: {e}", dir.path.display());
            return Default::default();
        }
    };
    let git_dir = dir.path;
    if let Some((p, entries)) = memory.and_then(|m| m.entries.take())
        && p.key == key
        && p.git_dir == git_dir
        && p.repo == repo
        && FileStamp::read(&p.path).is_ok_and(|s| s == p.disk)
    {
        return (Some(p), entries, false);
    }
    let path = cache_dir.join(format!("git/{}.json", cache::sha256_hex16(&[key.as_bytes()])));
    let (disk, file) = match cache::read_stamped::<CacheFile>(&path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("statusline: 读取缓存 {} 失败: {e}", path.display());
            return Default::default();
        }
    };
    let p = Persist { path, key: key.to_owned(), git_dir, repo, disk };
    match file {
        // 旧版可能含远程凭据或错误计数，即使本次只查询远程也重写。
        Some(f) if f.version != CACHE_VERSION => (Some(p), Entries::default(), true),
        Some(f) if f.cwd == key && f.repo == Some(repo) => (Some(p), f.entries, false),
        _ => (Some(p), Entries::default(), false),
    }
}

const BRANCH_ARGS: &[&str] = &["branch", "--show-current"];

fn nonempty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

fn parse_probe(text: Option<&str>) -> Probe {
    let Some(text) = text else {
        return Probe::default();
    };
    let mut lines = text.split('\n');
    if lines.next() != Some("true") {
        return Probe::default();
    }
    let mut next = || lines.next().filter(|l| !l.is_empty()).map(str::to_string);
    Probe { inside: true, toplevel: next(), git_dir: next() }
}

/// 流式解析 `status --porcelain=v2 --branch -z`，只保留计数
#[derive(Default)]
struct StatusParser {
    partial: Vec<u8>,
    /// 重命名/复制条目后面紧跟一段原路径
    skip_next: bool,
    out: StatusSummary,
}

impl StatusParser {
    fn feed(&mut self, chunk: &[u8]) {
        let mut rest = chunk;
        while let Some(i) = rest.iter().position(|&b| b == 0) {
            if self.partial.is_empty() {
                self.record(&rest[..i]);
            } else {
                let mut rec = std::mem::take(&mut self.partial);
                rec.extend_from_slice(&rest[..i]);
                self.record(&rec);
            }
            rest = &rest[i + 1..];
        }
        self.partial.extend_from_slice(rest);
    }

    fn finish(mut self) -> StatusSummary {
        let rec = std::mem::take(&mut self.partial);
        self.record(&rec);
        self.out
    }

    fn record(&mut self, rec: &[u8]) {
        if std::mem::take(&mut self.skip_next) || rec.is_empty() {
            return;
        }
        const CHANGED: &[u8] = b"MADRCTU";
        match rec[0] {
            b'#' => {
                if let Some(name) = rec.strip_prefix(b"# branch.head ") {
                    self.out.branch = (name != b"(detached)").then(|| String::from_utf8_lossy(name).into_owned());
                } else if let Some(ab) = rec.strip_prefix(b"# branch.ab ") {
                    self.out.ahead_behind = parse_ab_header(&String::from_utf8_lossy(ab));
                }
            }
            kind @ (b'1' | b'2' | b'u') if rec.len() >= 4 => {
                if CHANGED.contains(&rec[2]) {
                    self.out.staged += 1;
                }
                if CHANGED.contains(&rec[3]) {
                    self.out.unstaged += 1;
                }
                match kind {
                    b'2' => self.skip_next = true,
                    b'u' => self.out.conflicts += 1,
                    _ => {}
                }
            }
            b'?' => self.out.untracked += 1,
            _ => {}
        }
    }
}

/// `+<ahead> -<behind>`
fn parse_ab_header(s: &str) -> Option<(i64, i64)> {
    let (a, b) = s.split_once(' ')?;
    Some((a.strip_prefix('+')?.parse().ok()?, b.strip_prefix('-')?.parse().ok()?))
}

/// `rev-list --left-right --count` 的 `<ahead>\t<behind>`
fn parse_ahead_behind(s: &str) -> Option<(i64, i64)> {
    let parts: Vec<&str> = s.split(is_js_space).collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    Some((crate::claude::fmt::parse_int(parts[0])?, crate::claude::fmt::parse_int(parts[1])?))
}

/// `diff --shortstat` 的 (新增行, 删除行)：`/(\d+)\s+insertion/` 与 `/(\d+)\s+deletion/` 的数字，没有时为 0
fn parse_shortstat(stat: &str) -> (u64, u64) {
    let count = |word| count_before_word(stat, word, Sep::AnySpace).map_or(0, |d| d.parse().unwrap_or(u64::MAX));
    (count("insertion"), count("deletion"))
}

/// `ls-files --unmerged` 中不同路径的个数
fn count_unmerged(bytes: &[u8]) -> u64 {
    // 同一路径的各 stage 相邻，按原始字节比较（文件名可含空白或非 UTF-8 字节）。
    let mut last = None;
    bytes
        .split(|&b| b == 0)
        .filter_map(|r| Some(&r[r.iter().position(|&b| b == b'\t')? + 1..]))
        .filter(|&path| last.replace(path) != Some(path))
        .count() as u64
}

/// `remote -v`：每个远程一项（git 已按名字排序），URL 取 fetch 行
fn parse_remotes(text: &str) -> Vec<Remote> {
    let mut list: Vec<Remote> = Vec::new();
    for line in text.split('\n') {
        let (name, rest) = line.split_once('\t').unwrap_or((line, ""));
        if name.is_empty() {
            continue;
        }
        let info = rest
            .rsplit_once(" (fetch)")
            .filter(|(_, suffix)| suffix.is_empty() || (suffix.starts_with(" [") && suffix.ends_with(']')))
            .and_then(|(url, _)| parse_remote_url(url));
        match list.last_mut() {
            Some(r) if r.name == name => {
                if r.info.is_none() {
                    r.info = info;
                }
            }
            _ => list.push(Remote { name: name.to_string(), info }),
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_v2_parse_across_chunks() {
        let out = b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 M. N... 100644 100644 100644 a b a.txt\0\
1 .M N... 100644 100644 100644 a b b.txt\0\
1 MM N... 100644 100644 100644 a b c.txt\0\
2 R. N... 100644 100644 100644 a b R100 new.txt\0old.txt\0\
u UU N... 100644 100644 100644 100644 a b c x.txt\0\
? dir/\0? n.txt\0";
        for split in [1, 7, 50, out.len()] {
            let mut p = StatusParser::default();
            for chunk in out.chunks(split) {
                p.feed(chunk);
            }
            let s = p.finish();
            assert_eq!(
                s,
                StatusSummary {
                    branch: Some("main".into()),
                    ahead_behind: Some((2, 1)),
                    staged: 4,
                    unstaged: 3,
                    untracked: 2,
                    conflicts: 1
                }
            );
        }
        let mut p = StatusParser::default();
        p.feed(b"# branch.oid (initial)\0# branch.head (detached)\0");
        assert_eq!(p.finish(), StatusSummary::default());
    }

    #[test]
    fn small_parsers() {
        assert_eq!(parse_shortstat(" 2 files changed, 5 insertions(+), 1 deletion(-)"), (5, 1));
        assert_eq!(parse_shortstat(" 1 file changed, 1 deletion(-)"), (0, 1));
        assert_eq!(parse_shortstat(""), (0, 0));
        assert_eq!(parse_ahead_behind("3\t4"), Some((3, 4)));
        assert_eq!(parse_ahead_behind("3"), None);
        assert_eq!(count_unmerged(b"100644 a 1\ta.txt\x00100644 b 2\ta.txt\x00100644 c 2\tb c.txt"), 2);
        assert_eq!(
            parse_remotes("nourl\t\norigin\tgit@x:a/b.git (fetch) [blob:none]\norigin\thttps://y/a/b (push)\nz\tu (fetch)\nz\tu (push)"),
            vec![
                Remote { name: "nourl".into(), info: None },
                Remote { name: "origin".into(), info: parse_remote_url("git@x:a/b.git") },
                Remote { name: "z".into(), info: None }
            ]
        );
        assert_eq!(parse_probe(Some("true\n/r\n.git")), Probe { inside: true, toplevel: Some("/r".into()), git_dir: Some(".git".into()) });
        assert_eq!(parse_probe(Some("false")), Probe::default());
    }

    /// 在 `dir/work` 建一个有一次提交的仓库，返回工作目录
    fn init_repo(dir: &Path, extra: &str) -> PathBuf {
        let work = dir.join("work");
        fs::create_dir_all(&work).unwrap();
        let script =
            format!("git init -q -b main . && echo hi > a && git add a && git -c user.name=t -c user.email=t@e commit -q -m init {extra}");
        let setup = Command::new("sh")
            .args(["-c", &script])
            .current_dir(&work)
            .envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null")])
            .status()
            .unwrap();
        assert!(setup.success());
        work
    }

    fn options(cache_dir: Option<&Path>, ttl_ms: f64, status_planned: bool, now_ms: i64) -> RepoOptions<'_> {
        RepoOptions { ttl_ms, status_planned, now_ms, cache_dir, memory: None }
    }

    /// 持久缓存：TTL 内命中；HEAD 或 index 的 mtime 变化即整份失效；TTL 为 0 时不按时间过期
    #[test]
    fn persistent_cache() {
        use crate::claude::widgets::testing::NOW_MS;
        use std::time::{Duration, SystemTime};
        let dir = crate::testing::TempDir::new("git-persist");
        let work = init_repo(&dir, "");
        let cache_dir = dir.join("cache");
        let cwd = work.to_str().unwrap();
        let sha = |ttl_s: u32, now: i64| {
            let opts = options(Some(&cache_dir), ttl_s as f64 * 1000.0, false, now);
            Repo::open(Some(cwd.to_string()), opts).short_sha().unwrap().unwrap()
        };
        // 把缓存里的 sha 换成标记值：读到标记说明命中缓存
        let path = cache_dir.join(format!("git/{}.json", cache::sha256_hex16(&[cwd.as_bytes()])));
        let seed = || {
            let mut file: CacheFile = cache::load(&path).unwrap();
            file.entries.sha = Some(Timed { at: NOW_MS, v: Some("cached".into()) });
            cache::store(&path, &file);
        };
        let touch = |name: &str| {
            let file = fs::File::options().write(true).open(work.join(".git").join(name)).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
        };

        let real = sha(5, NOW_MS);
        assert_ne!(real, "cached");
        seed();
        assert_eq!(sha(5, NOW_MS + 5000), "cached");
        assert_eq!(sha(5, NOW_MS + 5001), real);
        seed();
        assert_eq!(sha(0, NOW_MS + 86_400_000), "cached");
        touch("HEAD");
        assert_eq!(sha(0, NOW_MS), real);
        // 重新计算后记下了新的 mtime
        seed();
        assert_eq!(sha(0, NOW_MS), "cached");
        touch("index");
        assert_eq!(sha(0, NOW_MS), real);
    }

    #[test]
    fn memory_renews_ttl_without_replacing_unchanged_results() {
        let dir = crate::testing::TempDir::new("git-memory");
        let work = init_repo(&dir, "");
        let cwd = work.to_str().unwrap();
        let memory = Rc::new(Memory::default());
        let cache = dir.join("cache");
        let path = cache.join(format!("git/{}.json", cache::sha256_hex16(&[cwd.as_bytes()])));
        let changes = |now| {
            let opts = RepoOptions { memory: Some(memory.clone()), ..options(Some(&cache), 5000.0, false, now) };
            Repo::open(Some(cwd.into()), opts).changes().unwrap()
        };
        assert_eq!(changes(1), (0, 0));
        let stamp = FileStamp::read(&path).unwrap().unwrap();
        assert_eq!(changes(5002), (0, 0));
        assert_eq!(FileStamp::read(&path).unwrap(), Some(stamp));
        fs::write(work.join("a"), "hi\nmore\n").unwrap();
        // 磁盘里的时刻已过期，仍在内存有效期内。
        assert_eq!(changes(10002), (0, 0));
        assert_eq!(changes(10003), (1, 0));
        assert_ne!(FileStamp::read(&path).unwrap(), Some(stamp));
        assert_eq!(cache::load::<CacheFile>(&path).unwrap().entries.changes.unwrap().v, (1, 0));
    }

    #[test]
    fn late_writer_cannot_overwrite_newer_results() {
        let dir = crate::testing::TempDir::new("git-writers");
        let work = init_repo(&dir, "");
        let cache = dir.join("cache");
        let memory = Rc::new(Memory::default());
        let open = |now, memory| {
            let opts = RepoOptions { memory, ..options(Some(&cache), 5000.0, false, now) };
            Repo::open(Some(work.to_str().unwrap().into()), opts)
        };
        let old = open(1, Some(memory.clone()));
        assert_eq!(old.changes().unwrap(), (0, 0));
        fs::write(work.join("a"), "hi\nmore\n").unwrap();
        assert_eq!(open(2, None).changes().unwrap(), (1, 0));
        fs::write(work.join("a"), "hi\nmore\nmore\n").unwrap();
        drop(old);
        // 旧进程有未提交的 0，新进程写入 1，现场已经是 2。
        assert_eq!(open(3, Some(memory)).changes().unwrap(), (1, 0));
        assert_eq!(open(3, None).changes().unwrap(), (1, 0));
    }

    /// 没有 cache_dir 时不读写持久缓存（后台刷新用）；有 cache_dir 时只写在它下面
    #[test]
    fn no_cache_dir_writes_nothing() {
        let dir = crate::testing::TempDir::new("git-no-cache");
        let work = init_repo(&dir, "&& git remote add origin https://user:secret@github.com/o/r.git");
        let cwd = Some(work.to_string_lossy().into_owned());
        let repo = Repo::open(cwd.clone(), options(None, 0.0, false, 0));
        assert!(repo.persist.is_none());
        assert_eq!(repo.review_ref().unwrap(), "branch:main");
        assert_eq!(repo.remote_url("origin").unwrap().as_deref(), Some("https://user:secret@github.com/o/r.git"));
        assert_eq!(repo.remote_url("missing").unwrap(), None);
        drop(repo);
        let cache_dir = dir.join("cache");
        let repo = Repo::open(cwd, options(Some(&cache_dir), 0.0, false, 0));
        repo.remote_url("origin").unwrap();
        repo.short_sha().unwrap();
        drop(repo);
        let written: Vec<_> = fs::read_dir(cache_dir.join("git")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(written.len(), 1);
        // 远程原始 URL 不进入持久缓存
        assert!(!fs::read_to_string(&written[0]).unwrap().contains("secret"));
        assert!(
            Repo::open(Some(dir.join("missing").to_string_lossy().into_owned()), options(None, 0.0, false, 0))
                .remote_url("origin")
                .is_err()
        );
    }

    /// 渲染端（可能用 git status 取分支）与后台刷新端（不用）算出的 review 引用一致，因而缓存路径一致
    #[test]
    fn review_ref_same_for_renderer_and_refresher() {
        let dir = crate::testing::TempDir::new("git-review-ref");
        let work = init_repo(&dir, "&& git checkout -q -b feature/x");
        let cwd = Some(work.to_string_lossy().into_owned());
        let refs = |cwd: &Option<String>| {
            [true, false].map(|status_planned| Repo::open(cwd.clone(), options(None, 5000.0, status_planned, 0)).review_ref().unwrap())
        };
        assert_eq!(refs(&cwd), ["branch:feature/x", "branch:feature/x"]);
        Command::new("git").args(["checkout", "-q", "--detach"]).current_dir(&work).status().unwrap();
        let [a, b] = refs(&cwd);
        assert_eq!(a, b);
        assert!(a.starts_with("head:") && a.len() == "head:".len() + 7, "{a}");
        let repo = Repo::open(cwd, options(None, 0.0, false, 0));
        assert_eq!(repo.cwd(), work.to_string_lossy());
    }

    #[test]
    fn git_file_pointer() {
        let dir = crate::testing::TempDir::new("gitfile");
        fs::create_dir(dir.join("sub")).unwrap();
        let memory = Memory::default();
        let discover = || discover_git_dir(&dir.join("sub"), Some(&memory)).map(|d| d.path);
        let marker = dir.write(".git", "  GitDir:  ../store/g \n");
        let first = paths::absolute(&dir.join("../store/g")).unwrap();
        assert_eq!(discover(), Some(first.clone()));
        assert_eq!(discover(), Some(first));
        // 工具可能保留原修改时间并原子替换等长指针。
        let next = dir.write("new", "  GitDir:  ../store/h \n");
        fs::File::options().write(true).open(&next).unwrap().set_modified(marker.metadata().unwrap().modified().unwrap()).unwrap();
        fs::rename(next, marker).unwrap();
        assert_eq!(discover(), Some(paths::absolute(&dir.join("../store/h")).unwrap()));
        dir.write(".git", "gitdir: a\nextra");
        assert_eq!(discover(), None);
    }
}
