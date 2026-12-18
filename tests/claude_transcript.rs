// transcript 组 widget：input/output/total-speed、session-clock、compaction-counter、cache-timer、block-timer。
// 覆盖显示选项、transcript 解析的边界情况、增量读取缓存与 5 小时块缓存。规格见 docs/ccstatusline/05。
mod common;

use common::*;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const SEC: i64 = 1000;
const MIN: i64 = 60 * SEC;
const HOUR: i64 = 60 * MIN;
const BLOCK: i64 = 5 * HOUR;

// ---------- transcript 记录 ----------

fn user(ms: i64) -> Value {
    json!({ "type": "user", "timestamp": iso(ms) })
}

fn asst(ms: i64, input: u64, output: u64) -> Value {
    json!({ "type": "assistant", "timestamp": iso(ms), "message": { "usage": { "input_tokens": input, "output_tokens": output } } })
}

fn system(ms: i64) -> Value {
    json!({ "type": "system", "timestamp": iso(ms) })
}

/// 带缓存读写 token 的 assistant
fn cache_asst(ms: i64, read: u64, creation: u64) -> Value {
    json!({
        "type": "assistant",
        "timestamp": iso(ms),
        "message": { "usage": { "input_tokens": 1, "output_tokens": 1, "cache_read_input_tokens": read, "cache_creation_input_tokens": creation } }
    })
}

fn compact(meta: Value) -> Value {
    json!({ "type": "system", "subtype": "compact_boundary", "compactMetadata": meta })
}

/// 5 小时块扫描计入的记录（usage 的 input/output 都是数字、时间戳为字符串）
fn activity(ms: i64) -> Value {
    json!({ "timestamp": iso(ms), "message": { "usage": { "input_tokens": 1, "output_tokens": 1 } } })
}

/// 合并顶层字段
fn with(mut v: Value, extra: Value) -> Value {
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

/// 每条记录一行，以换行结尾
fn jsonl(entries: &[Value]) -> String {
    entries.iter().map(|e| format!("{e}\n")).collect()
}

fn stdin_for(path: &Path) -> Value {
    json!({ "transcript_path": path })
}

/// 在 work 下写 transcript，返回 stdin
fn transcript(sb: &Sandbox, name: &str, content: impl AsRef<[u8]>) -> Value {
    stdin_for(&sb.write(sb.work.join(name), content))
}

fn append(path: &Path, content: &str) {
    use std::io::Write;
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(content.as_bytes()).unwrap();
}

fn set_mtime(path: &Path, ms: i64) {
    fs::File::options().write(true).open(path).unwrap().set_modified(UNIX_EPOCH + Duration::from_millis(ms as u64)).unwrap();
}

/// 去掉全部权限。当前用户仍能读取（root）时返回 false，调用方跳过该场景
fn make_unreadable(path: &Path) -> bool {
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = if path.is_dir() { fs::read_dir(path).is_ok() } else { fs::File::open(path).is_ok() };
    !readable
}

fn restore(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// 目录下的普通文件（排序）；目录不存在时为空
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd.map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect(),
        Err(_) => Vec::new(),
    };
    out.sort();
    out
}

// ---------- 渲染 ----------

/// 每个 item 单独一行，行首放 `|` 标记（widget 为空时该行仍然输出），返回去掉标记的可见文本
fn render_with(sb: &Sandbox, stdin: &Value, items: &[Value], extra: Value) -> Vec<String> {
    let lines: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut item = item.clone();
            item["id"] = json!(format!("w{i}"));
            json!([widget("custom-text", json!({ "id": format!("m{i}"), "customText": "|" })), item])
        })
        .collect();
    sb.settings(&line_with(json!([]), with(json!({ "lines": lines }), extra)));
    sb.run(stdin).ok().iter().map(|l| l.strip_prefix('|').unwrap_or_else(|| panic!("缺少行首标记: {l:?}")).to_string()).collect()
}

fn render(sb: &Sandbox, stdin: &Value, items: &[Value]) -> Vec<String> {
    render_with(sb, stdin, items, json!({}))
}

/// 一个 widget 的可见文本
fn show(sb: &Sandbox, stdin: &Value, item: Value) -> String {
    render(sb, stdin, &[item]).remove(0)
}

/// (item, 期望文本) 表：一次渲染全部 item 后逐行核对
fn check(sb: &Sandbox, stdin: &Value, cases: &[(Value, &str)], what: &str) {
    let items: Vec<Value> = cases.iter().map(|c| c.0.clone()).collect();
    let got = render(sb, stdin, &items);
    for ((item, want), got) in cases.iter().zip(&got) {
        assert_eq!(got, want, "{what}: {item}");
    }
}

fn speed(kind: &str) -> Value {
    widget(kind, json!({}))
}

fn speed_window(kind: &str, window: &str) -> Value {
    widget(kind, json!({ "metadata": { "windowSeconds": window } }))
}

// ==================== 速度 ====================

#[test]
fn speed_widgets_labels_and_raw_values() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    // 两个请求区间各 10 秒：输入 300、输出 800
    let stdin =
        transcript(&sb, "t.jsonl", jsonl(&[user(t), asst(t + 10 * SEC, 100, 500), user(t + 20 * SEC), asst(t + 30 * SEC, 200, 300)]));
    let raw = json!({ "rawValue": true });
    check(
        &sb,
        &stdin,
        &[
            (speed("input-speed"), "输入: 15.0 t/s"),
            (speed("output-speed"), "输出: 40.0 t/s"),
            (speed("total-speed"), "合计: 55.0 t/s"),
            (widget("input-speed", raw.clone()), "15.0 t/s"),
            (widget("output-speed", raw.clone()), "40.0 t/s"),
            (widget("total-speed", raw), "55.0 t/s"),
        ],
        "全会话平均",
    );
    let minimal = render_with(&sb, &stdin, &[speed("input-speed"), speed("total-speed")], json!({ "minimalistMode": true }));
    assert_eq!(minimal, ["15.0 t/s", "55.0 t/s"]);
}

#[test]
fn speed_number_formatting() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let rows: [(i64, u64, u64, [&str; 3]); 4] = [
        // 1499.5 t/s 以 k 显示；输入 0.5 t/s
        (2 * SEC, 1, 2999, ["输入: 0.5 t/s", "输出: 1.5k t/s", "合计: 1.5k t/s"]),
        // 999.95 不进入 k 分支，toFixed 后为 1000.0
        (20 * SEC, 0, 19999, ["输入: 0.0 t/s", "输出: 1000.0 t/s", "合计: 1000.0 t/s"]),
        // JS toFixed 在精确中点进位：0.25 → 0.3
        (4 * SEC, 0, 1, ["输入: 0.0 t/s", "输出: 0.3 t/s", "合计: 0.3 t/s"]),
        (SEC, 0, 1_000_000, ["输入: 0.0 t/s", "输出: 1000.0k t/s", "合计: 1000.0k t/s"]),
    ];
    for (i, (duration, input, output, want)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), jsonl(&[user(t), asst(t + duration, input, output)]));
        let got = render(&sb, &stdin, &[speed("input-speed"), speed("output-speed"), speed("total-speed")]);
        assert_eq!(got, want, "时长 {duration} ms，输入 {input}，输出 {output}");
    }
}

#[test]
fn speed_without_usable_transcript() {
    let sb = Sandbox::new();
    let items = [speed("input-speed"), speed_window("output-speed", "30"), widget("total-speed", json!({ "rawValue": true }))];
    // 没有 transcript_path：不显示；空字符串等同缺失
    assert_eq!(render(&sb, &json!({}), &items), ["", "", ""]);
    assert_eq!(render(&sb, &json!({ "transcript_path": "" }), &items), ["", "", ""]);
    let dash = ["输入: —", "输出: —", "—"];
    let cases: Vec<(&str, Value)> = vec![
        ("文件不存在", stdin_for(&sb.work.join("missing.jsonl"))),
        ("路径是目录", stdin_for(&sb.work)),
        ("空文件", transcript(&sb, "empty.jsonl", "")),
        ("只有空白", transcript(&sb, "blank.jsonl", "\n  \n\n")),
        ("全是无效行", transcript(&sb, "garbage.jsonl", "garbage\n{\"type\":\n")),
        ("只有 user", transcript(&sb, "user.jsonl", jsonl(&[user(now_ms())]))),
    ];
    for (what, stdin) in cases {
        assert_eq!(render(&sb, &stdin, &items), dash, "{what}");
    }
    let locked = sb.write(sb.work.join("locked.jsonl"), jsonl(&[user(0), asst(10 * SEC, 1, 1)]));
    if make_unreadable(&locked) {
        assert_eq!(render(&sb, &stdin_for(&locked), &items), dash, "无法读取");
    }
}

