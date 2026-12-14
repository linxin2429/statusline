// 状态树：由 Codex 传来的状态栏快照生成各项内容。字段缺失与类型错误按所属项处理：
// agent.state、app.cli_version 以及平均值、实时速率相关错误显示为「计时不可用」，其余返回 -32602。
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use serde_json::{Map, Value, json};

use super::average::TurnRate;
use super::live::Observer;
use super::{State, git};

const QUERY_STACK: usize = 256 * 1024;

// -32602 的消息正文：缺失或类型错误的字段路径。
pub(super) struct Invalid(pub String);

fn missing(path: &str) -> Invalid {
    Invalid(format!("缺少 {path}"))
}

fn wrong(path: &str) -> Invalid {
    Invalid(format!("{path} 类型错误"))
}

type Object = Map<String, Value>;

fn object<'a>(value: &'a Value, path: &str) -> Result<&'a Object, Invalid> {
    value.as_object().ok_or_else(|| wrong(path))
}

fn key<'a>(object: &'a Object, name: &str, path: &str) -> Result<&'a Value, Invalid> {
    object.get(name).ok_or_else(|| missing(path))
}

// Python 真值判断。
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// Python 的 int 与 float（bool 也是 int）。
#[derive(Clone, Copy)]
enum Number {
    Int(i128),
    Float(f64),
}

impl Number {
    fn of(value: &Value) -> Option<Number> {
        match value {
            Value::Bool(b) => Some(Number::Int(*b as i128)),
            Value::Number(n) => Some(match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => Number::Int(i.into()),
                (_, Some(u)) => Number::Int(u.into()),
                _ => Number::Float(n.as_f64().expect("JSON 数字")),
            }),
            _ => None,
        }
    }

    fn float(self) -> f64 {
        match self {
            Number::Int(i) => i as f64,
            Number::Float(f) => f,
        }
    }

    fn combine(self, other: Number, int: fn(i128, i128) -> i128, float: fn(f64, f64) -> f64) -> Number {
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => Number::Int(int(a, b)),
            _ => Number::Float(float(self.float(), other.float())),
        }
    }
}

// Python repr(float)：最短往返表示，指数小于 -4 或不小于 16 时用科学计数法。
fn float_repr(x: f64) -> String {
    let sci = format!("{x:e}");
    let (mantissa, exponent) = sci.split_once('e').expect("{:e} 含指数");
    let exponent: i32 = exponent.parse().expect("指数");
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        let body = if point <= 0 {
            format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
        } else if point as usize >= digits.len() {
            format!("{digits}{}.0", "0".repeat(point as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        };
        format!("{sign}{body}")
    } else {
        let tail = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        let mark = if exponent < 0 { '-' } else { '+' };
        format!("{sign}{}{tail}e{mark}{:02}", &digits[..1], exponent.unsigned_abs())
    }
}

// Python str() 对 JSON 值：字符串取原文，数字按 int 或 float 的 repr。
pub(super) fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(_) => match Number::of(value) {
            Some(Number::Int(i)) => i.to_string(),
            Some(Number::Float(f)) => float_repr(f),
            None => unreachable!(),
        },
        other => other.to_string(),
    }
}

// 每个会话的平均值状态和观察端。
pub(super) struct Rate {
    pub(super) turn: TurnRate,
    pub(super) live: Observer,
}

