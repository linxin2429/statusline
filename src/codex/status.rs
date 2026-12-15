// 状态树：由 Codex 传来的状态栏快照生成各项内容。字段缺失与类型错误按所属项处理：
// agent.state、app.cli_version 以及平均值、实时速率相关错误显示为「计时不可用」，其余返回 -32602。
// 各项的数据来自 git、average 与 live，文字格式只在这里决定。
use serde_json::{Value, json};

use super::average::Average;
use super::git::{PrInfo, PrState};
use super::live::Live;
use super::mcp::{Invalid, Object, key, object, wrong};
use super::py::{Number, float_repr, truthy};
use super::{AgentState, Session, State};

const UNTIMED: &str = "计时不可用";
const LIVE_UNAVAILABLE: &str = "实时速率不可用";
const PR_UNAVAILABLE: &str = "PR 不可用";
const TIMING_KIND: &str = "读取 Codex 计时失败";
const BRANCH_KIND: &str = "状态栏分支读取失败";

// 状态栏的一项。
struct Part {
    item: &'static str,
    value: Value,
    color: &'static str,
}

// 速率项：Err 为「计时不可用」的原因，写入日志。
type Speed = Result<String, String>;

pub(super) fn statusline(state: &mut State, snapshot: &Value, now: f64) -> Result<Value, Invalid> {
    let snapshot = object(snapshot, "state")?;
    let thread = object(key(snapshot, "thread", "thread")?, "thread")?;
    let config = object(key(snapshot, "config", "config")?, "config")?;
    let items = key(config, "statusline_items", "config.statusline_items")?.as_array().ok_or_else(|| wrong("config.statusline_items"))?;
    // 字段读取顺序决定哪条 -32602 消息先出现：先取 model 与 usage，再检查 model 的类型。
    let model = key(thread, "model", "thread.model")?;
    let usage = key(thread, "usage", "thread.usage")?;
    let mut parts = vec![model_name(model)?];
    let usage = object(usage, "thread.usage")?;
    parts.extend(context_left(usage)?);
    parts.extend(used_tokens(usage)?);

    let id = key(thread, "id", "thread.id")?.as_str().ok_or_else(|| wrong("thread.id"))?;
    let speed = speed(state, snapshot, thread, id, now)?;
    let speed = state.log.track(TIMING_KIND, speed).unwrap_or_else(|| UNTIMED.into());

    let workspace = object(key(thread, "workspace", "thread.workspace")?, "thread.workspace")?;
    let cwd = key(workspace, "cwd", "thread.workspace.cwd")?.as_str().ok_or_else(|| wrong("thread.workspace.cwd"))?;
    repo_parts(state, thread, items, cwd, now, &mut parts)?;

    let mut order: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
    let at = order.iter().position(|item| *item == "used-tokens").map_or(0, |i| i + 1);
    order.insert(at, "speed");
    if !speed.is_empty() {
        parts.push(Part { item: "speed", value: speed.into(), color: "accent" });
    }
    let mut children = Vec::new();
    for item in order {
        let Some(part) = parts.iter().find(|part| part.item == item) else {
            continue;
        };
        if !children.is_empty() {
            children.push(" · ".into());
        }
        children.push(json!({"type": "text", "props": {"color": part.color}, "children": [part.value]}));
    }
    Ok(json!({"type": "text", "props": {"preserveWhitespace": true}, "children": children}))
}

fn model_name(model: &Value) -> Result<Part, Invalid> {
    let model = object(model, "thread.model")?;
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
    Ok(Part { item: "model-with-reasoning", value: name.join(" ").into(), color: "cyan" })
}

fn context_left(usage: &Object) -> Result<Option<Part>, Invalid> {
    let context = object(key(usage, "context", "thread.usage.context")?, "thread.usage.context")?;
    let Some(pct) = context.get("used_percentage").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let pct = Number::of(pct).ok_or_else(|| wrong("thread.usage.context.used_percentage"))?;
    let left = match Number::Int(100).combine(pct, |a, b| a - b, |a, b| a - b) {
        Number::Int(i) => i.to_string(),
        // Python round 是四舍六入五成双，加 0.0 去掉负零。
        Number::Float(f) => format!("{:.0}", f.round_ties_even() + 0.0),
    };
    Ok(Some(Part { item: "context-remaining", value: format!("Context {left}% left").into(), color: "green" }))
}

fn used_tokens(usage: &Object) -> Result<Option<Part>, Invalid> {
    let Some(total) = usage.get("total").filter(|v| truthy(v)) else {
        return Ok(None);
    };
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
    if used.float() == 0.0 {
        return Ok(None);
    }
    let text = if used.float() >= 1000.0 {
        format!("{:.1}K used", used.float() / 1000.0)
    } else {
        match used {
            Number::Int(i) => format!("{i} used"),
            Number::Float(f) => format!("{} used", float_repr(f)),
        }
    };
    Ok(Some(Part { item: "used-tokens", value: text.into(), color: "yellow" }))
}