#[test]
fn speed_window_seconds() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    // 窗口终点是所有行的最大时间戳（system 行的 t+55），不是最后一个请求
    let stdin = transcript(
        &sb,
        "t.jsonl",
        jsonl(&[user(t), asst(t + 20 * SEC, 0, 1000), user(t + 30 * SEC), asst(t + 50 * SEC, 0, 300), system(t + 55 * SEC)]),
    );
    check(
        &sb,
        &stdin,
        &[
            // 全会话：40 秒 1300 个
            (speed("output-speed"), "输出: 32.5 t/s"),
            // [t+25, t+55]：只有第二个请求，区间 20 秒
            (speed_window("output-speed", "30"), "输出: 15.0 t/s"),
            // [t+45, t+55]：区间裁剪为 [t+45, t+50]
            (speed_window("output-speed", "10"), "输出: 60.0 t/s"),
            // [t+10, t+55]：第一个区间裁剪为 [t+10, t+20]，共 30 秒 1300 个
            (speed_window("output-speed", "45"), "输出: 43.3 t/s"),
            (speed_window("input-speed", "45"), "输入: 0.0 t/s"),
            (speed_window("total-speed", "45"), "合计: 43.3 t/s"),
            // parseInt 语义与 0..=120 的钳制
            (speed_window("output-speed", "500"), "输出: 32.5 t/s"),
            (speed_window("output-speed", "120"), "输出: 32.5 t/s"),
            (speed_window("output-speed", " 7x"), "输出: 150.0 t/s"),
            (speed_window("output-speed", "abc"), "输出: 32.5 t/s"),
            (speed_window("output-speed", "-5"), "输出: 32.5 t/s"),
            (speed_window("output-speed", ""), "输出: 32.5 t/s"),
            // "1e3" 解析为 1：[t+54, t+55] 内没有请求
            (speed_window("output-speed", "1e3"), "输出: —"),
            (widget("output-speed", json!({ "rawValue": true, "metadata": { "windowSeconds": "30" } })), "15.0 t/s"),
        ],
        "速度窗口",
    );
}

#[test]
fn speed_transcript_parsing_rules() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let lone_surrogate = format!(
        r#"{{"type":"assistant","timestamp":"{}","message":{{"content":"\ud83d","usage":{{"input_tokens":0,"output_tokens":100}}}}}}"#,
        iso(s(10))
    );
    let duplicate_keys = format!(
        r#"{{"type":"user","type":"assistant","timestamp":"{}","message":{{"usage":{{"output_tokens":5,"output_tokens":100}}}}}}"#,
        iso(s(10))
    );
    let big = json!({
        "type": "assistant",
        "timestamp": iso(s(10)),
        "message": { "content": "x".repeat(200_000), "usage": { "input_tokens": 0, "output_tokens": 100 } }
    });
    let api_error = |ms: i64, out: u64| with(asst(ms, 0, out), json!({ "isApiErrorMessage": true }));
    let side = |v: Value| with(v, json!({ "isSidechain": true }));
    // 一条 API 响应的多个 content block：相同 message.id、requestId 与 usage
    let dup = json!({
        "type": "assistant",
        "timestamp": iso(s(10)),
        "requestId": "r1",
        "message": { "id": "m1", "usage": { "input_tokens": 0, "output_tokens": 100 } }
    });
    let rows: Vec<(&str, String, &str, &str)> = vec![
        // 同一 message.id 的多行不去重，区间重叠只算一次
        ("重复 message.id", jsonl(&[user(t), dup.clone(), dup.clone()]), "", "20.0 t/s"),
        ("assistant 之后不清空上一个 user", jsonl(&[user(t), asst(s(10), 0, 100), asst(s(20), 0, 100)]), "", "10.0 t/s"),
        (
            "assistant 没有时间戳：计 token 不计区间",
            jsonl(&[user(t), asst(s(10), 0, 100), json!({ "type": "assistant", "message": { "usage": { "output_tokens": 100 } } })]),
            "",
            "20.0 t/s",
        ),
        ("时间倒序：区间无效", jsonl(&[user(t), asst(s(10), 0, 100), user(s(30)), asst(s(25), 0, 100)]), "", "20.0 t/s"),
        (
            "无效时间戳的 user 不更新起点",
            jsonl(&[user(t), asst(s(10), 0, 100), json!({ "type": "user", "timestamp": "bad" }), asst(s(20), 0, 100)]),
            "",
            "10.0 t/s",
        ),
        (
            "没有时间戳的 user 不更新起点",
            jsonl(&[user(t), asst(s(10), 0, 100), json!({ "type": "user" }), asst(s(20), 0, 100)]),
            "",
            "10.0 t/s",
        ),
        ("没有 user 的请求没有区间", jsonl(&[asst(s(10), 0, 100)]), "", "—"),
        ("assistant 没有 usage 不是请求", jsonl(&[user(t), json!({ "type": "assistant", "timestamp": iso(s(10)) })]), "", "—"),
        (
            "usage 为空对象：0 个 token",
            jsonl(&[user(t), json!({ "type": "assistant", "timestamp": iso(s(10)), "message": { "usage": {} } })]),
            "",
            "0.0 t/s",
        ),
        // 非数字 token 按 0 处理（05 §13.2 的既定偏差）
        (
            "token 为字符串",
            jsonl(&[user(t), json!({ "type": "assistant", "timestamp": iso(s(10)), "message": { "usage": { "output_tokens": "100" } } })]),
            "",
            "0.0 t/s",
        ),
        (
            "非 assistant 的 usage 不计",
            jsonl(&[
                user(t),
                json!({ "type": "progress", "timestamp": iso(s(5)), "message": { "usage": { "output_tokens": 1000 } } }),
                asst(s(10), 0, 100),
            ]),
            "",
            "10.0 t/s",
        ),
        // 主文件的 sidechain 行完全忽略，时间戳也不推后窗口终点
        ("sidechain 行忽略", jsonl(&[user(t), asst(s(10), 0, 100), side(user(s(11))), side(asst(s(20), 0, 1000))]), "", "10.0 t/s"),
        ("sidechain 时间戳不计入窗口终点", jsonl(&[user(t), asst(s(10), 0, 100), side(system(s(100)))]), "5", "20.0 t/s"),
        ("API 错误行忽略", jsonl(&[user(t), asst(s(10), 0, 100), api_error(s(15), 5000)]), "", "10.0 t/s"),
        ("API 错误时间戳不计入窗口终点", jsonl(&[user(t), asst(s(10), 0, 100), api_error(s(100), 5000)]), "5", "20.0 t/s"),
        // 时间戳格式：时区偏移、空格分隔、数字（epoch 毫秒）、小数秒截断到毫秒
        (
            "时区偏移与空格分隔",
            jsonl(&[
                json!({ "type": "user", "timestamp": "2026-01-01T08:00:00+08:00" }),
                json!({ "type": "assistant", "timestamp": "2026-01-01 00:00:10Z", "message": { "usage": { "output_tokens": 100 } } }),
            ]),
            "",
            "10.0 t/s",
        ),
        (
            "数字时间戳",
            jsonl(&[
                json!({ "type": "user", "timestamp": t }),
                json!({ "type": "assistant", "timestamp": t + 10 * SEC, "message": { "usage": { "output_tokens": 100 } } }),
            ]),
            "",
            "10.0 t/s",
        ),
        (
            "小数秒截断",
            jsonl(&[
                json!({ "type": "user", "timestamp": "2026-01-01T00:00:00.000Z" }),
                json!({ "type": "assistant", "timestamp": "2026-01-01T00:00:00.0019Z", "message": { "usage": { "output_tokens": 100 } } }),
            ]),
            "",
            "100.0k t/s",
        ),
        // 非 ISO 的宽松格式视为无效（05 §13.1 的既定偏差）
        (
            "宽松日期格式无效",
            jsonl(&[
                user(1_767_225_600_000),
                json!({ "type": "assistant", "timestamp": "2026/01/01 00:00:10", "message": { "usage": { "output_tokens": 100 } } }),
            ]),
            "",
            "—",
        ),
        // BOM、CRLF、空行、空白行、语法错误、非对象 JSON 都不影响其余行
        (
            "无效行与行尾",
            format!(
                "\u{feff}{}\r\ngarbage\n\n   \n[1,2]\nnull\n5\n\"s\"\n{{\"type\":\"assistant\",\"timestamp\":\n{}\r\n",
                user(t),
                asst(s(10), 0, 100)
            ),
            "",
            "10.0 t/s",
        ),
        ("孤立代理项转义", format!("{}\n{lone_surrogate}\n", user(t)), "", "10.0 t/s"),
        ("重复键以最后一个为准", format!("{}\n{duplicate_keys}\n", user(t)), "", "10.0 t/s"),
        ("超过 64 KiB 的行", jsonl(&[user(t), big]), "", "10.0 t/s"),
    ];
    for (i, (what, content, window, want)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), content);
        let item = widget("output-speed", json!({ "rawValue": true, "metadata": { "windowSeconds": window } }));
        assert_eq!(show(&sb, &stdin, item), want, "{what}");
    }
}