pub(super) fn statusline(state: &mut State, snapshot: &Value, now: f64) -> Result<Value, Invalid> {
    let snapshot = object(snapshot, "state")?;
    let thread = object(key(snapshot, "thread", "thread")?, "thread")?;
    let config = object(key(snapshot, "config", "config")?, "config")?;
    let items = key(config, "statusline_items", "config.statusline_items")?.as_array().ok_or_else(|| wrong("config.statusline_items"))?;
    let model = key(thread, "model", "thread.model")?;
    let usage = key(thread, "usage", "thread.usage")?;
    let model = object(model, "thread.model")?;

    let mut parts: Vec<(&'static str, Value, &'static str)> = Vec::new();
    let mut name: Vec<&str> = Vec::new();
    for (field, value) in [
        ("display_name", Some(key(model, "display_name", "thread.model.display_name")?)),
        ("reasoning_level", model.get("reasoning_level")),
        ("service_tier_display_name", model.get("service_tier_display_name")),
    ] {
        if let Some(value) = value.filter(|v| truthy(v)) {
            name.push(value.as_str().ok_or_else(|| wrong(&format!("thread.model.{field}")))?);
        }
    }
    parts.push(("model-with-reasoning", name.join(" ").into(), "cyan"));

    let usage = object(usage, "thread.usage")?;
    let context = object(key(usage, "context", "thread.usage.context")?, "thread.usage.context")?;
    if let Some(pct) = context.get("used_percentage").filter(|v| !v.is_null()) {
        let pct = Number::of(pct).ok_or_else(|| wrong("thread.usage.context.used_percentage"))?;
        let left = match Number::Int(100).combine(pct, |a, b| a - b, |a, b| a - b) {
            Number::Int(i) => i.to_string(),
            // Python round 是四舍六入五成双，加 0.0 去掉负零。
            Number::Float(f) => format!("{:.0}", f.round_ties_even() + 0.0),
        };
        parts.push(("context-remaining", format!("Context {left}% left").into(), "green"));
    }
    if let Some(total) = usage.get("total").filter(|v| truthy(v)) {
        let total = object(total, "thread.usage.total")?;
        let field = |name: &str| -> Result<Number, Invalid> {
            let path = format!("thread.usage.total.{name}");
            Number::of(key(total, name, &path)?).ok_or_else(|| wrong(&path))
        };
        let used = field("total_input_tokens")?.combine(field("cache_read_input_tokens")?, |a, b| a - b, |a, b| a - b).combine(
            field("output_tokens")?,
            |a, b| a + b,
            |a, b| a + b,
        );
        if used.float() != 0.0 {
            let text = if used.float() >= 1000.0 {
                format!("{:.1}K used", used.float() / 1000.0)
            } else {
                match used {
                    Number::Int(i) => format!("{i} used"),
                    Number::Float(f) => format!("{} used", float_repr(f)),
                }
            };
            parts.push(("used-tokens", text.into(), "yellow"));
        }
    }

    let id = key(thread, "id", "thread.id")?.as_str().ok_or_else(|| wrong("thread.id"))?;
    let speed = match speed(state, snapshot, thread, id, now)? {
        Ok(speed) => {
            state.log.report("读取 Codex 计时失败", None);
            speed
        }
        Err(error) => {
            state.log.report("读取 Codex 计时失败", Some(error));
            "计时不可用".to_owned()
        }
    };

    let workspace = object(key(thread, "workspace", "thread.workspace")?, "thread.workspace")?;
    let cwd = key(workspace, "cwd", "thread.workspace.cwd")?.as_str().ok_or_else(|| wrong("thread.workspace.cwd"))?;
    let wanted = |name: &str| items.iter().any(|item| item == name);
    let pull_request = wanted("pull-request-number");
    let branch_wanted = pull_request || wanted("git-branch");
    // 配置中没有仓库相关项时不运行 git，没有分支相关项时不读取 HEAD。
    if (branch_wanted || wanted("project-name"))
        && let Some(repository) = state.repository(cwd, (now / 60.0) as u64)
    {
        parts.push(("project-name", repository.project.clone().into(), "blue"));
        let reference = match &repository.head {
            Some(head) if branch_wanted => match std::fs::read_to_string(head) {
                Ok(text) => Some(text.trim().to_owned()),
                Err(error) => {
                    state.log.report("状态栏分支读取失败", Some(error.to_string()));
                    None
                }
            },
            _ => None,
        };
        if let Some(reference) = reference.filter(|r| !r.is_empty()) {
            state.log.report("状态栏分支读取失败", None);
            let symbolic = reference.starts_with("ref: ");
            let branch: String = if symbolic {
                reference.strip_prefix("ref: refs/heads/").unwrap_or(&reference).to_owned()
            } else {
                reference.chars().take(8).collect()
            };
            parts.push(("git-branch", branch.clone().into(), "magenta"));
            if pull_request
                && symbolic
                && network(thread)?
                && let Some(pr) = state.pull_request(cwd, &branch, (now / 300.0) as u64)
            {
                parts.push(("pull-request-number", pr, "green"));
            }
        }
    }

    let mut order: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
    let at = order.iter().position(|item| *item == "used-tokens").map_or(0, |i| i + 1);
    order.insert(at, "speed");
    if !speed.is_empty() {
        parts.push(("speed", speed.into(), "accent"));
    }
    let mut children = Vec::new();
    for item in order {
        let Some((_, value, color)) = parts.iter().find(|(key, _, _)| *key == item) else {
            continue;
        };
        if !children.is_empty() {
            children.push(" · ".into());
        }
        children.push(json!({"type": "text", "props": {"color": color}, "children": [value]}));
    }
    Ok(json!({"type": "text", "props": {"preserveWhitespace": true}, "children": children}))
}

