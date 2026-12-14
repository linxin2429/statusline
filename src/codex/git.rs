// git 与 gh 查询，对应 provider.py 的 repository 和 pull_request。缓存与日志由调用方处理。
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::status::display;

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

// 等待子进程结束，超时后 kill 并 wait。输出都很短，进程结束后再读取管道。
fn run(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let limit = Instant::now() + timeout;
    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= limit {
            kill(&mut child)?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("超过 {} 秒未结束", timeout.as_secs()),
            ));
        }
        thread::sleep(pause.min(limit.saturating_duration_since(Instant::now())));
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    child
        .stdout
        .take()
        .expect("stdout 为管道")
        .read_to_end(&mut stdout)?;
    child
        .stderr
        .take()
        .expect("stderr 为管道")
        .read_to_end(&mut stderr)?;
    Ok(Output {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn kill(child: &mut Child) -> io::Result<()> {
    child.kill()?;
    child.wait().map(drop)
}

// 与 Python Path.name 相同：最后一个路径分量，根目录为空串。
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
        Command::new(git)
            .args(["rev-parse", "--show-toplevel", "--absolute-git-dir"])
            .current_dir(cwd)
            .env("LC_ALL", "C"),
        Duration::from_secs(1),
    )
    .map_err(|error| error.to_string())?;
    if !output.success {
        if output.stderr.contains("not a git repository") {
            return Ok(Repository {
                project: name(&cwd.to_string_lossy()),
                head: None,
            });
        }
        return Err(output.stderr.trim().to_owned());
    }
    let lines: Vec<&str> = output.stdout.lines().collect();
    let [root, git_dir] = lines[..] else {
        return Err(format!("git 输出 {} 行", lines.len()));
    };
    Ok(Repository {
        project: name(root),
        head: Some(Path::new(git_dir).join("HEAD")),
    })
}

// Ok(None) 表示没有打开的 PR，Err 为写入日志的失败原因。
pub(super) fn pull_request(gh: &Path, cwd: &Path) -> Result<Option<Value>, String> {
    let output = run(
        Command::new(gh)
            .args(["pr", "view", "--json", "number,url,state"])
            .current_dir(cwd)
            .env("GH_PROMPT_DISABLED", "1"),
        Duration::from_secs(2),
    )
    .map_err(|error| error.to_string())?;
    if !output.success {
        if output.stderr.contains("no pull requests found")
            || output.stderr.contains("no git remotes")
        {
            return Ok(None);
        }
        return Err(output.stderr.trim().to_owned());
    }
    let pr: Value =
        serde_json::from_str(&output.stdout).map_err(|error| format!("输出无法解析 {error}"))?;
    let field = |key: &str| pr.get(key).ok_or_else(|| format!("输出缺少 {key}"));
    if field("state")? != "OPEN" {
        return Ok(None);
    }
    let number = display(field("number")?);
    Ok(Some(
        json!({"type": "link", "props": {"href": field("url")?}, "children": [format!("PR #{number}")]}),
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    // 写脚本的同时并行测试 fork 出的子进程会短暂持有写入句柄，exec 报 ETXTBSY。启动子进程的测试依次运行。
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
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
        let status = Command::new(git)
            .args(["init", "-q", "-b", "main"])
            .arg(&work)
            .status()
            .unwrap();
        assert!(status.success());
        let repo = repository(git, &work).unwrap();
        assert_eq!(repo.project, "work");
        assert_eq!(
            fs::read_to_string(repo.head.unwrap()).unwrap().trim(),
            "ref: refs/heads/main"
        );
    }

    #[test]
    fn git_failures() {
        let _serial = serial();
        let temp = crate::codex::tests::temp_dir("git-fail");
        assert!(repository(&temp.join("missing"), &temp).is_err());
        let failure = script(&temp, "fail", "echo 'fatal: not a work tree' >&2; exit 128");
        assert_eq!(
            repository(&failure, &temp).err().unwrap(),
            "fatal: not a work tree"
        );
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
            (
                "echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'",
                Ok(Some(link)),
            ),
            (
                "echo '{\"number\":7,\"url\":\"u\",\"state\":\"MERGED\"}'",
                Ok(None),
            ),
            (
                "echo 'no pull requests found for branch' >&2; exit 1",
                Ok(None),
            ),
            ("echo 'no git remotes found' >&2; exit 1", Ok(None)),
            ("echo 'HTTP 502' >&2; exit 1", Err("HTTP 502".to_owned())),
        ];
        for (index, (body, expected)) in cases.into_iter().enumerate() {
            let gh = script(&temp, &format!("gh{index}"), body);
            assert_eq!(pull_request(&gh, &temp), expected, "{body}");
        }
        let gh = script(&temp, "json", "echo 'not json'");
        assert!(
            pull_request(&gh, &temp)
                .unwrap_err()
                .starts_with("输出无法解析")
        );
        let gh = script(&temp, "slow", "exec sleep 5");
        let started = Instant::now();
        assert!(pull_request(&gh, &temp).unwrap_err().contains("超过 2 秒"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