#[test]
fn speed_includes_referenced_subagents() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let proj = sb.work.join("proj");
    let main = sb.write(
        proj.join("sess.jsonl"),
        jsonl(&[
            user(t),
            asst(s(10), 0, 100),
            with(user(s(11)), json!({ "toolUseResult": { "status": "completed", "agentId": "aaa" } })),
            json!({ "type": "progress", "data": { "nested": [{ "agentId": "a.b" }] } }),
            json!({ "type": "progress", "agentId": "   " }),
            // API 错误行和 sidechain 行中的引用同样收集
            json!({ "type": "system", "isApiErrorMessage": true, "toolUseResult": { "agentId": "ddd" } }),
            json!({ "type": "system", "isSidechain": true, "agentId": "eee" }),
        ]),
    );
    let side = |v: Value| with(v, json!({ "isSidechain": true }));
    // <stem>/subagents：子代理文件中的 sidechain 行照常计入
    sb.write(proj.join("sess/subagents/agent-aaa.jsonl"), jsonl(&[side(user(s(12))), side(asst(s(22), 50, 200))]));
    // <dir>/subagents，id 含点号
    let ab = sb.write(proj.join("subagents/agent-a.b.jsonl"), jsonl(&[user(s(120)), asst(s(125), 10, 100)]));
    // 两个目录中的同名文件都计入
    for dir in ["subagents", "sess/subagents"] {
        sb.write(proj.join(dir).join("agent-eee.jsonl"), jsonl(&[user(s(130)), asst(s(132), 0, 20)]));
    }
    // 未被引用的文件、指向普通文件的符号链接都不计
    sb.write(proj.join("sess/subagents/agent-ccc.jsonl"), jsonl(&[user(t), asst(s(540), 0, 1)]));
    let real = sb.write(sb.work.join("elsewhere/ddd.jsonl"), jsonl(&[user(s(200)), asst(s(300), 0, 7)]));
    std::os::unix::fs::symlink(&real, proj.join("subagents/agent-ddd.jsonl")).unwrap();
    let stdin = stdin_for(&main);
    let items = [
        speed("input-speed"),
        speed("output-speed"),
        speed("total-speed"),
        // 窗口终点是子代理 eee 的 t+132：[t+122, t+132] 内 a.b 区间裁剪为 3 秒、eee 2 秒，共 140 个输出
        speed_window("output-speed", "10"),
    ];
    // 区间 [t,t+10] [t+12,t+22] [t+120,t+125] [t+130,t+132] 共 27 秒；输入 60、输出 440
    assert_eq!(render(&sb, &stdin, &items), ["输入: 2.2 t/s", "输出: 16.3 t/s", "合计: 18.5 t/s", "输出: 28.0 t/s"]);
    // 子代理文件追加后更新：a.b 新增 [t+140, t+150] 的 280 个输出
    append(&ab, &jsonl(&[user(s(140)), asst(s(150), 0, 280)]));
    assert_eq!(render(&sb, &stdin, &items[1..2]), ["输出: 19.5 t/s"]);
    assert_eq!(files_in(&sb.home.join(".cache/statusline/subagent")).len(), 4, "每个子代理文件一个缓存");
}

#[test]
fn speed_skips_unreadable_subagent_sources() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let proj = sb.work.join("proj");
    let main = sb.write(
        proj.join("sess.jsonl"),
        jsonl(&[
            user(t),
            asst(t + 10 * SEC, 0, 100),
            json!({ "type": "system", "agentId": "zzz" }),
            json!({ "type": "system", "agentId": "yyy" }),
        ]),
    );
    let locked = sb.write(proj.join("sess/subagents/agent-zzz.jsonl"), jsonl(&[user(t), asst(t + 100 * SEC, 0, 9000)]));
    // <dir>/subagents 是普通文件：跳过该目录
    sb.write(proj.join("subagents"), "");
    // 名为 agent-yyy.jsonl 的目录不是文件
    fs::create_dir_all(proj.join("sess/subagents/agent-yyy.jsonl")).unwrap();
    if !make_unreadable(&locked) {
        return;
    }
    assert_eq!(show(&sb, &stdin_for(&main), speed("output-speed")), "输出: 10.0 t/s");
    restore(&locked);
}

// ==================== 增量读取与缓存 ====================

#[test]
fn token_only_scan_skips_speed_history_and_enabling_speed_recovers_it() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let mut content = jsonl(&[user(t), json!({"agentId":"sub"})]);
    content.push_str(&jsonl(&[asst(t + 10 * SEC, 0, 1)]).repeat(512));
    let input = transcript(&sb, "speed.jsonl", content);
    let token = widget("tokens-output", json!({"rawValue":true}));
    assert_eq!(show(&sb, &input, token.clone()), "512");
    let cache = files_in(&sb.home.join(".cache/statusline/transcript")).remove(0);
    let saved = || serde_json::from_slice::<Value>(&fs::read(&cache).unwrap()).unwrap()["state"].clone();
    let tokens = saved();
    assert!(tokens.get("speed").is_none() && tokens.get("agents").is_none());
    assert_eq!(render(&sb, &input, &[token, speed_window("output-speed", "60")]), ["512", "输出: 51.2 t/s"]);
    let full = saved();
    assert_eq!(full["speed"]["recent"].as_array().unwrap().len(), 512);
    assert_eq!(full["agents"], json!(["sub"]));
}

#[test]
fn combined_transcript_uses_one_checkpoint_and_preserves_partial_records() {
    let sb = Sandbox::new();
    let path = sb.work.join("combined.jsonl");
    let input = stdin_for(&path);
    let raw = |kind| widget(kind, json!({"rawValue":true}));
    let mut items = [raw("session-name"), raw("thinking-effort"), raw("cache-timer"), raw("tokens-output")];
    let title = |s: &str| json!({"type":"custom-title","customTitle":s});
    let effort = |s: &str| json!({"message":{"content":format!("<local-command-stdout>Set effort level to {s}</local-command-stdout>")}});
    let old = now_ms() - HOUR;
    let long = with(effort("high"), json!({"a":"x".repeat(130_000)}));
    sb.write(&path, jsonl(&[title("first"), long, cache_asst(old, 10, 0), user(old + SEC)]));
    assert_eq!(render(&sb, &input, &items), ["first", "high", "🔥 HOT", "1"]);
    let root = sb.home.join(".cache/statusline");
    assert_eq!(files_in(&root.join("transcript")).len(), 1);
    for dir in ["effort", "session-name", "cache-timer"] {
        assert!(files_in(&root.join(dir)).is_empty(), "{dir}");
    }
    items.reverse();
    append(&path, &jsonl(&[cache_asst(old + 2 * SEC, 0, 0), effort("low")]));
    append(&path, &title("partial").to_string());
    // 最近一条 assistant 结束了回合，仍能找到此前回合的缓存活动。
    for _ in 0..2 {
        assert_eq!(render(&sb, &input, &items), ["2", "❄️ COLD", "low", "partial"]);
    }
    // 未换行的标题变成坏行，不得把它留在缓存中。
    append(&path, "broken\n");
    assert_eq!(render(&sb, &input, &items), ["2", "❄️ COLD", "low", "first"]);
    sb.write(&path, jsonl(&[title("new"), user(old)]));
    assert_eq!(render(&sb, &input, &items), ["0", "🔥 HOT", "default", "new"]);
}

#[test]
fn combined_transcript_preserves_title_errors_and_stdin_effort() {
    let sb = Sandbox::new();
    let items = [widget("tokens-total", json!({})), widget("thinking-effort", json!({})), widget("session-name", json!({}))];
    let input = transcript(&sb, "with-title.jsonl", "{\"type\":\"custom-title\",\"customTitle\":\"T\"}\n");
    assert_eq!(render(&sb, &with(input, json!({"effort":{"level":"max"}})), &items), ["合计: 0", "思考: max", "会话: T"]);
    let out = sb.run(&stdin_for(&sb.work));
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(!out.stderr.is_empty());
}