// 返回 Err 时为 -32602，Ok(Err) 时为「计时不可用」。
fn speed(state: &mut State, snapshot: &Object, thread: &Object, id: &str, now: f64) -> Result<Result<String, String>, Invalid> {
    let agent = match thread.get("agent") {
        None => return Ok(Err("缺少 thread.agent".into())),
        Some(agent) => object(agent, "thread.agent")?,
    };
    let Some(agent_state) = agent.get("state") else {
        return Ok(Err("缺少 thread.agent.state".into()));
    };
    // 状态只用于比较，非字符串取 JSON 文本，不会与任何状态名相同。
    let agent_state = agent_state.as_str().map_or_else(|| agent_state.to_string(), str::to_owned);
    let app = match snapshot.get("app") {
        None => return Ok(Err("缺少 app".into())),
        Some(app) => object(app, "app")?,
    };
    let Some(version) = app.get("cli_version") else {
        return Ok(Err("缺少 app.cli_version".into()));
    };
    let home = state.home.clone();
    let socket = state.socket.clone();
    if state.rates.get(id).is_none() {
        let rate = Rate { turn: TurnRate::new(id.to_owned()), live: Observer::new(id.to_owned()) };
        state.rates.insert(id.to_owned(), rate);
    }
    let rate = state.rates.get(id).expect("刚插入");
    let live = rate.live.label(&socket, &agent_state, version, now);
    if let Err(error) = rate.turn.update(&home, &agent_state, now) {
        return Ok(Err(error.to_string()));
    }
    Ok(Ok(live.unwrap_or_else(|| rate.turn.label(&agent_state))))
}

fn network(thread: &Object) -> Result<bool, Invalid> {
    let Some(permissions) = thread.get("permissions") else {
        return Ok(false);
    };
    let permissions = object(permissions, "thread.permissions")?;
    Ok(permissions.get("type").is_some_and(|v| v == "disabled") || permissions.get("network").is_some_and(|v| v == "enabled"))
}

impl State {
    // 按分钟缓存，包括失败结果，避免每秒运行 git。
    fn repository(&mut self, cwd: &str, minute: u64) -> Option<git::Repository> {
        let key = (cwd.to_owned(), minute);
        if let Some(cached) = self.repositories.get(&key) {
            return cached.clone();
        }
        let value = match git::repository(&self.git, Path::new(cwd)) {
            Ok(repository) => {
                self.log.report("状态栏仓库信息查询失败", None);
                Some(repository)
            }
            Err(message) => {
                self.log.report("状态栏仓库信息查询失败", Some(message));
                None
            }
        };
        self.repositories.insert(key, value).clone()
    }

