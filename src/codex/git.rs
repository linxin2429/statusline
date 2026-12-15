// git 与 gh 查询及其缓存：项目名与 HEAD 文件位置按分钟缓存，当前分支打开的 PR 在后台查询、按周期缓存。
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use super::py::display;
use super::{Log, Lru, THREAD_STACK, spawn};
use crate::sys;

const GIT: &str = "/usr/bin/git";
const GH: &str = "/usr/bin/gh";
const REPOSITORIES: usize = 16;
const REPO_KIND: &str = "状态栏仓库信息查询失败";
const PR_KIND: &str = "PR 查询失败";

pub(super) struct Repository {
    pub(super) project: String,
    // 普通目录没有 HEAD。
    pub(super) head: Option<PathBuf>,
}

// 打开的 PR。number 已按 Python str() 转为文字。
#[derive(Debug, PartialEq)]
pub(super) struct PrInfo {
    pub(super) number: String,
    pub(super) url: String,
}

// 最近一次完成的 PR 查询结果。没有打开的 PR 时不保存状态。
pub(super) enum PrState {
    Open(PrInfo),
    Unavailable,
}

// 某个周期内的缓存值，周期变化时重新查询。
struct Periodic<V> {
    period: u64,
    value: V,
}

// 一个工作目录与分支的 PR 查询状态。
#[derive(Default)]
struct PullRequest {
    value: Option<PrState>,
    // 最近一次发起查询的周期。
    period: Option<u64>,
    query: Option<JoinHandle<Result<Option<PrInfo>, String>>>,
}

pub(super) struct RepoCache {
    git: PathBuf,
    gh: PathBuf,
    repositories: Lru<String, Periodic<Option<Repository>>>,
    pull_requests: Lru<(String, String), PullRequest>,
}

impl RepoCache {
    pub(super) fn new() -> Self {
        RepoCache {
            git: PathBuf::from(GIT),
            gh: PathBuf::from(GH),
            repositories: Lru::new(REPOSITORIES),
            pull_requests: Lru::new(REPOSITORIES),
        }
    }

    // 按分钟缓存，包括失败结果，避免每秒运行 git。
    pub(super) fn repository(&mut self, log: &mut Log, cwd: &str, minute: u64) -> Option<&Repository> {
        let git = &self.git;
        let mut query = || log.track(REPO_KIND, repository(git, Path::new(cwd)));
        let entry =
            self.repositories.get_or_insert_with(|key| key == cwd, || (cwd.to_owned(), Periodic { period: minute, value: query() }));
        if entry.period != minute {
            *entry = Periodic { period: minute, value: query() };
        }
        entry.value.as_ref()
    }

    // gh 在后台线程运行，渲染不等待：返回最近一次查询的结果，首次查询完成前不显示。每个周期只查询一次，
    // 失败也作为结果保留到下个周期，避免离线时每秒访问 GitHub。
    pub(super) fn pull_request(&mut self, log: &mut Log, cwd: &str, branch: &str, period: u64) -> Option<&PrState> {
        let entry = self
            .pull_requests
            .get_or_insert_with(|(c, b)| c == cwd && b == branch, || ((cwd.to_owned(), branch.to_owned()), PullRequest::default()));
        if let Some(query) = entry.query.take_if(|query| query.is_finished()) {
            let result = query.join().unwrap_or_else(|_| Err("查询线程 panic".into()));
            entry.value = match log.track(PR_KIND, result) {
                Some(found) => found.map(PrState::Open),
                None => Some(PrState::Unavailable),
            };
        }
        if entry.query.is_none() && entry.period != Some(period) {
            entry.period = Some(period);
            let (gh, cwd, branch) = (self.gh.clone(), PathBuf::from(cwd), branch.to_owned());
            match spawn("gh", THREAD_STACK, move || pull_request(&gh, &cwd, &branch)) {
                Ok(query) => entry.query = Some(query),
                Err(error) => {
                    log.report(PR_KIND, Some(format!("无法创建查询线程 {error}")));
                    entry.value = Some(PrState::Unavailable);
                }
            }
        }
        entry.value.as_ref()
    }

    // 测试用：放入某个周期的仓库信息，不运行 git。
    #[cfg(test)]
    pub(super) fn hold_repository(&mut self, cwd: &str, minute: u64, value: Option<Repository>) {
        self.repositories.insert(cwd.to_owned(), Periodic { period: minute, value });
    }

    // 测试用：放入某个周期已完成的 PR 查询结果。
    #[cfg(test)]
    pub(super) fn hold_pull_request(&mut self, cwd: &str, branch: &str, period: u64, value: PrState) {
        let entry = PullRequest { value: Some(value), period: Some(period), query: None };
        self.pull_requests.insert((cwd.to_owned(), branch.to_owned()), entry);
    }