// 项目名、分支与 PR。配置中没有仓库相关项时不运行 git，没有分支相关项时不读取 HEAD。
fn repo_parts(state: &mut State, thread: &Object, items: &[Value], cwd: &str, now: f64, parts: &mut Vec<Part>) -> Result<(), Invalid> {
    let wanted = |name: &str| items.iter().any(|item| item == name);
    let pull_request = wanted("pull-request-number");
    let branch_wanted = pull_request || wanted("git-branch");
    if !branch_wanted && !wanted("project-name") {
        return Ok(());
    }
    let Some(repository) = state.repos.repository(&mut state.log, cwd, (now / 60.0) as u64) else {
        return Ok(());
    };
    parts.push(Part { item: "project-name", value: repository.project.as_str().into(), color: "blue" });
    let head = match &repository.head {
        Some(head) if branch_wanted => head,
        _ => return Ok(()),
    };
    let Some(reference) = state.log.track(BRANCH_KIND, std::fs::read_to_string(head)) else {
        return Ok(());
    };
    let reference = reference.trim();
    if reference.is_empty() {
        return Ok(());
    }
    let symbolic = reference.starts_with("ref: ");
    let branch: String = if symbolic {
        reference.strip_prefix("ref: refs/heads/").unwrap_or(reference).to_owned()
    } else {
        reference.chars().take(8).collect()
    };
    parts.push(Part { item: "git-branch", value: branch.as_str().into(), color: "magenta" });
    if pull_request
        && symbolic
        && network(thread)?
        && let Some(pr) = state.repos.pull_request(&mut state.log, cwd, &branch, (now / 300.0) as u64)
    {
        let value = match pr {
            PrState::Open(info) => pr_node(info),
            PrState::Unavailable => PR_UNAVAILABLE.into(),
        };
        parts.push(Part { item: "pull-request-number", value, color: "green" });
    }
    Ok(())
}

fn pr_node(info: &PrInfo) -> Value {
    json!({"type": "link", "props": {"href": info.url}, "children": [format!("PR #{}", info.number)]})
}

// 返回 Err 时为 -32602。
fn speed(state: &mut State, snapshot: &Object, thread: &Object, id: &str, now: f64) -> Result<Speed, Invalid> {
    let agent = match thread.get("agent") {
        None => return Ok(Err("缺少 thread.agent".into())),
        Some(agent) => object(agent, "thread.agent")?,
    };
    let Some(agent_state) = agent.get("state") else {
        return Ok(Err("缺少 thread.agent.state".into()));
    };
    let agent_state = AgentState::parse(agent_state);
    let app = match snapshot.get("app") {
        None => return Ok(Err("缺少 app".into())),
        Some(app) => object(app, "app")?,
    };
    let Some(version) = app.get("cli_version") else {
        return Ok(Err("缺少 app.cli_version".into()));
    };
    let State { home, socket, sessions, .. } = state;
    let session = sessions.get_or_insert_with(|key| key == id, || (id.to_owned(), Session::new(id)));
    let live = session.live.sample(socket, agent_state.busy(), version, now);
    if let Err(error) = session.turn.update(home, &agent_state, now) {
        return Ok(Err(error.to_string()));
    }
    Ok(Ok(speed_text(&agent_state, live, session.turn.average())))
}

// 速率项的显示优先级：实时速率，然后是生成中的状态文字，最后是本轮平均值。
fn speed_text(state: &AgentState, live: Live, average: Average) -> String {
    match live {
        Live::Rate(rate) => return format!("~{rate:.1} tok/s"),
        Live::Unavailable => return LIVE_UNAVAILABLE.into(),
        Live::Idle => {}
    }
    match state {
        AgentState::Working => return "Working".into(),
        AgentState::Thinking => return "Thinking".into(),
        AgentState::Waiting => return "Waiting".into(),
        AgentState::Ready | AgentState::Other(_) => {}
    }
    match average {
        Average::Empty => String::new(),
        Average::Untimed => UNTIMED.into(),
        Average::Rate(rate) => format!("{rate:.1} tok/s avg"),
    }
}