    // gh 在后台线程运行，渲染不等待：返回最近一次查询的结果，首次查询完成前不显示。每个周期只查询一次，
    // 失败也作为结果保留到下个周期，避免离线时每秒访问 GitHub。
    fn pull_request(&mut self, cwd: &str, branch: &str, period: u64) -> Option<Value> {
        let key = (cwd.to_owned(), branch.to_owned());
        if self.pull_requests.get(&key).is_none() {
            self.pull_requests.insert(key.clone(), PullRequest::default());
        }
        let entry = self.pull_requests.get(&key).expect("刚插入");
        if let Some(query) = entry.query.take_if(|query| query.is_finished()) {
            let result = query.join().unwrap_or_else(|_| Err("查询线程 panic".into()));
            entry.value = match result {
                Ok(value) => {
                    self.log.report("PR 查询失败", None);
                    value
                }
                Err(message) => {
                    self.log.report("PR 查询失败", Some(message));
                    Some("PR 不可用".into())
                }
            };
        }
        if entry.query.is_none() && entry.period != Some(period) {
            entry.period = Some(period);
            let (gh, cwd, branch) = (self.gh.clone(), PathBuf::from(cwd), key.1);
            let spawned =
                thread::Builder::new().name("gh".into()).stack_size(QUERY_STACK).spawn(move || git::pull_request(&gh, &cwd, &branch));
            match spawned {
                Ok(query) => entry.query = Some(query),
                Err(error) => {
                    self.log.report("PR 查询失败", Some(format!("无法创建查询线程 {error}")));
                    entry.value = Some("PR 不可用".into());
                }
            }
        }
        entry.value.clone()
    }
}

// 一个工作目录与分支的 PR 查询状态。
#[derive(Default)]
pub(super) struct PullRequest {
    value: Option<Value>,
    // 最近一次发起查询的周期。
    period: Option<u64>,
    query: Option<JoinHandle<Result<Option<Value>, String>>>,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::codex::average::tests::{Rollout, message, record, started_rate, task_started};
    use crate::codex::tests::{TempDir, temp_dir};

    const NOW: f64 = 1000.0;
    const ITEMS: [&str; 3] = ["model-with-reasoning", "used-tokens", "git-branch"];

    fn snapshot(agent: &str, items: &[&str]) -> Value {
        json!({"app": {"cli_version": "0.177.4"}, "config": {"statusline_items": items},
               "thread": {"id": "a", "agent": {"state": agent}, "workspace": {"cwd": "/"},
                          "model": {"display_name": "GPT", "reasoning_level": "high"},
                          "usage": {"context": {}, "total": {"total_input_tokens": 200,
                                    "cache_read_input_tokens": 100, "output_tokens": 50}}}})
    }

    fn with(mut snapshot: Value, key: &str, value: Value) -> Value {
        snapshot["thread"][key] = value;
        snapshot
    }

    fn texts(tree: &Value) -> Vec<Value> {
        tree["children"].as_array().unwrap().iter().filter(|c| c.is_object()).map(|c| c["children"][0].clone()).collect()
    }

    struct Fixture {
        state: State,
        _home: TempDir,
    }

    // 会话 a 已有一条 24 tok/s 的消息，不查询 SQLite，不启动观察端线程。
    fn fixture(agent: &str, repository: Option<(&str, Option<PathBuf>)>, live: Option<&str>) -> Fixture {
        let home = temp_dir("status");
        let mut state = State::new(home.to_path_buf());
        let mut turn = started_rate();
        turn.consume(&serde_json::from_str(&message("final", Some(24), Some(0), Some(1000))).unwrap()).unwrap();
        turn.state = Some(agent.into());
        turn.paused_until = f64::INFINITY;
        let live_observer = Observer::new("a".into());
        live_observer.hold(live.map(|text| (NOW - 1.5, text)));
        state.rates.insert("a".into(), Rate { turn, live: live_observer });
        let repository = repository.map(|(project, head)| git::Repository { project: project.into(), head });
        for minute in [(NOW / 60.0) as u64, (super::super::now() / 60.0) as u64] {
            state.repositories.insert(("/".into(), minute), repository.clone());
        }
        Fixture { state, _home: home }
    }

