// 状态栏：校验快照并转换为统一数据（`StatusJson` 与 `Codex`），按 ccstatusline 配置渲染，再转换为 Codex 的 UI 树。
// 显示内容和格式全部由 widget 决定；这里只提供速率等数据。
use serde_json::Value;

use super::average::Average;
use super::live::Live;
use super::mcp::Invalid;
use super::snapshot::Snapshot;
use super::{AgentState, Log, Rates, Session, State, config, tree};
use crate::claude::colors::Colors;
use crate::claude::context::{CodexRate, RenderContext, Source};
use crate::claude::widgets::common::resolve_cwd;
use crate::claude::{paths, render, with_config_badge};
use crate::sys;

const UNTIMED: &str = "计时不可用";
const LIVE_UNAVAILABLE: &str = "实时速率不可用";
const TIMING_KIND: &str = "读取 Codex 计时失败";
const RENDER_KIND: &str = "状态栏渲染失败";

/// 返回 Err 时为 -32602。渲染失败或 UI 树超出 Codex 的限制时返回只含说明文字的树，并写去重日志
pub(super) fn statusline(state: &mut State, raw: &Value, now: f64) -> Result<Value, Invalid> {
    let snapshot = Snapshot::parse(raw)?;
    let data = snapshot.status_json();
    let State { config, rates, log, git } = state;
    let loaded = config.get(config::load);
    let speed = if loaded.speed {
        rate(rates, log, &snapshot, now)
    } else {
        // 热加载关闭速率后停止续租，重新开启时从当前轮次开始。
        rates.sessions.entries.clear();
        log.report(TIMING_KIND, None);
        Ok(None)
    };
    let codex = snapshot.codex(speed);
    let mut ctx = RenderContext::new(&data, &loaded.settings, None, sys::now_ms(), paths::cache_dir());
    ctx.source = Source::Codex(&codex);
    if loaded.git {
        let cwd = resolve_cwd(&data);
        ctx.git_cache = Some(git.get_or_insert_with(|key| key.as_deref() == cwd, || (cwd.map(str::to_owned), Default::default())));
    }
    ctx.colors = Colors::for_codex(loaded.settings.color_level);
    let tree = render::render_lines(&ctx)
        .map_err(|error| error.to_string())
        .and_then(|lines| tree::ui_tree(&with_config_badge(lines, loaded.invalid, &ctx.colors)));
    Ok(match tree {
        Ok(tree) => {
            log.report(RENDER_KIND, None);
            tree
        }
        Err(message) => {
            let tree = tree::error_tree(&message);
            log.report(RENDER_KIND, Some(message));
            tree
        }
    })
}

/// 会话的输出速率：更新平均值状态并续租观察端。读取会话记录出错时写去重日志
fn rate(rates: &mut Rates, log: &mut Log, snapshot: &Snapshot, now: f64) -> Result<Option<CodexRate>, String> {
    let agent = AgentState::parse(snapshot.run_state);
    let Rates { home, socket, sessions } = rates;
    let id = snapshot.thread_id;
    let session = sessions.get_or_insert_with(|key| key == id, || (id.to_owned(), Session::new(id)));
    let live = session.live.sample(socket, agent.busy(), snapshot.cli_version, now);
    let timed = log.track(TIMING_KIND, session.turn.update(home, &agent, now).map_err(|error| error.to_string())).is_some();
    rate_of(agent.busy(), live, timed, session.turn.average())
}

