// git 与 gh 查询：项目名与 HEAD 文件位置、当前分支打开的 PR 链接。缓存与日志由调用方处理。
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use super::status::display;
use crate::sys;

#[derive(Clone)]
pub(crate) struct Repository {
    pub(crate) project: String,
    // 普通目录没有 HEAD。
    pub(crate) head: Option<PathBuf>,
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

// 运行命令并收集 stdout 与 stderr。读取管道和等待退出共用一个期限，超时后结束子进程。
fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let captured = sys::run_capture_all(command, timeout).map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut => io::Error::new(io::ErrorKind::TimedOut, format!("超过 {} 秒未结束", timeout.as_secs())),
        _ => error,
    })?;
    Ok(Output {
        success: captured.status.success(),
        stdout: String::from_utf8_lossy(&captured.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&captured.stderr).into_owned(),
    })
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
pub(super) fn repository(git: &Path, cwd: &Path) -> Result<Repository, String> {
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
pub(super) fn pull_request(gh: &Path, cwd: &Path, branch: &str) -> Result<Option<Value>, String> {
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
    Ok(Some(json!({"type": "link", "props": {"href": field("url")?}, "children": [format!("PR #{number}")]})))
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use super::*;

    // 写脚本的同时并行测试 fork 出的子进程会短暂持有写入句柄，exec 报 ETXTBSY。启动子进程的测试依次运行。
    pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn git_repository_and_plain_folder() {
        let _serial = serial();
        let temp = crate::codex::tests::temp_dir("git");
        let work = temp.join("work");
        fs::create_dir(&work).unwrap();
        let git = Path::new(super::super::GIT);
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
        let temp = crate::codex::tests::temp_dir("git-fail");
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
    fn pull_requests() {
        let _serial = serial();
        let temp = crate::codex::tests::temp_dir("gh");
        let link = json!({"type": "link", "props": {"href": "u"}, "children": ["PR #7"]});
        let cases = [
            ("echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'", Ok(Some(link))),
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
        let temp = crate::codex::tests::temp_dir("gh-pipes");
        // stderr 超过管道缓冲区时照常成功
        let noisy = script(&temp, "noisy", "head -c 100000 /dev/zero >&2; echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        assert!(pull_request(&noisy, &temp, "main").unwrap().is_some());
        // 后台进程仍持有 stdout 时按超时返回，不等它结束
        let held = script(&temp, "held", "(sleep 6) & echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        let started = Instant::now();
        assert!(pull_request(&held, &temp, "main").unwrap_err().contains("超过 2 秒"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
