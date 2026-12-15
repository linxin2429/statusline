// context 组 widget：模型、输出风格、token、缓存、上下文、费用、终端宽度、版本与思考力度。
// 规格见 docs/ccstatusline/04-context-tokens.md。
mod common;

use common::*;

/// 一次运行渲染多个 widget：第 i 行是 custom-text `#i=` 加第 i 个 widget，
/// 返回每个 widget 的可见文本（隐藏时为空串）。extra 合并到配置顶层
fn render_with(sb: &Sandbox, stdin: &Value, items: &[Value], extra: Value) -> Vec<String> {
    let lines: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let mut it = it.clone();
            it["id"] = json!(format!("w{i}"));
            json!([widget("custom-text", json!({ "id": format!("p{i}"), "customText": format!("#{i}=") })), it])
        })
        .collect();
    sb.settings(&line_with(json!([]), json!({ "lines": lines })).merged(extra));
    let out = sb.run(stdin).ok();
    assert_eq!(out.len(), items.len(), "{out:?}");
    out.iter()
        .enumerate()
        .map(|(i, l)| l.strip_prefix(&format!("#{i}=")).unwrap_or_else(|| panic!("第 {i} 行缺少前缀: {l:?}")).to_string())
        .collect()
}

fn render(sb: &Sandbox, stdin: &Value, items: &[Value]) -> Vec<String> {
    render_with(sb, stdin, items, json!({}))
}

/// 渲染单个 widget
fn one(sb: &Sandbox, stdin: &Value, item: Value) -> String {
    render(sb, stdin, &[item]).remove(0)
}

trait Merge {
    fn merged(self, extra: Value) -> Value;
}

impl Merge for Value {
    fn merged(mut self, extra: Value) -> Value {
        for (k, v) in extra.as_object().expect("extra 必须是对象") {
            self[k] = v.clone();
        }
        self
    }
}

fn w(t: &str) -> Value {
    widget(t, json!({}))
}

fn raw(t: &str) -> Value {
    widget(t, json!({ "rawValue": true }))
}

fn meta(t: &str, metadata: Value) -> Value {
    widget(t, json!({ "metadata": metadata }))
}

/// 2026-01-01T00:00:00Z 之后 sec 秒的 ISO 时间
fn ts(sec: i64) -> String {
    iso(1_767_225_600_000 + sec * 1000)
}

/// 一条带 usage 的 assistant 记录；stop 为 Some 时写入 message.stop_reason（可为 null）
fn assistant(sec: i64, usage: Value, stop: Option<Value>) -> Value {
    let mut e = json!({ "type": "assistant", "timestamp": ts(sec), "message": { "role": "assistant", "usage": usage } });
    if let Some(s) = stop {
        e["message"]["stop_reason"] = s;
    }
    e
}

/// 本地命令输出（/effort、/model 写入 transcript 的形式）
fn command_output(content: &str) -> Value {
    json!({ "type": "user", "timestamp": ts(0), "message": { "role": "user", "content": content } })
}

fn jsonl(entries: &[Value]) -> String {
    entries.iter().map(|e| format!("{e}\n")).collect()
}

/// 在 work/t.jsonl 写 transcript，返回绝对路径
fn transcript(sb: &Sandbox, entries: &[Value]) -> String {
    sb.write("work/t.jsonl", jsonl(entries)).display().to_string()
}

/// stdin 无效时以 1 退出、stdout 为空，stderr 报出出错的字段
fn assert_invalid(sb: &Sandbox, stdin: &Value, field: &str) {
    sb.settings(&line(json!([w("model")])));
    let out = sb.run(stdin);
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""), "{stdin}");
    assert!(out.stderr.starts_with("statusline: stdin 状态 JSON 格式无效: "), "{stdin}: {}", out.stderr);
    assert!(out.stderr.contains(field), "{stdin}: {}", out.stderr);
}

/// 规格 4 节的示例：本轮 current_usage 为对象
fn turn_window() -> Value {
    json!({
        "context_window_size": 200000,
        "current_usage": { "input_tokens": 1000, "output_tokens": 500, "cache_read_input_tokens": 48000, "cache_creation_input_tokens": 2000 }
    })
}

// ---------- model / output-style / version / session-cost / terminal-width ----------

#[test]
fn model_name_sources_and_paren_suffix() {
    let sb = Sandbox::new();
    let cases: Vec<(Value, &str, &str)> = vec![
        (json!("claude-sonnet-4-5"), "模型: claude-sonnet-4-5", "claude-sonnet-4-5"),
        // display_name 优先于 id，末尾括号说明去掉
        (json!({ "id": "claude-opus-4-6", "display_name": "Opus 4.6 (1M context)" }), "模型: Opus 4.6", "Opus 4.6"),
        (json!({ "id": "claude-x" }), "模型: claude-x", "claude-x"),
        // display_name 为空串时不回退到 id
        (json!({ "id": "claude-x", "display_name": "" }), "", ""),
        (json!({}), "", ""),
        (json!(""), "", ""),
        // 从最左边能匹配到行尾的括号开始删除；括号后还有文字时不删
        (json!("a (b) c (d)"), "模型: a", "a"),
        (json!("Sonnet (beta) 4"), "模型: Sonnet (beta) 4", "Sonnet (beta) 4"),
        (json!("Opus\n(x)"), "模型: Opus", "Opus"),
        // 整个名字都是括号：带标签时只剩标签，rawValue 时隐藏
        (json!("(a)"), "模型: ", ""),
        // 不 trim
        (json!({ "display_name": " Opus" }), "模型:  Opus", " Opus"),
    ];
    for (model, labeled, raw_value) in cases {
        let stdin = json!({ "model": model });
        assert_eq!(render(&sb, &stdin, &[w("model"), raw("model")]), [labeled, raw_value], "{model}");
    }
    assert_eq!(one(&sb, &json!({}), w("model")), "");
}

#[test]
fn output_style_and_version() {
    let sb = Sandbox::new();
    let items = [w("output-style"), raw("output-style"), w("version"), raw("version")];
    let full = json!({ "output_style": { "name": "Explanatory" }, "version": "2.1.0" });
    assert_eq!(render(&sb, &full, &items), ["风格: Explanatory", "Explanatory", "v2.1.0", "2.1.0"]);
    for stdin in [json!({}), json!({ "output_style": {}, "version": "" }), json!({ "output_style": { "name": "" } })] {
        assert_eq!(render(&sb, &stdin, &items), ["", "", "", ""], "{stdin}");
    }
}

