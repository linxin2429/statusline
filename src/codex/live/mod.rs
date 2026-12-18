// 实时速率：以 TUI 的身份连接共享 App Server，只读订阅当前会话，按最近 5 秒的消息增量估算生成速度。
// window 是速率窗口，session 是观察端线程在一条连接上的协议状态机，protocol 是消息与错误类型。
mod protocol;
mod session;
mod window;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use super::{Log, THREAD_STACK, now, spawn};
use protocol::Error;
pub(super) use window::MIN_SAMPLE;
use window::Window;

const LOG_KIND: &str = "状态栏实时速率";

// 一次读取的实时速率。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Live {
    // 会话不在生成，或样本不足：由状态文字或平均值代替。
    Idle,
    // 观察端连接中断或无法启动。
    Unavailable,
    // tok/s
    Rate(f64),
}

#[derive(Clone, Copy)]
struct Timing {
    lease: f64,
    reconnect: f64,
    rpc_timeout: f64,
    resume_retry: f64,
    // 握手后每次写入的期限。对端停止读取时写入不会无限阻塞，超时按连接失败处理。
    write_timeout: f64,
}

const TIMING: Timing = Timing { lease: 6.0, reconnect: 5.0, rpc_timeout: 3.0, resume_retry: 0.25, write_timeout: 2.0 };

// f64 按位存入原子变量，供状态栏线程和观察端线程共享。
struct Clock(AtomicU64);

impl Clock {
    fn new(value: f64) -> Self {
        Clock(AtomicU64::new(value.to_bits()))
    }

    fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

// 状态栏线程与观察端线程共享的状态。
struct Shared {
    thread_id: String,
    timing: Timing,
    deadline: Clock,
    retry_at: Clock,
    error: AtomicBool,
    window: Mutex<Window>,
    // 去重日志跨连接沿用。不写入 RPC 正文或服务端返回的数据。
    log: Mutex<Log>,
}

impl Shared {
    fn window(&self) -> MutexGuard<'_, Window> {
        self.window.lock().expect("观察端窗口锁")
    }

    fn reset(&self) {
        *self.window() = Window::default();
    }

    // 日志状态在任何时刻都完整，持锁线程 panic 后照常使用。
    fn note(&self, message: Option<String>) {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).report(LOG_KIND, message);
    }

    fn fail(&self, error: &Error) {
        self.unavailable(format!("连接中断 {error}"));
    }

    // 实时速率暂不可用：释放窗口，等待重连间隔后重试。
    fn unavailable(&self, message: String) {
        self.reset();
        self.retry_at.set(now() + self.timing.reconnect);
        self.error.store(true, Ordering::Relaxed);
        self.note(Some(message));
    }

    // 测试用：去掉类别前缀的日志。
    #[cfg(test)]
    fn notes(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.lines.iter().map(|line| line.strip_prefix(LOG_KIND).unwrap().trim_start().to_owned()).collect()
    }
}

pub(super) struct Observer {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Observer {
    fn drop(&mut self) {
        // 关闭速率或淘汰会话后，连接在下次唤醒时按原协议取消订阅。
        self.shared.deadline.set(0.0);
    }
}

impl Observer {
    pub(super) fn new(thread_id: String) -> Self {
        Self::with_timing(thread_id, TIMING)
    }

    // 测试用：不启动观察端线程，可选地放入一段增量。
    #[cfg(test)]
    pub(super) fn hold(&self, delta: Option<(f64, &str)>) {
        self.shared.retry_at.set(f64::INFINITY);
        if let Some((at, text)) = delta {
            self.shared.window().add(at, text);
        }
    }

    fn with_timing(thread_id: String, timing: Timing) -> Self {
        Observer {
            shared: Arc::new(Shared {
                thread_id,
                timing,
                deadline: Clock::new(0.0),
                retry_at: Clock::new(0.0),
                error: AtomicBool::new(false),
                window: Mutex::default(),
                log: Mutex::default(),
            }),
            worker: None,
        }
    }

