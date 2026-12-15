// Codex MCP 状态栏：每个工作目录一个进程，经 stdio 提供状态栏资源，自己观察会话并分词。
// mcp 是 JSON-RPC 与参数校验，status 由快照组装状态树，git、average、live 是各项的数据来源，py 是 Python 值语义。
mod average;
mod git;
mod live;
mod mcp;
mod py;
mod status;
mod tree;

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use serde_json::Value;

use average::TurnRate;
use live::Observer;

const SOCKET: &str = "app-server-control/app-server-control.sock";
// 平均值状态与观察端合并为一项，按会话保留最近使用的若干项。
const SESSIONS: usize = 12;
// 后台线程（gh 查询、观察端）的栈大小。
pub(crate) const THREAD_STACK: usize = 256 * 1024;

pub fn run() -> ExitCode {
    let home = match codex_home() {
        Ok(home) => home,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let mut state = State::new(home);
    match serve(&mut state, io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("状态栏 stdio 失败 {error}");
            ExitCode::FAILURE
        }
    }
}

fn codex_home() -> Result<PathBuf, String> {
    match crate::sys::env_absolute_dir("CODEX_HOME")? {
        Some(home) => Ok(home),
        None => Ok(crate::sys::home_dir()?.join(".codex")),
    }
}

fn serve(state: &mut State, mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if let Some(response) = mcp::handle(state, &line) {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

// 进程内单调时钟的秒数。
pub(crate) fn now() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

// 以给定栈大小启动命名的后台线程。资源不足时返回错误，由调用方显示为不可用。
pub(crate) fn spawn<T: Send + 'static>(name: &str, stack: usize, f: impl FnOnce() -> T + Send + 'static) -> io::Result<JoinHandle<T>> {
    thread::Builder::new().name(name.into()).stack_size(stack).spawn(f)
}

pub(crate) struct State {
    home: PathBuf,
    socket: PathBuf,
    log: Log,
    sessions: Lru<String, Session>,
    repos: git::RepoCache,
}

impl State {
    fn new(home: PathBuf) -> Self {
        State { socket: home.join(SOCKET), home, log: Log::default(), sessions: Lru::new(SESSIONS), repos: git::RepoCache::new() }
    }
}

// 每个会话的平均值状态和观察端。
pub(crate) struct Session {
    turn: TurnRate,
    live: Observer,
}

impl Session {
    fn new(id: &str) -> Self {
        Session { turn: TurnRate::new(id.to_owned()), live: Observer::new(id.to_owned()) }
    }
}

// 快照中的 thread.agent.state。
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum AgentState {
    Ready,
    Working,
    Thinking,
    Waiting,
    // 其他状态只用于比较：字符串取原文，非字符串取 JSON 文本，状态在未知值之间变化时同样能识别。
    Other(String),
}

impl AgentState {
    pub(crate) fn parse(value: &Value) -> Self {
        match value.as_str() {
            Some("ready") => AgentState::Ready,
            Some("working") => AgentState::Working,
            Some("thinking") => AgentState::Thinking,
            Some("waiting") => AgentState::Waiting,
            Some(other) => AgentState::Other(other.to_owned()),
            None => AgentState::Other(value.to_string()),
        }
    }

    // 正在生成：观察端显示实时速率，状态栏显示状态文字而不是平均值。
    pub(crate) fn busy(&self) -> bool {
        matches!(self, AgentState::Working | AgentState::Thinking | AgentState::Waiting)
    }
}

// 写入 stderr 的去重日志：每类问题只在原因变化时记录一次，恢复正常后再出现时重新记录，避免每秒刷新重复写日志。
#[derive(Default)]
pub(crate) struct Log {
    last: HashMap<&'static str, String>,
    #[cfg(test)]
    pub(crate) lines: Vec<String>,
}

impl Log {
    // message 为 None 表示该类问题已恢复。
    pub(crate) fn report(&mut self, kind: &'static str, message: Option<String>) {
        match message {
            None => {
                self.last.remove(kind);
            }
            Some(message) => {
                if self.last.get(kind) == Some(&message) {
                    return;
                }
                eprintln!("{kind} {message}");
                #[cfg(test)]
                self.lines.push(format!("{kind} {message}"));
                self.last.insert(kind, message);
            }
        }
    }

    // 成功时清除该类问题，失败时记录原因。
    pub(crate) fn track<T, E: ToString>(&mut self, kind: &'static str, result: Result<T, E>) -> Option<T> {
        match result {
            Ok(value) => {
                self.report(kind, None);
                Some(value)
            }
            Err(error) => {
                self.report(kind, Some(error.to_string()));
                None
            }
        }
    }
}

// 容量很小的 LRU，命中时移到末尾，满时淘汰开头一项。
pub(crate) struct Lru<K, V> {
    entries: Vec<(K, V)>,
    capacity: usize,
}

impl<K, V> Lru<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Lru { entries: Vec::new(), capacity }
    }

    // 查找一项并移到末尾；没有时用 make 创建，只在未命中时分配键。
    pub(crate) fn get_or_insert_with(&mut self, matches: impl Fn(&K) -> bool, make: impl FnOnce() -> (K, V)) -> &mut V {
        match self.entries.iter().position(|(key, _)| matches(key)) {
            Some(index) => self.entries[index..].rotate_left(1),
            None => {
                if self.entries.len() == self.capacity {
                    self.entries.remove(0);
                }
                self.entries.push(make());
            }
        }
        let last = self.entries.len() - 1;
        &mut self.entries[last].1
    }

    #[cfg(test)]
    pub(crate) fn insert(&mut self, key: K, value: V)
    where
        K: PartialEq,
    {
        self.entries.retain(|(k, _)| *k != key);
        self.get_or_insert_with(|_| false, || (key, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_least_recent() {
        let mut lru = Lru::new(2);
        lru.insert(1, "a");
        lru.insert(2, "b");
        assert_eq!(*lru.get_or_insert_with(|k| *k == 1, || unreachable!()), "a");
        lru.insert(3, "c");
        assert_eq!(*lru.get_or_insert_with(|k| *k == 2, || (2, "new")), "new");
        let keys: Vec<i32> = lru.entries.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, [3, 2]);
    }

    #[test]
    fn report_once_per_reason() {
        let mut log = Log::default();
        for _ in 0..3 {
            log.report("类", Some("原因".into()));
        }
        log.report("其他", Some("原因".into()));
        log.report("类", None);
        log.report("类", Some("原因".into()));
        assert_eq!(log.lines, ["类 原因", "其他 原因", "类 原因"]);
        assert_eq!(log.track("类", Ok::<_, String>(1)), Some(1));
        assert_eq!(log.track("类", Err::<(), _>("原因")), None);
        assert_eq!(log.lines.len(), 4);
    }

    #[test]
    fn agent_states() {
        assert_eq!(AgentState::parse(&"working".into()), AgentState::Working);
        assert!(AgentState::parse(&"waiting".into()).busy());
        assert!(!AgentState::parse(&"ready".into()).busy());
        // 非字符串状态取 JSON 文本，不会与任何状态名相同。
        assert_eq!(AgentState::parse(&serde_json::json!(["ready"])), AgentState::Other(r#"["ready"]"#.into()));
        assert_ne!(AgentState::parse(&serde_json::json!(1)), AgentState::parse(&serde_json::json!(2)));
    }

    #[test]
    fn stdio_lines() {
        let mut state = State::new(PathBuf::from("/nonexistent"));
        let input = b"not json\n{\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}";
        let mut output = Vec::new();
        serve(&mut state, &input[..], &mut output).unwrap();
        let responses: Vec<Value> =
            output.split(|&b| b == b'\n').filter(|line| !line.is_empty()).map(|line| serde_json::from_slice(line).unwrap()).collect();
        assert_eq!(responses.len(), 2);
        assert_eq!((&responses[0]["id"], &responses[0]["error"]["code"]), (&Value::Null, &(-32700).into()));
        assert_eq!((&responses[1]["id"], &responses[1]["result"]), (&9.into(), &serde_json::json!({})));
    }
}