#[test]
fn minimalist_mode_forces_raw_values() {
    let sb = Sandbox::new();
    let stdin = json!({
        "model": "Opus (1M)", "version": "2.1.0", "output_style": { "name": "Learning" }, "cost": { "total_cost_usd": 1.5 },
        "effort": { "level": "high" }, "context_window": turn_window()
    });
    let items =
        ["model", "version", "output-style", "session-cost", "thinking-effort", "context-length", "context-percentage", "cache-hit-rate"]
            .map(w);
    assert_eq!(
        render_with(&sb, &stdin, &items, json!({ "minimalistMode": true })),
        ["Opus", "2.1.0", "Learning", "$1.50", "high", "51.0k", "25.8%", "96.0%"]
    );
}

#[test]
fn session_cost_uses_js_to_fixed() {
    let sb = Sandbox::new();
    let cases: Vec<(Value, &str)> = vec![
        (json!(0.125), "$0.13"),
        // 1.005 与 2.675 的精确值都略低于平局点
        (json!(1.005), "$1.00"),
        (json!(2.675), "$2.67"),
        (json!(-0.001), "$-0.00"),
        (json!(-0.0), "$0.00"),
        (json!(0), "$0.00"),
        (json!(0.0000001), "$0.00"),
        (json!(1234.5), "$1234.50"),
        // 数字字符串先 trim 再按 JS Number() 转换
        (json!(" 12.3456 "), "$12.35"),
        (json!("0x10"), "$16.00"),
        (json!("1e3"), "$1000.00"),
    ];
    for (cost, expected) in cases {
        let stdin = json!({ "cost": { "total_cost_usd": cost } });
        assert_eq!(
            render(&sb, &stdin, &[w("session-cost"), raw("session-cost")]),
            [format!("费用: {expected}"), expected.into()],
            "{cost}"
        );
    }
    for stdin in [json!({}), json!({ "cost": {} }), json!({ "cost": { "total_duration_ms": 5 } })] {
        assert_eq!(one(&sb, &stdin, w("session-cost")), "", "{stdin}");
    }
}

#[test]
fn terminal_width_from_env() {
    for (env, labeled, raw_value) in [("88cols", "终端: 88", "88"), ("  77", "终端: 77", "77"), ("120", "终端: 120", "120")] {
        let mut sb = Sandbox::new();
        sb.env("CCSTATUSLINE_WIDTH", env);
        assert_eq!(render(&sb, &json!({}), &[w("terminal-width"), raw("terminal-width")]), [labeled, raw_value], "{env}");
    }
}

// ---------- tokens-* ----------

#[test]
fn token_widgets_from_stdin_totals_without_transcript() {
    let sb = Sandbox::new();
    let items = [w("tokens-input"), w("tokens-output"), w("tokens-cached"), w("tokens-total"), raw("tokens-input")];
    let stdin = json!({ "context_window": { "total_input_tokens": 1250, "total_output_tokens": "-5" } });
    // 1.25 恰好是平局点，JS 进位；负数钳为 0；cached/total 没有 stdin 来源
    assert_eq!(render(&sb, &stdin, &items), ["输入: 1.3k", "输出: 0", "", "", "1.3k"]);
    let stdin = json!({ "context_window": { "total_input_tokens": null, "total_output_tokens": 999950 } });
    assert_eq!(render(&sb, &stdin, &items), ["", "输出: 1.0M", "", "", ""]);
    for stdin in [json!({}), json!({ "context_window": null }), json!({ "transcript_path": "", "context_window": {} })] {
        assert_eq!(render(&sb, &stdin, &items), ["", "", "", "", ""], "{stdin}");
    }
    // 空的 transcript_path 等同没有，回退到 stdin 总量
    let stdin = json!({ "transcript_path": "", "context_window": { "total_input_tokens": 42 } });
    assert_eq!(one(&sb, &stdin, w("tokens-input")), "输入: 42");
}

#[test]
fn token_widgets_prefer_transcript_even_when_unreadable() {
    let sb = Sandbox::new();
    let items = [w("tokens-input"), w("tokens-output"), w("tokens-cached"), w("tokens-total")];
    let totals = json!({ "total_input_tokens": 5000, "total_output_tokens": 6000 });
    // 文件不存在、路径是目录：全 0，不回退到 stdin
    for path in [sb.root.join("missing.jsonl"), sb.work.clone()] {
        let stdin = json!({ "transcript_path": path, "context_window": totals });
        assert_eq!(render(&sb, &stdin, &items), ["输入: 0", "输出: 0", "缓存: 0", "合计: 0"], "{}", path.display());
    }
}

/// 旧格式（没有 stop_reason）：全部 usage 条目计入；上下文长度取时间最新的主链条目
fn legacy_transcript(sb: &Sandbox) -> String {
    let mut sidechain = assistant(5, json!({ "input_tokens": 400, "output_tokens": 100 }), None);
    sidechain["isSidechain"] = json!(true);
    let mut api_error = assistant(9, json!({ "input_tokens": 7 }), None);
    api_error["isApiErrorMessage"] = json!(true);
    let path = transcript(
        sb,
        &[
            assistant(
                1,
                json!({ "input_tokens": 1000, "output_tokens": 200, "cache_read_input_tokens": 5000, "cache_creation_input_tokens": 300 }),
                None,
            ),
            sidechain,
            assistant(3, json!({ "input_tokens": 2000, "output_tokens": 300, "cache_read_input_tokens": 6000 }), None),
            api_error,
            json!({ "type": "user", "timestamp": ts(10), "message": { "role": "user", "content": "hi" } }),
        ],
    );
    // 无效 JSON 行跳过
    sb.write("work/t.jsonl", format!("{}not json\n", sb.read("work/t.jsonl")));
    path
}

#[test]
fn token_widgets_from_legacy_transcript() {
    let sb = Sandbox::new();
    let path = legacy_transcript(&sb);
    let stdin = json!({ "transcript_path": path, "context_window": { "total_input_tokens": 1, "total_output_tokens": 1 } });
    let items = [
        w("tokens-input"),
        w("tokens-output"),
        w("tokens-cached"),
        w("tokens-total"),
        raw("tokens-total"),
        w("context-length"),
        w("context-percentage"),
        w("context-percentage-usable"),
        w("context-bar"),
        w("context-window"),
    ];
    // input 1000+400+2000+7，output 600，cached 11000+300；上下文取 3 秒那条主链（sidechain、API 错误不参与）
    assert_eq!(
        render(&sb, &stdin, &items),
        [
            "输入: 3.4k",
            "输出: 600",
            "缓存: 11.3k",
            "合计: 15.3k",
            "15.3k",
            "上下文: 8.0k",
            "已用: 4.0%",
            "已用: 5.0%",
            "上下文: [█░░░░░░░░░░░░░░░] 8k/200k (4%)",
            "窗口: 200.0k",
        ]
    );
}