#[test]
fn shared_metadata_handles_split_markers_and_configuration_changes() {
    let sb = Sandbox::new();
    let path = sb.work.join("metadata.jsonl");
    let input = stdin_for(&path);
    let split = |suffix: &str, marker: &str| {
        let prefix = r#"{"pad":""#;
        let pad = 65_536 - prefix.len() - suffix.find(marker).unwrap() - 3;
        format!("{prefix}{}{suffix}\n", "x".repeat(pad))
    };
    let title = split(r#"","type":"custom-title","customTitle":"old"}"#, "custom-title");
    let effort =
        split(r#"","message":{"content":"<local-command-stdout>Set effort level to high</local-command-stdout>"}}"#, "local-command");
    sb.write(&path, format!("{title}{effort}{}\n", user(now_ms())));
    let raw = |kind| widget(kind, json!({"rawValue":true}));
    let items = [raw("tokens-total"), raw("session-name"), raw("thinking-effort")];
    assert_eq!(show(&sb, &input, items[0].clone()), "0");
    let root = sb.home.join(".cache/statusline");
    let saved = files_in(&root.join("transcript")).remove(0);
    assert!(!fs::read_to_string(&saved).unwrap().contains("old"));
    assert_eq!(render(&sb, &input, &items[..2]), ["0", "old"]);
    assert_eq!(render(&sb, &input, &items), ["0", "old", "high"]);
    let explicit = with(input.clone(), json!({"effort":{"level":null}}));
    assert_eq!(render(&sb, &explicit, &items), ["0", "old", "default"]);
    assert_eq!(render(&sb, &input, &items[1..]), ["old", "high"]);
    let metadata = files_in(&root.join("transcript-details")).remove(0);
    assert!(!fs::read_to_string(metadata).unwrap().contains("speed"));
    let pair = [raw("cache-timer"), raw("session-name"), raw("thinking-effort")];
    assert_eq!(render(&sb, &input, &pair), ["🔥 HOT", "old", "high"]);
    append(&path, r#"{"message":{"content":"<local-command-stdout>Set model to Opus</local-command-stdout>"}}"#);
    assert_eq!(render(&sb, &input, &pair), ["🔥 HOT", "old", "default"]);
    append(&path, "broken\n");
    assert_eq!(render(&sb, &input, &pair), ["🔥 HOT", "old", "high"]);
    for dir in ["effort", "session-name", "cache-timer"] {
        assert!(files_in(&root.join(dir)).is_empty(), "{dir}");
    }
}

#[test]
fn transcript_appended_between_runs() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let path = sb.work.join("t.jsonl");
    let content = jsonl(&[user(t), asst(s(10), 0, 100), with(compact(json!({ "trigger": "auto" })), json!({ "timestamp": iso(s(15)) }))]);
    sb.write(&path, content);
    let stdin = stdin_for(&path);
    let items = [
        speed("output-speed"),
        widget("session-clock", json!({ "rawValue": true })),
        widget("compaction-counter", json!({ "metadata": { "showTriggers": "true" } })),
    ];
    assert_eq!(render(&sb, &stdin, &items), ["输出: 10.0 t/s", "<1m", "↻ 1 (1 auto)"]);
    append(
        &path,
        &jsonl(&[user(s(120)), asst(s(130), 0, 300), with(compact(json!({ "trigger": "manual" })), json!({ "timestamp": iso(s(150)) }))]),
    );
    assert_eq!(render(&sb, &stdin, &items), ["输出: 20.0 t/s", "2m", "↻ 2 (1 auto, 1 manual)"]);

    // 新建的缓存目录 0700、缓存文件 0600，每个 transcript 一个缓存文件
    let cache = sb.home.join(".cache/statusline/transcript");
    let files = files_in(&cache);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(
        (mode(&sb.home.join(".cache")), mode(&sb.home.join(".cache/statusline")), mode(&cache), mode(&files[0])),
        (0o700, 0o700, 0o700, 0o600)
    );
    let other = transcript(&sb, "other.jsonl", jsonl(&[user(t), asst(s(5), 0, 100)]));
    assert_eq!(show(&sb, &other, speed("output-speed")), "输出: 20.0 t/s");
    assert_eq!(files_in(&cache).len(), 2);
}

#[test]
fn appended_transcript_reuses_parsed_prefix() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let path = sb.work.join("t.jsonl");
    let pad = |v: Value, c: &str| with(v, json!({ "pad": c.repeat(100) }));
    // 中间一行改写不在首尾 64 字节的指纹范围内
    let old = jsonl(&[pad(user(t), "x"), asst(s(10), 0, 100), pad(system(s(11)), "y")]);
    sb.write(&path, &old);
    let stdin = stdin_for(&path);
    assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 10.0 t/s");
    let rewritten = old.replace("\"output_tokens\":100}", "\"output_tokens\":900}");
    assert_ne!(rewritten, old);
    let grown = rewritten + &jsonl(&[user(s(20)), asst(s(30), 0, 100)]);
    // 文件变长时只解析新增的行：已处理部分沿用缓存（transcript 只追加），区间 20 秒共 200 个
    fs::write(&path, &grown).unwrap();
    assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 10.0 t/s");
    // 同样内容换成新文件（inode 不同）时从头扫描：900 + 100
    let tmp = sb.write(sb.work.join("t.jsonl.new"), &grown);
    fs::rename(tmp, &path).unwrap();
    assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 50.0 t/s");
}

#[test]
fn truncated_or_rewritten_transcript_is_rescanned() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let path = sb.work.join("t.jsonl");
    let stdin = stdin_for(&path);
    let out = |sb: &Sandbox| show(sb, &stdin, speed("output-speed"));
    let head = jsonl(&[user(t), asst(s(10), 0, 100)]);
    sb.write(&path, head.clone() + &jsonl(&[user(s(20)), asst(s(30), 0, 300)]));
    assert_eq!(out(&sb), "输出: 20.0 t/s");
    // 截短
    fs::File::options().write(true).open(&path).unwrap().set_len(head.len() as u64).unwrap();
    assert_eq!(out(&sb), "输出: 10.0 t/s");
    // 原地改写为更长的不同内容（开头不同）
    let regrown = jsonl(&[with(user(t), json!({ "pad": "zzzzzzz" })), asst(s(10), 0, 700), user(s(20)), asst(s(30), 0, 300), user(s(40))]);
    fs::write(&path, regrown).unwrap();
    assert_eq!(out(&sb), "输出: 50.0 t/s");

    // 等长改写文件中段：靠 ctime 识别。重写到 ctime 与扫描时不同为止（文件时间戳的粒度可能是一个时钟节拍）
    let pad = |v: Value, c: &str| with(v, json!({ "pad": c.repeat(100) }));
    let same = sb.work.join("same.jsonl");
    let old = jsonl(&[pad(user(t), "x"), asst(s(10), 0, 100), pad(system(s(11)), "y")]);
    sb.write(&same, &old);
    let ctime = |p: &Path| {
        let m = fs::metadata(p).unwrap();
        (m.ctime(), m.ctime_nsec())
    };
    let scanned = ctime(&same);
    assert_eq!(show(&sb, &stdin_for(&same), speed("output-speed")), "输出: 10.0 t/s");
    let new = old.replace("\"output_tokens\":100}", "\"output_tokens\":900}");
    assert_eq!(new.len(), old.len());
    wait_until("ctime 变化", Duration::from_secs(5), || {
        fs::write(&same, &new).unwrap();
        ctime(&same) != scanned
    });
    assert_eq!(show(&sb, &stdin_for(&same), speed("output-speed")), "输出: 90.0 t/s");
}

#[test]
fn partial_last_line_is_counted_once() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let s = |n: i64| t + n * SEC;
    let big = json!({
        "type": "assistant",
        "timestamp": iso(s(10)),
        "message": { "content": "x".repeat(100_000), "usage": { "input_tokens": 0, "output_tokens": 100 } }
    })
    .to_string();
    for (i, last) in [asst(s(10), 0, 100).to_string(), big].into_iter().enumerate() {
        // 最后一行是完整 JSON 但没有换行：本次计入；补上换行并追加后只计一次（重复计入会是 25.0）
        let path = sb.write(sb.work.join(format!("complete{i}.jsonl")), format!("{}\n{last}", user(t)));
        let stdin = stdin_for(&path);
        assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 10.0 t/s", "完整的末行 {i}");
        append(&path, &format!("\n{}", jsonl(&[user(s(20)), asst(s(30), 0, 300)])));
        assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 20.0 t/s", "追加后 {i}");

        // 写到一半的行：本次忽略，写完后计入
        let cut = last.len() * 2 / 3;
        let path = sb.write(sb.work.join(format!("half{i}.jsonl")), format!("{}\n{}", user(t), &last[..cut]));
        let stdin = stdin_for(&path);
        assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: —", "半行 {i}");
        append(&path, &format!("{}\n", &last[cut..]));
        assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 10.0 t/s", "写完后 {i}");
    }
}

#[test]
fn invalid_transcript_cache_is_ignored() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    let path = sb.work.join("t.jsonl");
    sb.write(&path, jsonl(&[user(t), asst(t + 10 * SEC, 0, 100)]));
    let stdin = stdin_for(&path);
    assert_eq!(show(&sb, &stdin, speed("output-speed")), "输出: 10.0 t/s");
    let cache = files_in(&sb.home.join(".cache/statusline/transcript")).remove(0);
    for (i, junk) in ["{not json", "{\"v\":999}", "", "[]"].into_iter().enumerate() {
        fs::write(&cache, junk).unwrap();
        let n = i as i64 + 1;
        append(&path, &jsonl(&[user(t + n * 100 * SEC), asst(t + n * 100 * SEC + 10 * SEC, 0, 100)]));
        // 每轮多一个 10 秒、100 个的请求，速度不变；缓存重写为有效 JSON
        assert_eq!(show(&sb, &stdin, speed("total-speed")), "合计: 10.0 t/s", "缓存内容 {junk:?}");
        let rewritten: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).expect("缓存应被重写");
        assert!(rewritten.is_object());
    }
}

#[test]
fn unwritable_cache_dir_does_not_affect_output() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    // 缓存目录的位置被普通文件占用
    sb.write(sb.home.join(".cache/statusline"), "");
    let stdin = transcript(&sb, "t.jsonl", jsonl(&[user(t), asst(t + 10 * SEC, 0, 100)]));
    sb.settings(&line(json!([speed("output-speed")])));
    let out = sb.run(&stdin);
    assert_eq!((out.code(), out.visible()), (0, vec!["输出: 10.0 t/s".to_string()]));
    assert!(!out.stderr.is_empty() && out.stderr.lines().all(|l| l.starts_with("statusline: ")), "{:?}", out.stderr);
}

#[test]
fn relative_transcript_path_resolves_against_cwd() {
    let sb = Sandbox::new();
    let t = now_ms() - HOUR;
    sb.write(sb.work.join("rel/t.jsonl"), jsonl(&[user(t), asst(t + 10 * SEC, 0, 100)]));
    assert_eq!(show(&sb, &json!({ "transcript_path": "rel/t.jsonl" }), speed("output-speed")), "输出: 10.0 t/s");
}

// ==================== 会话时钟 ====================

#[test]
fn session_clock_from_status_duration() {
    let sb = Sandbox::new();
    let t = now_ms() - 3 * HOUR;
    // 有效的 cost.total_duration_ms 优先于 transcript
    let path = sb.write(sb.work.join("t.jsonl"), jsonl(&[user(t), user(t + 2 * HOUR)]));
    let rows: [(Value, bool, &str); 10] = [
        (json!(0), false, "会话: <1分"),
        (json!(59_999), false, "会话: <1分"),
        (json!(60_000), false, "会话: 1分"),
        (json!(3_600_000), false, "会话: 1时"),
        (json!(5_430_000), false, "会话: 1时 30分"),
        (json!(90_061_000), false, "会话: 25时 1分"),
        (json!(2_700_000), true, "45分"),
        (json!(" 5430000 "), false, "会话: 1时 30分"),
        // 负数不是有效时长：改用 transcript 首末时间差（英文格式）
        (json!(-1), false, "会话: 2hr"),
        (json!(-1), true, "2hr"),
    ];
    for (ms, raw, want) in rows {
        let stdin = json!({ "transcript_path": path, "cost": { "total_duration_ms": ms } });
        assert_eq!(show(&sb, &stdin, widget("session-clock", json!({ "rawValue": raw }))), want, "{ms}");
    }
    let minimal = render_with(
        &sb,
        &json!({ "cost": { "total_duration_ms": 5_430_000 } }),
        &[widget("session-clock", json!({}))],
        json!({ "minimalistMode": true }),
    );
    assert_eq!(minimal, ["1时 30分"]);
}

