// 两种模式共用的底层系统调用。可执行文件静态链接 glibc，这里不调用任何依赖 NSS 的函数。

use std::ffi::{CString, OsStr};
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

/// 主目录：`HOME`；未设置时取 /etc/passwd 中当前 uid 的家目录。
/// `HOME` 为空或不是绝对路径时报错：相对路径会让配置、凭据和缓存落到进程当前目录（通常是项目目录）
pub fn home_dir() -> Result<PathBuf, String> {
    let Some(home) = std::env::var_os("HOME") else {
        return passwd_home();
    };
    let home = PathBuf::from(home);
    if home.as_os_str().is_empty() {
        return Err("HOME 为空".into());
    }
    if !home.is_absolute() {
        return Err(format!("HOME 不是绝对路径: {}", home.display()));
    }
    Ok(home)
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
    /// 收集 stderr；否则丢弃
    pub stderr: bool,
    /// stdout 累计超过此字节数时（Node 的 maxBuffer）向进程组发 SIGTERM、不再读取 stdout，继续等待退出；
    /// 越过上限的那块数据不交给回调
    pub max_stdout: Option<usize>,
    /// 读写管道与等待退出共用的期限，None 为不限时
    pub timeout: Option<Duration>,
}

/// 子进程退出后的结果
pub struct Exit {
    pub status: ExitStatus,
    /// 只有 `Options::stderr` 时收集
    pub stderr: Vec<u8>,
    /// stdout 超过了 `Options::max_stdout`
    pub overflowed: bool,
}

/// 收集 stdout 的执行结果
#[derive(Debug)]
pub struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// 只有 `run_capture_all` 收集，其他情况为空
    pub stderr: Vec<u8>,
}

/// 运行命令并收集 stdout，stderr 丢弃。`input` 写入 stdin 后关闭（None 时 stdin 为 /dev/null）。期限见 `run`
pub fn run_capture(cmd: &mut Command, input: Option<&[u8]>, timeout: Duration) -> io::Result<Captured> {
    capture(cmd, &Options { input, timeout: Some(timeout), ..Options::default() })
}

/// 运行命令并收集 stdout 与 stderr，stdin 为 /dev/null。期限见 `run`
pub fn run_capture_all(cmd: &mut Command, timeout: Duration) -> io::Result<Captured> {
    capture(cmd, &Options { stderr: true, timeout: Some(timeout), ..Options::default() })
}

fn capture(cmd: &mut Command, opts: &Options) -> io::Result<Captured> {
    let mut stdout = Vec::new();
    let exit = run(cmd, opts, &mut |chunk| stdout.extend_from_slice(chunk))?;
    Ok(Captured { status: exit.status, stdout, stderr: exit.stderr })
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

/// 子进程测试的辅助函数：后台进程把自己的 pid 写入文件，测试确认它已结束
#[cfg(test)]
pub mod testing {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// 进程仍在运行（不存在或已成僵尸都算结束）
    fn running(pid: &str) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| s.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z')))
    }

    /// 等待文件写入一整行，返回去掉换行的内容
    pub fn read_line_when_ready(path: &Path) -> String {
        let started = Instant::now();
        loop {
            if let Ok(s) = std::fs::read_to_string(path)
                && let Some(line) = s.strip_suffix('\n')
            {
                return line.to_string();
            }
            assert!(started.elapsed() < Duration::from_secs(5), "{} 未写入", path.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 等待进程结束，最多 2 秒
    pub fn wait_stopped(pid: &str) {
        let started = Instant::now();
        while running(pid) {
            assert!(started.elapsed() < Duration::from_secs(2), "进程 {pid} 未结束");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 新建空的临时目录
    pub fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("statusline-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{read_line_when_ready, temp_dir, wait_stopped};
    use super::*;

    #[test]
    fn capture_and_timeout() {
        let r = run_capture(Command::new("sh").args(["-c", "cat; echo err >&2"]), Some(b"hello"), Duration::from_secs(5)).unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, b"hello");
        let e = run_capture(Command::new("sleep").arg("5"), None, Duration::from_millis(100)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let r = run_capture(&mut Command::new("false"), None, Duration::from_secs(5)).unwrap();
        assert!(!r.status.success());
    }

    #[test]
    fn capture_all_reads_both_pipes_under_one_deadline() {
        // stderr 超过管道缓冲区（64 KiB）时子进程不会因写阻塞而超时
        let script = "head -c 200000 /dev/zero >&2; echo out";
        let r = run_capture_all(Command::new("sh").args(["-c", script]), Duration::from_secs(5)).unwrap();
        assert!(r.status.success());
        assert_eq!((r.stdout.as_slice(), r.stderr.len()), (&b"out\n"[..], 200_000));
        // 后台子孙进程持有管道时，在期限内返回超时
        let started = Instant::now();
        let e = run_capture_all(Command::new("sh").args(["-c", "(sleep 3) & echo out"]), Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn timeout_kills_process_group() {
        let dir = temp_dir("sys-timeout");
        let pid_file = dir.join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let opts = Options { timeout: Some(Duration::from_millis(500)), ..Options::default() };
        let e = run(Command::new("sh").args(["-c", &script]), &opts, &mut |_| {}).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        wait_stopped(&read_line_when_ready(&pid_file));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stdout_limit() {
        let mut got = 0;
        let opts = Options { max_stdout: Some(100_000), ..Options::default() };
        let r = run(Command::new("sh").args(["-c", "yes | head -c 100000"]), &opts, &mut |c| got += c.len()).unwrap();
        // 恰好达到上限不算超出
        assert!(!r.overflowed && r.status.success());
        assert_eq!(got, 100_000);
        let mut got = 0;
        let opts = Options { max_stdout: Some(100_000), timeout: Some(Duration::from_secs(5)), ..Options::default() };
        let started = Instant::now();
        let r = run(Command::new("sh").args(["-c", "yes; sleep 5"]), &opts, &mut |c| got += c.len()).unwrap();
        // 超出时整个进程组收到 SIGTERM，越过上限的数据不交给回调
        assert!(r.overflowed);
        assert!(got <= 100_000);
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&r.status), Some(libc::SIGTERM));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn large_stdin() {
        // 超过管道缓冲区（64 KiB）：分多次非阻塞部分写入，同时读回 stdout，不会互相阻塞
        let input: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let r = run_capture(&mut Command::new("cat"), Some(&input), Duration::from_secs(5)).unwrap();
        assert!(r.status.success());
        assert!(r.stdout == input);
        // 子进程不读 stdin 就退出：写端收到 BrokenPipe，按写完处理
        let r = run_capture(Command::new("sh").args(["-c", "exit 3"]), Some(&input), Duration::from_secs(5)).unwrap();
        assert_eq!(r.status.code(), Some(3));
        let r = run_capture(Command::new("sh").args(["-c", "head -c 10"]), Some(&input), Duration::from_secs(5)).unwrap();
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
            let r = run(Command::new("sh").args(["-c", &script]), &Options::default(), &mut |_| {});
            panic!("子进程应被 SIGTERM 结束: {:?}", r.map(|e| e.status));
        }
        let dir = temp_dir("sys-forward");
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
        std::fs::remove_dir_all(&dir).unwrap();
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
        let dir = temp_dir("sys-register");
        let pid_file = dir.join("pid");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sys::tests::termination_during_registration", "--test-threads=1"])
            .env(ENV, &pid_file)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
        wait_stopped(&read_line_when_ready(&pid_file));
        std::fs::remove_dir_all(dir).unwrap();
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
}