#[test]
fn token_widgets_filter_by_stop_reason() {
    let usage = |input: i64| json!({ "input_tokens": input, "output_tokens": input / 100, "cache_read_input_tokens": input / 1000 });
    let user = json!({ "type": "user", "timestamp": ts(6), "message": { "role": "user", "content": "next" } });
    let base = [
        assistant(1, usage(1000), Some(json!(null))),
        assistant(2, usage(2000), Some(json!("tool_use"))),
        // 没有 stop_reason 键、stop_reason 为假值：排除
        assistant(3, usage(4000), None),
        assistant(4, usage(16000), Some(json!(""))),
    ];
    let items = ["tokens-input", "tokens-output", "tokens-cached", "tokens-total", "context-length"].map(raw);
    let cases: Vec<(Vec<Value>, [&str; 5])> = vec![
        // 最后一条带 usage 的条目 stop_reason 为 null：计入（之后的无 usage 行不影响）
        (vec![assistant(5, usage(8000), Some(json!(null))), user.clone()], ["10.0k", "100", "10", "10.1k", "8.0k"]),
        // null 条目之后还有带 usage 的条目：null 条目不计入
        (vec![assistant(5, usage(8000), Some(json!(null))), assistant(6, usage(32000), None)], ["2.0k", "20", "2", "2.0k", "2.0k"]),
        (vec![assistant(5, usage(8000), Some(json!("end_turn")))], ["10.0k", "100", "10", "10.1k", "8.0k"]),
    ];
    for (tail, expected) in cases {
        let sb = Sandbox::new();
        let entries: Vec<Value> = base.iter().cloned().chain(tail).collect();
        let stdin = json!({ "transcript_path": transcript(&sb, &entries) });
        assert_eq!(render(&sb, &stdin, &items), expected);
    }
}

// ---------- cache-hit-rate / cache-read / cache-write ----------

const CACHE: [&str; 3] = ["cache-hit-rate", "cache-read", "cache-write"];

fn cache_items(metadata: Value) -> Vec<Value> {
    CACHE.iter().map(|t| meta(t, metadata.clone())).collect()
}

#[test]
fn cache_widgets_turn_scope() {
    let sb = Sandbox::new();
    let usage = |u: Value| json!({ "context_window": { "current_usage": u } });
    let cases: Vec<(Value, [&str; 3], [&str; 3])> = vec![
        (
            json!({ "context_window": turn_window() }),
            ["缓存命中: 96.0%", "缓存读取: 48.0k (94.1%)", "缓存写入: 2.0k (3.9%)"],
            ["缓存命中: 96.0%", "缓存读取: 48.0k (94.1%)", "缓存写入: 2.0k (3.9%)"],
        ),
        // 全 0：命中率分母为 0 显示 0.0%，读写占比分母为 0 不带百分比
        (usage(json!({})), ["缓存命中: 0.0%", "缓存读取: 0", "缓存写入: 0"], ["", "", ""]),
        (
            usage(json!({ "cache_read_input_tokens": 10 })),
            ["缓存命中: 100.0%", "缓存读取: 10 (100.0%)", "缓存写入: 0 (0.0%)"],
            ["缓存命中: 100.0%", "缓存读取: 10 (100.0%)", ""],
        ),
        (
            usage(json!({ "input_tokens": 30, "cache_creation_input_tokens": 10 })),
            ["缓存命中: 0.0%", "缓存读取: 0 (0.0%)", "缓存写入: 10 (25.0%)"],
            ["", "", "缓存写入: 10 (25.0%)"],
        ),
        // 负数与 null 字段按 0 计
        (
            usage(json!({ "input_tokens": -50, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 1 })),
            ["缓存命中: 75.0%", "缓存读取: 3 (75.0%)", "缓存写入: 1 (25.0%)"],
            ["缓存命中: 75.0%", "缓存读取: 3 (75.0%)", "缓存写入: 1 (25.0%)"],
        ),
        // current_usage 为数字、缺失或 null：没有本轮数据
        (usage(json!(5000)), ["缓存命中: n/a", "缓存读取: n/a", "缓存写入: n/a"], ["", "", ""]),
        (usage(json!(null)), ["缓存命中: n/a", "缓存读取: n/a", "缓存写入: n/a"], ["", "", ""]),
        (json!({}), ["缓存命中: n/a", "缓存读取: n/a", "缓存写入: n/a"], ["", "", ""]),
    ];
    for (stdin, shown, hide_when_empty) in cases {
        let mut items = cache_items(json!({}));
        items.extend(cache_items(json!({ "hideWhenEmpty": "true" })));
        let out = render(&sb, &stdin, &items);
        assert_eq!(out[..3], shown, "{stdin}");
        assert_eq!(out[3..], hide_when_empty, "{stdin}");
    }
    // 开关只认字符串 "true"
    let stdin = usage(json!({}));
    assert_eq!(render(&sb, &stdin, &cache_items(json!({ "hideWhenEmpty": "TRUE" }))), ["缓存命中: 0.0%", "缓存读取: 0", "缓存写入: 0"]);
    assert_eq!(render(&sb, &json!({ "context_window": turn_window() }), &CACHE.map(raw)), ["96.0%", "48.0k (94.1%)", "2.0k (3.9%)"]);
}

#[test]
fn cache_widgets_session_scope() {
    let session = json!({ "cacheScopeSession": "true" });
    let sb = Sandbox::new();
    let path = legacy_transcript(&sb);
    // 会话范围读 transcript，忽略本轮 current_usage：read 11000、creation 300、input 3407
    let stdin = json!({ "transcript_path": path, "context_window": turn_window() });
    assert_eq!(render(&sb, &stdin, &cache_items(session.clone())), ["缓存命中: 97.3%", "缓存读取: 11.0k (74.8%)", "缓存写入: 300 (2.0%)"]);
    // 没有 transcript_path：n/a；transcript 不存在：全 0
    let stdin = json!({ "context_window": turn_window() });
    assert_eq!(render(&sb, &stdin, &cache_items(session.clone())), ["缓存命中: n/a", "缓存读取: n/a", "缓存写入: n/a"]);
    let stdin = json!({ "transcript_path": sb.root.join("missing.jsonl") });
    assert_eq!(render(&sb, &stdin, &cache_items(session)), ["缓存命中: 0.0%", "缓存读取: 0", "缓存写入: 0"]);
    let both = json!({ "cacheScopeSession": "true", "hideWhenEmpty": "true" });
    assert_eq!(render(&sb, &stdin, &cache_items(both)), ["", "", ""]);
    // "TRUE" 不启用会话范围
    let stdin = json!({ "transcript_path": path, "context_window": turn_window() });
    assert_eq!(one(&sb, &stdin, meta("cache-hit-rate", json!({ "cacheScopeSession": "TRUE" }))), "缓存命中: 96.0%");
}

// ---------- context-length / context-window ----------