#[test]
fn session_clock_from_transcript() {
    let sb = Sandbox::new();
    let t = now_ms() - 3 * HOUR;
    let at = |ms: i64| json!({ "type": "progress", "timestamp": iso(ms) });
    let rows: Vec<(&str, String, &str)> = vec![
        ("2 小时 5 分", jsonl(&[user(t), at(t + 2 * HOUR + 5 * MIN + 30 * SEC)]), "2hr 5m"),
        ("45 分", jsonl(&[user(t), at(t + 45 * MIN + 30 * SEC)]), "45m"),
        ("整小时", jsonl(&[user(t), at(t + HOUR + 30 * SEC)]), "1hr"),
        ("不足 1 分", jsonl(&[user(t), at(t + 30 * SEC)]), "<1m"),
        ("末次早于首次", jsonl(&[user(t), at(t - 10 * MIN)]), "<1m"),
        ("只有一个时间戳", jsonl(&[user(t)]), "<1m"),
        // 首末各自跳过没有时间戳、时间戳为空串和无法解析的行
        (
            "跳过首末的无时间戳行",
            format!(
                "{}garbage\n{}{}{}{{\"type\":\"user\"",
                jsonl(&[json!({ "type": "summary" }), json!({ "type": "user", "timestamp": "" })]),
                jsonl(&[user(t), at(t + MIN)]),
                jsonl(&[at(t + 2 * HOUR + 30 * SEC)]),
                jsonl(&[json!({ "type": "system" })]),
            ),
            "2hr",
        ),
        // 不区分 sidechain
        ("sidechain 行计入", jsonl(&[user(t), with(at(t + 10 * MIN + 30 * SEC), json!({ "isSidechain": true }))]), "10m"),
        ("数字时间戳", jsonl(&[json!({ "type": "user", "timestamp": t }), at(t + 3 * MIN + 30 * SEC)]), "3m"),
        // 时间戳无法解析时视为没有时长（原版显示 NaNhr NaNm，已登记的差异）
        ("首个时间戳无效", jsonl(&[json!({ "type": "user", "timestamp": "bad" }), at(t + HOUR)]), "0分"),
        ("末个时间戳无效", jsonl(&[user(t), json!({ "type": "user", "timestamp": "bad" })]), "0分"),
        ("没有时间戳", jsonl(&[json!({ "type": "user" })]), "0分"),
        ("空文件", String::new(), "0分"),
    ];
    for (i, (what, content, want)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), content);
        let got = render(&sb, &stdin, &[widget("session-clock", json!({})), widget("session-clock", json!({ "rawValue": true }))]);
        assert_eq!(got, [format!("会话: {want}"), want.to_string()], "{what}");
    }
    assert_eq!(show(&sb, &json!({}), widget("session-clock", json!({}))), "会话: 0分");
    assert_eq!(show(&sb, &stdin_for(&sb.work.join("missing.jsonl")), widget("session-clock", json!({}))), "会话: 0分");
}

// ==================== 压缩计数 ====================

fn counter(metadata: Value) -> Value {
    widget("compaction-counter", json!({ "metadata": metadata }))
}

#[test]
fn compaction_counter_display_options() {
    let sb = Sandbox::new();
    let stdin = transcript(
        &sb,
        "t.jsonl",
        jsonl(&[
            compact(json!({ "trigger": "auto", "preTokens": 150_000, "postTokens": 20_000 })),
            // 压缩后反而变多：按 0 计
            compact(json!({ "trigger": "manual", "preTokens": 90_000, "postTokens": 100_000 })),
            with(compact(json!({ "trigger": "auto", "preTokens": 9_000_000, "postTokens": 0 })), json!({ "isSidechain": true })),
            compact(json!([])),
            compact(json!({ "trigger": "AUTO", "preTokens": "5", "postTokens": 1 })),
            json!({ "type": "system", "subtype": "compact_boundary" }),
            json!({ "type": "user", "subtype": "compact_boundary", "compactMetadata": { "trigger": "auto" } }),
            json!({ "type": "system", "subtype": "compact", "compactMetadata": { "trigger": "auto" } }),
        ]),
    );
    let triggers = "(1 auto, 1 manual, 3 unknown)";
    check(
        &sb,
        &stdin,
        &[
            (counter(json!({})), "↻ 5"),
            (counter(json!({ "nerdFont": "true" })), "\u{f021} 5"),
            (counter(json!({ "format": "text-and-number" })), "压缩次数: 5"),
            (counter(json!({ "format": "text-and-number", "nerdFont": "true" })), "压缩次数: 5"),
            (counter(json!({ "format": "number" })), "5"),
            (counter(json!({ "format": "bogus" })), "↻ 5"),
            (counter(json!({ "showTriggers": "true" })), &format!("↻ 5 {triggers}")),
            (counter(json!({ "showReclaimed": "true" })), "↻ 5 ↓130.0k"),
            (counter(json!({ "showReclaimed": "true", "symbolReclaimed": "" })), "↻ 5 130.0k"),
            (counter(json!({ "showReclaimed": "true", "symbolReclaimed": "R" })), "↻ 5 R130.0k"),
            (counter(json!({ "showTriggers": "true", "showReclaimed": "true" })), &format!("↻ 5 {triggers} ↓130.0k")),
            (counter(json!({ "format": "number", "showTriggers": "true" })), &format!("5 {triggers}")),
            (counter(json!({ "showTriggers": "yes" })), "↻ 5"),
            (counter(json!({ "hideZero": "true" })), "↻ 5"),
            // 单项指标忽略 format、showTriggers、showReclaimed
            (counter(json!({ "metric": "auto", "showTriggers": "true", "format": "text-and-number" })), "1"),
            (counter(json!({ "metric": "manual" })), "1"),
            (counter(json!({ "metric": "unknown" })), "3"),
            (counter(json!({ "metric": "reclaimed", "showReclaimed": "true" })), "130.0k"),
            (counter(json!({ "metric": "count", "format": "number" })), "5"),
            (counter(json!({ "metric": "nope", "format": "number" })), "5"),
            // 不读 rawValue
            (widget("compaction-counter", json!({ "rawValue": true })), "↻ 5"),
        ],
        "压缩计数",
    );
    let minimal = render_with(&sb, &stdin, &[counter(json!({ "format": "text-and-number" }))], json!({ "minimalistMode": true }));
    assert_eq!(minimal, ["压缩次数: 5"]);
}

#[test]
fn compaction_counter_zero_and_large_values() {
    let sb = Sandbox::new();
    let zero_cases = [
        (counter(json!({})), "↻ 0"),
        (counter(json!({ "showTriggers": "true", "showReclaimed": "true" })), "↻ 0"),
        (counter(json!({ "hideZero": "true" })), ""),
        (counter(json!({ "metric": "reclaimed" })), "0"),
        (counter(json!({ "metric": "manual", "hideZero": "true" })), ""),
        (counter(json!({ "metric": "reclaimed", "hideZero": "true" })), ""),
    ];
    let zero_inputs = [
        ("没有 transcript_path", json!({})),
        ("文件不存在", stdin_for(&sb.work.join("missing.jsonl"))),
        ("没有压缩记录", transcript(&sb, "none.jsonl", jsonl(&[user(now_ms())]))),
    ];
    for (what, stdin) in &zero_inputs {
        check(&sb, stdin, &zero_cases, what);
    }
    let pre_post = |pre: u64, post: u64| jsonl(&[compact(json!({ "trigger": "auto", "preTokens": pre, "postTokens": post }))]);
    let rows = [(1_200_000, 70_000, "1.1M"), (999_949, 0, "999.9k"), (999_950, 0, "1.0M"), (5_999, 5_000, "999")];
    for (i, (pre, post, want)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), pre_post(pre, post));
        let got = render(&sb, &stdin, &[counter(json!({ "metric": "reclaimed" })), counter(json!({ "showReclaimed": "true" }))]);
        assert_eq!(got, [want.to_string(), format!("↻ 1 ↓{want}")], "{pre} - {post}");
    }
}

// ==================== 缓存计时器 ====================

fn timer(extra: Value) -> Value {
    widget("cache-timer", extra)
}

fn timer_meta(metadata: Value) -> Value {
    timer(json!({ "metadata": metadata }))
}

