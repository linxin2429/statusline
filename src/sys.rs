// 两种模式共用的底层系统调用。可执行文件静态链接 glibc，这里不调用任何依赖 NSS 的函数。

use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, ExitStatus, Stdio};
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

/// `$HOME`；未设置时为空串（静态 glibc 下不能查 passwd）
pub fn home_dir() -> String {
    std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()).unwrap_or_default()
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
    pub stderr: Vec<u8>,
}

impl Captured {
    /// 退出码为 0 时的 stdout（UTF-8 有损解码）
    pub fn stdout_if_success(&self) -> Option<String> {
        self.status.success().then(|| String::from_utf8_lossy(&self.stdout).into_owned())
    }
}

/// 运行命令并收集 stdout/stderr。`input` 写入 stdin 后关闭（None 时 stdin 为 /dev/null）；
/// 超过 `timeout` 时杀掉子进程并返回 `ErrorKind::TimedOut`。单线程实现：用 poll 同时读写三个管道。
pub fn run_capture(cmd: &mut Command, input: Option<&[u8]>, timeout: Duration) -> io::Result<Captured> {
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let result = pump(&mut child, input.unwrap_or_default(), Instant::now() + timeout);
    match result {
        Ok((stdout, stderr)) => Ok(Captured { status: child.wait()?, stdout, stderr }),
        Err(e) => {
            // 超时或读写失败：结束子进程并回收，返回原始错误
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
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

fn pump(child: &mut Child, input: &[u8], deadline: Instant) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("stdout 已设为管道");
    let mut stderr = child.stderr.take().expect("stderr 已设为管道");
    if let Some(s) = &stdin {
        set_nonblocking(s.as_raw_fd())?;
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_open, mut err_open) = (true, true);
    let mut written = 0;
    if input.is_empty() {
        stdin = None;
    }
    let mut buf = [0u8; 8192];
    while out_open || err_open {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "子进程超时"));
        }
        let mut fds = Vec::with_capacity(3);
        if out_open {
            fds.push(libc::pollfd { fd: stdout.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        if err_open {
            fds.push(libc::pollfd { fd: stderr.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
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
            if out_open && p.fd == stdout.as_raw_fd() {
                let n = stdout.read(&mut buf)?;
                if n == 0 { out_open = false } else { out.extend_from_slice(&buf[..n]) }
            } else if err_open && p.fd == stderr.as_raw_fd() {
                let n = stderr.read(&mut buf)?;
                if n == 0 { err_open = false } else { err.extend_from_slice(&buf[..n]) }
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
        assert_eq!(r.stderr, b"err\n");
        let e = run_capture(Command::new("sleep").arg("5"), None, Duration::from_millis(100)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let r = run_capture(&mut Command::new("false"), None, Duration::from_secs(5)).unwrap();
        assert_eq!(r.stdout_if_success(), None);
    }
}