#[test]
fn context_length_format_tokens_thresholds() {
    let sb = Sandbox::new();
    let cases: Vec<(Value, &str)> = vec![
        (json!(0), "0"),
        (json!(0.5), "0.5"),
        (json!(999), "999"),
        (json!(1000), "1.0k"),
        (json!(1250), "1.3k"),
        // 18.45 的精确值略低于平局点
        (json!(18450), "18.4k"),
        (json!(999949), "999.9k"),
        (json!(999950), "1.0M"),
        (json!(12345678), "12.3M"),
        (json!(1e9), "1000.0M"),
        (json!("140.00000000000003"), "140.00000000000003"),
        (json!("0x10"), "16"),
        (json!(-5), "0"),
    ];
    for (n, expected) in cases {
        let stdin = json!({ "context_window": { "current_usage": n } });
        assert_eq!(
            render(&sb, &stdin, &[w("context-length"), raw("context-length")]),
            [format!("上下文: {expected}"), expected.into()],
            "{n}"
        );
    }
}

#[test]
fn context_length_sources_and_precedence() {
    let sb = Sandbox::new();
    let path = legacy_transcript(&sb);
    let cases: Vec<(Value, &str)> = vec![
        // current_usage 对象：input + creation + read，不含 output
        (json!({ "context_window": turn_window() }), "51.0k"),
        (json!({ "transcript_path": path, "context_window": turn_window() }), "51.0k"),
        (json!({ "transcript_path": path, "context_window": { "current_usage": 777 } }), "777"),
        // 没有 current_usage 时由 used_percentage × 窗口推算
        (json!({ "context_window": { "context_window_size": 1000000, "used_percentage": 12.5 } }), "125.0k"),
        (json!({ "transcript_path": path, "context_window": { "context_window_size": 1000000, "used_percentage": 12.5 } }), "125.0k"),
        // 有百分比但没有窗口大小：无法推算，回退到 transcript
        (json!({ "transcript_path": path, "context_window": { "used_percentage": 12.5, "current_usage": null } }), "8.0k"),
        (json!({ "transcript_path": path }), "8.0k"),
        (json!({ "transcript_path": sb.root.join("missing") }), "0"),
        (json!({ "context_window": { "used_percentage": 12.5 } }), ""),
        (json!({ "context_window": { "context_window_size": 200000 } }), ""),
        (json!({}), ""),
    ];
    for (stdin, expected) in cases {
        assert_eq!(one(&sb, &stdin, raw("context-length")), expected, "{stdin}");
    }
}

#[test]
fn context_window_size_sources() {
    let sb = Sandbox::new();
    let size = |s: Value, model: Value| json!({ "model": model, "context_window": { "context_window_size": s } });
    let model = |m: Value| json!({ "model": m });
    let cases: Vec<(Value, &str)> = vec![
        (json!({}), "200.0k"),
        (json!({ "context_window": null }), "200.0k"),
        // stdin 窗口大小优先于模型名
        (size(json!(200000), json!("x [1m]")), "200.0k"),
        (json!({ "context_window": { "context_window_size": "1000000" } }), "1.0M"),
        (json!({ "context_window": { "context_window_size": 128000 } }), "128.0k"),
        // 窗口大小为 0、负数或 null 时按模型名推断
        (size(json!(0), json!("claude-opus-4-6[1m]")), "1.0M"),
        (size(json!(-1), json!("claude-opus-4-6[1m]")), "1.0M"),
        (size(json!(null), json!("claude-opus-4-6[1m]")), "1.0M"),
        (model(json!("claude-opus-4-6")), "200.0k"),
        (model(json!({ "id": "claude-opus-4-6", "display_name": "Opus 4.6 (1M context)" })), "1.0M"),
        // id 为空串时模型标识为空，不回退到 display_name
        (model(json!({ "id": "", "display_name": "Opus (1M)" })), "200.0k"),
        (model(json!({ "display_name": "Opus (1M)" })), "1.0M"),
        (model(json!("x [1.5m]")), "1.5M"),
        (model(json!("x (1_000k)")), "1.0M"),
        (model(json!("x (1,000 K]")), "1.0M"),
        (model(json!("Sonnet 500K token context")), "500.0k"),
        (model(json!("foo-128k")), "128.0k"),
        (model(json!("x 1Mcontexts")), "200.0k"),
        // 括号内的值为 0：第二个正则从头找到同一个 0k，同样无效
        (model(json!("x (0k) 300k")), "200.0k"),
        // Kelvin 符号不是 k
        (model(json!("x 2\u{212A}")), "200.0k"),
    ];
    for (stdin, expected) in cases {
        assert_eq!(
            render(&sb, &stdin, &[w("context-window"), raw("context-window")]),
            [format!("窗口: {expected}"), expected.into()],
            "{stdin}"
        );
    }
}

#[test]
fn context_window_fallback_env() {
    let cases = [("300000abc", "300.0k"), ("1e6", "1"), ("0", "200.0k"), ("-5", "200.0k"), ("abc", "200.0k"), ("", "200.0k")];
    for (env, expected) in cases {
        let mut sb = Sandbox::new();
        sb.env("CCSTATUSLINE_CONTEXT_SIZE_FALLBACK", env);
        assert_eq!(one(&sb, &json!({}), raw("context-window")), expected, "{env:?}");
        // 模型名推断优先于环境变量
        assert_eq!(one(&sb, &json!({ "model": "x (1m)" }), raw("context-window")), "1.0M", "{env:?}");
    }
}

// ---------- context-percentage / context-percentage-usable ----------

#[test]
fn context_percentage_from_stdin() {
    let sb = Sandbox::new();
    let inverse = json!({ "inverse": "true" });
    let items = [w("context-percentage"), meta("context-percentage", inverse), raw("context-percentage")];
    let pct = |p: Value| json!({ "context_window": { "used_percentage": p, "remaining_percentage": 10 } });
    let cases: Vec<(Value, [&str; 3])> = vec![
        // 剩余固定为 100 - 已用，不读 remaining_percentage；0.25 与 99.75 是平局点，JS 进位
        (pct(json!(0.25)), ["已用: 0.3%", "剩余: 99.8%", "0.3%"]),
        (pct(json!(12.34)), ["已用: 12.3%", "剩余: 87.7%", "12.3%"]),
        (pct(json!(130)), ["已用: 100.0%", "剩余: 0.0%", "100.0%"]),
        (pct(json!(-5)), ["已用: 0.0%", "剩余: 100.0%", "0.0%"]),
        (pct(json!("40")), ["已用: 40.0%", "剩余: 60.0%", "40.0%"]),
        // used_percentage 优先于 current_usage
        (
            json!({ "context_window": { "used_percentage": 40, "context_window_size": 200000, "current_usage": 190000 } }),
            ["已用: 40.0%", "剩余: 60.0%", "40.0%"],
        ),
        // 没有百分比：current_usage 总量（含 output）/ 窗口；74.25 是平局点
        (json!({ "context_window": turn_window() }), ["已用: 25.8%", "剩余: 74.3%", "25.8%"]),
        (
            json!({ "context_window": { "context_window_size": 200000, "current_usage": 50000, "used_percentage": null } }),
            ["已用: 25.0%", "剩余: 75.0%", "25.0%"],
        ),
        (json!({ "context_window": { "context_window_size": 1000, "current_usage": 5000 } }), ["已用: 100.0%", "剩余: 0.0%", "100.0%"]),
        // 没有窗口大小、没有 transcript：隐藏
        (json!({ "context_window": { "current_usage": 50000 } }), ["", "", ""]),
        (json!({}), ["", "", ""]),
    ];
    for (stdin, expected) in cases {
        assert_eq!(render(&sb, &stdin, &items), expected, "{stdin}");
    }
    // inverse 只认 "true"
    assert_eq!(one(&sb, &pct(json!(30)), meta("context-percentage", json!({ "inverse": "TRUE" }))), "已用: 30.0%");
}

