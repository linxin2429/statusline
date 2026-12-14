// 两种模式共用的底层系统调用。可执行文件静态链接 glibc，这里不调用任何依赖 NSS 的函数。

use std::ffi::{CString, OsStr};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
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

/// 子进程的执行结果
#[derive(Debug)]
pub struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// 只有 `run_capture_all` 收集，其他情况为空
    pub stderr: Vec<u8>,
}

/// 运行命令并收集 stdout，stderr 丢弃。`input` 写入 stdin 后关闭（None 时 stdin 为 /dev/null）。
/// 读写管道与等待退出共用一个期限 `timeout`，超过时杀掉子进程并返回 `ErrorKind::TimedOut`
pub fn run_capture(cmd: &mut Command, input: Option<&[u8]>, timeout: Duration) -> io::Result<Captured> {
    run(cmd, input, false, timeout)
}

/// 运行命令并收集 stdout 与 stderr，stdin 为 /dev/null。期限同 `run_capture`
pub fn run_capture_all(cmd: &mut Command, timeout: Duration) -> io::Result<Captured> {
    run(cmd, None, true, timeout)
}

fn run(cmd: &mut Command, input: Option<&[u8]>, stderr: bool, timeout: Duration) -> io::Result<Captured> {
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(if stderr {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let deadline = Instant::now() + timeout;
    let mut child = cmd.spawn()?;
    let result = pump(&mut child, input.unwrap_or_default(), deadline)
        .and_then(|(stdout, stderr)| Ok(Captured { status: wait_until(&mut child, deadline)?, stdout, stderr }));
    if result.is_err() {
        // 超时或读写失败：结束子进程并回收，返回原始错误。后台子孙进程仍持有管道时不再等待
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "子进程超时")
}

/// 管道都已关闭后等待子进程退出，最多等到 deadline
fn wait_until(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(timed_out());
        }
        std::thread::sleep(pause.min(deadline - now));
        pause = (pause * 2).min(Duration::from_millis(20));
    }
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

/// 管道读到的一块数据并入 sink；读到 EOF 时关闭管道
fn drain<R: Read>(pipe: &mut Option<R>, buf: &mut [u8], sink: &mut Vec<u8>) -> io::Result<()> {
    if let Some(r) = pipe {
        match r.read(buf)? {
            0 => *pipe = None,
            n => sink.extend_from_slice(&buf[..n]),
        }
    }
    Ok(())
}

/// 用 poll 同时写 stdin、读 stdout 与 stderr（已设为管道的），直到输出管道都关闭或超过 deadline
fn pump(child: &mut Child, input: &[u8], deadline: Instant) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut stdin = child.stdin.take().filter(|_| !input.is_empty());
    if let Some(s) = &stdin {
        set_nonblocking(s.as_raw_fd())?;
    }
    let mut stdout: Option<ChildStdout> = child.stdout.take();
    let mut stderr: Option<ChildStderr> = child.stderr.take();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut written = 0;
    let mut buf = [0u8; 8192];
    while stdout.is_some() || stderr.is_some() {
        let now = Instant::now();
        if now >= deadline {
            return Err(timed_out());
        }
        let out_fd = stdout.as_ref().map(AsRawFd::as_raw_fd);
        let err_fd = stderr.as_ref().map(AsRawFd::as_raw_fd);
        let mut fds = Vec::with_capacity(3);
        fds.extend(out_fd.into_iter().chain(err_fd).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }));
        if let Some(s) = &stdin {
            fds.push(libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLOUT, revents: 0 });
        }
        let wait_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: fds 是有效的 pollfd 数组
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms.max(1)) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        for p in &fds {
            if p.revents == 0 {
                continue;
            }
            if Some(p.fd) == out_fd {
                drain(&mut stdout, &mut buf, &mut out)?;
            } else if Some(p.fd) == err_fd {
                drain(&mut stderr, &mut buf, &mut err)?;
            } else if let Some(s) = &mut stdin {
                match s.write(&input[written..]) {
                    Ok(n) => written += n,
                    // 子进程不读 stdin 就退出时忽略，与 Node execSync 一致
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => written = input.len(),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                if written >= input.len() {
                    stdin = None;
                }
            }
        }
    }
    Ok((out, err))
}

#[cfg(test)]
mod tests {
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
    fn passwd_home_lookup() {
        let text = b"root:x:0:0:root:/root:/bin/sh\nbad:x:7:7\nrel:x:8:8::home/rel:/bin/sh\nu:x:1000:1000:U,,,:/home/u:/bin/zsh\n";
        assert_eq!(passwd_lookup(text, 0), Some(PathBuf::from("/root")));
        assert_eq!(passwd_lookup(text, 1000), Some(PathBuf::from("/home/u")));
        assert_eq!(passwd_lookup(text, 7), None);
        assert_eq!(passwd_lookup(text, 8), None);
        assert_eq!(passwd_lookup(text, 9), None);
    }
}