#[test]
fn cache_timer_countdown() {
    let sb = Sandbox::new();
    // 剩余秒数都带 0.5 秒余量，运行耗时不会让显示跨过整秒
    let now = now_ms();
    let ago = |ms: i64| cache_asst(now - ms, 10, 0);
    type Cases = Vec<(Value, &'static str)>;
    let rows: Vec<(&str, Value, Cases)> = vec![
        (
            "剩余 284.5 秒（> 50%）",
            ago(10_500),
            vec![
                (timer(json!({})), "缓存: 🟢 4:44"),
                (timer(json!({ "rawValue": true })), "🟢 4:44"),
                (timer_meta(json!({ "symbolFresh": "F" })), "缓存: F 4:44"),
                (timer_meta(json!({ "symbolFresh": "" })), "缓存: 4:44"),
                (timer_meta(json!({ "hideWhenEmpty": "true" })), "缓存: 🟢 4:44"),
                // TTL：parseInt 后大于 5 才采用
                (timer_meta(json!({ "ttlSeconds": "3600" })), "缓存: 🟢 59:44"),
                (timer_meta(json!({ "ttlSeconds": " 600x" })), "缓存: 🟢 9:44"),
                (timer_meta(json!({ "ttlSeconds": "5" })), "缓存: 🟢 4:44"),
                (timer_meta(json!({ "ttlSeconds": "abc" })), "缓存: 🟢 4:44"),
                (timer_meta(json!({ "ttlSeconds": "-100" })), "缓存: 🟢 4:44"),
                (timer_meta(json!({ "ttlSeconds": "" })), "缓存: 🟢 4:44"),
                // TTL 6 秒只剩 1 秒可用
                (timer_meta(json!({ "ttlSeconds": "6" })), "缓存: ❄\u{fe0f} 已过期"),
            ],
        ),
        (
            "剩余 134.5 秒（20%–50%）",
            ago(160_500),
            vec![
                (timer(json!({})), "缓存: 🟡 2:14"),
                (timer_meta(json!({ "symbolDraining": "D" })), "缓存: D 2:14"),
                (timer(json!({ "rawValue": true })), "🟡 2:14"),
            ],
        ),
        (
            "剩余 44.5 秒（< 20%）",
            ago(250_500),
            vec![(timer(json!({})), "缓存: 🔴 0:44"), (timer_meta(json!({ "symbolUrgent": "U" })), "缓存: U 0:44")],
        ),
        (
            "已过期",
            ago(400_500),
            vec![
                (timer(json!({})), "缓存: ❄\u{fe0f} 已过期"),
                (timer(json!({ "rawValue": true })), "❄\u{fe0f} COLD"),
                (timer_meta(json!({ "symbolCold": "" })), "缓存: 已过期"),
                (timer_meta(json!({ "symbolCold": "C" })), "缓存: C 已过期"),
                (timer_meta(json!({ "hideWhenEmpty": "true" })), "缓存: ❄\u{fe0f} 已过期"),
                (timer_meta(json!({ "ttlSeconds": "3600" })), "缓存: 🟢 53:14"),
            ],
        ),
        ("时间戳在未来：剩余超过 TTL", ago(-100_500), vec![(timer(json!({})), "缓存: 🟢 6:35")]),
        ("只有缓存写入", cache_asst(now - 10_500, 0, 7), vec![(timer(json!({})), "缓存: 🟢 4:44")]),
    ];
    for (i, (what, entry, cases)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), jsonl(&[user(now - 20 * MIN), entry]));
        check(&sb, &stdin, &cases, what);
    }
}

#[test]
fn cache_timer_tail_scan_rules() {
    let sb = Sandbox::new();
    let now = now_ms();
    let fresh = || cache_asst(now - 10_500, 10, 0);
    let side = |v: Value| with(v, json!({ "isSidechain": true }));
    let api_error = |v: Value, flag: Value| with(v, json!({ "isApiErrorMessage": flag }));
    let big = |v: Value| with(v, json!({ "content": "x".repeat(200_000) }));
    let hot = "缓存: 🔥 工作中";
    let countdown = "缓存: 🟢 4:44";
    let none = "缓存: 无数据";
    let rows: Vec<(&str, String, &str)> = vec![
        // 最后的主链记录是 user：工作中；其后的 sidechain、system、summary 不影响
        (
            "回合进行中",
            jsonl(&[fresh(), user(now - 5 * SEC), side(cache_asst(now - 2 * SEC, 5, 0)), system(now - SEC), json!({ "type": "summary" })]),
            hot,
        ),
        ("只有 user", jsonl(&[user(now - 5 * SEC)]), hot),
        ("末行是没有换行的完整 user", format!("{}\n{}", fresh(), user(now - SEC)), hot),
        // 无缓存活动的 assistant 只标记回合结束，继续向前找
        ("最新 assistant 无缓存活动", jsonl(&[fresh(), user(now - 5 * SEC), cache_asst(now - 2 * SEC, 0, 0)]), countdown),
        // isApiErrorMessage === true 的 assistant 跳过（同样标记回合结束）；其他真值不算 API 错误
        ("API 错误", jsonl(&[fresh(), user(now - 5 * SEC), api_error(cache_asst(now - SEC, 5, 0), json!(true))]), countdown),
        ("isApiErrorMessage 为 1", jsonl(&[cache_asst(now - 60_500, 5, 0), api_error(fresh(), json!(1))]), countdown),
        (
            "没有 usage 也算缓存活动",
            jsonl(&[cache_asst(now - 60_500, 5, 0), json!({ "type": "assistant", "timestamp": iso(now - 10_500) })]),
            countdown,
        ),
        (
            "时间戳无效或缺失时继续向前",
            jsonl(&[
                fresh(),
                json!({ "type": "assistant", "timestamp": "bad", "message": { "usage": { "cache_read_input_tokens": 5 } } }),
                json!({ "type": "assistant", "message": { "usage": { "cache_read_input_tokens": 5 } } }),
            ]),
            countdown,
        ),
        ("末尾的无效行与半行", format!("{}garbage\n\n{{\"type\":\"user\"", jsonl(&[fresh()])), countdown),
        ("BOM 与 CRLF", format!("\u{feff}{}\r\n", fresh()), countdown),
        ("超过 64 KiB 的 assistant", jsonl(&[user(now - MIN), big(fresh())]), countdown),
        ("其后有超过 64 KiB 的 system", jsonl(&[user(now - MIN), fresh(), big(system(now - SEC))]), countdown),
        ("其后有超过 64 KiB 的 user", jsonl(&[fresh(), big(user(now - SEC))]), hot),
        ("只有 sidechain", jsonl(&[side(fresh()), side(user(now - SEC))]), none),
        ("只有无关记录", jsonl(&[system(now - SEC), json!({ "type": "summary", "summary": "s" })]), none),
        ("只有无缓存活动的 assistant", jsonl(&[user(now - MIN), cache_asst(now - SEC, 0, 0)]), none),
        ("空文件", String::new(), none),
        ("只有空白", "\n  \n\n".to_string(), none),
    ];
    for (i, (what, content, want)) in rows.into_iter().enumerate() {
        let stdin = transcript(&sb, &format!("t{i}.jsonl"), content);
        assert_eq!(show(&sb, &stdin, timer(json!({}))), want, "{what}");
        let shared = render(&sb, &stdin, &[timer(json!({})), speed("tokens-total")]);
        assert_eq!(shared[0], want, "组合扫描 {what}");
    }
}

#[test]
fn large_timer_only_reuses_negative_scan_and_detects_changes() {
    let sb = Sandbox::new();
    let old = now_ms() - HOUR;
    let body = jsonl(&[cache_asst(old, 0, 0)]).repeat(1000);
    let path = sb.write(sb.work.join("long.jsonl"), &body);
    let input = stdin_for(&path);
    let show_timer = || show(&sb, &input, timer(json!({"rawValue":true})));
    assert_eq!(show_timer(), "n/a");
    let root = sb.home.join(".cache/statusline");
    assert!(files_in(&root.join("transcript")).is_empty());
    let saved = files_in(&root.join("cache-timer")).remove(0);
    let version = fs::metadata(&saved).unwrap().ino();
    assert_eq!(show_timer(), "n/a");
    assert_eq!(fs::metadata(&saved).unwrap().ino(), version);
    // 等长改写中间一条，首尾指纹仍然一样。
    let (first, second) = body.split_at(body.len() / 2);
    let changed = first.to_owned() + &second.replacen(&cache_asst(old, 0, 0).to_string(), &cache_asst(old, 1, 0).to_string(), 1);
    assert_eq!(changed.len(), body.len());
    assert_ne!(changed, body);
    sb.write(&path, &changed);
    assert_eq!(show_timer(), "❄️ COLD");
    let replacement = sb.write(sb.work.join("replace.jsonl"), &body);
    fs::rename(replacement, &path).unwrap();
    assert_eq!(show_timer(), "n/a");
    append(&path, &user(old).to_string());
    assert_eq!(show_timer(), "🔥 HOT");
    append(&path, "broken\n");
    assert_eq!(show_timer(), "n/a");
    append(&path, &jsonl(&[user(old), cache_asst(old, 1, 0)]));
    assert_eq!(show_timer(), "❄️ COLD");
    sb.write(&path, jsonl(&[user(old)]));
    assert_eq!(show_timer(), "🔥 HOT");
}

#[test]
fn cache_timer_without_data() {
    let sb = Sandbox::new();
    let cases = [
        (timer(json!({})), "缓存: 无数据"),
        (timer(json!({ "rawValue": true })), "n/a"),
        (timer_meta(json!({ "hideWhenEmpty": "true" })), ""),
    ];
    let inputs = [
        ("没有 transcript_path", json!({})),
        ("transcript_path 为空串", json!({ "transcript_path": "" })),
        ("文件不存在", stdin_for(&sb.work.join("missing.jsonl"))),
        ("路径是目录", stdin_for(&sb.work)),
    ];
    for (what, stdin) in &inputs {
        check(&sb, stdin, &cases, what);
    }
    let locked = sb.write(sb.work.join("locked.jsonl"), jsonl(&[user(now_ms())]));
    if make_unreadable(&locked) {
        check(&sb, &stdin_for(&locked), &cases, "无法读取");
    }
    // 工作中不受 hideWhenEmpty 影响
    let hot = transcript(&sb, "hot.jsonl", jsonl(&[user(now_ms())]));
    check(
        &sb,
        &hot,
        &[
            (timer_meta(json!({ "hideWhenEmpty": "true" })), "缓存: 🔥 工作中"),
            (timer(json!({ "rawValue": true })), "🔥 HOT"),
            (timer_meta(json!({ "symbolHot": "*" })), "缓存: * 工作中"),
            (timer_meta(json!({ "symbolHot": "" })), "缓存: 工作中"),
        ],
        "工作中",
    );
    // 只读 transcript 尾部，不写增量缓存
    assert!(!sb.home.join(".cache").exists());
}