#[test]
fn context_percentage_slider_display() {
    let sb = Sandbox::new();
    let stdin = json!({ "context_window": { "used_percentage": 25 } });
    let items = [
        meta("context-percentage", json!({ "display": "slider" })),
        meta("context-percentage", json!({ "display": "slider-only" })),
        meta("context-percentage", json!({ "display": "slider", "inverse": "true" })),
        meta("context-percentage", json!({ "display": "slider-only", "inverse": "true" })),
        // 其他取值当作文本
        meta("context-percentage", json!({ "display": "progress" })),
        widget("context-percentage", json!({ "rawValue": true, "metadata": { "display": "slider" } })),
    ];
    // 填充格数 round(p/10)：25% → 3（2.5 进位），75% → 8
    assert_eq!(
        render(&sb, &stdin, &items),
        ["已用: ▓▓▓░░░░░░░ 25.0%", "已用: ▓▓▓░░░░░░░", "剩余: ▓▓▓▓▓▓▓▓░░ 75.0%", "剩余: ▓▓▓▓▓▓▓▓░░", "已用: 25.0%", "▓▓▓░░░░░░░ 25.0%"]
    );
    let stdin = json!({ "context_window": { "used_percentage": 100 } });
    assert_eq!(one(&sb, &stdin, meta("context-percentage", json!({ "display": "slider" }))), "已用: ▓▓▓▓▓▓▓▓▓▓ 100.0%");
    let stdin = json!({ "context_window": { "used_percentage": 4 } });
    assert_eq!(one(&sb, &stdin, meta("context-percentage", json!({ "display": "slider-only" }))), "已用: ░░░░░░░░░░");
}

/// 单条主链记录、上下文长度为 n 的 transcript
fn context_transcript(sb: &Sandbox, n: i64) -> String {
    transcript(
        sb,
        &[assistant(
            1,
            json!({ "input_tokens": n / 2, "output_tokens": 999, "cache_read_input_tokens": n - n / 2 }),
            Some(json!("end_turn")),
        )],
    )
}

#[test]
fn context_percentages_fall_back_to_transcript() {
    let sb = Sandbox::new();
    let path = context_transcript(&sb, 50000);
    let items = [raw("context-percentage"), raw("context-percentage-usable")];
    let with = |extra: Value| json!({ "transcript_path": path }).merged(extra);
    let cases: Vec<(Value, [&str; 2])> = vec![
        // 默认窗口 200000，可用 160000
        (with(json!({})), ["25.0%", "31.3%"]),
        (with(json!({ "model": "claude-opus-4-6[1m]" })), ["5.0%", "6.3%"]),
        // 只有窗口大小：分母用它
        (with(json!({ "context_window": { "context_window_size": 100000 } })), ["50.0%", "62.5%"]),
        (with(json!({ "context_window": { "context_window_size": 40000 } })), ["100.0%", "100.0%"]),
        (json!({ "transcript_path": sb.root.join("missing") }), ["0.0%", "0.0%"]),
        // stdin 有数据时不看 transcript
        (with(json!({ "context_window": { "used_percentage": 10, "context_window_size": 200000 } })), ["10.0%", "12.5%"]),
    ];
    for (stdin, expected) in cases {
        assert_eq!(render(&sb, &stdin, &items), expected, "{stdin}");
    }
    let mut sb = Sandbox::new();
    sb.env("CCSTATUSLINE_CONTEXT_SIZE_FALLBACK", "100000");
    let stdin = json!({ "transcript_path": context_transcript(&sb, 40000) });
    assert_eq!(render(&sb, &stdin, &items), ["40.0%", "50.0%"]);
}

#[test]
fn context_percentage_usable_from_stdin() {
    let sb = Sandbox::new();
    let items = [
        w("context-percentage-usable"),
        meta("context-percentage-usable", json!({ "inverse": "true" })),
        meta("context-percentage-usable", json!({ "display": "slider" })),
        meta("context-percentage-usable", json!({ "display": "slider-only", "inverse": "true" })),
    ];
    let window = |size: Value, usage: Value| json!({ "context_window": { "context_window_size": size, "current_usage": usage } });
    let cases: Vec<(Value, [&str; 4])> = vec![
        // 分子不含 output：51000 / 160000
        (json!({ "context_window": turn_window() }), ["已用: 31.9%", "剩余: 68.1%", "已用: ▓▓▓░░░░░░░ 31.9%", "剩余: ▓▓▓▓▓▓▓░░░"]),
        // 由百分比推算上下文长度：25% × 200000 / 160000 = 31.25（平局点，JS 进位）
        (
            json!({ "context_window": { "context_window_size": 200000, "used_percentage": 25 } }),
            ["已用: 31.3%", "剩余: 68.8%", "已用: ▓▓▓░░░░░░░ 31.3%", "剩余: ▓▓▓▓▓▓▓░░░"],
        ),
        (window(json!(1000000), json!(400000)), ["已用: 50.0%", "剩余: 50.0%", "已用: ▓▓▓▓▓░░░░░ 50.0%", "剩余: ▓▓▓▓▓░░░░░"]),
        // 没有窗口大小：按模型名推断
        (
            json!({ "model": "x (1m)", "context_window": { "current_usage": 80000 } }),
            ["已用: 10.0%", "剩余: 90.0%", "已用: ▓░░░░░░░░░ 10.0%", "剩余: ▓▓▓▓▓▓▓▓▓░"],
        ),
        (window(json!(1000), json!(5000)), ["已用: 100.0%", "剩余: 0.0%", "已用: ▓▓▓▓▓▓▓▓▓▓ 100.0%", "剩余: ░░░░░░░░░░"]),
        // 窗口为 1：可用 0，0/0 得 NaN；正数 / 0 得 Infinity，钳为 100
        (window(json!(1), json!(0)), ["已用: NaN%", "剩余: NaN%", "已用: ░░░░░░░░░░ NaN%", "剩余: ░░░░░░░░░░"]),
        (window(json!(1), json!(5)), ["已用: 100.0%", "剩余: 0.0%", "已用: ▓▓▓▓▓▓▓▓▓▓ 100.0%", "剩余: ░░░░░░░░░░"]),
        (json!({ "context_window": { "context_window_size": 200000 } }), ["", "", "", ""]),
        (json!({}), ["", "", "", ""]),
    ];
    for (stdin, expected) in cases {
        assert_eq!(render(&sb, &stdin, &items), expected, "{stdin}");
    }
}