/// 有实时样本时取实时速率，否则取本轮平均值。`timed` 为 false 表示读取会话记录出错。
/// 生成中只显示可用的平均值，读取出错或缺少计时时没有速率，不打断实时显示
fn rate_of(busy: bool, live: Live, timed: bool, average: Average) -> Result<Option<CodexRate>, String> {
    match live {
        Live::Rate(rate) => return Ok(Some(CodexRate { tokens_per_sec: rate, live: true })),
        Live::Unavailable => return Err(LIVE_UNAVAILABLE.into()),
        Live::Idle if busy => {
            return Ok(match average {
                Average::Rate(rate) if timed => Some(CodexRate { tokens_per_sec: rate, live: false }),
                _ => None,
            });
        }
        Live::Idle => {}
    }
    match average {
        _ if !timed => Err(UNTIMED.into()),
        Average::Empty => Ok(None),
        Average::Untimed => Err(UNTIMED.into()),
        Average::Rate(rate) => Ok(Some(CodexRate { tokens_per_sec: rate, live: false })),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::codex::average::TurnRate;
    use crate::codex::average::tests::{Rollout, message, record, task_started};
    use crate::codex::live::Observer;
    use crate::codex::snapshot::example;

    const NOW: f64 = 1000.0;

    fn live(rate: f64) -> Result<Option<CodexRate>, String> {
        Ok(Some(CodexRate { tokens_per_sec: rate, live: true }))
    }

    fn average(rate: f64) -> Result<Option<CodexRate>, String> {
        Ok(Some(CodexRate { tokens_per_sec: rate, live: false }))
    }

    #[test]
    fn rate_states() {
        let rate = Average::Rate(15.0);
        assert_eq!(rate_of(true, Live::Rate(0.7), true, rate), live(0.7));
        assert_eq!(rate_of(true, Live::Unavailable, true, rate), Err("实时速率不可用".into()));
        // 生成中样本不足：显示本轮平均值；没有可用的平均值或读取出错时没有速率
        assert_eq!(rate_of(true, Live::Idle, true, rate), average(15.0));
        assert_eq!(rate_of(true, Live::Idle, false, rate), Ok(None));
        assert_eq!(rate_of(true, Live::Idle, true, Average::Empty), Ok(None));
        assert_eq!(rate_of(true, Live::Idle, true, Average::Untimed), Ok(None));
        assert_eq!(rate_of(false, Live::Idle, true, rate), average(15.0));
        assert_eq!(rate_of(false, Live::Idle, true, Average::Empty), Ok(None));
        assert_eq!(rate_of(false, Live::Idle, true, Average::Untimed), Err("计时不可用".into()));
        assert_eq!(rate_of(false, Live::Idle, false, rate), Err("计时不可用".into()));
        assert_eq!(rate_of(false, Live::Idle, false, Average::Empty), Err("计时不可用".into()));
    }

    fn snapshot(state: &str) -> Value {
        let mut snapshot = example();
        snapshot["thread"]["id"] = json!("a");
        snapshot["thread"]["agent"]["state"] = json!(state);
        snapshot
    }

    fn rate_at(state: &mut State, agent: &str, now: f64) -> Result<Option<CodexRate>, String> {
        rate(&mut state.rates, &mut state.log, &Snapshot::parse(&snapshot(agent)).unwrap(), now)
    }

    // 会话 a 已有一条 24 tok/s 的消息，不查询 SQLite，不启动观察端线程
    fn held(agent: &str, delta: Option<&str>) -> State {
        let mut state = State::new(PathBuf::from("/nonexistent"), PathBuf::from("/nonexistent/settings.json"));
        let turn = TurnRate::held("a", AgentState::parse(agent), (24, 1000));
        let observer = Observer::new("a".into());
        observer.hold(delta.map(|text| (NOW - 1.5, text)));
        state.rates.sessions.insert("a".into(), Session { turn, live: observer });
        state
    }

    #[test]
    fn rate_from_session() {
        assert_eq!(rate_at(&mut held("ready", None), "ready", NOW), average(24.0));
        // 60 个 " test" 共 60 个 token，样本 1.5 秒
        assert_eq!(rate_at(&mut held("working", Some(&" test".repeat(60))), "working", NOW), live(40.0));
        // 生成中没有实时样本：本轮平均值
        assert_eq!(rate_at(&mut held("thinking", None), "thinking", NOW), average(24.0));
        // starting 不是生成中，取平均值
        assert_eq!(rate_at(&mut held("starting", None), "starting", NOW), average(24.0));
    }

    #[test]
    fn reports_read_errors_once() {
        let rollout = Rollout::new();
        rollout.register(&[("one", Some(0))]);
        let mut state = State::new(rollout.home.to_path_buf(), PathBuf::from("/nonexistent/settings.json"));
        let observer = Observer::new("a".into());
        observer.hold(None);
        state.rates.sessions.insert("a".into(), Session { turn: TurnRate::new("a".into()), live: observer });
        for _ in 0..3 {
            assert_eq!(rate_at(&mut state, "ready", NOW), Err("计时不可用".into()));
        }
        assert_eq!(state.log.lines.iter().filter(|line| line.starts_with("读取 Codex 计时失败")).count(), 1);
        // 记录出现后，出错暂停到期时恢复
        std::fs::write(&rollout.path, [record(&task_started("one")), record(&message("m", Some(30), Some(0), Some(1500)))].concat())
            .unwrap();
        assert_eq!(rate_at(&mut state, "ready", NOW + 1.0), Err("计时不可用".into()));
        let later = NOW + crate::codex::average::ERROR_PAUSE;
        assert_eq!(rate_at(&mut state, "ready", later), average(20.0));
        assert_eq!(state.log.lines.len(), 1);
    }
}
