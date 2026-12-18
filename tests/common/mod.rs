// 端到端测试的公共设施：每个用例一个隔离沙箱（临时 HOME、工作目录、伪造命令目录），
// 以清空后的环境变量运行刚编译出的 statusline，按字节检查 stdout、stderr、退出码和落盘文件。
// 各测试 crate 只用到其中一部分。
#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use serde_json::{Value, json};

pub const BINARY: &str = env!("CARGO_BIN_EXE_statusline");
/// 单次运行的上限；超时视为挂起，杀掉进程组后让用例失败
pub const RUN_TIMEOUT: Duration = Duration::from_secs(20);

/// 用例结束时删除的临时目录
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos();
        let name = format!("statusline-e2e-{tag}-{}-{}-{nanos}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // 后台子进程可能仍在写入，删除失败不影响结果
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 一次运行的结果
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn code(&self) -> i32 {
        self.status.code().expect("进程被信号终止")
    }

    /// stdout 按行拆分，去掉每行的 `ESC[0m` 前缀并把 NBSP 还原为空格；保留其余 ANSI 序列
    pub fn lines(&self) -> Vec<String> {
        self.stdout.split_terminator('\n').map(|l| l.strip_prefix("\x1b[0m").unwrap_or(l).replace('\u{a0}', " ")).collect()
    }

    /// 同 `lines`，再去掉全部 ANSI 序列（CSI 与 OSC 8 链接）
    pub fn visible(&self) -> Vec<String> {
        self.lines().iter().map(|l| strip_ansi(l)).collect()
    }

    /// 断言退出码为 0 且 stderr 为空，返回可见文本行
    pub fn ok(&self) -> Vec<String> {
        assert_eq!((self.code(), self.stderr.as_str()), (0, ""), "stdout: {:?}", self.stdout);
        self.visible()
    }
}

/// 去掉 CSI（`ESC [ … 终止字节`）与 OSC（`ESC ] … BEL` 或 `ESC ] … ESC \`）序列
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(other) => {
                out.push('\x1b');
                out.push(other);
            }
            None => out.push('\x1b'),
        }
    }
    out
}