// ---------- context-bar ----------

#[test]
fn context_bar_display_modes() {
    let sb = Sandbox::new();
    let stdin = json!({ "context_window": { "context_window_size": 200000, "current_usage": 50000 } });
    let bar = |display: &str| meta("context-bar", json!({ "display": display }));
    let items = [
        w("context-bar"),
        bar("progress"),
        bar("slider"),
        bar("slider-only"),
        bar("other"),
        widget("context-bar", json!({ "rawValue": true, "metadata": { "display": "slider" } })),
    ];
    assert_eq!(
        render(&sb, &stdin, &items),
        [
            "上下文: [████░░░░░░░░░░░░] 50k/200k (25%)".to_string(),
            format!("上下文: [{}{}] 50k/200k (25%)", "█".repeat(8), "░".repeat(24)),
            "上下文: ▓▓▓░░░░░░░ 50k/200k (25%)".into(),
            "上下文: ▓▓▓░░░░░░░".into(),
            "上下文: [████░░░░░░░░░░░░] 50k/200k (25%)".into(),
            "▓▓▓░░░░░░░ 50k/200k (25%)".into(),
        ]
    );
}

#[test]
fn context_bar_values_and_rounding() {
    let sb = Sandbox::new();
    let window = |size: Value, usage: Value| json!({ "context_window": { "context_window_size": size, "current_usage": usage } });
    let cases: Vec<(Value, &str)> = vec![
        // 不含 output：51000 / 200000 = 25.5% → 26
        (json!({ "context_window": turn_window() }), "[████░░░░░░░░░░░░] 51k/200k (26%)"),
        (window(json!(200000), json!(25000)), "[██░░░░░░░░░░░░░░] 25k/200k (13%)"),
        (window(json!(200000), json!(1)), "[░░░░░░░░░░░░░░░░] 1/200k (0%)"),
        (window(json!(200000), json!(0)), "[░░░░░░░░░░░░░░░░] 0/200k (0%)"),
        // 整数千位：18.5k → 19k；超过窗口钳为 100%
        (window(json!(1000), json!(18500)), "[████████████████] 19k/1k (100%)"),
        (window(json!(2000000), json!(999499)), "[████████░░░░░░░░] 999k/2.0M (50%)"),
        (window(json!(2000000), json!(999500)), "[████████░░░░░░░░] 1.0M/2.0M (50%)"),
        (json!({ "context_window": { "context_window_size": 1000000, "used_percentage": 75 } }), "[████████████░░░░] 750k/1.0M (75%)"),
    ];
    for (stdin, expected) in cases {
        assert_eq!(one(&sb, &stdin, raw("context-bar")), expected, "{stdin}");
    }
}

#[test]
fn context_bar_sources() {
    let sb = Sandbox::new();
    let path = context_transcript(&sb, 250000);
    let with = |extra: Value| json!({ "transcript_path": path }).merged(extra);
    let cases: Vec<(Value, &str)> = vec![
        // 只有 transcript：窗口由模型名或默认值推断
        (with(json!({ "model": "m [1m]" })), "[████░░░░░░░░░░░░] 250k/1.0M (25%)"),
        (with(json!({})), "[████████████████] 250k/200k (100%)"),
        // 只有 stdin 窗口：上下文长度取 transcript
        (with(json!({ "context_window": { "context_window_size": 500000 } })), "[████████░░░░░░░░] 250k/500k (50%)"),
        // 只有 stdin 上下文长度：有 transcript_path 才推断窗口
        (with(json!({ "context_window": { "current_usage": 50000 } })), "[████░░░░░░░░░░░░] 50k/200k (25%)"),
        (
            json!({ "transcript_path": sb.root.join("missing"), "context_window": { "current_usage": 50000 } }),
            "[████░░░░░░░░░░░░] 50k/200k (25%)",
        ),
        (json!({ "context_window": { "current_usage": 50000 } }), ""),
        (json!({ "model": "m [1m]", "context_window": { "context_window_size": 200000 } }), ""),
        (json!({ "model": "m [1m]" }), ""),
        // stdin 两项齐全时不看 transcript
        (with(json!({ "context_window": { "context_window_size": 100000, "current_usage": 10000 } })), "[██░░░░░░░░░░░░░░] 10k/100k (10%)"),
    ];
    for (stdin, expected) in cases {
        assert_eq!(one(&sb, &stdin, raw("context-bar")), expected, "{stdin}");
    }
}

// ---------- flexMode full-until-compact 依赖已用百分比 ----------

#[test]
fn full_until_compact_uses_context_percentage() {
    let sb = Sandbox::new();
    let text = "x".repeat(100);
    let settings = line_with(
        json!([widget("custom-text", json!({ "customText": text }))]),
        json!({ "flexMode": "full-until-compact", "compactThreshold": 60 }),
    );
    sb.settings(&settings);
    let truncated = format!("{}...", "x".repeat(77));
    let path = context_transcript(&sb, 150000);
    let (truncated, text) = (truncated.as_str(), text.as_str());
    let cases: Vec<(Value, &str)> = vec![
        // 达到阈值：宽度 120 - 40，否则 120 - 6
        (json!({ "context_window": { "used_percentage": 70 } }), truncated),
        (json!({ "context_window": { "used_percentage": 60 } }), truncated),
        (json!({ "context_window": { "used_percentage": 50 } }), text),
        (json!({ "transcript_path": path }), truncated),
        (json!({}), text),
    ];
    for (stdin, expected) in cases {
        assert_eq!(sb.run(&stdin).ok(), [expected], "{stdin}");
    }
}

// ---------- thinking-effort ----------

fn effort_line(level: &str) -> Value {
    command_output(&format!("<local-command-stdout>Set effort level to {level}</local-command-stdout>"))
}

fn model_line(rest: &str) -> Value {
    command_output(&format!("<local-command-stdout>Set model to {rest}</local-command-stdout>"))
}