    fn render(fixture: &mut Fixture, snapshot: &Value) -> Vec<Value> {
        match statusline(&mut fixture.state, snapshot, NOW) {
            Ok(tree) => texts(&tree),
            Err(Invalid(message)) => panic!("{message}"),
        }
    }

    #[test]
    fn resource() {
        let mut fixture = fixture("ready", Some(("work", None)), None);
        let request = json!({"id": 1, "method": "resources/read", "params": {"uri": super::super::mcp::URI,
                             "_meta": {"com.openai/codex-statusline-state": snapshot("ready", &ITEMS)}}});
        let response = super::super::mcp::handle(&mut fixture.state, request.to_string().as_bytes()).unwrap();
        let content = &response["result"]["contents"][0];
        assert_eq!(content["mimeType"], "application/json");
        let tree: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
        assert_eq!(tree["props"], json!({"preserveWhitespace": true}));
        assert_eq!(tree["children"][1], " · ");
        assert_eq!(tree["children"][2]["props"]["color"], "yellow");
        assert_eq!(texts(&tree), ["GPT high", "150 used", "24.0 tok/s avg"]);
    }

    #[test]
    fn live_rate_and_order() {
        let mut fixture = fixture("working", None, Some(&" test".repeat(60)));
        let texts = render(&mut fixture, &snapshot("working", &["git-branch", "model-with-reasoning"]));
        assert_eq!(texts, ["~40.0 tok/s", "GPT high"]);
    }

    #[test]
    fn context_and_branch() {
        let temp = temp_dir("head");
        let head = temp.join("HEAD");
        std::fs::write(&head, "0123456789abcdef\n").unwrap();
        let mut fixture = fixture("ready", Some(("work", Some(head))), None);
        let usage = json!({"context": {"used_percentage": 57.99}, "total": {
            "total_input_tokens": 5000, "cache_read_input_tokens": 1000, "output_tokens": 100}});
        let items = ["context-remaining", "used-tokens", "project-name", "git-branch"];
        let texts = render(&mut fixture, &with(snapshot("ready", &items), "usage", usage));
        assert_eq!(texts, ["Context 42% left", "4.1K used", "24.0 tok/s avg", "work", "01234567"]);
    }

    #[test]
    fn pull_request_needs_network() {
        let temp = temp_dir("pr");
        let head = temp.join("HEAD");
        std::fs::write(&head, "ref: refs/heads/feature\n").unwrap();
        let mut fixture = fixture("ready", Some(("work", Some(head))), None);
        let cached = PullRequest { value: Some("PR #3".into()), period: Some((NOW / 300.0) as u64), query: None };
        fixture.state.pull_requests.insert(("/".into(), "feature".into()), cached);
        let items = ["git-branch", "pull-request-number"];
        let restricted = json!({"type": "sandbox", "network": "restricted"});
        let texts = render(&mut fixture, &with(snapshot("ready", &items), "permissions", restricted));
        assert_eq!(texts, ["24.0 tok/s avg", "feature"]);
        for permissions in [json!({"type": "sandbox", "network": "enabled"}), json!({"type": "disabled"})] {
            let texts = render(&mut fixture, &with(snapshot("ready", &items), "permissions", permissions));
            assert_eq!(texts, ["24.0 tok/s avg", "feature", "PR #3"]);
        }
        let error = statusline(&mut fixture.state, &with(snapshot("ready", &items), "permissions", json!(null)), NOW);
        assert!(error.is_err());
    }