    #[cfg(test)]
    pub(super) fn set_git(&mut self, git: PathBuf) {
        self.git = git;
    }
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

// 运行命令并收集 stdout 与 stderr。读取管道和等待退出共用一个期限，超时后结束子进程。
fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let opts = sys::Options { stderr: true, ..sys::Options::timeout(timeout) };
    let captured = sys::capture(command, &opts).map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut => io::Error::new(io::ErrorKind::TimedOut, format!("超过 {} 秒未结束", timeout.as_secs())),
        _ => error,
    })?;
    Ok(Output { success: captured.status.success(), stdout: sys::lossy_text(captured.stdout), stderr: sys::lossy_text(captured.stderr) })
}

// 路径的最后一个分量，根目录为空串。
fn name(path: &str) -> String {
    match Path::new(path).components().next_back() {
        Some(Component::Normal(name)) => name.to_string_lossy().into_owned(),
        Some(Component::ParentDir) => "..".into(),
        _ => String::new(),
    }
}

// Err 为写入日志的失败原因。
fn repository(git: &Path, cwd: &Path) -> Result<Repository, String> {
    let output = run(
        Command::new(git).args(["rev-parse", "--show-toplevel", "--absolute-git-dir"]).current_dir(cwd).env("LC_ALL", "C"),
        Duration::from_secs(1),
    )
    .map_err(|error| error.to_string())?;
    if !output.success {
        if output.stderr.contains("not a git repository") {
            return Ok(Repository { project: name(&cwd.to_string_lossy()), head: None });
        }
        return Err(output.stderr.trim().to_owned());
    }
    let lines: Vec<&str> = output.stdout.lines().collect();
    let [root, git_dir] = lines[..] else {
        return Err(format!("git 输出 {} 行", lines.len()));
    };
    Ok(Repository { project: name(root), head: Some(Path::new(git_dir).join("HEAD")) })
}

