// 两种模式共用的底层系统调用。可执行文件静态链接 glibc，这里不调用任何依赖 NSS 的函数。

use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 收紧 glibc malloc：单 arena、64 KiB 以上直接 mmap、释放超过 128 KiB 的堆顶空闲内存
pub fn tune_malloc() {
    // SAFETY: mallopt 只修改分配器参数，在进程启动、尚未创建线程时调用
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 65536);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 131072);
    }
}

/// 主目录：`HOME`；未设置时取 /etc/passwd 中当前 uid 的家目录。`HOME` 的检查见 `env_absolute_dir`
pub fn home_dir() -> Result<PathBuf, String> {
    env_absolute_dir("HOME")?.map_or_else(passwd_home, Ok)
}

/// 环境变量给出的目录，未设置时为 Ok(None)。
/// 为空或不是绝对路径时报错：相对路径会让配置、凭据、缓存和 socket 落到进程当前目录（通常是项目目录）
pub fn env_absolute_dir(name: &str) -> Result<Option<PathBuf>, String> {
    absolute_dir(name, std::env::var_os(name))
}

fn absolute_dir(name: &str, value: Option<OsString>) -> Result<Option<PathBuf>, String> {
    let Some(dir) = value.map(PathBuf::from) else {
        return Ok(None);
    };
    if dir.as_os_str().is_empty() {
        return Err(format!("{name} 为空"));
    }
    if !dir.is_absolute() {
        return Err(format!("{name} 不是绝对路径: {}", dir.display()));
    }
    Ok(Some(dir))
}

/// /etc/passwd 中当前 uid 的家目录。静态 glibc 不能调用 getpwuid（NSS），所以直接解析文件
fn passwd_home() -> Result<PathBuf, String> {
    // SAFETY: getuid 没有失败情况
    let uid = unsafe { libc::getuid() };
    let text = std::fs::read("/etc/passwd").map_err(|e| format!("HOME 未设置，读取 /etc/passwd 失败: {e}"))?;
    passwd_lookup(&text, uid).ok_or_else(|| format!("HOME 未设置，/etc/passwd 中没有 uid {uid} 的绝对家目录"))
}

/// passwd 格式 `name:pw:uid:gid:gecos:dir:shell` 中 uid 对应的家目录（必须是绝对路径）
fn passwd_lookup(text: &[u8], uid: u32) -> Option<PathBuf> {
    let uid = uid.to_string();
    text.split(|b| *b == b'\n').find_map(|line| {
        let fields: Vec<&[u8]> = line.split(|b| *b == b':').collect();
        let dir = Path::new(OsStr::from_bytes(fields.get(5)?));
        (fields.len() >= 7 && fields[2] == uid.as_bytes() && dir.is_absolute()).then(|| dir.to_path_buf())
    })
}

/// fd 是否连接到终端
pub fn is_tty(fd: i32) -> bool {
    // SAFETY: isatty 只查询 fd 状态
    unsafe { libc::isatty(fd) == 1 }
}

/// sysinfo 给出的 (总内存, 空闲内存) 字节数
pub fn system_memory() -> io::Result<(u64, u64)> {
    // SAFETY: sysinfo 只填充传入的结构体
    let mut si: libc::sysinfo = unsafe { std::mem::zeroed() };
    if unsafe { libc::sysinfo(&mut si) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = si.mem_unit as u64;
    Ok((si.totalram as u64 * unit, si.freeram as u64 * unit))
}

/// 当前 Unix 时间（毫秒）
pub fn now_ms() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).expect("系统时间早于 1970 年");
    d.as_millis() as i64
}

/// 打开终端设备并用 TIOCGWINSZ 读取列数；失败或为 0 时返回 None
pub fn tty_columns(device: &str) -> Option<u16> {
    let path = CString::new(device).ok()?;
    // SAFETY: path 是以 NUL 结尾的有效字符串；fd 在本函数内关闭
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC);
        if fd < 0 {
            return None;
        }
        let mut ws: libc::winsize = std::mem::zeroed();
        let rc = libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws);
        libc::close(fd);
        if rc != 0 || ws.ws_col == 0 { None } else { Some(ws.ws_col) }
    }
}