fn network(thread: &Object) -> Result<bool, Invalid> {
    let Some(permissions) = thread.get("permissions") else {
        return Ok(false);
    };
    let permissions = object(permissions, "thread.permissions")?;
    Ok(permissions.get("type").is_some_and(|v| v == "disabled") || permissions.get("network").is_some_and(|v| v == "enabled"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::codex::average::TurnRate;
    use crate::codex::average::tests::{Rollout, message, record, task_started};
    use crate::codex::git::Repository;
    use crate::codex::live::Observer;
    use crate::codex::mcp::{self, URI};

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

    fn minute(now: f64) -> u64 {
        (now / 60.0) as u64
    }

    struct Fixture {
        state: State,
        _home: crate::testing::TempDir,
    }

    // 会话 a 已有一条 24 tok/s 的消息，不查询 SQLite，不启动观察端线程。
    fn fixture(agent: &str, repository: Option<(&str, Option<PathBuf>)>, live: Option<&str>) -> Fixture {
        let home = crate::testing::TempDir::new("status");
        let mut state = State::new(home.to_path_buf());
        let turn = TurnRate::held("a", AgentState::parse(&agent.into()), (24, 1000));
        let live_observer = Observer::new("a".into());
        live_observer.hold(live.map(|text| (NOW - 1.5, text)));
        state.sessions.insert("a".into(), Session { turn, live: live_observer });
        let repository = repository.map(|(project, head)| Repository { project: project.into(), head });
        state.repos.hold_repository("/", minute(NOW), repository);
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
        let mut fixture = fixture("ready", None, None);
        // 经 MCP 读取时用进程时钟。
        let repository = Repository { project: "work".into(), head: None };
        fixture.state.repos.hold_repository("/", minute(crate::codex::now()), Some(repository));
        let request = json!({"id": 1, "method": "resources/read", "params": {"uri": URI,
                             "_meta": {"com.openai/codex-statusline-state": snapshot("ready", &ITEMS)}}});
        let response = mcp::handle(&mut fixture.state, request.to_string().as_bytes()).unwrap();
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
    fn speed_precedence() {
        let rate = Average::Rate(15.0);
        assert_eq!(speed_text(&AgentState::Working, Live::Rate(0.7), rate), "~0.7 tok/s");
        assert_eq!(speed_text(&AgentState::Thinking, Live::Unavailable, rate), "实时速率不可用");
        assert_eq!(speed_text(&AgentState::Working, Live::Idle, rate), "Working");
        assert_eq!(speed_text(&AgentState::Waiting, Live::Idle, rate), "Waiting");
        assert_eq!(speed_text(&AgentState::Thinking, Live::Idle, rate), "Thinking");
        assert_eq!(speed_text(&AgentState::Ready, Live::Idle, rate), "15.0 tok/s avg");
        assert_eq!(speed_text(&AgentState::Other("x".into()), Live::Idle, Average::Untimed), "计时不可用");
        assert_eq!(speed_text(&AgentState::Ready, Live::Idle, Average::Empty), "");
    }

    #[test]
    fn context_and_branch() {
        let temp = crate::testing::TempDir::new("head");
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
        let temp = crate::testing::TempDir::new("pr");
        let head = temp.join("HEAD");
        std::fs::write(&head, "ref: refs/heads/feature\n").unwrap();
        let mut fixture = fixture("ready", Some(("work", Some(head))), None);
        let open = PrState::Open(PrInfo { number: "3".into(), url: "u".into() });
        fixture.state.repos.hold_pull_request("/", "feature", (NOW / 300.0) as u64, open);
        let items = ["git-branch", "pull-request-number"];
        let restricted = json!({"type": "sandbox", "network": "restricted"});
        let texts = render(&mut fixture, &with(snapshot("ready", &items), "permissions", restricted));
        assert_eq!(texts, ["24.0 tok/s avg", "feature"]);
        let link = json!({"type": "link", "props": {"href": "u"}, "children": ["PR #3"]});
        for permissions in [json!({"type": "sandbox", "network": "enabled"}), json!({"type": "disabled"})] {
            let texts = render(&mut fixture, &with(snapshot("ready", &items), "permissions", permissions));
            assert_eq!(texts, [json!("24.0 tok/s avg"), json!("feature"), link.clone()]);
        }
        fixture.state.repos.hold_pull_request("/", "feature", (NOW / 300.0) as u64, PrState::Unavailable);
        let texts = render(&mut fixture, &with(snapshot("ready", &items), "permissions", json!({"type": "disabled"})));
        assert_eq!(texts, ["24.0 tok/s avg", "feature", "PR 不可用"]);
        let error = statusline(&mut fixture.state, &with(snapshot("ready", &items), "permissions", json!(null)), NOW);
        assert!(error.is_err());
    }

    #[test]
    fn repository_only_when_configured() {
        let mut fixture = fixture("ready", None, None);
        let queried = |fixture: &mut Fixture, items: &[&str]| {
            fixture.state.repos = crate::codex::git::RepoCache::new();
            fixture.state.repos.set_git(PathBuf::from("/nonexistent/git"));
            fixture.state.log = crate::codex::Log::default();
            render(fixture, &snapshot("ready", items));
            fixture.state.log.lines.iter().any(|line| line.starts_with("状态栏仓库信息查询失败"))
        };
        assert!(!queried(&mut fixture, &["model-with-reasoning", "used-tokens", "context-remaining"]));
        for item in ["project-name", "git-branch", "pull-request-number"] {
            assert!(queried(&mut fixture, &[item]), "{item}");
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
        state.repos.hold_repository("/", minute(NOW), None);
        let observer = Observer::new("a".into());
        observer.hold(None);
        state.sessions.insert("a".into(), Session { turn: TurnRate::new("a".into()), live: observer });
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
        // model 类型错误与缺少 usage 同时出现时报告缺少 usage。
        let mut no_usage = with(base.clone(), "model", json!(1));
        no_usage["thread"].as_object_mut().unwrap().remove("usage");
        assert_eq!(invalid(&mut fixture, no_usage), "缺少 thread.usage");
        assert_eq!(invalid(&mut fixture, with(base.clone(), "model", json!(1))), "thread.model 类型错误");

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
    }
}