#[test]
fn thinking_effort_from_stdin() {
    let mut sb = Sandbox::new();
    // 设置文件与 transcript 都没有时为 default
    sb.env("CLAUDE_CONFIG_DIR", sb.root.join("none").display().to_string());
    let level = |l: &str| json!({ "effort": { "level": l } });
    let cases: Vec<(Value, String)> = vec![
        (level("HIGH"), "high".into()),
        (level("xhigh"), "xhigh".into()),
        (level("super-max"), "super-max?".into()),
        (level("Turbo2"), "turbo2?".into()),
        (level("x"), "default".into()),
        (level("--"), "default".into()),
        (level("has space"), "default".into()),
        // 未知级别最长 20 个字符
        (level(&"a".repeat(21)), "default".into()),
        (level(&"a".repeat(20)), format!("{}?", "a".repeat(20))),
        (json!({ "effort": { "level": null } }), "default".into()),
        (json!({ "effort": null }), "default".into()),
        (json!({}), "default".into()),
    ];
    for (stdin, expected) in cases {
        assert_eq!(
            render(&sb, &stdin, &[w("thinking-effort"), raw("thinking-effort")]),
            [format!("思考: {expected}"), expected],
            "{stdin}"
        );
    }
}

#[test]
fn thinking_effort_source_precedence() {
    let stdin_level = |level: Value| json!({ "effort": { "level": level } });
    let cases: Vec<(Value, &str)> = vec![
        (stdin_level(json!("Max")), "max"),
        // level 为 null：直接 default，不看 transcript 与设置
        (stdin_level(json!(null)), "default"),
        // level 无效、为空或缺失：回退到 transcript
        (stdin_level(json!("")), "low"),
        (stdin_level(json!("x")), "low"),
        (json!({ "effort": {} }), "low"),
        (json!({ "effort": null }), "low"),
    ];
    for (stdin, expected) in cases {
        let sb = Sandbox::new();
        sb.write(sb.home.join(".claude/settings.json"), r#"{"effortLevel":"medium"}"#);
        let stdin = stdin.merged(json!({ "transcript_path": transcript(&sb, &[effort_line("low")]) }));
        assert_eq!(one(&sb, &stdin, raw("thinking-effort")), expected, "{stdin}");
    }
    // transcript 没有结果、文件不存在或路径为空：回退到设置
    for path in [json!(null), json!(""), json!("missing.jsonl")] {
        let sb = Sandbox::new();
        sb.write(sb.home.join(".claude/settings.json"), r#"{"effortLevel":"medium"}"#);
        let mut stdin = json!({});
        if !path.is_null() {
            stdin["transcript_path"] = path.clone();
        }
        assert_eq!(one(&sb, &stdin, raw("thinking-effort")), "medium", "{path}");
    }
}

#[test]
fn thinking_effort_from_transcript_commands() {
    let ansi = command_output("\x1b[1m <local-command-stdout>Set effort level to \x1b[32mlow\x1b[0m</local-command-stdout>");
    let array = json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "<local-command-stdout>Set effort level to low</local-command-stdout>" }] } });
    let cases: Vec<(Vec<Value>, &str)> = vec![
        // 取最后一条决定性行
        (vec![effort_line("low"), effort_line("MAX (this session)")], "max"),
        (vec![effort_line("high"), model_line("Opus (1M) with XHIGH effort")], "xhigh"),
        (vec![model_line("Opus with low effort"), effort_line("medium")], "medium"),
        (vec![command_output("<local-command-stdout>Set model to with max EFFORT</LOCAL-command-stdout>")], "max"),
        // \b 回溯：high- → high，a-b_c → a-
        (vec![effort_line("high-")], "high"),
        (vec![effort_line("a-b_c")], "a-?"),
        (vec![effort_line("Turbo")], "turbo?"),
        // ANSI 序列与首尾空白去掉后再匹配
        (vec![effort_line("high"), ansi], "low"),
        // 不匹配的 effort 行、结构化 content、前缀大小写不符、普通消息：继续向前找
        (vec![effort_line("high"), effort_line("?")], "high"),
        (vec![effort_line("high"), array], "high"),
        (vec![effort_line("high"), command_output("<local-command-stdout>set effort level to low</local-command-stdout>")], "high"),
        (vec![effort_line("high"), command_output("Set effort level to low")], "high"),
        // 最后一条 model 行没有 with X effort：停止查找，回退到设置
        (vec![effort_line("high"), model_line("Opus")], "medium"),
        (vec![effort_line("high"), model_line("Opus with  max effort")], "medium"),
        // effort 行匹配但归一化无效：同样回退到设置
        (vec![effort_line("high"), effort_line("x")], "medium"),
        (vec![], "medium"),
    ];
    for (entries, expected) in cases {
        let sb = Sandbox::new();
        sb.write(sb.home.join(".claude/settings.json"), r#"{"effortLevel":"medium"}"#);
        let stdin = json!({ "transcript_path": transcript(&sb, &entries) });
        assert_eq!(one(&sb, &stdin, raw("thinking-effort")), expected, "{entries:?}");
    }
}

#[test]
fn thinking_effort_transcript_line_formats() {
    let decisive = |level: &str| effort_line(level).to_string();
    // 超过 64 KiB 的决定性行；带标记但 content 为数组的超长行不算
    let pad = "y".repeat(200_000);
    let mut long = effort_line("high");
    long["pad"] = json!(pad);
    let tool = json!({ "message": { "content": [{ "type": "tool_result", "content": format!("{pad}<local-command-stdout>Set effort level to low</local-command-stdout>") }] } });
    let cases: Vec<(String, &str)> = vec![
        (format!("{long}\n{tool}\n"), "high"),
        // 开头的 BOM 与 CRLF 行尾
        (format!("\u{feff}{}\r\n{}\r\n", decisive("low"), decisive("max")), "max"),
        (format!("\u{feff}{}\r\n", decisive("low")), "low"),
        // 空行与无效 JSON 行跳过
        (format!("{}\n\n{{broken\n", decisive("medium")), "medium"),
    ];
    for (content, expected) in cases {
        let sb = Sandbox::new();
        let path = sb.write("work/t.jsonl", &content);
        assert_eq!(
            one(&sb, &json!({ "transcript_path": path }), raw("thinking-effort")),
            expected,
            "{:?}",
            content.chars().take(80).collect::<String>()
        );
    }
}