// Ok(None) 表示没有打开的 PR，Err 为写入日志的失败原因。
fn pull_request(gh: &Path, cwd: &Path, branch: &str) -> Result<Option<PrInfo>, String> {
    let output = run(
        Command::new(gh).args(["pr", "view", "--json", "number,url,state", "--", branch]).current_dir(cwd).env("GH_PROMPT_DISABLED", "1"),
        Duration::from_secs(2),
    )
    .map_err(|error| error.to_string())?;
    if !output.success {
        if output.stderr.contains("no pull requests found") || output.stderr.contains("no git remotes") {
            return Ok(None);
        }
        return Err(output.stderr.trim().to_owned());
    }
    let pr: Value = serde_json::from_str(&output.stdout).map_err(|error| format!("输出无法解析 {error}"))?;
    let field = |key: &str| pr.get(key).ok_or_else(|| format!("输出缺少 {key}"));
    if field("state")? != "OPEN" {
        return Ok(None);
    }
    let number = display(field("number")?);
    let url = field("url")?.as_str().ok_or("输出的 url 不是字符串")?.to_owned();
    Ok(Some(PrInfo { number, url }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::testing::{TempDir, script, serial};

    #[test]
    fn git_repository_and_plain_folder() {
        let _serial = serial();
        let temp = TempDir::new("git");
        let work = temp.join("work");
        fs::create_dir(&work).unwrap();
        let git = Path::new(GIT);
        let plain = repository(git, &work).unwrap();
        assert_eq!((plain.project.as_str(), plain.head), ("work", None));
        let status = Command::new(git).args(["init", "-q", "-b", "main"]).arg(&work).status().unwrap();
        assert!(status.success());
        let repo = repository(git, &work).unwrap();
        assert_eq!(repo.project, "work");
        assert_eq!(fs::read_to_string(repo.head.unwrap()).unwrap().trim(), "ref: refs/heads/main");
    }

    #[test]
    fn git_failures() {
        let _serial = serial();
        let temp = TempDir::new("git-fail");
        assert!(repository(&temp.join("missing"), &temp).is_err());
        let failure = script(&temp, "fail", "echo 'fatal: not a work tree' >&2; exit 128");
        assert_eq!(repository(&failure, &temp).err().unwrap(), "fatal: not a work tree");
        let one = script(&temp, "one", "echo only-one-line");
        assert_eq!(repository(&one, &temp).err().unwrap(), "git 输出 1 行");
        assert_eq!(name("/"), "");
        assert_eq!(name("/a/b/"), "b");
        assert_eq!(name("/a/.."), "..");
    }

    #[test]
    fn repository_cached_per_minute() {
        let _serial = serial();
        let temp = TempDir::new("git-cache");
        let cwd = temp.to_str().unwrap();
        let mut cache = RepoCache::new();
        let mut log = Log::default();
        cache.git = script(&temp, "count", &format!("echo x >> {cwd}/calls; echo 'fatal: not a git repository' >&2; exit 128"));
        let calls = || fs::read_to_string(temp.join("calls")).unwrap().lines().count();
        for _ in 0..2 {
            assert!(cache.repository(&mut log, cwd, 0).unwrap().head.is_none());
        }
        assert_eq!(calls(), 1);
        // 超过 16 个分钟边界后同一工作目录仍只占一项。
        for minute in 1..=20 {
            cache.repository(&mut log, cwd, minute);
        }
        assert_eq!(calls(), 21);
        assert_eq!(cache.repositories.entries.len(), 1);
    }

    #[test]
    fn pull_requests() {
        let _serial = serial();
        let temp = TempDir::new("gh");
        let open = PrInfo { number: "7".into(), url: "u".into() };
        let cases = [
            ("echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'", Ok(Some(open))),
            ("echo '{\"number\":7,\"url\":\"u\",\"state\":\"MERGED\"}'", Ok(None)),
            ("echo 'no pull requests found for branch' >&2; exit 1", Ok(None)),
            ("echo 'no git remotes found' >&2; exit 1", Ok(None)),
            ("echo 'HTTP 502' >&2; exit 1", Err("HTTP 502".to_owned())),
        ];
        for (index, (body, expected)) in cases.into_iter().enumerate() {
            let gh = script(&temp, &format!("gh{index}"), &format!("[ \"$6\" = feature/old ] || exit 2\n{body}"));
            assert_eq!(pull_request(&gh, &temp, "feature/old"), expected, "{body}");
        }
        let gh = script(&temp, "json", "echo 'not json'");
        assert!(pull_request(&gh, &temp, "main").unwrap_err().starts_with("输出无法解析"));
        let gh = script(&temp, "slow", "exec sleep 5");
        let started = Instant::now();
        assert!(pull_request(&gh, &temp, "main").unwrap_err().contains("超过 2 秒"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn pipes_are_read_under_the_timeout() {
        let _serial = serial();
        let temp = TempDir::new("gh-pipes");
        // stderr 超过管道缓冲区时照常成功
        let noisy = script(&temp, "noisy", "head -c 100000 /dev/zero >&2; echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        assert!(pull_request(&noisy, &temp, "main").unwrap().is_some());
        // 后台进程仍持有 stdout 时按超时返回，不等它结束
        let held = script(&temp, "held", "(sleep 6) & echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        let started = Instant::now();
        assert!(pull_request(&held, &temp, "main").unwrap_err().contains("超过 2 秒"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    // 反复读取直到后台查询给出与 before 不同的结果。
    fn settled(cache: &mut RepoCache, log: &mut Log, cwd: &str, period: u64, before: Option<String>) -> Option<String> {
        let limit = Instant::now() + Duration::from_secs(5);
        loop {
            let value = shown(cache.pull_request(log, cwd, "b", period));
            if value != before || Instant::now() > limit {
                return value;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn shown(state: Option<&PrState>) -> Option<String> {
        state.map(|state| match state {
            PrState::Open(info) => format!("PR #{}", info.number),
            PrState::Unavailable => "PR 不可用".into(),
        })
    }

    #[test]
    fn pull_request_queried_in_background() {
        let _serial = serial();
        let temp = TempDir::new("pr-background");
        let cwd = temp.to_str().unwrap();
        let mut cache = RepoCache::new();
        let mut log = Log::default();
        let fail = script(&temp, "fail", "sleep 0.3; echo 'HTTP 502' >&2; exit 1");
        let open = script(&temp, "open", "echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        let link = Some("PR #7".to_owned());
        let unavailable = Some("PR 不可用".to_owned());
        let failures = |log: &Log| log.lines.iter().filter(|line| *line == "PR 查询失败 HTTP 502").count();

        // 渲染不等待 gh，首次结果出来前不显示。
        cache.gh = fail;
        let started = Instant::now();
        assert!(cache.pull_request(&mut log, cwd, "b", 0).is_none());
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(settled(&mut cache, &mut log, cwd, 0, None), unavailable);
        assert_eq!(failures(&log), 1);
        // 同一周期内不再查询，失败结果保留。
        cache.gh = open.clone();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(shown(cache.pull_request(&mut log, cwd, "b", 0)), unavailable);

        // 下个周期查询期间显示上次的结果，成功后清除失败记录。
        assert_eq!(settled(&mut cache, &mut log, cwd, 1, unavailable.clone()), link);
        // 恢复后再次失败时重新记录。
        cache.gh = script(&temp, "fail-again", "echo 'HTTP 502' >&2; exit 1");
        assert_eq!(settled(&mut cache, &mut log, cwd, 2, link), unavailable);
        assert_eq!(failures(&log), 2);
    }
}