/// 隔离沙箱：`root/home` 为 HOME，`root/work` 为工作目录（stdin 的 cwd 通常指向它），
/// `root/bin` 放伪造命令并排在 PATH 最前。默认环境只含 HOME、PATH、TZ=UTC、
/// CCSTATUSLINE_WIDTH=120 与屏蔽系统级 git 配置的变量。
pub struct Sandbox {
    _dir: TempDir,
    pub root: PathBuf,
    pub home: PathBuf,
    pub work: PathBuf,
    pub bin: PathBuf,
    vars: Vec<(String, String)>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = TempDir::new("sb");
        let root = dir.path().to_path_buf();
        let (home, work, bin) = (root.join("home"), root.join("work"), root.join("bin"));
        for d in [&home, &work, &bin] {
            fs::create_dir(d).unwrap();
        }
        let vars = vec![
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())),
            ("TZ".into(), "UTC".into()),
            ("CCSTATUSLINE_WIDTH".into(), "120".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ];
        Sandbox { _dir: dir, root, home, work, bin, vars }
    }

    /// 设置环境变量（覆盖同名项）
    pub fn env(&mut self, key: &str, value: impl AsRef<str>) -> &mut Self {
        self.unset(key);
        self.vars.push((key.into(), value.as_ref().into()));
        self
    }

    /// 从运行环境中去掉变量
    pub fn unset(&mut self, key: &str) -> &mut Self {
        self.vars.retain(|(k, _)| k != key);
        self
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn vars(&self) -> &[(String, String)] {
        &self.vars
    }

    /// 写文件（相对路径相对 root），自动创建父目录，返回绝对路径
    pub fn write(&self, path: impl AsRef<Path>, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// 读文件（相对路径相对 root）
    pub fn read(&self, path: impl AsRef<Path>) -> String {
        let path = self.root.join(path);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("读取 {} 失败: {e}", path.display()))
    }

    /// 写 ccstatusline 配置到默认位置 `~/.config/ccstatusline/settings.json`
    pub fn settings(&self, settings: &Value) -> PathBuf {
        self.write(self.home.join(".config/ccstatusline/settings.json"), settings.to_string())
    }

    /// 在 bin 目录写可执行的 sh 脚本，用来伪造 gh、glab、jj、curl、ssh 等命令
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// 在 dir 中执行 sh 脚本（沙箱环境），失败时 panic
    pub fn sh_in(&self, dir: &Path, script: &str) -> String {
        let out = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(dir)
            .env_clear()
            .envs(self.vars.iter().map(|(k, v)| (k, v)))
            .envs(GIT_IDENTITY)
            .output()
            .unwrap();
        assert!(out.status.success(), "脚本失败: {script}\n{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// 在工作目录执行 sh 脚本
    pub fn sh(&self, script: &str) -> String {
        self.sh_in(&self.work, script)
    }

    /// 在工作目录建 git 仓库：默认分支 main，固定身份与提交时间，含一个初始提交（README）
    pub fn git_repo(&self) {
        self.git_repo_in(&self.work);
    }

    pub fn git_repo_in(&self, dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        self.sh_in(dir, "git init -q -b main && echo hello > README && git add README && git commit -q -m init");
    }

    /// 运行 statusline：参数、stdin 原始字节，工作目录为 work
    pub fn run_raw(&self, args: &[&str], stdin: &[u8]) -> Output {
        self.command(args).run(stdin)
    }

    /// 以 stdin JSON 渲染（不带参数）
    pub fn run(&self, stdin: &Value) -> Output {
        self.run_raw(&[], stdin.to_string().as_bytes())
    }

    /// 只给 `cwd` 为 work 的最小 stdin
    pub fn run_cwd(&self) -> Output {
        self.run(&json!({ "cwd": self.work }))
    }

    /// 自定义运行方式（工作目录、额外环境、stdout 重定向）的构造器
    pub fn command(&self, args: &[&str]) -> Run {
        let mut cmd = Command::new(BINARY);
        cmd.args(args).current_dir(&self.work).env_clear().envs(self.vars.iter().map(|(k, v)| (k, v)));
        Run { cmd, stdout: None }
    }
}

/// git 提交的固定身份与时间，让 SHA 稳定
pub const GIT_IDENTITY: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Test"),
    ("GIT_AUTHOR_EMAIL", "test@example.com"),
    ("GIT_COMMITTER_NAME", "Test"),
    ("GIT_COMMITTER_EMAIL", "test@example.com"),
    ("GIT_AUTHOR_DATE", "2024-01-01T00:00:00Z"),
    ("GIT_COMMITTER_DATE", "2024-01-01T00:00:00Z"),
];

pub struct Run {
    pub cmd: Command,
    stdout: Option<Stdio>,
}

impl Run {
    /// 把 stdout 接到指定文件（例如 /dev/full 或已关闭读端的管道）
    pub fn stdout_to(mut self, stdout: impl Into<Stdio>) -> Self {
        self.stdout = Some(stdout.into());
        self
    }

    /// 运行并收集输出；超过 RUN_TIMEOUT 杀掉进程组并 panic
    pub fn run(mut self, stdin: &[u8]) -> Output {
        use std::os::unix::process::CommandExt;
        let piped_stdout = self.stdout.is_none();
        self.cmd.stdin(Stdio::piped()).stdout(self.stdout.take().unwrap_or_else(Stdio::piped)).stderr(Stdio::piped());
        self.cmd.process_group(0);
        let mut child = self.cmd.spawn().unwrap();
        let pid = child.id() as i32;
        let mut input = child.stdin.take().unwrap();
        let stdin = stdin.to_vec();
        // 程序可能不读 stdin 就退出，写入失败（EPIPE）不算错误
        let writer = thread::spawn(move || {
            let _ = input.write_all(&stdin);
        });
        let reader = |mut r: Box<dyn Read + Send>| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                r.read_to_end(&mut buf).unwrap();
                String::from_utf8(buf).expect("输出不是 UTF-8")
            })
        };
        let out = piped_stdout.then(|| reader(Box::new(child.stdout.take().unwrap())));
        let err = reader(Box::new(child.stderr.take().unwrap()));
        let deadline = Instant::now() + RUN_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                panic!("statusline 运行超过 {RUN_TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(5));
        };
        writer.join().unwrap();
        Output { status, stdout: out.map_or_else(String::new, |h| h.join().unwrap()), stderr: err.join().unwrap() }
    }
}

/// 一行 widget 的 v3 配置：colorLevel 0（无颜色序列），其余取默认
pub fn line(items: Value) -> Value {
    json!({ "version": 3, "colorLevel": 0, "lines": [items] })
}

/// 在 line(items) 的基础上合并顶层字段
pub fn line_with(items: Value, extra: Value) -> Value {
    let mut s = line(items);
    for (k, v) in extra.as_object().expect("extra 必须是对象") {
        s[k] = v.clone();
    }
    s
}

/// 单个 widget 的 item：`{"id":..,"type":..}` 合并 extra 字段
pub fn widget(widget_type: &str, extra: Value) -> Value {
    let mut item = json!({ "id": widget_type, "type": widget_type });
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            item[k] = v.clone();
        }
    }
    item
}

/// Git 与 PR 缓存文件名使用的 SHA-256 前 16 位
pub fn hash16(parts: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 当前 Unix 毫秒
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

/// Unix 毫秒转 ISO 8601（UTC，毫秒精度，`Z` 结尾）
pub fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant 的 civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, ms.rem_euclid(1000))
}

/// 轮询直到条件成立；超时 panic（用于等待后台子进程写缓存）
pub fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !cond() {
        assert!(Instant::now() < deadline, "等待超时: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// 文件权限位
pub fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
