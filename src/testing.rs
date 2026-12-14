// 全仓单元测试共用的支持代码：临时目录、可执行脚本与串行锁、等待子进程、TZ 锁。

use std::ops::Deref;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 新建的空临时目录 `statusline-<tag>-<pid>-<序号>`，离开作用域时删除（断言失败展开时也删除）
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let id = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("statusline-{tag}-{}-{id}", std::process::id()));
        // 已存在说明有同名残留，不复用
        std::fs::create_dir(&path).unwrap_or_else(|e| panic!("创建临时目录 {} 失败: {e}", path.display()));
        TempDir(path)
    }

    /// 写入目录下的 `rel`（自动创建上级目录），返回完整路径
    pub fn write(&self, rel: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().expect("临时目录下的路径有上级")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // 已在展开时不再 panic（会直接 abort），否则删除失败按测试失败报告
        if let Err(e) = std::fs::remove_dir_all(&self.0)
            && !std::thread::panicking()
        {
            panic!("删除临时目录 {} 失败: {e}", self.0.display());
        }
    }
}

/// 写入可执行的 sh 脚本。运行它的测试要先取得 [`serial`]
pub fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn lock(mutex: &'static Mutex<()>) -> MutexGuard<'static, ()> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 写脚本的同时并行测试 fork 出的子进程会短暂持有写入句柄，exec 报 ETXTBSY。运行新写入的可执行文件的测试依次运行
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    lock(&LOCK)
}

/// 用到指定时区（会临时修改 TZ）或本地时区（经 localtime_r 读 TZ）的用例都先取得这把锁
pub fn tz_lock() -> MutexGuard<'static, ()> {
    static TZ_LOCK: Mutex<()> = Mutex::new(());
    lock(&TZ_LOCK)
}

/// 进程仍在运行（不存在或已成僵尸都算结束）
fn running(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z')))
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
