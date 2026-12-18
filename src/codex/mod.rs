// Codex MCP 状态栏：每个工作目录一个进程，经 stdio 提供状态栏资源，自己观察会话并分词。
// mcp 是 JSON-RPC 与参数校验，snapshot 校验快照并转换为统一数据，status 渲染并生成 UI 树，
// config 缓存配置，average、live 是速率的数据来源，tree 把渲染出的 ANSI 行转换为 UI 树。
mod average;
mod config;
mod live;
mod mcp;
mod snapshot;
mod status;
mod tree;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use average::TurnRate;
use live::Observer;

use crate::claude::{paths, widgets::git};

const SOCKET: &str = "app-server-control/app-server-control.sock";
// 平均值状态与观察端合并为一项，按会话保留最近使用的若干项。
const SESSIONS: usize = 12;
// 观察端线程的栈大小。
pub(crate) const THREAD_STACK: usize = 256 * 1024;
const USAGE: &str = "用法: statusline codex [--config <配置文件路径>]";

/// `args` 是 `codex` 之后的参数
pub fn run(args: Vec<OsString>) -> ExitCode {
    let mut state = match start(args) {
        Ok(state) => state,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    match serve(&mut state, io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("状态栏 stdio 失败 {error}");
            ExitCode::FAILURE
        }
    }
}

/// 解析参数、确定 CODEX_HOME 与主目录（配置和 widget 缓存在主目录下）
fn start(args: Vec<OsString>) -> Result<State, String> {
    let config = config_arg(args)?;
    let home = codex_home()?;
    paths::init_home()?;
    let settings = match config {
        Some(path) => paths::absolute(&path).map_err(|e| format!("无法解析配置路径 {}: {e}", path.display()))?,
        None => paths::default_settings_path(),
    };
    Ok(State::new(home, settings))
}

/// 唯一的选项 `--config <路径>`；路径可以不是 UTF-8
fn config_arg(args: Vec<OsString>) -> Result<Option<PathBuf>, String> {
    let mut args = args.into_iter();
    match (args.next(), args.next(), args.next()) {
        (None, _, _) => Ok(None),
        (Some(flag), Some(path), None) if flag == "--config" => Ok(Some(path.into())),
        (Some(flag), None, _) if flag == "--config" => Err(format!("--config 需要配置文件路径\n{USAGE}")),
        _ => Err(USAGE.into()),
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
    rates: Rates,
    git: Lru<Option<String>, git::Cache>,
    log: Log,
    config: config::Cached<config::Loaded>,
}

struct Rates {
    home: PathBuf,
    socket: PathBuf,
    sessions: Lru<String, Session>,
}

impl State {
    /// `home` 是 CODEX_HOME，`settings` 是 ccstatusline 配置文件的绝对路径
    fn new(home: PathBuf, settings: PathBuf) -> Self {
        let rates = Rates { socket: home.join(SOCKET), home, sessions: Lru::new(SESSIONS) };
        State { rates, git: Lru::new(SESSIONS), log: Log::default(), config: config::Cached::new(settings) }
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
    // starting 与新版 Codex 增加的状态，取原文，状态在这些值之间变化时同样能识别。
    Other(String),
}

impl AgentState {
    pub(crate) fn parse(state: &str) -> Self {
        match state {
            "ready" => AgentState::Ready,
            "working" => AgentState::Working,
            "thinking" => AgentState::Thinking,
            "waiting" => AgentState::Waiting,
            other => AgentState::Other(other.to_owned()),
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
    use serde_json::Value;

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
        assert_eq!(AgentState::parse("working"), AgentState::Working);
        assert!(AgentState::parse("waiting").busy());
        assert!(!AgentState::parse("ready").busy());
        assert!(!AgentState::parse("starting").busy());
        assert_ne!(AgentState::parse("starting"), AgentState::parse("compacting"));
    }

    #[test]
    fn config_argument() {
        let parse = |args: &[&str]| config_arg(args.iter().map(OsString::from).collect());
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["--config", "a.json"]), Ok(Some(PathBuf::from("a.json"))));
        assert_eq!(parse(&["--config"]), Err(format!("--config 需要配置文件路径\n{USAGE}")));
        for args in [&["--config", "a", "b"][..], &["--verbose"], &["a.json"], &["--version"]] {
            assert_eq!(parse(args), Err(USAGE.into()), "{args:?}");
        }
        // 路径不要求是 UTF-8
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(b"a\xff.json".to_vec());
        assert_eq!(config_arg(vec!["--config".into(), path.clone()]), Ok(Some(path.into())));
    }

    #[test]
    fn stdio_lines() {
        let mut state = State::new(PathBuf::from("/nonexistent"), PathBuf::from("/nonexistent/settings.json"));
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