    // 续租并按需启动观察端线程。busy 表示会话正在生成，只有这时才读取速率窗口。
    pub(super) fn sample(&mut self, socket: &Path, busy: bool, version: &str, now: f64) -> Live {
        let shared = &self.shared;
        shared.deadline.set(now + shared.timing.lease);
        let alive = self.worker.as_ref().is_some_and(|worker| !worker.is_finished());
        if !alive && now >= shared.retry_at.get() {
            self.start(THREAD_STACK, socket, busy, version);
        }
        if !busy {
            return Live::Idle;
        }
        if self.shared.error.load(Ordering::Relaxed) {
            return Live::Unavailable;
        }
        let Some((text, duration)) = self.shared.window().sample(now) else {
            return Live::Idle;
        };
        Live::Rate(crate::tokenizer::count(&text) as f64 / duration)
    }

    // 启动观察端线程。线程 panic 时信息已由默认 hook 写入 stderr。资源不足无法创建线程时与连接失败一样，
    // 显示「实时速率不可用」并在重连间隔后重试。
    fn start(&mut self, stack: usize, socket: &Path, working: bool, version: &str) {
        let (shared, socket, version) = (self.shared.clone(), socket.to_owned(), version.to_owned());
        match spawn("observer", stack, move || session::run(&shared, &socket, working, &version)) {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => {
                self.worker = None;
                self.shared.unavailable(format!("无法创建观察端线程 {error}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle(observer: &Observer) {
        observer.shared.retry_at.set(f64::INFINITY);
    }

    #[test]
    fn dropping_observer_ends_lease() {
        let mut observer = Observer::new("a".into());
        idle(&observer);
        observer.sample(Path::new("/none"), false, "1", now());
        let shared = observer.shared.clone();
        assert!(shared.deadline.get() > now());
        drop(observer);
        assert_eq!(shared.deadline.get(), 0.0);
    }

    #[test]
    fn tokenize_across_delta_boundaries() {
        assert_eq!(crate::tokenizer::count(" test test test"), 3);
        let mut observer = Observer::new("a".into());
        idle(&observer);
        observer.shared.window().add(100.0, " hel");
        observer.shared.window().add(101.4, "lo");
        let version = "1";
        // " hello" 是 1 个 token，样本 1.5 秒。
        assert_eq!(observer.sample(Path::new("/none"), true, version, 101.5), Live::Rate(1.0 / 1.5));
        assert_eq!(observer.sample(Path::new("/none"), false, version, 101.5), Live::Idle);
    }

    #[test]
    fn sample_states() {
        let mut observer = Observer::new("a".into());
        idle(&observer);
        let version = "1";
        assert_eq!(observer.sample(Path::new("/none"), true, version, now()), Live::Idle);
        observer.shared.error.store(true, Ordering::Relaxed);
        assert_eq!(observer.sample(Path::new("/none"), true, version, now()), Live::Unavailable);
        assert_eq!(observer.sample(Path::new("/none"), false, version, now()), Live::Idle);
        assert!(observer.worker.is_none());
    }

    #[test]
    fn worker_started_after_retry_delay() {
        let mut observer = Observer::new("a".into());
        let version = "1.2";
        observer.shared.retry_at.set(now() + 60.0);
        observer.sample(Path::new("/not-present"), true, version, now());
        assert!(observer.worker.is_none());
        observer.shared.retry_at.set(0.0);
        let start = now();
        observer.sample(Path::new("/not-present"), true, version, start);
        assert!((observer.shared.deadline.get() - start - TIMING.lease).abs() < 1e-9);
        observer.worker.take().unwrap().join().unwrap();
        assert_eq!(observer.shared.notes(), ["未连接共享 App Server"]);
        assert!(observer.shared.retry_at.get() > start);
    }

    #[test]
    fn spawn_failure_shows_unavailable() {
        let mut observer = Observer::new("a".into());
        let version = "1";
        // 超出地址空间的栈无法分配，模拟资源不足。
        for _ in 0..2 {
            observer.shared.retry_at.set(0.0);
            observer.start(1 << 47, Path::new("/none"), true, version);
        }
        assert!(observer.worker.is_none());
        assert!(observer.shared.retry_at.get() > now());
        let notes = observer.shared.notes();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("无法创建观察端线程 "), "{notes:?}");
        assert_eq!(observer.sample(Path::new("/none"), true, version, now()), Live::Unavailable);
        assert!(observer.worker.is_none());
    }
}