    // 反复读取直到后台查询给出与 before 不同的结果。
    fn settled(state: &mut State, cwd: &str, period: u64, before: Option<Value>) -> Option<Value> {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let value = state.pull_request(cwd, "b", period);
            if value != before || std::time::Instant::now() > limit {
                return value;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn pull_request_queried_in_background() {
        let _serial = git::tests::serial();
        let temp = temp_dir("pr-background");
        let cwd = temp.to_str().unwrap();
        let mut state = State::new(temp.to_path_buf());
        let fail = git::tests::script(&temp, "fail", "sleep 0.3; echo 'HTTP 502' >&2; exit 1");
        let open = git::tests::script(&temp, "open", "echo '{\"number\":7,\"url\":\"u\",\"state\":\"OPEN\"}'");
        let link = json!({"type": "link", "props": {"href": "u"}, "children": ["PR #7"]});
        let failures = |state: &State| state.log.lines.iter().filter(|line| *line == "PR 查询失败 HTTP 502").count();

        // 渲染不等待 gh，首次结果出来前不显示。
        state.gh = fail;
        let started = std::time::Instant::now();
        assert_eq!(state.pull_request(cwd, "b", 0), None);
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert_eq!(settled(&mut state, cwd, 0, None), Some("PR 不可用".into()));
        assert_eq!(failures(&state), 1);
        // 同一周期内不再查询，失败结果保留。
        state.gh = open.clone();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(state.pull_request(cwd, "b", 0), Some("PR 不可用".into()));

        // 下个周期查询期间显示上次的结果，成功后清除失败记录。
        assert_eq!(settled(&mut state, cwd, 1, Some("PR 不可用".into())), Some(link.clone()));
        // 恢复后再次失败时重新记录。
        state.gh = git::tests::script(&temp, "fail-again", "echo 'HTTP 502' >&2; exit 1");
        assert_eq!(settled(&mut state, cwd, 2, Some(link)), Some("PR 不可用".into()));
        assert_eq!(failures(&state), 2);
    }

    #[test]
    fn repository_only_when_configured() {
        let mut fixture = fixture("ready", None, None);
        fixture.state.repositories = super::super::Lru::new(1);
        fixture.state.git = PathBuf::from("/nonexistent/git");
        let queried = |fixture: &Fixture| fixture.state.log.lines.iter().any(|line| line.starts_with("状态栏仓库信息查询失败"));
        render(&mut fixture, &snapshot("ready", &["model-with-reasoning", "used-tokens", "context-remaining"]));
        assert!(!queried(&fixture));
        for item in ["project-name", "git-branch", "pull-request-number"] {
            fixture.state.repositories = super::super::Lru::new(1);
            fixture.state.log = super::super::Log::default();
            render(&mut fixture, &snapshot("ready", &[item]));
            assert!(queried(&fixture), "{item}");
        }
    }

    #[test]
    fn missing_head_reported() {
        let mut fixture = fixture("ready", Some(("work", Some(PathBuf::from("/missing/HEAD")))), None);
        // 不显示分支时不读取 HEAD。
        assert_eq!(render(&mut fixture, &snapshot("ready", &["project-name"])), ["24.0 tok/s avg", "work"]);
        assert!(fixture.state.log.lines.is_empty());
        let texts = render(&mut fixture, &snapshot("ready", &["project-name", "git-branch"]));
        assert_eq!(texts, ["24.0 tok/s avg", "work"]);
        assert!(fixture.state.log.lines.iter().any(|line| line.starts_with("状态栏分支读取失败")));
    }

    #[test]
    fn reports_read_errors_once() {
        let rollout = Rollout::new();
        rollout.register(&[("one", Some(0))]);
        let mut state = State::new(rollout.home.to_path_buf());
        state.repositories.insert(("/".into(), (NOW / 60.0) as u64), None);
        let observer = Observer::new("a".into());
        observer.hold(None);
        state.rates.insert("a".into(), Rate { turn: TurnRate::new("a".into()), live: observer });
        let mut texts = Vec::new();
        for _ in 0..3 {
            texts = texts_of(statusline(&mut state, &snapshot("ready", &ITEMS), NOW));
        }
        assert!(texts.contains(&"计时不可用".into()));
        assert_eq!(state.log.lines.iter().filter(|line| line.starts_with("读取 Codex 计时失败")).count(), 1);
        // 记录出现后，出错暂停到期时恢复。
        std::fs::write(&rollout.path, [record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat())
            .unwrap();
        assert!(texts_of(statusline(&mut state, &snapshot("ready", &ITEMS), NOW + 1.0)).contains(&"计时不可用".into()));
        let later = NOW + crate::codex::average::ERROR_PAUSE;
        assert!(texts_of(statusline(&mut state, &snapshot("ready", &ITEMS), later)).contains(&"20.0 tok/s avg".into()));
    }

    fn texts_of(result: Result<Value, Invalid>) -> Vec<Value> {
        texts(&result.ok().expect("状态树"))
    }

    #[test]
    fn field_errors_follow_python() {
        let mut fixture = fixture("ready", None, None);
        let base = snapshot("ready", &ITEMS);
        let invalid = |fixture: &mut Fixture, snapshot: Value| match statusline(&mut fixture.state, &snapshot, NOW) {
            Err(Invalid(message)) => message,
            Ok(tree) => panic!("应当无效 {tree}"),
        };
        let mut no_thread = base.clone();
        no_thread.as_object_mut().unwrap().remove("thread");
        assert_eq!(invalid(&mut fixture, no_thread), "缺少 thread");
        assert_eq!(invalid(&mut fixture, with(base.clone(), "agent", json!([]))), "thread.agent 类型错误");
        assert_eq!(invalid(&mut fixture, with(base.clone(), "workspace", json!({}))), "缺少 thread.workspace.cwd");
        assert_eq!(invalid(&mut fixture, with(base.clone(), "id", json!(1))), "thread.id 类型错误");
        let model = json!({"display_name": 5});
        assert_eq!(invalid(&mut fixture, with(base.clone(), "model", model)), "thread.model.display_name 类型错误");
        let usage = json!({"context": {}, "total": {"total_input_tokens": 1}});
        assert_eq!(invalid(&mut fixture, with(base.clone(), "usage", usage)), "缺少 thread.usage.total.cache_read_input_tokens");

        // agent.state 与 app.cli_version 缺失时显示「计时不可用」。
        let mut no_app = base.clone();
        no_app.as_object_mut().unwrap().remove("app");
        for snapshot in [with(base.clone(), "agent", json!({})), no_app] {
            assert!(render(&mut fixture, &snapshot).contains(&"计时不可用".into()));
        }
        assert_eq!(fixture.state.log.lines.len(), 2);

        // 空值不计入模型名称，服务层级附在最后。
        let model = json!({"display_name": "GPT", "reasoning_level": "", "service_tier_display_name": "Fast"});
        assert_eq!(render(&mut fixture, &with(base.clone(), "model", model))[0], "GPT Fast");
        // total 为空对象时不显示用量。
        let usage = json!({"context": {}, "total": {}});
        assert_eq!(render(&mut fixture, &with(base, "usage", usage)), ["GPT high", "24.0 tok/s avg"]);
    }

    #[test]
    fn python_number_formatting() {
        let mut fixture = fixture("ready", None, None);
        let items = ["context-remaining", "used-tokens"];
        let cases = [
            (json!(57.5), json!(150), "Context 42% left", "150 used"),
            (json!(42.5), json!(150.5), "Context 58% left", "150.5 used"),
            (json!(100.4), json!(-5), "Context 0% left", "-5 used"),
            (json!(30), json!(999), "Context 70% left", "999 used"),
            (json!(0.0), json!(1050), "Context 100% left", "1.1K used"),
            (json!(true), json!(1250), "Context 99% left", "1.2K used"),
        ];
        for (pct, output, context, used) in cases {
            let usage = json!({"context": {"used_percentage": pct},
                               "total": {"total_input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": output}});
            let texts = render(&mut fixture, &with(snapshot("ready", &items), "usage", usage));
            assert_eq!(texts[..2], [json!(context), json!(used)]);
        }
        for (value, text) in [
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e16, "1e+16"),
            (123456.75, "123456.75"),
            (-2.5e-7, "-2.5e-07"),
            (1e15, "1000000000000000.0"),
            (0.5, "0.5"),
            (5e300, "5e+300"),
        ] {
            assert_eq!(float_repr(value), text);
        }
        assert_eq!(display(&json!(7)), "7");
        assert_eq!(display(&json!("x")), "x");
    }
}