#[test]
fn minimalist_mode_forces_raw_values() {
    let sb = Sandbox::new();
    let now = now_ms();
    let reply = json!({
        "type": "assistant",
        "timestamp": iso(now - 10_500),
        "message": { "usage": { "input_tokens": 0, "output_tokens": 100, "cache_read_input_tokens": 5 } }
    });
    let stdin = transcript(&sb, "t.jsonl", jsonl(&[user(now - 20_500), reply]));
    let items = [
        speed("output-speed"),
        widget("session-clock", json!({})),
        timer(json!({})),
        widget("compaction-counter", json!({})),
        widget("block-timer", json!({})),
    ];
    let got = render_with(&sb, &stdin, &items, json!({ "minimalistMode": true }));
    assert_eq!(got, ["10.0 t/s", "<1m", "🟢 4:44", "↻ 0", "0时 0分"]);
}

// ==================== 时段计时器 ====================

fn floor_hour(ms: i64) -> i64 {
    ms - ms.rem_euclid(HOUR)
}

/// formatUsageDuration：按天、时、分拆分，省略 0；compact 时不加空格；全为 0 时为 0分
fn usage_duration(ms: i64, compact: bool) -> String {
    let (hours, minutes) = (ms / HOUR, ms % HOUR / MIN);
    let parts: Vec<String> =
        [(hours / 24, "天"), (hours % 24, "时"), (minutes, "分")].iter().filter(|p| p.0 > 0).map(|(n, u)| format!("{n}{u}")).collect();
    if parts.is_empty() { "0分".into() } else { parts.join(if compact { "" } else { " " }) }
}

/// part / 5h 的百分比，一位小数（四舍五入）
fn percent(part: i64) -> String {
    let tenths = (part * 1000 + BLOCK / 2) / BLOCK;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn bar(part: i64, width: i64) -> String {
    let filled = (part * width / BLOCK) as usize;
    "█".repeat(filled) + &"░".repeat(width as usize - filled)
}

fn block_items() -> Vec<Value> {
    vec![
        widget("block-timer", json!({})),
        widget("block-timer", json!({ "metadata": { "compact": "true" } })),
        widget("block-timer", json!({ "metadata": { "display": "progress" } })),
        widget("block-timer", json!({ "metadata": { "display": "progress-short", "invert": "true" } })),
        widget("block-timer", json!({ "rawValue": true })),
        widget("block-timer", json!({ "metadata": { "display": "slider" } })),
    ]
}

/// block_items 在块起点为 start、当前时刻为 now 时的期望输出
fn block_expected(start: Option<i64>, now: i64) -> Vec<String> {
    let Some(start) = start else {
        return vec![
            "时段: 0时 0分".into(),
            "时段: 0时".into(),
            format!("时段 [{}] 0.0%", "░".repeat(32)),
            format!("时段 [{}] 0.0%", "░".repeat(16)),
            "0时 0分".into(),
            "时段: 0时 0分".into(),
        ];
    };
    let elapsed = (now - start).clamp(0, BLOCK);
    let remaining = BLOCK - elapsed;
    vec![
        format!("时段: {}", usage_duration(elapsed, false)),
        format!("时段: {}", usage_duration(elapsed, true)),
        format!("时段 [{}] {}%", bar(elapsed, 32), percent(elapsed)),
        format!("时段 [{}] {}%", bar(remaining, 16), percent(remaining)),
        usage_duration(elapsed, false),
        format!("时段: {}", usage_duration(elapsed, false)),
    ]
}

/// 渲染 block_items，与运行前、后两个时刻的期望之一相符（运行期间可能跨过分钟边界）
fn assert_block(sb: &Sandbox, start: Option<i64>, what: &str) {
    let before = now_ms();
    let got = render(sb, &json!({}), &block_items());
    let after = now_ms();
    let (a, b) = (block_expected(start, before), block_expected(start, after));
    assert!(got == a || got == b, "{what}\n实际 {got:?}\n期望 {a:?}");
}

/// 在 Claude 配置目录的 projects 下写 JSONL
fn project(config_dir: &Path, rel: &str, entries: &[Value]) -> PathBuf {
    let path = config_dir.join("projects").join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, jsonl(entries)).unwrap();
    path
}

fn claude_dir(sb: &Sandbox) -> PathBuf {
    sb.home.join(".claude")
}

#[test]
fn block_timer_without_activity() {
    let sb = Sandbox::new();
    assert_block(&sb, None, "没有 projects 目录");
    let now = now_ms();
    // 最近活动超过 5 小时
    project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 5 * HOUR - 10 * MIN)]);
    assert_block(&sb, None, "最近活动超过 5 小时");
}

#[test]
fn block_timer_from_rate_limits() {
    let sb = Sandbox::new();
    let now = now_ms();
    // stdin 的 5 小时重置时间优先于 projects 推算的块
    project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 20 * MIN)]);
    let reset = |secs: i64| json!({ "rate_limits": { "five_hour": { "used_percentage": 5, "resets_at": now / 1000 + secs } } });
    let items = block_items();
    // 已用约 3 时 0 分 30 秒
    let got = render(&sb, &reset(2 * 3600 - 30), &items);
    assert_eq!(
        got,
        [
            "时段: 3时".to_string(),
            "时段: 3时".into(),
            format!("时段 [{}{}] 60.2%", "█".repeat(19), "░".repeat(13)),
            format!("时段 [{}{}] 39.8%", "█".repeat(6), "░".repeat(10)),
            "3时".into(),
            "时段: 3时".into(),
        ]
    );
    // 重置时间已过：钳制为 5 小时
    let got = render(&sb, &reset(-100), &items);
    assert_eq!(
        got,
        [
            "时段: 5时".to_string(),
            "时段: 5时".into(),
            format!("时段 [{}] 100.0%", "█".repeat(32)),
            format!("时段 [{}] 0.0%", "░".repeat(16)),
            "5时".into(),
            "时段: 5时".into(),
        ]
    );
    // 重置时间在 5 小时以后：已用 0
    let got = render(&sb, &reset(6 * 3600), &items[..3]);
    assert_eq!(got, ["时段: 0分".to_string(), "时段: 0分".into(), format!("时段 [{}] 0.0%", "░".repeat(32))]);
    assert!(!sb.home.join(".cache/statusline/block").exists(), "有重置时间时不扫描 projects");
}

#[test]
fn block_timer_finds_current_block() {
    let rows: Vec<(&str, Vec<i64>, Option<i64>)> = vec![
        ("单次活动", vec![20 * MIN], Some(20 * MIN)),
        // 与更早的活动相隔超过 5 小时：连续工作从 3 时 20 分前开始
        ("间隔超过 5 小时", vec![12 * HOUR, 3 * HOUR + 20 * MIN, 10 * MIN], Some(3 * HOUR + 20 * MIN)),
        // 连续工作 7 小时：第一个块在 2 小时多以前结束，当前块由 2 小时前的活动开启
        ("连续工作跨块", vec![7 * HOUR, 5 * HOUR + 30 * MIN, 4 * HOUR, 2 * HOUR, 10 * MIN], Some(2 * HOUR)),
        // 最近活动在 5 小时内，但它所在的块已经结束，当前时刻不在任何块中
        ("活动所在的块已结束", vec![8 * HOUR, 4 * HOUR], None),
    ];
    for (what, agos, start_ago) in rows {
        let sb = Sandbox::new();
        let now = now_ms();
        let entries: Vec<Value> = agos.iter().map(|a| activity(now - a)).collect();
        project(&claude_dir(&sb), "p/s.jsonl", &entries);
        assert_block(&sb, start_ago.map(|a| floor_hour(now - a)), what);
    }
}

#[test]
fn block_timer_lookback_by_mtime() {
    // 10 小时窗口内的文件没有断点时，扩大到 20 小时读入更早的文件，找到 4 小时前的起点
    let sb = Sandbox::new();
    let now = now_ms();
    let dir = claude_dir(&sb);
    project(&dir, "p/a.jsonl", &[activity(now - 2 * HOUR), activity(now - 30 * MIN)]);
    let older = project(&dir, "p/b.jsonl", &[activity(now - 12 * HOUR), activity(now - 4 * HOUR)]);
    set_mtime(&older, now - 15 * HOUR);
    assert_block(&sb, Some(floor_hour(now - 4 * HOUR)), "扩大回看窗口");

    // 修改时间在 48 小时内的文件最终都会读入；更早的不读
    for (mtime_ago, start) in [(30 * HOUR, Some(floor_hour(now - 10 * MIN))), (49 * HOUR, None)] {
        let sb = Sandbox::new();
        let f = project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 10 * MIN)]);
        set_mtime(&f, now - mtime_ago);
        assert_block(&sb, start, &format!("修改时间在 {} 小时前", mtime_ago / HOUR));
    }
}