/// 子进程的运行方式
#[derive(Default)]
pub struct Options<'a> {
    /// 写入 stdin 后关闭；None 时 stdin 为 /dev/null
    pub input: Option<&'a [u8]>,
    /// 收集 stderr 到结果的 `stderr`；否则丢弃，结果的 `stderr` 为空
    pub stderr: bool,
    /// stdout 累计超过此字节数时（Node 的 maxBuffer）向进程组发 SIGTERM、不再读取 stdout，继续等待退出；
    /// 越过上限的那块数据不交给回调（`capture` 不收集），结果的 `overflowed` 为真
    pub max_stdout: Option<usize>,
    /// 读写管道与等待退出共用的期限，None 为不限时
    pub timeout: Option<Duration>,
}

impl Options<'_> {
    /// 只设期限，其余为默认值
    pub fn timeout(t: Duration) -> Self {
        Options { timeout: Some(t), ..Options::default() }
    }
}

/// `run` 的结果：子进程退出后的状态
pub struct Exit {
    pub status: ExitStatus,
    pub stderr: Vec<u8>,
    pub overflowed: bool,
}

/// `capture` 的结果：`Exit` 加上收集的 stdout
#[derive(Debug)]
pub struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub overflowed: bool,
}

/// 运行命令并收集 stdout，运行方式与期限见 `run`
pub fn capture(cmd: &mut Command, opts: &Options) -> io::Result<Captured> {
    let mut stdout = Vec::new();
    let exit = run(cmd, opts, &mut |chunk| stdout.extend_from_slice(chunk))?;
    Ok(Captured { status: exit.status, stdout, stderr: exit.stderr, overflowed: exit.overflowed })
}

/// 有损 UTF-8 解码：合法 UTF-8 时原地转换，大输出不再复制一份
pub fn lossy_text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// 以新会话（setsid）启动后台进程，不等待它结束。stdin、stdout 为 /dev/null，stderr 由调用方给出。
/// 两次 fork：中间进程 setsid 后再 fork 并立即退出，由这里回收；执行命令的孙进程交给 init 回收，
/// 常驻进程（Codex 模式）不会累积僵尸进程。孙进程保留 std 报告 exec 失败的管道，exec 失败仍返回错误；
/// setsid 或第二次 fork 失败时命令不会执行，返回该错误
pub fn spawn_detached(cmd: &mut Command, stderr: Stdio) -> io::Result<()> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr);
    // SAFETY: setsid、fork、_exit 都是 async-signal-safe，在 fork 后、exec 前的子进程中调用，不分配内存
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    cmd.spawn()?.wait().map(drop)
}

/// 运行命令直到它退出且输出管道都关闭，stdout 分块交给 `on_stdout`。
/// 子进程放入独立进程组：超过期限或读写失败时向整个进程组发 SIGKILL（包括仍持有管道的后台子孙进程），
/// 回收子进程后返回原始错误，超时为 `ErrorKind::TimedOut`
pub fn run(cmd: &mut Command, opts: &Options, on_stdout: &mut dyn FnMut(&[u8])) -> io::Result<Exit> {
    cmd.stdin(if opts.input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(if opts.stderr { Stdio::piped() } else { Stdio::null() })
        .process_group(0);
    forward_termination();
    let slot = GroupSlot::reserve()?;
    let deadline = opts.timeout.map(|t| Instant::now() + t);
    let mut child = cmd.spawn()?;
    slot.register(child.id());
    let result = pump(&mut child, opts, deadline, on_stdout);
    if result.is_err() {
        signal_group(child.id(), libc::SIGKILL);
    }
    // 先取消登记再回收：子进程回收前进程组号不会被复用
    drop(slot);
    let status = child.wait();
    let (stderr, overflowed) = result?;
    Ok(Exit { status: status?, stderr, overflowed })
}

/// 运行中子进程的进程组号（0 为空闲，-1 为已占用、尚未启动）
static GROUPS: [AtomicI32; 32] = [const { AtomicI32::new(0) }; 32];
static TERMINATION: AtomicI32 = AtomicI32::new(0);

/// `GROUPS` 中的一个登记位置，离开作用域时释放
struct GroupSlot(&'static AtomicI32);

impl GroupSlot {
    fn reserve() -> io::Result<GroupSlot> {
        let slot = GROUPS
            .iter()
            .find(|g| g.compare_exchange(0, -1, Ordering::SeqCst, Ordering::Relaxed).is_ok())
            .map(GroupSlot)
            .ok_or_else(|| io::Error::other(format!("同时运行的子进程超过 {} 个", GROUPS.len())))?;
        // 信号可能由另一线程处理。槽与信号使用同一全序，保证处理函数看到占位或这里看到终止请求。
        if TERMINATION.load(Ordering::SeqCst) != 0 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "正在终止，不能启动子进程"));
        }
        Ok(slot)
    }

    fn register(&self, pid: u32) {
        self.0.store(pid as i32, Ordering::SeqCst);
        resume_termination();
    }
}

