// Codex MCP 状态栏：每个工作目录一个进程，经 stdio 提供状态栏资源，自己观察会话并分词。
mod average;
mod git;
mod live;
mod mcp;
mod status;

use std::borrow::Borrow;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::Instant;

use serde_json::Value;

const GIT: &str = "/usr/bin/git";
const GH: &str = "/usr/bin/gh";
const SOCKET: &str = "app-server-control/app-server-control.sock";
// 平均值状态与观察端合并为一项，按会话保留最近使用的若干项。
const RATES: usize = 12;
const REPOSITORIES: usize = 16;

pub fn run() -> ExitCode {
    crate::sys::tune_malloc();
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

// 静态链接 glibc 时不能调用 getpwuid 等 NSS 函数，主目录只取 HOME。
fn codex_home() -> Result<PathBuf, &'static str> {
    if let Some(home) = std::env::var_os("CODEX_HOME") {
        return Ok(PathBuf::from(home));
    }
    let home = std::env::var_os("HOME").ok_or("缺少 HOME 和 CODEX_HOME 环境变量")?;
    Ok(Path::new(&home).join(".codex"))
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

pub(crate) struct State {
    home: PathBuf,
    socket: PathBuf,
    git: PathBuf,
    gh: PathBuf,
    reported: HashMap<&'static str, String>,
    rates: Lru<String, status::Rate>,
    repositories: Lru<(String, u64), Option<git::Repository>>,
    pull_requests: Lru<(String, String, u64), Option<Value>>,
    #[cfg(test)]
    log: Vec<String>,
}

impl State {
    fn new(home: PathBuf) -> Self {
        State {
            socket: home.join(SOCKET),
            home,
            git: PathBuf::from(GIT),
            gh: PathBuf::from(GH),
            reported: HashMap::new(),
            rates: Lru::new(RATES),
            repositories: Lru::new(REPOSITORIES),
            pull_requests: Lru::new(REPOSITORIES),
            #[cfg(test)]
            log: Vec::new(),
        }
    }

    // 每类问题只在原因变化时记录一次，避免每秒刷新重复写日志。
    fn report(&mut self, kind: &'static str, message: Option<String>) {
        match message {
            None => {
                self.reported.remove(kind);
            }
            Some(message) => {
                if self.reported.get(kind) == Some(&message) {
                    return;
                }
                eprintln!("{kind} {message}");
                #[cfg(test)]
                self.log.push(format!("{kind} {message}"));
                self.reported.insert(kind, message);
            }
        }
    }
}

// 容量很小的 LRU，命中时移到末尾，满时淘汰开头一项。
pub(crate) struct Lru<K, V> {
    entries: Vec<(K, V)>,
    capacity: usize,
}

impl<K: PartialEq, V> Lru<K, V> {
    fn new(capacity: usize) -> Self {
        Lru {
            entries: Vec::new(),
            capacity,
        }
    }

    fn get<Q: PartialEq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let index = self.entries.iter().position(|(k, _)| k.borrow() == key)?;
        let entry = self.entries.remove(index);
        self.entries.push(entry);
        self.entries.last_mut().map(|(_, v)| v)
    }

    fn insert(&mut self, key: K, value: V) -> &mut V {
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(index);
        } else if self.entries.len() == self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((key, value));
        &mut self.entries.last_mut().expect("刚插入").1
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::ops::Deref;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    // 测试用临时目录，离开作用域时删除。
    pub(crate) struct TempDir(PathBuf);

    impl Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn temp_dir(name: &str) -> TempDir {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let id = COUNT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("statusline-{name}-{}-{id}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        TempDir(path)
    }

    #[test]
    fn lru_evicts_least_recent() {
        let mut lru = Lru::new(2);
        lru.insert(1, "a");
        lru.insert(2, "b");
        assert_eq!(lru.get(&1), Some(&mut "a"));
        lru.insert(3, "c");
        assert!(lru.get(&2).is_none());
        assert!(lru.get(&1).is_some() && lru.get(&3).is_some());
    }

    #[test]
    fn report_once_per_reason() {
        let mut state = State::new(PathBuf::from("/nonexistent"));
        for _ in 0..3 {
            state.report("类", Some("原因".into()));
        }
        state.report("类", None);
        state.report("类", Some("原因".into()));
        assert_eq!(state.log.len(), 2);
    }

    #[test]
    fn stdio_lines() {
        let mut state = State::new(PathBuf::from("/nonexistent"));
        let input = b"not json\n{\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}";
        let mut output = Vec::new();
        serve(&mut state, &input[..], &mut output).unwrap();
        let responses: Vec<Value> = output
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 2);
        assert_eq!(
            (&responses[0]["id"], &responses[0]["error"]["code"]),
            (&Value::Null, &(-32700).into())
        );
        assert_eq!(
            (&responses[1]["id"], &responses[1]["result"]),
            (&9.into(), &serde_json::json!({}))
        );
    }
}