#[test]
fn block_timer_ignored_entries_and_files() {
    // 正确结果的起点在 30 分钟前；被误计入的记录（3 时 20 分前）会把连续工作的起点提前
    let noise_at = |now: i64| now - 3 * HOUR - 20 * MIN;
    type Noise = fn(i64) -> Value;
    let ignored: Vec<(&str, &str, Noise)> = vec![
        ("sidechain", "p/n.jsonl", |ms| with(activity(ms), json!({ "isSidechain": true }))),
        ("缺 output_tokens", "p/n.jsonl", |ms| json!({ "timestamp": iso(ms), "message": { "usage": { "input_tokens": 1 } } })),
        (
            "token 为字符串",
            "p/n.jsonl",
            |ms| json!({ "timestamp": iso(ms), "message": { "usage": { "input_tokens": "1", "output_tokens": 1 } } }),
        ),
        ("没有 usage", "p/n.jsonl", |ms| json!({ "timestamp": iso(ms), "message": {} })),
        ("usage 为 null", "p/n.jsonl", |ms| json!({ "timestamp": iso(ms), "message": { "usage": null } })),
        ("数字时间戳", "p/n.jsonl", |ms| json!({ "timestamp": ms, "message": { "usage": { "input_tokens": 1, "output_tokens": 1 } } })),
        ("隐藏目录", ".hidden/n.jsonl", activity),
        ("隐藏文件", "p/.n.jsonl", activity),
        ("扩展名不是 .jsonl", "p/n.json", activity),
    ];
    for (what, rel, noise) in ignored {
        let sb = Sandbox::new();
        let now = now_ms();
        let dir = claude_dir(&sb);
        project(&dir, "p/a.jsonl", &[activity(now - 30 * MIN)]);
        project(&dir, rel, &[noise(noise_at(now))]);
        assert_block(&sb, Some(floor_hour(now - 30 * MIN)), what);
    }
    // 计入的位置：projects 根目录、深层目录、符号链接的目录与文件
    let counted: [(&str, &str); 4] = [
        ("projects 根目录", "n.jsonl"),
        ("深层目录", "a/b/c/n.jsonl"),
        ("符号链接目录", "linkdir/n.jsonl"),
        ("符号链接文件", "p/link.jsonl"),
    ];
    for (what, rel) in counted {
        let sb = Sandbox::new();
        let now = now_ms();
        let dir = claude_dir(&sb);
        project(&dir, "p/a.jsonl", &[activity(now - 30 * MIN)]);
        let outside = sb.root.join("outside");
        let target = project(&outside, "real/n.jsonl", &[activity(noise_at(now))]);
        match rel {
            "linkdir/n.jsonl" => std::os::unix::fs::symlink(target.parent().unwrap(), dir.join("projects/linkdir")).unwrap(),
            "p/link.jsonl" => std::os::unix::fs::symlink(&target, dir.join("projects/p/link.jsonl")).unwrap(),
            _ => {
                project(&dir, rel, &[activity(noise_at(now))]);
            }
        }
        assert_block(&sb, Some(floor_hour(noise_at(now))), what);
    }
}

#[test]
fn block_timer_uses_claude_config_dir() {
    let now = now_ms();
    let (home_ago, custom_ago) = (30 * MIN, HOUR + 40 * MIN);
    let setup = || {
        let sb = Sandbox::new();
        project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - home_ago)]);
        project(&sb.work.join("cfg"), "p/s.jsonl", &[activity(now - custom_ago)]);
        sb
    };
    let custom = Some(floor_hour(now - custom_ago));
    let home = Some(floor_hour(now - home_ago));
    let rows: Vec<(&str, Option<&str>, Option<i64>)> = vec![
        ("绝对路径", Some("ABS"), custom),
        // 相对路径按进程当前目录解析
        ("相对路径", Some("cfg"), custom),
        ("空串", Some(""), home),
        ("不存在的目录照常使用", Some("missing"), None),
        // 已存在的普通文件：回退到 $HOME/.claude
        ("普通文件", Some("file"), home),
        ("未设置", None, home),
    ];
    for (what, value, start) in rows {
        let mut sb = setup();
        sb.write(sb.work.join("file"), "");
        if let Some(v) = value {
            let v = if v == "ABS" { sb.work.join("cfg").display().to_string() } else { v.to_string() };
            sb.env("CLAUDE_CONFIG_DIR", v);
        }
        assert_block(&sb, start, what);
    }
}

#[test]
fn block_cache_reused_until_block_ends() {
    let mut sb = Sandbox::new();
    let now = now_ms();
    let start = Some(floor_hour(now - 20 * MIN));
    let data = project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 20 * MIN)]);
    assert_block(&sb, start, "首次扫描");
    let cache_dir = sb.home.join(".cache/statusline/block");
    let files = files_in(&cache_dir);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!((mode(&cache_dir), mode(&files[0])), (0o700, 0o600));
    // 块结束前不再扫描：删掉数据后仍是同一个块
    fs::remove_file(&data).unwrap();
    assert_block(&sb, start, "缓存命中");
    // 缓存按配置目录区分
    let other = sb.work.join("cfg");
    project(&other, "p/s.jsonl", &[activity(now - 2 * HOUR - 10 * MIN)]);
    sb.env("CLAUDE_CONFIG_DIR", other.display().to_string());
    assert_block(&sb, Some(floor_hour(now - 2 * HOUR - 10 * MIN)), "另一个配置目录");
    assert_eq!(files_in(&cache_dir).len(), 2);
    sb.unset("CLAUDE_CONFIG_DIR");
    assert_block(&sb, start, "回到默认配置目录仍命中缓存");
    // 损坏的缓存视为未命中，重新扫描（数据已删除，没有块）
    fs::write(&files[0], "{broken").unwrap();
    assert_block(&sb, None, "缓存损坏");
}

#[test]
fn block_cache_expires_at_block_end() {
    let sb = Sandbox::new();
    let now = now_ms();
    let data = project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 20 * MIN)]);
    assert_block(&sb, Some(floor_hour(now - 20 * MIN)), "首次扫描");
    fs::remove_file(&data).unwrap();
    // 把缓存的块起点改到 6 小时前（块已结束），模拟时间推移
    let cache = files_in(&sb.home.join(".cache/statusline/block")).remove(0);
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    let active = v.pointer_mut("/result/Active").expect("缓存应记录活动块的起点");
    *active = json!(floor_hour(now) - 6 * HOUR);
    fs::write(&cache, v.to_string()).unwrap();
    assert_block(&sb, None, "块结束后重新扫描");
}

#[test]
fn block_idle_result_invalidated_by_new_activity() {
    type Mutate = fn(&Sandbox, &Path, i64);
    let rows: [(&str, Mutate); 3] = [
        ("追加记录", |_, file, now| append(file, &jsonl(&[activity(now - 10 * MIN)]))),
        ("新增修改时间较早的文件", |sb, _, now| {
            let f = project(&claude_dir(sb), "p/y.jsonl", &[activity(now - 10 * MIN)]);
            set_mtime(&f, now - 3 * HOUR);
        }),
        // 等长内容、相同修改时间的文件替换原文件
        ("替换为等长文件", |sb, file, now| {
            let tmp = sb.write(sb.work.join("new.jsonl"), jsonl(&[activity(now - 10 * MIN)]));
            assert_eq!(fs::metadata(&tmp).unwrap().len(), fs::metadata(file).unwrap().len());
            set_mtime(&tmp, now - 6 * HOUR);
            fs::rename(&tmp, file).unwrap();
        }),
    ];
    for (what, mutate) in rows {
        let sb = Sandbox::new();
        let now = now_ms();
        let file = project(&claude_dir(&sb), "p/x.jsonl", &[activity(now - 6 * HOUR)]);
        set_mtime(&file, now - 6 * HOUR);
        assert_block(&sb, None, what);
        assert_eq!(files_in(&sb.home.join(".cache/statusline/block")).len(), 1, "{what}: 无活动块的结果也缓存");
        mutate(&sb, &file, now);
        assert_block(&sb, Some(floor_hour(now - 10 * MIN)), what);
    }
}

#[test]
fn block_scan_fails_on_unreadable_project_file() {
    let sb = Sandbox::new();
    let now = now_ms();
    let file = project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 20 * MIN)]);
    if !make_unreadable(&file) {
        return;
    }
    // 扫描失败不推断块：整个渲染以退出码 1 结束，错误指出文件，不写块缓存
    sb.settings(&line(json!([widget("block-timer", json!({}))])));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.starts_with("statusline: ") && out.stderr.contains(&file.display().to_string()), "{:?}", out.stderr);
    assert!(files_in(&sb.home.join(".cache/statusline/block")).is_empty());
    restore(&file);
    assert_block(&sb, Some(floor_hour(now - 20 * MIN)), "恢复权限后");
}

#[test]
fn block_scan_error_names_unreadable_directory() {
    let sb = Sandbox::new();
    let now = now_ms();
    project(&claude_dir(&sb), "p/s.jsonl", &[activity(now - 20 * MIN)]);
    let locked = claude_dir(&sb).join("projects/locked");
    fs::create_dir_all(&locked).unwrap();
    if !make_unreadable(&locked) {
        return;
    }
    sb.settings(&line(json!([widget("block-timer", json!({}))])));
    let out = sb.run(&json!({}));
    restore(&locked);
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.contains(&locked.display().to_string()), "{:?}", out.stderr);
}