impl Drop for GroupSlot {
    fn drop(&mut self) {
        if self.0.swap(0, Ordering::SeqCst) == -1 {
            // spawn 失败也要完成被推迟的终止。
            resume_termination();
        }
    }
}

fn signal_group(pgid: u32, sig: libc::c_int) {
    // SAFETY: 向自己启动、尚未回收的子进程的进程组发信号；进程组已不存在（ESRCH）时没有需要结束的进程
    unsafe {
        libc::kill(-(pgid as libc::pid_t), sig);
    }
}

extern "C" fn forward_signal(sig: libc::c_int) {
    TERMINATION.store(sig, Ordering::SeqCst);
    resume_termination();
}

fn resume_termination() {
    let sig = TERMINATION.load(Ordering::SeqCst);
    if sig == 0 {
        return;
    }
    // 不在信号处理函数里等待，信号可能恰好打断了登记线程。
    if GROUPS.iter().any(|g| g.load(Ordering::SeqCst) == -1) {
        return;
    }
    for g in &GROUPS {
        let pgid = g.load(Ordering::Acquire);
        if pgid > 0 {
            signal_group(pgid as u32, sig);
        }
    }
    // SAFETY: signal 与 raise 是 async-signal-safe。处理函数返回后，重新发出的信号按默认动作结束本进程
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// 子进程不在本进程的进程组里，Claude Code 取消上一次运行时发给整个进程组的 SIGTERM 到不了它们。
/// 本进程收到 SIGTERM、SIGINT、SIGHUP 时先转发给运行中的子进程组，再按默认动作结束；原本被忽略的信号保持忽略
fn forward_termination() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: sigaction 结构按零初始化后填写；处理函数只调用 async-signal-safe 的函数
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                assert_eq!(libc::sigaction(sig, std::ptr::null(), &mut old), 0, "读取信号 {sig} 的处理方式失败");
                if old.sa_sigaction != libc::SIG_DFL {
                    continue;
                }
                let mut act: libc::sigaction = std::mem::zeroed();
                act.sa_sigaction = forward_signal as *const () as libc::sighandler_t;
                act.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut act.sa_mask);
                assert_eq!(libc::sigaction(sig, &act, std::ptr::null_mut()), 0, "设置信号 {sig} 的处理函数失败");
            }
        }
    });
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "子进程超时")
}

fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open 只创建引用该进程的 fd；成功时 fd 归调用方所有
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd 是刚创建、未被其他对象持有的有效 fd
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: 只修改本进程持有的管道 fd 的标志
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// 读一块已就绪的数据：`Ok(Some(0))` 为 EOF，`Ok(None)` 表示被信号打断、下一轮重试
fn read_ready(r: &mut impl Read, buf: &mut [u8]) -> io::Result<Option<usize>> {
    match r.read(buf) {
        Ok(n) => Ok(Some(n)),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
        Err(e) => Err(e),
    }
}

/// 把 `input[*written..]` 写入非阻塞的 stdin，可能只写入一部分。返回是否不用再写：已写完，或子进程已关闭读端
fn feed(w: &mut impl Write, input: &[u8], written: &mut usize) -> io::Result<bool> {
    match w.write(&input[*written..]) {
        Ok(n) => *written += n,
        // 子进程不读 stdin 就退出时忽略，与 Node execSync 一致
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(true),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
        Err(e) => return Err(e),
    }
    Ok(*written >= input.len())
}