#[test]
fn thinking_effort_transcript_updates_between_runs() {
    let sb = Sandbox::new();
    let path = transcript(&sb, &[effort_line("low"), json!({ "type": "user", "message": { "content": "hi" } })]);
    let stdin = json!({ "transcript_path": path });
    let run = || one(&sb, &stdin, raw("thinking-effort"));
    assert_eq!(run(), "low");
    // 追加：末尾没有换行的行也参与
    let appended = format!("{}{}", sb.read("work/t.jsonl"), effort_line("xhigh"));
    sb.write("work/t.jsonl", &appended);
    assert_eq!(run(), "xhigh");
    sb.write("work/t.jsonl", format!("{appended}\n{}", jsonl(&[model_line("Opus")])));
    assert_eq!(run(), "default");
    // 改写为更短的内容、改写为等长的不同内容：重新扫描
    sb.write("work/t.jsonl", jsonl(&[effort_line("low")]));
    assert_eq!(run(), "low");
    sb.write("work/t.jsonl", jsonl(&[effort_line("max")]));
    assert_eq!(run(), "max");
}

#[test]
fn thinking_effort_from_claude_settings() {
    let cases: Vec<(&str, &str)> = vec![
        (r#"{"effortLevel":"Medium"}"#, "medium"),
        (r#"{"effortLevel":"turbo","model":"opus"}"#, "turbo?"),
        // 重复键以最后一个为准
        (r#"{"effortLevel":"low","effortLevel":"high"}"#, "high"),
        (r#"{"effortLevel":""}"#, "default"),
        (r#"{"effortLevel":5}"#, "default"),
        (r#"{"effortLevel":null}"#, "default"),
        (r#"{"model":"opus"}"#, "default"),
        ("not json", "default"),
        ("[]", "default"),
    ];
    for (content, expected) in cases {
        let sb = Sandbox::new();
        sb.write(sb.home.join(".claude/settings.json"), content);
        assert_eq!(one(&sb, &json!({}), raw("thinking-effort")), expected, "{content}");
    }
}

#[test]
fn thinking_effort_settings_location() {
    // (CLAUDE_CONFIG_DIR，期望)：~/.claude 中为 high，root/cfg 中为 low
    let cases: Vec<(Option<&str>, &str)> = vec![
        (None, "high"),
        (Some(""), "high"),
        (Some("{root}/cfg"), "low"),
        (Some("{root}/cfg/../cfg/"), "low"),
        // 相对路径基于进程工作目录（work）
        (Some("../cfg"), "low"),
        // 不存在的目录照样使用；是普通文件时回到 ~/.claude
        (Some("{root}/absent"), "default"),
        (Some("{root}/file"), "high"),
    ];
    for (dir, expected) in cases {
        let mut sb = Sandbox::new();
        sb.write(sb.home.join(".claude/settings.json"), r#"{"effortLevel":"high"}"#);
        sb.write("cfg/settings.json", r#"{"effortLevel":"low"}"#);
        sb.write("file", r#"{"effortLevel":"max"}"#);
        if let Some(d) = dir {
            sb.env("CLAUDE_CONFIG_DIR", d.replace("{root}", &sb.root.display().to_string()));
        }
        assert_eq!(one(&sb, &json!({ "cwd": sb.work }), raw("thinking-effort")), expected, "{dir:?}");
    }
}

#[test]
fn thinking_effort_ignores_other_settings_files() {
    // 只读配置目录下的 settings.json；项目级与 local 设置不参与
    let sb = Sandbox::new();
    for p in
        [sb.work.join(".claude/settings.json"), sb.work.join(".claude/settings.local.json"), sb.home.join(".claude/settings.local.json")]
    {
        sb.write(p, r#"{"effortLevel":"max"}"#);
    }
    let stdin = json!({ "cwd": sb.work, "workspace": { "current_dir": sb.work, "project_dir": sb.work } });
    assert_eq!(one(&sb, &stdin, w("thinking-effort")), "思考: default");
}

// ---------- 默认颜色与输入校验 ----------

#[test]
fn default_colors() {
    let sb = Sandbox::new();
    let stdin = json!({
        "model": "Opus", "version": "2.1.0", "output_style": { "name": "Learning" }, "cost": { "total_cost_usd": 1 },
        "effort": { "level": "high" }, "transcript_path": sb.root.join("missing"), "context_window": turn_window()
    });
    let cases = [
        ("tokens-input", "26", "输入: 0"),
        ("tokens-output", "188", "输出: 0"),
        ("tokens-cached", "30", "缓存: 0"),
        ("tokens-total", "30", "合计: 0"),
        ("cache-hit-rate", "70", "缓存命中: 96.0%"),
        ("cache-read", "70", "缓存读取: 48.0k (94.1%)"),
        ("cache-write", "178", "缓存写入: 2.0k (3.9%)"),
        ("context-length", "59", "上下文: 51.0k"),
        ("context-window", "59", "窗口: 200.0k"),
        ("context-percentage", "26", "已用: 25.8%"),
        ("context-percentage-usable", "70", "已用: 31.9%"),
        ("context-bar", "26", "上下文: [████░░░░░░░░░░░░] 51k/200k (26%)"),
        ("session-cost", "70", "费用: $1.00"),
        ("model", "30", "模型: Opus"),
        ("output-style", "30", "风格: Learning"),
        ("thinking-effort", "96", "思考: high"),
        ("version", "", "v2.1.0"),
        ("terminal-width", "", "终端: 120"),
    ];
    let lines: Vec<Value> = cases.iter().map(|(t, _, _)| json!([w(t)])).collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 2, "flexMode": "full", "lines": lines }));
    let out = sb.run(&stdin);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    // gray 不输出颜色序列
    let expected: Vec<String> =
        cases.iter().map(|(_, c, text)| if c.is_empty() { text.to_string() } else { format!("\x1b[38;5;{c}m{text}\x1b[39m") }).collect();
    assert_eq!(out.lines(), expected);
}

#[test]
fn invalid_context_fields_reject_stdin() {
    let sb = Sandbox::new();
    let cases: Vec<(Value, &str)> = vec![
        (json!({ "cost": null }), "cost"),
        (json!({ "cost": { "total_cost_usd": null } }), "total_cost_usd"),
        (json!({ "cost": { "total_cost_usd": "abc" } }), "total_cost_usd"),
        (json!({ "cost": { "total_cost_usd": " " } }), "total_cost_usd"),
        (json!({ "context_window": "x" }), "context_window"),
        (json!({ "context_window": { "context_window_size": true } }), "context_window_size"),
        (json!({ "context_window": { "used_percentage": "12%" } }), "used_percentage"),
        (json!({ "context_window": { "current_usage": "x" } }), "current_usage"),
        (json!({ "context_window": { "current_usage": { "input_tokens": "x" } } }), "input_tokens"),
        (json!({ "model": 5 }), "model"),
        (json!({ "model": { "id": 5 } }), "id"),
        (json!({ "output_style": { "name": 1 } }), "name"),
        (json!({ "version": 2 }), "version"),
        (json!({ "effort": { "level": 5 } }), "level"),
        (json!({ "effort": "high" }), "effort"),
    ];
    for (stdin, field) in cases {
        assert_invalid(&sb, &stdin, field);
    }
}