/// 用 poll 同时写 stdin、读 stdout 与 stderr、等待子进程退出（pidfd，不回收），直到子进程退出且输出管道都关闭。
/// 返回收集的 stderr 与 stdout 是否超出上限
fn pump(child: &mut Child, opts: &Options, deadline: Option<Instant>, on_stdout: &mut dyn FnMut(&[u8])) -> io::Result<(Vec<u8>, bool)> {
    let pid = child.id();
    let pidfd = pidfd_open(pid)?;
    let input = opts.input.unwrap_or_default();
    let mut stdin = child.stdin.take().filter(|_| !input.is_empty());
    if let Some(s) = &stdin {
        set_nonblocking(s.as_raw_fd())?;
    }
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut err = Vec::new();
    let (mut written, mut received) = (0, 0);
    let (mut exited, mut overflowed) = (false, false);
    let mut buf = [0u8; 8192];
    while stdout.is_some() || stderr.is_some() || !exited {
        let wait_ms = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    return Err(timed_out());
                }
                (d - now).as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
            }
            None => -1,
        };
        // 负的 fd 被 poll 忽略
        let poll_fd = |fd: Option<i32>, events| libc::pollfd { fd: fd.unwrap_or(-1), events, revents: 0 };
        let mut fds = [
            poll_fd(stdout.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
            poll_fd(stderr.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
            poll_fd(stdin.as_ref().map(AsRawFd::as_raw_fd), libc::POLLOUT),
            poll_fd((!exited).then(|| pidfd.as_raw_fd()), libc::POLLIN),
        ];
        // SAFETY: fds 是有效的 pollfd 数组
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[0].revents != 0
            && let Some(r) = &mut stdout
            && let Some(n) = read_ready(r, &mut buf)?
        {
            received += n;
            if n == 0 {
                stdout = None;
            } else if opts.max_stdout.is_some_and(|max| received > max) {
                signal_group(pid, libc::SIGTERM);
                stdout = None;
                overflowed = true;
            } else {
                on_stdout(&buf[..n]);
            }
        }
        if fds[1].revents != 0
            && let Some(r) = &mut stderr
            && let Some(n) = read_ready(r, &mut buf)?
        {
            if n == 0 {
                stderr = None;
            } else {
                err.extend_from_slice(&buf[..n]);
            }
        }
        if fds[2].revents != 0
            && let Some(w) = &mut stdin
            && feed(w, input, &mut written)?
        {
            stdin = None;
        }
        if fds[3].revents != 0 {
            exited = true;
        }
    }
    Ok((err, overflowed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TempDir, read_line_when_ready, wait_stopped};

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn capture_and_timeout() {
        let opts = Options { input: Some(b"hello"), ..Options::timeout(Duration::from_secs(5)) };
        let r = capture(&mut sh("cat; echo err >&2"), &opts).unwrap();
        assert!(r.status.success() && !r.overflowed);
        assert_eq!((r.stdout.as_slice(), r.stderr.as_slice()), (&b"hello"[..], &b""[..]));
        let e = capture(Command::new("sleep").arg("5"), &Options::timeout(Duration::from_millis(100))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let r = capture(&mut Command::new("false"), &Options::timeout(Duration::from_secs(5))).unwrap();
        assert!(!r.status.success());
    }

    #[test]
    fn capture_reads_both_pipes_under_one_deadline() {
        // stderr 超过管道缓冲区（64 KiB）时子进程不会因写阻塞而超时
        let opts = Options { stderr: true, ..Options::timeout(Duration::from_secs(5)) };
        let r = capture(&mut sh("head -c 200000 /dev/zero >&2; echo out"), &opts).unwrap();
        assert!(r.status.success());
        assert_eq!((r.stdout.as_slice(), r.stderr.len()), (&b"out\n"[..], 200_000));
        // 后台子孙进程持有管道时，在期限内返回超时
        let started = Instant::now();
        let opts = Options { stderr: true, ..Options::timeout(Duration::from_millis(300)) };
        let e = capture(&mut sh("(sleep 3) & echo out"), &opts).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn lossy_text_replaces_invalid_bytes() {
        assert_eq!(lossy_text(b"ok".to_vec()), "ok");
        assert_eq!(lossy_text(b"\xffok".to_vec()), "\u{FFFD}ok");
    }

    #[test]
    fn timeout_kills_process_group() {
        let dir = TempDir::new("sys-timeout");
        let pid_file = dir.join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let e = run(&mut sh(&script), &Options::timeout(Duration::from_millis(500)), &mut |_| {}).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        wait_stopped(&read_line_when_ready(&pid_file));
    }

    /// /proc/<pid>/stat 进程名之后的第 `n` 个字段（0 为状态，1 为父进程号，3 为会话号）
    fn stat_field(stat: &str, n: usize) -> String {
        let (_, rest) = stat.rsplit_once(") ").expect("stat 含进程名");
        rest.split(' ').nth(n).expect("stat 字段").to_string()
    }

    #[test]
    fn spawn_detached_starts_new_session() {
        let dir = TempDir::new("sys-detached");
        let (stat, err) = (dir.join("stat"), dir.join("err"));
        let stderr = std::fs::File::create(&err).unwrap();
        let mut cmd = sh("echo err >&2; cat /proc/$$/stat > \"$1\"");
        spawn_detached(cmd.arg("sh").arg(&stat), stderr.into()).unwrap();
        let child = read_line_when_ready(&stat);
        let parent = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert_ne!(stat_field(&child, 3), stat_field(&parent, 3));
        // 执行命令的是孙进程，不是本进程的子进程，结束后不会留在本进程的僵尸进程中
        assert_ne!(stat_field(&child, 1), std::process::id().to_string());
        assert_eq!(read_line_when_ready(&err), "err");
        // 进程组组长不能 setsid：命令不执行，返回错误
        let e = spawn_detached(Command::new("true").process_group(0), Stdio::null()).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EPERM));
        // exec 失败由孙进程经 std 的管道报告
        let e = spawn_detached(&mut Command::new(dir.join("missing")), Stdio::null()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    /// Node maxBuffer 的边界
    #[test]
    fn stdout_limit() {
        let opts = Options { max_stdout: Some(100_000), ..Options::timeout(Duration::from_secs(5)) };
        // 恰好达到上限不算超出
        let r = capture(&mut sh("yes | head -c 100000"), &opts).unwrap();
        assert!(!r.overflowed && r.status.success());
        assert_eq!(r.stdout.len(), 100_000);
        // 多 1 字节即超出，越过上限的数据不收集
        let r = capture(&mut sh("yes | head -c 100001"), &opts).unwrap();
        assert!(r.overflowed && r.stdout.len() <= 100_000);
        // 超出后子进程仍在写：整个进程组收到 SIGTERM，不会卡住
        let started = Instant::now();
        let r = capture(&mut sh("yes; sleep 5"), &opts).unwrap();
        assert!(r.overflowed && r.stdout.len() <= 100_000);
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&r.status), Some(libc::SIGTERM));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn large_stdin() {
        // 超过管道缓冲区（64 KiB）：分多次非阻塞部分写入，同时读回 stdout，不会互相阻塞
        let input: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let opts = Options { input: Some(&input), ..Options::timeout(Duration::from_secs(5)) };
        let r = capture(&mut Command::new("cat"), &opts).unwrap();
        assert!(r.status.success());
        assert!(r.stdout == input);
        // 子进程不读 stdin 就退出：写端收到 BrokenPipe，按写完处理
        let r = capture(&mut sh("exit 3"), &opts).unwrap();
        assert_eq!(r.status.code(), Some(3));
        let r = capture(&mut sh("head -c 10"), &opts).unwrap();
        assert_eq!(r.stdout, &input[..10]);
    }

    /// 每次最多接受 `chunk` 字节，按 `script` 依次返回错误
    struct Pipe {
        chunk: usize,
        script: Vec<io::ErrorKind>,
        data: Vec<u8>,
    }

    impl Write for Pipe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.script.is_empty() {
                return Err(self.script.remove(0).into());
            }
            let n = buf.len().min(self.chunk);
            self.data.extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn feed_partial_writes() {
        use io::ErrorKind::{BrokenPipe, Interrupted, PermissionDenied, WouldBlock};
        let input = b"0123456789";
        let mut p = Pipe { chunk: 4, script: vec![WouldBlock, Interrupted], data: Vec::new() };
        let mut written = 0;
        let mut rounds = 0;
        while !feed(&mut p, input, &mut written).unwrap() {
            rounds += 1;
        }
        // 两次暂时不可写，三次部分写入
        assert_eq!((rounds, written, p.data.as_slice()), (4, 10, &input[..]));
        let mut p = Pipe { chunk: 4, script: vec![BrokenPipe], data: Vec::new() };
        let mut written = 0;
        assert!(feed(&mut p, input, &mut written).unwrap());
        let mut p = Pipe { chunk: 4, script: vec![PermissionDenied], data: Vec::new() };
        assert_eq!(feed(&mut p, input, &mut 0).unwrap_err().kind(), PermissionDenied);
    }

    /// 本进程被 SIGTERM 结束时，转发给运行中的子进程组：在子测试进程中运行不会自己结束的命令，父测试向它发 SIGTERM
    #[test]
    fn termination_reaches_child_group() {
        const ENV: &str = "STATUSLINE_SYS_FORWARD_PID_FILE";
        if let Some(pid_file) = std::env::var_os(ENV) {
            let script = format!("sleep 30 & echo $! > '{}'; wait", Path::new(&pid_file).display());
            let r = run(&mut sh(&script), &Options::default(), &mut |_| {});
            panic!("子进程应被 SIGTERM 结束: {:?}", r.map(|e| e.status));
        }
        let dir = TempDir::new("sys-forward");
        let pid_file = dir.join("pid");
        let mut test = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sys::tests::termination_reaches_child_group", "--test-threads=1"])
            .env(ENV, &pid_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let sleep_pid = read_line_when_ready(&pid_file);
        // SAFETY: 向自己启动的子测试进程发信号
        unsafe {
            libc::kill(test.id() as libc::pid_t, libc::SIGTERM);
        }
        let status = test.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
        wait_stopped(&sleep_pid);
    }

    #[test]
    fn termination_during_registration() {
        const ENV: &str = "STATUSLINE_TEST_REGISTER_PID";
        if let Some(pid_file) = std::env::var_os(ENV) {
            forward_termination();
            let slot = GroupSlot::reserve().unwrap();
            let mut child = Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
            std::fs::write(pid_file, format!("{}\n", child.id())).unwrap();
            // SAFETY: 在独立测试进程中精确模拟另一个线程在登记前收到终止信号。
            std::thread::spawn(|| unsafe { libc::raise(libc::SIGTERM) }).join().unwrap();
            slot.register(child.id());
            child.wait().unwrap();
            panic!("登记后应立即终止");
        }
        let dir = TempDir::new("sys-register");
        let pid_file = dir.join("pid");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sys::tests::termination_during_registration", "--test-threads=1"])
            .env(ENV, &pid_file)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
        wait_stopped(&read_line_when_ready(&pid_file));
    }

    #[test]
    fn passwd_home_lookup() {
        let text = b"root:x:0:0:root:/root:/bin/sh\nbad:x:7:7\nrel:x:8:8::home/rel:/bin/sh\nu:x:1000:1000:U,,,:/home/u:/bin/zsh\n";
        assert_eq!(passwd_lookup(text, 0), Some(PathBuf::from("/root")));
        assert_eq!(passwd_lookup(text, 1000), Some(PathBuf::from("/home/u")));
        assert_eq!(passwd_lookup(text, 7), None);
        assert_eq!(passwd_lookup(text, 8), None);
        assert_eq!(passwd_lookup(text, 9), None);
    }

    #[test]
    fn env_dir_must_be_absolute() {
        let dir = |value: Option<&str>| absolute_dir("CODEX_HOME", value.map(OsString::from));
        assert_eq!(dir(None), Ok(None));
        assert_eq!(dir(Some("/data/codex")), Ok(Some(PathBuf::from("/data/codex"))));
        assert_eq!(dir(Some("")), Err("CODEX_HOME 为空".into()));
        assert_eq!(dir(Some("codex")), Err("CODEX_HOME 不是绝对路径: codex".into()));
    }
}
