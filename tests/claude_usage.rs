// usage 组：session/weekly/sonnet/opus 用量、超额三件套、两个重置计时器，
// 以及用量数据的来源（stdin rate_limits、用量 API、5 小时块回退）、凭据、缓存、锁与请求失败。
// 用量 API 经伪造的 curl 访问，真实 curl 永远不会运行。
mod common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SECOND: i64 = 1000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// 规格与单元测试共用的样例 token，sha256 前 16 位已知
const TOKEN: &str = "fake-test-token";
const TOKEN_HASH: &str = "f107256e2eaaa3db";

// ---------- 伪造 curl ----------

fn curl_dir(sb: &Sandbox) -> PathBuf {
    sb.root.join("curl")
}

/// 安装伪造 curl：每次调用在 root/curl/<序号>/ 下记录参数、stdin（`-K -` 配置）与环境，
/// 然后输出 root/curl/response、以 root/curl/exit 中的退出码退出；root/curl/delay 存在时先等待。
/// 默认回应 HTTP 500，意外的请求会显示为错误
fn install_curl(sb: &Sandbox) {
    let dir = curl_dir(sb);
    fs::create_dir_all(&dir).unwrap();
    sb.script(
        "curl",
        &format!(
            r#"d='{}'
i=0
while ! mkdir "$d/$i" 2>/dev/null; do i=$((i+1)); done
printf '%s\n' "$@" > "$d/$i/args"
cat > "$d/$i/stdin"
env > "$d/$i/env"
if [ -f "$d/delay" ]; then sleep "$(cat "$d/delay")"; fi
cat "$d/response"
exit "$(cat "$d/exit")"
"#,
            dir.display()
        ),
    );
    reply(sb, "", 500, "");
}

/// curl 成功退出，输出响应体 + 状态码行 + Retry-After 行（fetch.rs 的 write-out 格式）
fn reply(sb: &Sandbox, body: &str, code: u16, retry_after: &str) {
    fs::write(curl_dir(sb).join("response"), format!("{body}\n{code}\n{retry_after}")).unwrap();
    fs::write(curl_dir(sb).join("exit"), "0").unwrap();
}

/// curl 以非零退出码失败（如 7 连接失败、28 超时），没有输出
fn curl_fails(sb: &Sandbox, exit_code: i32) {
    fs::write(curl_dir(sb).join("response"), "").unwrap();
    fs::write(curl_dir(sb).join("exit"), exit_code.to_string()).unwrap();
}

fn curl_calls(sb: &Sandbox) -> usize {
    fs::read_dir(curl_dir(sb)).unwrap().filter(|e| e.as_ref().unwrap().file_type().unwrap().is_dir()).count()
}

/// 第 i 次调用记录的 args / stdin / env
fn curl_call(sb: &Sandbox, i: usize, what: &str) -> String {
    fs::read_to_string(curl_dir(sb).join(i.to_string()).join(what)).unwrap()
}

/// 已安装伪造 curl 的沙箱
fn usage_sandbox() -> Sandbox {
    let sb = Sandbox::new();
    install_curl(&sb);
    sb
}

// ---------- 凭据、缓存与锁 ----------

fn write_creds(sb: &Sandbox, config_dir: &Path, token: &str) {
    let creds = json!({ "claudeAiOauth": { "accessToken": token, "refreshToken": "r", "expiresAt": now_ms() + DAY } });
    sb.write(config_dir.join(".credentials.json"), creds.to_string());
}

/// 默认位置 ~/.claude/.credentials.json
fn creds(sb: &Sandbox, token: &str) {
    write_creds(sb, &sb.home.join(".claude"), token);
}

fn cache_dir(sb: &Sandbox) -> PathBuf {
    sb.home.join(".cache/ccstatusline")
}

fn usage_cache(sb: &Sandbox) -> PathBuf {
    cache_dir(sb).join("usage.json")
}

fn usage_lock(sb: &Sandbox) -> PathBuf {
    cache_dir(sb).join("usage.lock")
}

/// 写文件并把 mtime 设为 age_secs 秒前
fn write_aged(sb: &Sandbox, path: &Path, content: &str, age_secs: i64) {
    sb.write(path, content);
    sb.sh(&format!("touch -m -d @{} '{}'", now_ms() / SECOND - age_secs, path.display()));
}

/// 锁文件的 (blockedUntil, error)
fn read_lock(sb: &Sandbox) -> (i64, String) {
    let v: Value = serde_json::from_str(&sb.read(usage_lock(sb))).unwrap();
    (v["blockedUntil"].as_i64().unwrap(), v["error"].as_str().unwrap().to_string())
}

fn sha16(sb: &Sandbox, token: &str) -> String {
    sb.sh(&format!("printf %s '{token}' | sha256sum"))[..16].to_string()
}

// ---------- 配置与输出 ----------

fn w(widget_type: &str, metadata: Value) -> Value {
    widget(widget_type, json!({ "metadata": metadata }))
}

fn raw(widget_type: &str, metadata: Value) -> Value {
    widget(widget_type, json!({ "metadata": metadata, "rawValue": true }))
}

/// 每个 widget 单独一行，行首放 custom-text "|"，让不显示的 widget 也留下一行
fn rows(items: &[Value]) -> Value {
    let lines: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut item = item.clone();
            item["id"] = json!(format!("w{i}"));
            json!([{ "id": format!("p{i}"), "type": "custom-text", "customText": "|" }, item])
        })
        .collect();
    json!({ "version": 3, "colorLevel": 0, "lines": lines })
}

/// 可见文本去掉行首的 "|"
fn shown(out: &Output) -> Vec<String> {
    out.visible().iter().map(|l| l.strip_prefix('|').unwrap_or_else(|| panic!("缺少行首标记: {l:?}")).to_string()).collect()
}

/// 按表格逐行渲染并断言：退出码 0、stderr 为空
fn assert_rows(sb: &Sandbox, stdin: &Value, cases: &[(Value, &str)]) {
    let items: Vec<Value> = cases.iter().map(|(item, _)| item.clone()).collect();
    sb.settings(&rows(&items));
    let out = sb.run(stdin);
    out.ok();
    let expected: Vec<&str> = cases.iter().map(|(_, e)| *e).collect();
    assert_eq!(shown(&out), expected);
}

fn rate_limits(rl: Value) -> Value {
    json!({ "rate_limits": rl })
}

/// 连接成串的字符：rep(&[("█", 3), ("░", 2)]) = "███░░"
fn rep(parts: &[(&str, usize)]) -> String {
    parts.iter().map(|(s, n)| s.repeat(*n)).collect()
}

/// 规格 6.2 `formatUsageDuration`
fn duration(ms: i64, compact: bool) -> String {
    let ms = ms.max(0);
    let (total_hours, m) = (ms / HOUR, ms % HOUR / MINUTE);
    let (d, h) = (total_hours / 24, total_hours % 24);
    let parts: Vec<String> = [(d, "天"), (h, "时"), (m, "分")].iter().filter(|(v, _)| *v > 0).map(|(v, u)| format!("{v}{u}")).collect();
    if parts.is_empty() { "0分".into() } else { parts.join(if compact { "" } else { " " }) }
}

/// 规格 5.4 用量进度条（四舍五入填充，cursor 向下取整）
fn usage_bar(percent: f64, width: usize, cursor: Option<f64>) -> String {
    let filled = (percent.clamp(0.0, 100.0) / 100.0 * width as f64).round() as usize;
    let pos = cursor.map(|c| ((c.clamp(0.0, 100.0) / 100.0 * width as f64).floor() as usize).min(width - 1));
    (0..width)
        .map(|i| {
            if Some(i) == pos {
                '│'
            } else if i < filled {
                '█'
            } else {
                '░'
            }
        })
        .collect()
}

/// 规格 5.4 计时器进度条（向下取整填充）
fn timer_bar(percent: f64, width: usize) -> String {
    let filled = (percent.clamp(0.0, 100.0) / 100.0 * width as f64).floor() as usize;
    rep(&[("█", filled), ("░", width - filled)])
}

/// RFC 1123 日期（Retry-After 的 HTTP 日期形式）
fn http_date(ms: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let s = iso(ms);
    let month: usize = s[5..7].parse().unwrap();
    format!("{}, {} {} {} {} GMT", WEEKDAYS[ms.div_euclid(DAY).rem_euclid(7) as usize], &s[8..10], MONTHS[month - 1], &s[..4], &s[11..19])
}

/// 用量 API 成功响应的最小形式
const API_SESSION_5: &str =
    r#"{"five_hour":{"utilization":5,"resets_at":null},"seven_day":{"utilization":6},"seven_day_sonnet":{"utilization":7}}"#;

// ---------- stdin rate_limits ----------

#[test]
fn percent_widgets_display_modes_from_rate_limits() {
    let sb = usage_sandbox();
    // 凭据存在也不请求：rate_limits 已满足全部需求
    creds(&sb, TOKEN);
    let now_s = now_ms() / SECOND;
    // 5 小时窗口已过去 1时50分（36.7%），周窗口已过去 3 天（42.9%），opus 窗口已过去 6 天（85.7%）
    let stdin = rate_limits(json!({
        "five_hour": { "used_percentage": 50, "resets_at": now_s + 3 * 3600 + 10 * 60 },
        "seven_day": { "used_percentage": 71.9, "resets_at": now_s + 4 * 86400 },
        "seven_day_sonnet": { "used_percentage": 0.25 },
        "seven_day_opus": { "used_percentage": 99.95, "resets_at": now_s + 86400 },
    }));
    let cursor = json!({ "cursor": "true" });
    let progress = |display: &str| json!({ "display": display, "cursor": "true" });
    assert_rows(
        &sb,
        &stdin,
        &[
            (w("session-usage", json!({})), "会话: 50.0%"),
            // cursor 在 floor(36.7% × 宽度)，填充为 round(50% × 宽度)
            (w("session-usage", progress("progress")), &format!("会话: [{}] 50.0%", rep(&[("█", 11), ("│", 1), ("█", 4), ("░", 16)]))),
            (w("session-usage", progress("progress-short")), &format!("会话: [{}] 50.0%", rep(&[("█", 5), ("│", 1), ("█", 2), ("░", 8)]))),
            (w("session-usage", progress("slider")), "会话: ▓▓▓│▓░░░░░ 50.0%"),
            (w("session-usage", progress("slider-only")), "会话: ▓▓▓│▓░░░░░"),
            (w("session-usage", json!({ "display": "progress" })), &format!("会话: [{}] 50.0%", rep(&[("█", 16), ("░", 16)]))),
            // time 模式不画 cursor，未知 display 按 time
            (w("session-usage", cursor.clone()), "会话: 50.0%"),
            (w("session-usage", json!({ "display": "bogus" })), "会话: 50.0%"),
            (raw("session-usage", json!({})), "50.0%"),
            (w("weekly-usage", json!({})), "周用量: 71.9%"),
            (w("weekly-usage", progress("progress")), &format!("周用量: [{}] 71.9%", rep(&[("█", 13), ("│", 1), ("█", 9), ("░", 9)]))),
            (
                w("weekly-usage", json!({ "display": "progress", "cursor": "true", "invert": "true" })),
                &format!("周用量: [{}] 28.1%", rep(&[("█", 9), ("░", 4), ("│", 1), ("░", 18)])),
            ),
            (w("weekly-usage", json!({ "invert": "true" })), "周用量: 28.1%"),
            (raw("weekly-usage", progress("progress-short")), &format!("[{}] 71.9%", rep(&[("█", 6), ("│", 1), ("█", 5), ("░", 4)]))),
            // JS toFixed：0.25 → 0.3（中点向上）
            (w("weekly-sonnet-usage", json!({})), "周 Sonnet: 0.3%"),
            // sonnet 没有 resets_at：cursor 用周窗口
            (w("weekly-sonnet-usage", progress("slider")), "周 Sonnet: ░░░░│░░░░░ 0.3%"),
            (w("weekly-opus-usage", json!({})), "周 Opus: 100.0%"),
            (w("weekly-opus-usage", progress("progress-short")), &format!("周 Opus: [{}] 100.0%", rep(&[("█", 13), ("│", 1), ("█", 2)]))),
            (raw("weekly-opus-usage", json!({})), "100.0%"),
        ],
    );
    assert_eq!(curl_calls(&sb), 0);
    assert!(!cache_dir(&sb).exists());
}

#[test]
fn percent_widgets_clamp_coerce_and_minimalist() {
    let sb = usage_sandbox();
    let stdin = rate_limits(json!({
        "five_hour": { "used_percentage": "150" },
        "seven_day": { "used_percentage": -5 },
        "seven_day_sonnet": null,
        "seven_day_opus": { "used_percentage": " 12.25 " },
    }));
    assert_rows(
        &sb,
        &stdin,
        &[
            (w("session-usage", json!({})), "会话: 100.0%"),
            (w("session-usage", json!({ "invert": "true" })), "会话: 0.0%"),
            (w("weekly-usage", json!({})), "周用量: 0.0%"),
            // seven_day_sonnet 为 null 表示用量 0
            (w("weekly-sonnet-usage", json!({})), "周 Sonnet: 0.0%"),
            (w("weekly-opus-usage", json!({})), "周 Opus: 12.3%"),
            (w("weekly-opus-usage", json!({ "display": "slider" })), "周 Opus: ▓░░░░░░░░░ 12.3%"),
        ],
    );
    assert_eq!(curl_calls(&sb), 0);

    // minimalistMode 下所有 widget 按 rawValue 渲染
    let mut settings = rows(&[w("session-usage", json!({})), w("weekly-opus-usage", json!({ "display": "progress-short" }))]);
    settings["minimalistMode"] = json!(true);
    sb.settings(&settings);
    let out = sb.run(&rate_limits(json!({ "five_hour": { "used_percentage": "0x10" }, "seven_day_opus": { "used_percentage": "1e3" } })));
    out.ok();
    assert_eq!(shown(&out), ["16.0%", &format!("[{}] 100.0%", "█".repeat(16))]);
}

#[test]
fn invalid_rate_limits_abort_render() {
    let sb = usage_sandbox();
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    let cases = [
        (json!({ "five_hour": null }), "statusline: stdin 状态 JSON 格式无效: status.rate_limits.five_hour: expected object\n"),
        (
            json!({ "five_hour": { "used_percentage": "abc" } }),
            "statusline: stdin 状态 JSON 格式无效: status.rate_limits.five_hour.used_percentage: expected number, received string\n",
        ),
        // 超出 Date 范围的重置时刻：原版抛 RangeError，整个进程失败
        (
            json!({ "five_hour": { "used_percentage": 1, "resets_at": 1e20 } }),
            "statusline: rate_limits.five_hour.resets_at 超出时间范围: 100000000000000000000\n",
        ),
    ];
    for (rl, stderr) in cases {
        let out = sb.run(&rate_limits(rl.clone()));
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (1, "", stderr), "{rl}");
    }
    assert_eq!(curl_calls(&sb), 0);
}

// ---------- 重置计时器 ----------

#[test]
fn reset_timers_relative_and_progress() {
    let sb = usage_sandbox();
    let now_s = now_ms() / SECOND;
    // 剩余 2时30分30秒 / 76时5分30秒，秒数被截断；离分钟边界 30 秒
    let stdin = rate_limits(json!({
        "five_hour": { "used_percentage": 1, "resets_at": now_s + 2 * 3600 + 30 * 60 + 30 },
        "seven_day": { "used_percentage": 1, "resets_at": now_s + 76 * 3600 + 5 * 60 + 30 },
    }));
    // 5 小时窗口已过去 49.8%，周窗口已过去 54.7%
    assert_rows(
        &sb,
        &stdin,
        &[
            (w("reset-timer", json!({})), "重置: 2时 30分"),
            (w("reset-timer", json!({ "compact": "true" })), "重置: 2时30分"),
            // slider 对计时器无意义，按 time；hours、weekday 只属于 weekly-reset-timer
            (w("reset-timer", json!({ "display": "slider", "hours": "true" })), "重置: 2时 30分"),
            (w("reset-timer", json!({ "display": "progress-short" })), &format!("重置 [{}] 49.8%", rep(&[("█", 7), ("░", 9)]))),
            (
                w("reset-timer", json!({ "display": "progress", "invert": "true" })),
                &format!("重置 [{}] 50.2%", rep(&[("█", 16), ("░", 16)])),
            ),
            (raw("reset-timer", json!({ "display": "progress-short" })), &format!("[{}] 49.8%", rep(&[("█", 7), ("░", 9)]))),
            (raw("reset-timer", json!({})), "2时 30分"),
            (w("weekly-reset-timer", json!({})), "周重置: 3天 4时 5分"),
            (w("weekly-reset-timer", json!({ "compact": "true" })), "周重置: 3天4时5分"),
            (w("weekly-reset-timer", json!({ "hours": "true" })), "周重置: 76时 5分"),
            (w("weekly-reset-timer", json!({ "hours": "true", "compact": "true" })), "周重置: 76时5分"),
            (w("weekly-reset-timer", json!({ "display": "progress" })), &format!("周重置 [{}] 54.7%", rep(&[("█", 17), ("░", 15)]))),
            (
                w("weekly-reset-timer", json!({ "display": "progress-short", "invert": "true" })),
                &format!("周重置 [{}] 45.3%", rep(&[("█", 7), ("░", 9)])),
            ),
        ],
    );

    // 已过重置时刻：剩余 0分、进度 100%；周窗口刚开始：7天 / 168时
    let stdin = rate_limits(json!({
        "five_hour": { "used_percentage": 1, "resets_at": now_s - 60 },
        "seven_day": { "used_percentage": 1, "resets_at": now_s + 7 * 86400 + 30 },
    }));
    assert_rows(
        &sb,
        &stdin,
        &[
            (w("reset-timer", json!({})), "重置: 0分"),
            (w("reset-timer", json!({ "display": "progress-short" })), &format!("重置 [{}] 100.0%", "█".repeat(16))),
            (w("weekly-reset-timer", json!({})), "周重置: 7天"),
            (w("weekly-reset-timer", json!({ "hours": "true" })), "周重置: 168时"),
            (w("weekly-reset-timer", json!({ "display": "progress-short" })), &format!("周重置 [{}] 0.0%", "░".repeat(16))),
        ],
    );
    assert_eq!(curl_calls(&sb), 0);
}

#[test]
fn reset_timers_show_loading_without_data() {
    // 只有计时器时取数错误被抑制，显示加载中；有用量 widget 时错误显示在所有缺数据的 widget 上
    let sb = usage_sandbox();
    assert_rows(
        &sb,
        &json!({}),
        &[
            (w("reset-timer", json!({})), "重置: [加载中]"),
            (w("reset-timer", json!({ "absolute": "true", "display": "progress" })), "重置: [加载中]"),
            (raw("reset-timer", json!({})), "[Loading]"),
            (w("weekly-reset-timer", json!({})), "周重置: [加载中]"),
            (raw("weekly-reset-timer", json!({})), "[Loading]"),
        ],
    );

    let mut settings = rows(&[w("reset-timer", json!({}))]);
    settings["minimalistMode"] = json!(true);
    sb.settings(&settings);
    let out = sb.run(&json!({}));
    out.ok();
    assert_eq!(shown(&out), ["[Loading]"]);

    assert_rows(
        &sb,
        &json!({}),
        &[
            (w("session-usage", json!({})), "[无凭证]"),
            (w("reset-timer", json!({})), "[无凭证]"),
            (raw("weekly-reset-timer", json!({})), "[无凭证]"),
            (w("extra-usage-used", json!({})), "[无凭证]"),
        ],
    );
    assert_eq!(curl_calls(&sb), 0);
    assert!(!cache_dir(&sb).exists());
}

/// 在 ~/.claude/projects 写一条 transcript 记录（时间为 ts_ms），用于 5 小时块回退
fn write_activity(sb: &Sandbox, ts_ms: i64) {
    let line = json!({ "timestamp": iso(ts_ms), "message": { "usage": { "input_tokens": 1, "output_tokens": 1 } } });
    sb.write(sb.home.join(".claude/projects/p/s.jsonl"), format!("{line}\n"));
}

/// 断言渲染结果等于以运行前或运行后的时刻算出的期望值之一（块回退的剩余时间无法远离分钟边界）
fn assert_either(actual: &[String], before: Vec<String>, after: Vec<String>) {
    assert!(actual == before || actual == after, "实际 {actual:?}\n运行前时刻的期望 {before:?}\n运行后时刻的期望 {after:?}");
}

#[test]
fn reset_timer_falls_back_to_transcript_block() {
    let sb = usage_sandbox();
    let before = now_ms();
    // 90 分钟前的活动：块从该时刻所在的 UTC 整点开始，持续 5 小时
    let activity = before - 90 * MINUTE;
    let start = activity - activity.rem_euclid(HOUR);
    write_activity(&sb, activity);
    sb.settings(&rows(&[
        w("reset-timer", json!({})),
        // 没有 sessionResetAt，absolute 退回剩余时长
        w("reset-timer", json!({ "absolute": "true", "compact": "true" })),
        w("reset-timer", json!({ "display": "progress-short" })),
        w("weekly-reset-timer", json!({})),
    ]));
    let out = sb.run(&json!({}));
    let after = now_ms();
    out.ok();
    let expect = |now: i64| {
        let remaining = start + 5 * HOUR - now;
        let elapsed = (now - start) as f64 / (5 * HOUR) as f64 * 100.0;
        vec![
            format!("重置: {}", duration(remaining, false)),
            format!("重置: {}", duration(remaining, true)),
            format!("重置 [{}] {elapsed:.1}%", timer_bar(elapsed, 16)),
            "周重置: [加载中]".to_string(),
        ]
    };
    assert_either(&shown(&out), expect(before), expect(after));
    assert_eq!(curl_calls(&sb), 0);
}

#[test]
fn session_cursor_falls_back_to_transcript_block() {
    // rate_limits 有用量但没有 resets_at：cursor 需求触发取数（无凭据，错误不影响已有的用量），
    // cursor 位置来自 transcript 的 5 小时块
    let sb = usage_sandbox();
    let before = now_ms();
    let activity = before - 90 * MINUTE;
    let start = activity - activity.rem_euclid(HOUR);
    write_activity(&sb, activity);
    sb.settings(&rows(&[w("session-usage", json!({ "display": "progress", "cursor": "true" })), w("weekly-reset-timer", json!({}))]));
    let out = sb.run(&rate_limits(json!({ "five_hour": { "used_percentage": 50 } })));
    let after = now_ms();
    out.ok();
    let expect = |now: i64| {
        let elapsed = (now - start) as f64 / (5 * HOUR) as f64 * 100.0;
        vec![format!("会话: [{}] 50.0%", usage_bar(50.0, 32, Some(elapsed))), "[无凭证]".to_string()]
    };
    assert_either(&shown(&out), expect(before), expect(after));
}

#[test]
fn absolute_reset_times_formats_zones_and_locales() {
    let a = |meta: Value| {
        let mut m = meta;
        m["absolute"] = json!("true");
        m
    };
    let full_bar = format!("重置 [{}] 100.0%", "█".repeat(16));
    /// (TZ, five_hour.resets_at, seven_day.resets_at, 用例)
    type Group<'a> = (&'a str, i64, i64, Vec<(Value, &'a str)>);
    let groups: Vec<Group> = vec![
        (
            "UTC",
            // 2026-03-12T20:25:00Z（周四）与 2026-03-13T01:25:00Z（周五）
            1_773_347_100,
            1_773_365_100,
            vec![
                (w("reset-timer", a(json!({}))), "重置: 2026-03-12 20:25 UTC"),
                (w("reset-timer", a(json!({ "compact": "true" }))), "重置: 03-12 20:25Z"),
                (w("reset-timer", a(json!({ "hour12": "true" }))), "重置: 2026-03-12 8:25 PM UTC"),
                (w("reset-timer", a(json!({ "hour12": "true", "compact": "true" }))), "重置: 03-12 8:25 PMZ"),
                (w("reset-timer", a(json!({ "weekday": "true" }))), "重置: 2026-03-12 20:25 UTC"),
                (w("reset-timer", a(json!({ "timezone": "", "locale": "" }))), "重置: 2026-03-12 20:25 UTC"),
                (w("reset-timer", a(json!({ "timezone": "UTC", "compact": "true" }))), "重置: 03-12 20:25Z"),
                // 只有恰为 "UTC" 才走固定格式；"utc" 经 Intl，compact 时没有 Z
                (w("reset-timer", a(json!({ "timezone": "utc", "compact": "true" }))), "重置: 03-12 20:25"),
                (w("reset-timer", a(json!({ "timezone": "utc" }))), "重置: 2026-03-12 20:25 UTC"),
                (w("reset-timer", a(json!({ "timezone": "Asia/Shanghai" }))), "重置: 2026-03-13 04:25 GMT+8"),
                (w("reset-timer", a(json!({ "timezone": "asia/shanghai" }))), "重置: 2026-03-13 04:25 GMT+8"),
                (w("reset-timer", a(json!({ "timezone": "America/New_York", "hour12": "true" }))), "重置: 2026-03-12 4:25 PM EDT"),
                (w("reset-timer", a(json!({ "timezone": "Asia/Shanghai", "compact": "true", "hour12": "true" }))), "重置: 03-13 4:25 AM"),
                (w("reset-timer", a(json!({ "timezone": "Asia/Kolkata" }))), "重置: 2026-03-13 01:55 GMT+5:30"),
                (w("reset-timer", a(json!({ "timezone": "Etc/GMT-8" }))), "重置: 2026-03-13 04:25 GMT+8"),
                (w("reset-timer", a(json!({ "timezone": "+08:00" }))), "重置: 2026-03-13 04:25 GMT+8"),
                (w("reset-timer", a(json!({ "timezone": "-0530" }))), "重置: 2026-03-12 14:55 GMT-5:30"),
                // 无效时区回退 UTC 格式；语法非法的 locale 改用 en-US
                (w("reset-timer", a(json!({ "timezone": "Mars/Phobos" }))), "重置: 2026-03-12 20:25 UTC"),
                (w("reset-timer", a(json!({ "timezone": "Mars/Phobos", "compact": "true", "hour12": "true" }))), "重置: 03-12 8:25 PMZ"),
                (w("reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "not a locale!" }))), "重置: 2026-03-13 04:25 GMT+8"),
                (
                    w("reset-timer", a(json!({ "timezone": "Asia/Riyadh", "locale": "ar-SA", "hour12": "true" }))),
                    "重置: ٢٠٢٦-٠٣-١٢ ١١:٢٥ م غرينتش+٣",
                ),
                (w("reset-timer", a(json!({ "timezone": "America/Sao_Paulo", "locale": "sv-SE" }))), "重置: 2026-03-12 17:25 GMT\u{2212}3"),
                // progress 优先于 absolute（重置时刻已过，进度 100%）
                (w("reset-timer", a(json!({ "display": "progress-short" }))), &full_bar),
                (raw("reset-timer", a(json!({}))), "2026-03-12 20:25 UTC"),
                (w("weekly-reset-timer", a(json!({}))), "周重置: 2026-03-13 01:25 UTC"),
                // absolute 成功时 hours 不起作用
                (w("weekly-reset-timer", a(json!({ "hours": "true" }))), "周重置: 2026-03-13 01:25 UTC"),
                (w("weekly-reset-timer", a(json!({ "weekday": "true" }))), "周重置: Fri 01:25 UTC"),
                (w("weekly-reset-timer", a(json!({ "weekday": "true", "compact": "true", "hour12": "true" }))), "周重置: Fri 1:25 AMZ"),
                (raw("weekly-reset-timer", a(json!({ "weekday": "true", "hour12": "true" }))), "Fri 1:25 AM UTC"),
                (w("weekly-reset-timer", a(json!({ "timezone": "America/New_York", "weekday": "true" }))), "周重置: Thu 21:25 EDT"),
                (
                    w(
                        "weekly-reset-timer",
                        a(json!({ "timezone": "Asia/Shanghai", "weekday": "true", "hour12": "true", "compact": "true" })),
                    ),
                    "周重置: Fri 9:25 AM",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "zh-CN", "weekday": "true" }))),
                    "周重置: 周五 09:25 GMT+8",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Tokyo", "locale": "ja-JP", "weekday": "true" }))),
                    "周重置: 金 10:25 GMT+9",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "fr-FR", "weekday": "true" }))),
                    "周重置: ven. 09:25 UTC+8",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Seoul", "locale": "ko-KR", "weekday": "true", "hour12": "true" }))),
                    "周重置: 금 10:25 오전 GMT+9",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Taipei", "locale": "zh-TW", "weekday": "true" }))),
                    "周重置: 週五 09:25 GMT+8",
                ),
            ],
        ),
        (
            "UTC",
            // 2026-03-12T04:05:00Z：上海正午、多伦多午夜（EDT）
            1_773_288_300,
            1_773_347_100,
            vec![
                (
                    w("reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "zh-CN", "hour12": "true" }))),
                    "重置: 2026-03-12 12:05 下午 GMT+8",
                ),
                // ja-JP 是 h11：正午显示 0 点
                (
                    w("reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "ja-JP", "hour12": "true" }))),
                    "重置: 2026-03-12 0:05 午後 GMT+8",
                ),
                // es-ES 的 "a. m." 去点后保留 U+202F；原版显示 CET，本程序不内置 CLDR 时区名，显示 GMT+1（有意差异）
                (
                    w("reset-timer", a(json!({ "timezone": "Europe/Madrid", "locale": "es-ES", "hour12": "true" }))),
                    "重置: 2026-03-12 5:05 A\u{202f}M GMT+1",
                ),
                (
                    w("reset-timer", a(json!({ "timezone": "America/Toronto", "locale": "en-CA", "hour12": "true" }))),
                    "重置: 2026-03-12 12:05 AM EDT",
                ),
                // 阿拉伯-印度数字的小时不去掉开头的 "٠"（只去 ASCII "0"）
                (
                    w("reset-timer", a(json!({ "timezone": "Asia/Riyadh", "locale": "ar-SA", "hour12": "true" }))),
                    "重置: ٢٠٢٦-٠٣-١٢ ٠٧:٠٥ ص غرينتش+٣",
                ),
                (
                    w("reset-timer", a(json!({ "timezone": "Europe/London", "locale": "en-GB", "hour12": "true" }))),
                    "重置: 2026-03-12 4:05 AM GMT",
                ),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "Asia/Shanghai", "locale": "fr-FR", "weekday": "true" }))),
                    "周重置: ven. 04:25 UTC+8",
                ),
            ],
        ),
        (
            "UTC",
            // 2026-03-12T00:05:00Z 与 12:05:00Z：12 小时制的午夜与正午
            1_773_273_900,
            1_773_317_100,
            vec![
                (w("reset-timer", a(json!({ "hour12": "true", "timezone": "UTC" }))), "重置: 2026-03-12 12:05 AM UTC"),
                (w("weekly-reset-timer", a(json!({ "hour12": "true", "compact": "true" }))), "周重置: 03-12 12:05 PMZ"),
            ],
        ),
        (
            // timezone=local 使用进程的 TZ；2026-06-09T10:13:20Z（周二），伦敦夏令时
            "Europe/London",
            1_781_000_000,
            1_781_000_000,
            vec![
                (w("reset-timer", a(json!({ "timezone": "local" }))), "重置: 2026-06-09 11:13 GMT+1"),
                // 未指定时区时与 TZ 无关
                (w("reset-timer", a(json!({}))), "重置: 2026-06-09 10:13 UTC"),
                (
                    w("weekly-reset-timer", a(json!({ "timezone": "local", "locale": "de-DE", "weekday": "true" }))),
                    "周重置: Di 11:13 GMT+1",
                ),
            ],
        ),
        (
            "America/New_York",
            1_781_000_000,
            // 2026-01-15T12:00:00Z（周四），纽约冬令时
            1_768_478_400,
            vec![
                (w("reset-timer", a(json!({ "timezone": "local", "hour12": "true" }))), "重置: 2026-06-09 6:13 AM EDT"),
                (w("weekly-reset-timer", a(json!({ "timezone": "america/new_york", "weekday": "true" }))), "周重置: Thu 07:00 EST"),
            ],
        ),
    ];
    for (tz, five, seven, cases) in groups {
        let mut sb = usage_sandbox();
        sb.env("TZ", tz);
        let stdin = rate_limits(json!({
            "five_hour": { "used_percentage": 1, "resets_at": five },
            "seven_day": { "used_percentage": 1, "resets_at": seven },
        }));
        assert_rows(&sb, &stdin, &cases);
        assert_eq!(curl_calls(&sb), 0);
    }
}

// ---------- 用量 API ----------

#[test]
fn api_success_maps_fields_and_writes_private_cache() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    let now = now_ms();
    // 毫秒之后的微秒与 +00:00 偏移是 API 的实际格式
    let session_reset = iso(now + 2 * HOUR + 30 * MINUTE + 30 * SECOND).replace('Z', "456+00:00");
    let weekly_reset = iso(now + 76 * HOUR + 5 * MINUTE + 30 * SECOND);
    let body = json!({
        "five_hour": { "utilization": 37, "resets_at": session_reset },
        "seven_day": { "utilization": 12.5, "resets_at": weekly_reset },
        "seven_day_sonnet": null,
        "seven_day_opus": { "utilization": 4, "resets_at": null },
        "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 1234, "utilization": 24.68, "currency": "EUR" },
        "unknown": 1,
    });
    reply(&sb, &body.to_string(), 200, "");
    let cases = [
        (w("session-usage", json!({})), "会话: 37.0%".to_string()),
        (w("weekly-usage", json!({})), "周用量: 12.5%".to_string()),
        // 窗口为 null 表示用量 0
        (w("weekly-sonnet-usage", json!({})), "周 Sonnet: 0.0%".to_string()),
        (w("weekly-opus-usage", json!({})), "周 Opus: 4.0%".to_string()),
        // opus 的 resets_at 为 null：cursor 用周窗口（已过去 54.7%）
        (
            w("weekly-opus-usage", json!({ "display": "progress", "cursor": "true" })),
            format!("周 Opus: [{}] 4.0%", rep(&[("█", 1), ("░", 16), ("│", 1), ("░", 14)])),
        ),
        (w("reset-timer", json!({})), "重置: 2时 30分".to_string()),
        (w("weekly-reset-timer", json!({})), "周重置: 3天 4时 5分".to_string()),
        (w("extra-usage-utilization", json!({})), "超额: 24.7%".to_string()),
        (w("extra-usage-remaining", json!({})), "超额剩余: €37.66".to_string()),
        (w("extra-usage-used", json!({})), "超额已用: €12.34".to_string()),
    ];
    let cases: Vec<(Value, &str)> = cases.iter().map(|(i, e)| (i.clone(), e.as_str())).collect();
    assert_rows(&sb, &json!({}), &cases);
    assert_eq!(curl_calls(&sb), 1);

    // 缓存格式与原版一致：固定键顺序、省略缺失字段、附带 token 指纹；目录 0700、文件 0600
    let expected_cache = format!(
        r#"{{"sessionUsage":37,"sessionResetAt":"{session_reset}","weeklyUsage":12.5,"weeklyResetAt":"{weekly_reset}","weeklySonnetUsage":0,"weeklyOpusUsage":4,"extraUsageEnabled":true,"extraUsageLimit":5000,"extraUsageUsed":1234,"extraUsageUtilization":24.68,"extraUsageCurrency":"EUR","tokenHash":"{TOKEN_HASH}"}}"#
    );
    assert_eq!(sb.read(usage_cache(&sb)), expected_cache);
    assert_eq!(mode(&cache_dir(&sb)), 0o700);
    assert_eq!(mode(&usage_cache(&sb)), 0o600);
    // 满足全部需求后删除请求锁，不留下临时文件
    let entries: Vec<String> = fs::read_dir(cache_dir(&sb)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(entries, ["usage.json"]);

    // 下一次渲染直接用新鲜缓存
    assert_rows(&sb, &json!({}), &cases);
    assert_eq!(curl_calls(&sb), 1);
}

#[test]
fn request_passes_token_through_stdin_config_only() {
    let mut sb = usage_sandbox();
    // 反斜杠与引号需要按 curl 配置文件的规则转义
    let token = r#"tok"en\x"#;
    creds(&sb, token);
    reply(&sb, API_SESSION_5, 200, "");
    // 除 HTTPS_PROXY 外的代理变量都不能传给 curl
    for var in ["https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy"] {
        sb.env(var, "http://127.0.0.1:9");
    }
    assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "会话: 5.0%")]);
    assert_eq!(curl_calls(&sb), 1);
    // -q 在最前（不读 ~/.curlrc），其余全部经 stdin 配置传入
    assert_eq!(curl_call(&sb, 0, "args"), "-q\n-K\n-\n");
    let expected_config = r#"url = "https://api.anthropic.com/api/oauth/usage"
header = "Authorization: Bearer tok\"en\\x"
header = "anthropic-beta: oauth-2025-04-20"
header = "User-Agent:"
header = "Accept:"
connect-timeout = "5"
speed-limit = "1"
speed-time = "5"
silent
http1.1
write-out = "\n%{http_code}\n%header{retry-after}"
"#;
    assert_eq!(curl_call(&sb, 0, "stdin"), expected_config);
    let env = curl_call(&sb, 0, "env");
    assert!(!env.contains("tok\"en"), "token 出现在 curl 的环境中: {env}");
    let proxy_vars: Vec<&str> = env.lines().filter(|l| l.to_ascii_lowercase().contains("_proxy=")).collect();
    assert!(proxy_vars.is_empty(), "{proxy_vars:?}");
}

#[test]
fn https_proxy_is_passed_explicitly_or_rejected() {
    // (HTTPS_PROXY, 配置中的 proxy 行；None 表示没有该行)
    let passed = [
        (" http://user:pw@127.0.0.1:9 ", Some("proxy = \"http://user:pw@127.0.0.1:9\"")),
        ("socks5h://127.0.0.1:1080", Some("proxy = \"socks5h://127.0.0.1:1080\"")),
        // 只含空白视为未设置
        ("  ", None),
    ];
    for (proxy, line) in passed {
        let mut sb = usage_sandbox();
        creds(&sb, TOKEN);
        reply(&sb, API_SESSION_5, 200, "");
        sb.env("HTTPS_PROXY", proxy);
        assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "会话: 5.0%")]);
        let config = curl_call(&sb, 0, "stdin");
        assert_eq!(config.lines().find(|l| l.starts_with("proxy")), line, "{proxy:?}");
        assert!(!curl_call(&sb, 0, "env").contains("HTTPS_PROXY="), "{proxy:?}");
    }

    // 不是合法 URL：不调用 curl，按请求失败处理（请求前写入的 timeout 锁保留）
    for proxy in ["::not a url::", "127.0.0.1:8080"] {
        let mut sb = usage_sandbox();
        creds(&sb, TOKEN);
        sb.env("HTTPS_PROXY", proxy);
        sb.settings(&rows(&[w("session-usage", json!({}))]));
        let before = now_ms() / SECOND;
        let out = sb.run(&json!({}));
        let after = now_ms() / SECOND;
        assert_eq!((out.code(), out.stderr.as_str()), (0, "statusline: 用量 API 请求失败: HTTPS_PROXY 不是合法 URL\n"), "{proxy:?}");
        assert_eq!(shown(&out), ["[API 错误]"]);
        assert_eq!(curl_calls(&sb), 0);
        let (blocked, error) = read_lock(&sb);
        assert!((before + 30..=after + 30).contains(&blocked) && error == "timeout", "{blocked} {error}");
    }
}

#[test]
fn rate_limits_take_precedence_over_api() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(
        &sb,
        r#"{"five_hour":{"utilization":1},"seven_day":{"utilization":2},"extra_usage":{"is_enabled":true,"used_credits":250}}"#,
        200,
        "",
    );
    // rate_limits 只缺 weekly：取数补齐，rate_limits 中已有的字段覆盖 API
    assert_rows(
        &sb,
        &rate_limits(json!({ "five_hour": { "used_percentage": 77 } })),
        &[
            (w("session-usage", json!({})), "会话: 77.0%"),
            (w("weekly-usage", json!({})), "周用量: 2.0%"),
            // rate_limits 不提供超额字段
            (w("extra-usage-used", json!({})), "超额已用: $2.50"),
        ],
    );
    assert_eq!(curl_calls(&sb), 1);

    // rate_limits 满足全部需求（包括 cursor 的备选字段 weeklyResetAt）时不读缓存也不请求
    fs::remove_dir_all(cache_dir(&sb)).unwrap();
    let now_s = now_ms() / SECOND;
    assert_rows(
        &sb,
        &rate_limits(json!({
            "seven_day": { "used_percentage": 50, "resets_at": now_s + 4 * 86400 + 30 },
            "seven_day_sonnet": { "used_percentage": 10 },
        })),
        &[
            (w("weekly-sonnet-usage", json!({ "display": "slider", "cursor": "true" })), "周 Sonnet: ▓░░░│░░░░░ 10.0%"),
            (w("weekly-reset-timer", json!({ "compact": "true" })), "周重置: 4天"),
        ],
    );
    assert_eq!(curl_calls(&sb), 1);
    assert!(!cache_dir(&sb).exists());

    // cursor 需求不看 display：time 模式下开着 cursor 也会为缺少的重置时刻发请求
    assert_rows(
        &sb,
        &rate_limits(json!({ "five_hour": { "used_percentage": 50 } })),
        &[(w("session-usage", json!({ "cursor": "true" })), "会话: 50.0%")],
    );
    assert_eq!(curl_calls(&sb), 2);

    // 没有用量类 widget 时不取数
    fs::remove_dir_all(cache_dir(&sb)).unwrap();
    sb.settings(&rows(&[widget("custom-text", json!({ "customText": "x" }))]));
    assert_eq!(shown(&sb.run(&json!({}))), ["x"]);
    assert_eq!(curl_calls(&sb), 2);
    assert!(!cache_dir(&sb).exists());
}

#[test]
fn cache_numbers_use_js_formatting() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, r#"{"five_hour":{"utilization":37.0},"seven_day":{"utilization":1e21},"seven_day_opus":{"utilization":1e-7}}"#, 200, "");
    assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "会话: 37.0%"), (w("weekly-usage", json!({})), "周用量: 100.0%")]);
    // 与原版 JSON.stringify 一致：37.0 写作 37，指数形式带符号
    assert_eq!(
        sb.read(usage_cache(&sb)),
        format!(r#"{{"sessionUsage":37,"weeklyUsage":1e+21,"weeklyOpusUsage":1e-7,"tokenHash":"{TOKEN_HASH}"}}"#)
    );
}

#[test]
fn unwritable_cache_dir_still_renders() {
    // 缓存目录被同名文件占用：锁与缓存都写不进去，只写日志，本次结果照常显示
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, API_SESSION_5, 200, "");
    sb.write(cache_dir(&sb), "not a directory");
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    for run in 1..=2 {
        let out = sb.run(&json!({}));
        assert_eq!(out.code(), 0);
        assert_eq!(shown(&out), ["会话: 5.0%"]);
        assert!(!out.stderr.is_empty() && out.stderr.lines().all(|l| l.starts_with("statusline: ")), "{:?}", out.stderr);
        // 没有缓存可用，每次都请求
        assert_eq!(curl_calls(&sb), run);
    }
}

// ---------- 凭据 ----------

#[test]
fn credentials_location() {
    // (CLAUDE_CONFIG_DIR，凭据写入的位置及 token；期望使用的 token，None 为无凭据)
    struct Case {
        config_dir: Option<&'static str>,
        creds_at: &'static [(&'static str, &'static str)],
        expected: Option<&'static str>,
    }
    let cases = [
        Case { config_dir: None, creds_at: &[("home/.claude", "home-token")], expected: Some("home-token") },
        Case { config_dir: Some(""), creds_at: &[("home/.claude", "home-token")], expected: Some("home-token") },
        Case {
            config_dir: Some("$ROOT/cfg"),
            creds_at: &[("home/.claude", "home-token"), ("cfg", "cfg-token")],
            expected: Some("cfg-token"),
        },
        // 相对路径相对进程当前目录（work）
        Case { config_dir: Some("rel"), creds_at: &[("work/rel", "rel-token")], expected: Some("rel-token") },
        // 按字面规范化：`..` 消去前一段，不要求该段存在
        Case { config_dir: Some("$ROOT/nowhere/../cfg"), creds_at: &[("cfg", "cfg-token")], expected: Some("cfg-token") },
        // 指向文件时回退到 ~/.claude
        Case { config_dir: Some("$ROOT/file"), creds_at: &[("home/.claude", "home-token")], expected: Some("home-token") },
        // 指向不存在的目录时照用该目录，不回退
        Case { config_dir: Some("$ROOT/missing"), creds_at: &[("home/.claude", "home-token")], expected: None },
        Case { config_dir: None, creds_at: &[], expected: None },
    ];
    for case in cases {
        let mut sb = usage_sandbox();
        reply(&sb, API_SESSION_5, 200, "");
        sb.write("file", "");
        for (dir, token) in case.creds_at {
            write_creds(&sb, &sb.root.join(dir), token);
        }
        if let Some(dir) = case.config_dir {
            let dir = dir.replace("$ROOT", &sb.root.display().to_string());
            sb.env("CLAUDE_CONFIG_DIR", dir);
        }
        let what = format!("CLAUDE_CONFIG_DIR={:?}", case.config_dir);
        sb.settings(&rows(&[w("session-usage", json!({}))]));
        let out = sb.run(&json!({}));
        out.ok();
        match case.expected {
            Some(token) => {
                assert_eq!(shown(&out), ["会话: 5.0%"], "{what}");
                assert_eq!(curl_calls(&sb), 1, "{what}");
                let config = curl_call(&sb, 0, "stdin");
                assert!(config.contains(&format!("header = \"Authorization: Bearer {token}\"\n")), "{what}: {config}");
            }
            None => {
                assert_eq!(shown(&out), ["[无凭证]"], "{what}");
                assert_eq!(curl_calls(&sb), 0, "{what}");
                assert!(!cache_dir(&sb).exists(), "{what}");
            }
        }
    }
}

#[test]
fn unusable_credentials_mean_no_credentials() {
    let contents = [
        "not json",
        "[]",
        "{}",
        r#"{"claudeAiOauth":null}"#,
        r#"{"claudeAiOauth":"token"}"#,
        r#"{"claudeAiOauth":{}}"#,
        r#"{"claudeAiOauth":{"accessToken":null}}"#,
        r#"{"claudeAiOauth":{"accessToken":""}}"#,
        r#"{"claudeAiOauth":{"accessToken":42}}"#,
    ];
    for content in contents {
        let sb = usage_sandbox();
        sb.write(sb.home.join(".claude/.credentials.json"), content);
        sb.settings(&rows(&[w("session-usage", json!({})), w("extra-usage-remaining", json!({}))]));
        let out = sb.run(&json!({}));
        out.ok();
        assert_eq!(shown(&out), ["[无凭证]", "[无凭证]"], "{content}");
        assert_eq!(curl_calls(&sb), 0, "{content}");
    }
}

#[test]
fn expired_credentials_are_still_sent() {
    // 本程序不检查 expiresAt，过期 token 照常请求，由 API 的 401 体现为请求失败
    let sb = usage_sandbox();
    let creds = json!({ "claudeAiOauth": { "accessToken": TOKEN, "expiresAt": now_ms() - DAY } });
    sb.write(sb.home.join(".claude/.credentials.json"), creds.to_string());
    reply(&sb, r#"{"error":"expired"}"#, 401, "");
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stderr.as_str()), (0, "statusline: 用量 API 请求失败: HTTP 401，响应体 19 字节\n"));
    assert_eq!(shown(&out), ["[API 错误]"]);
    assert!(curl_call(&sb, 0, "stdin").contains(&format!("Bearer {TOKEN}\"")));
}

// ---------- 缓存 ----------

#[test]
fn cache_reuse_requires_fresh_matching_complete_data() {
    let other_hash = {
        let sb = Sandbox::new();
        sha16(&sb, "other-token")
    };
    let full = |hash: &str| {
        format!(r#"{{"sessionUsage":41.25,"sessionResetAt":"2100-01-01T00:00:00.000Z","weeklyUsage":9.5,"tokenHash":"{hash}"}}"#)
    };
    // (说明, 缓存内容, 缓存年龄（秒）, widget, 期望显示, 是否请求)
    let cases: Vec<(&str, String, i64, Value, &str, bool)> = vec![
        ("新鲜", full(TOKEN_HASH), 0, w("session-usage", json!({})), "会话: 41.3%", false),
        ("170 秒仍新鲜", full(TOKEN_HASH), 170, w("session-usage", json!({})), "会话: 41.3%", false),
        ("190 秒过期", full(TOKEN_HASH), 190, w("session-usage", json!({})), "会话: 5.0%", true),
        ("其他凭据的缓存", full(&other_hash), 0, w("session-usage", json!({})), "会话: 5.0%", true),
        ("没有指纹", r#"{"sessionUsage":41.25}"#.into(), 0, w("session-usage", json!({})), "会话: 5.0%", true),
        ("带错误", full(TOKEN_HASH).replace("{", r#"{"error":"timeout","#), 0, w("session-usage", json!({})), "会话: 5.0%", true),
        ("字段类型不符", full(TOKEN_HASH).replace("41.25", "\"41\""), 0, w("session-usage", json!({})), "会话: 5.0%", true),
        ("不是 JSON", "{".into(), 0, w("session-usage", json!({})), "会话: 5.0%", true),
        ("缺少需要的字段", full(TOKEN_HASH), 0, w("weekly-sonnet-usage", json!({})), "周 Sonnet: 7.0%", true),
        ("多余字段忽略", full(TOKEN_HASH).replace("{", r#"{"future":[1],"#), 0, w("weekly-usage", json!({})), "周用量: 9.5%", false),
        // 用量存在时视为满足对应的重置时刻需求（API 在窗口无用量时 resets_at 可能为 null）
        (
            "用量代替重置时刻",
            format!(r#"{{"weeklyUsage":9.5,"tokenHash":"{TOKEN_HASH}"}}"#),
            0,
            w("weekly-usage", json!({ "display": "progress-short", "cursor": "true" })),
            "周用量: [██░░░░░░░░░░░░░░] 9.5%",
            false,
        ),
    ];
    for (what, cache, age, item, expected, requested) in cases {
        let sb = usage_sandbox();
        creds(&sb, TOKEN);
        reply(&sb, API_SESSION_5, 200, "");
        write_aged(&sb, &usage_cache(&sb), &cache, age);
        assert_rows(&sb, &json!({}), &[(item, expected)]);
        assert_eq!(curl_calls(&sb), usize::from(requested), "{what}");
        if requested {
            // 请求成功后缓存改写为当前凭据的结果
            assert!(sb.read(usage_cache(&sb)).ends_with(&format!(r#""tokenHash":"{TOKEN_HASH}"}}"#)), "{what}");
        } else {
            assert_eq!(sb.read(usage_cache(&sb)), cache, "{what}");
            assert!(!usage_lock(&sb).exists(), "{what}");
        }
    }
}

#[test]
fn cache_is_ignored_without_credentials() {
    // 有意差异：原版无凭据时会显示身份未知的缓存，本程序不读取
    for age in [0, 1000] {
        let sb = usage_sandbox();
        let cache = format!(r#"{{"sessionUsage":41.25,"tokenHash":"{TOKEN_HASH}"}}"#);
        write_aged(&sb, &usage_cache(&sb), &cache, age);
        assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "[无凭证]")]);
        assert_eq!(curl_calls(&sb), 0);
    }
}

#[test]
fn cached_reset_time_formats() {
    // 缓存中的重置时刻按 Date.parse 的规则解析；手写缓存可能出现 API 不会产生的形式
    let at = now_ms() + 76 * HOUR + 5 * MINUTE + 30 * SECOND;
    let shanghai = iso(at + 8 * HOUR);
    let expected = "周重置: 3天 4时 5分";
    let cases: Vec<(String, &str)> = vec![
        (iso(at), expected),
        (iso(at).replace('Z', "999+00:00"), expected),
        (iso(at).replace('T', " "), expected),
        (shanghai.replace('Z', "+08:00"), expected),
        (shanghai.replace('Z', "+0800"), expected),
        // 没有偏移时按进程时区（TZ=Asia/Shanghai）
        (shanghai.trim_end_matches('Z').to_string(), expected),
        (http_date(at), expected),
        // 字段存在但无法解析：满足需求、不请求，窗口无法计算
        ("garbage".into(), "周重置: [加载中]"),
        (String::new(), "周重置: [加载中]"),
    ];
    for (reset, expected) in cases {
        let mut sb = usage_sandbox();
        sb.env("TZ", "Asia/Shanghai");
        creds(&sb, TOKEN);
        let cache = json!({ "weeklyUsage": 1, "weeklyResetAt": reset, "tokenHash": TOKEN_HASH });
        write_aged(&sb, &usage_cache(&sb), &cache.to_string(), 0);
        assert_rows(&sb, &json!({}), &[(w("weekly-reset-timer", json!({})), expected)]);
        assert_eq!(curl_calls(&sb), 0, "{reset:?}");
    }
}

#[test]
fn stale_cache_covers_failed_request() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    let cache = format!(r#"{{"sessionUsage":41.25,"tokenHash":"{TOKEN_HASH}"}}"#);
    write_aged(&sb, &usage_cache(&sb), &cache, 1000);
    reply(&sb, "oops", 500, "");
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stderr.as_str()), (0, "statusline: 用量 API 请求失败: HTTP 500，响应体 4 字节\n"));
    assert_eq!(shown(&out), ["会话: 41.3%"]);
    assert_eq!(curl_calls(&sb), 1);
    // 过期缓存不满足需求时显示错误
    sb.settings(&rows(&[w("weekly-usage", json!({}))]));
    fs::remove_file(usage_lock(&sb)).unwrap();
    let out = sb.run(&json!({}));
    assert_eq!(shown(&out), ["[API 错误]"]);
    assert_eq!(curl_calls(&sb), 2);
}

// ---------- 锁与请求失败 ----------

#[test]
fn request_failures_show_errors_and_back_off() {
    struct Case {
        what: &'static str,
        setup: fn(&Sandbox),
        shown: &'static str,
        lock_error: &'static str,
        backoff: i64,
        stderr: &'static str,
        /// 锁有效期内的下一次渲染
        next: &'static str,
    }
    let api_error =
        |what, setup, stderr| Case { what, setup, shown: "[API 错误]", lock_error: "timeout", backoff: 30, stderr, next: "[超时]" };
    let rate_limited = |what, setup, backoff| Case {
        what,
        setup,
        shown: "[频率限制]",
        lock_error: "rate-limited",
        backoff,
        stderr: "",
        next: "[频率限制]",
    };
    let parse_error =
        |what, setup| Case {
            what, setup, shown: "[解析错误]", lock_error: "parse-error", backoff: 30, stderr: "", next: "[解析错误]"
        };
    let cases = [
        api_error("HTTP 500", |sb| reply(sb, "oops", 500, ""), "statusline: 用量 API 请求失败: HTTP 500，响应体 4 字节\n"),
        api_error("HTTP 403", |sb| reply(sb, "{}", 403, "60"), "statusline: 用量 API 请求失败: HTTP 403，响应体 2 字节\n"),
        api_error("200 空响应体", |sb| reply(sb, "", 200, ""), "statusline: 用量 API 请求失败: HTTP 200，响应体 0 字节\n"),
        api_error("curl 超时", |sb| curl_fails(sb, 28), "statusline: 用量 API 请求失败: curl exit status: 28\n"),
        api_error("curl 连接失败", |sb| curl_fails(sb, 7), "statusline: 用量 API 请求失败: curl exit status: 7\n"),
        rate_limited("429 Retry-After 秒数", |sb| reply(sb, "{}", 429, " 120 "), 120),
        rate_limited("429 没有 Retry-After", |sb| reply(sb, "", 429, ""), 300),
        rate_limited("429 Retry-After 为 0", |sb| reply(sb, "", 429, "0"), 300),
        rate_limited("429 Retry-After 无法解析", |sb| reply(sb, "", 429, "soon"), 300),
        rate_limited("429 Retry-After 为过去的日期", |sb| reply(sb, "", 429, &http_date(now_ms() - HOUR)), 300),
        parse_error("不是 JSON", |sb| reply(sb, "not json", 200, "")),
        parse_error("顶层是数组", |sb| reply(sb, "[]", 200, "")),
        parse_error("utilization 是字符串", |sb| reply(sb, r#"{"five_hour":{"utilization":"37"}}"#, 200, "")),
        parse_error("extra_usage 类型不符", |sb| reply(sb, r#"{"five_hour":{"utilization":1},"extra_usage":[]}"#, 200, "")),
        // 5 小时与 7 天窗口都没有用量
        parse_error("缺少会话和周用量", |sb| reply(sb, r#"{"seven_day_opus":{"utilization":1},"seven_day":{}}"#, 200, "")),
    ];
    for case in cases {
        let sb = usage_sandbox();
        creds(&sb, TOKEN);
        (case.setup)(&sb);
        // 计时器在有用量 widget 时同样显示错误
        sb.settings(&rows(&[w("session-usage", json!({})), w("reset-timer", json!({}))]));
        let before = now_ms() / SECOND;
        let out = sb.run(&json!({}));
        let after = now_ms() / SECOND;
        let what = case.what;
        assert_eq!((out.code(), out.stderr.as_str()), (0, case.stderr), "{what}");
        assert_eq!(shown(&out), [case.shown, case.shown], "{what}");
        assert_eq!(curl_calls(&sb), 1, "{what}");
        assert!(!usage_cache(&sb).exists(), "{what}");
        let (blocked, error) = read_lock(&sb);
        assert_eq!(mode(&usage_lock(&sb)), 0o600, "{what}");
        assert_eq!(error, case.lock_error, "{what}");
        assert!(
            (before + case.backoff..=after + case.backoff).contains(&blocked),
            "{what}: blockedUntil {blocked}, 运行于 {before}..={after}"
        );

        let out = sb.run(&json!({}));
        assert_eq!((out.code(), out.stderr.as_str()), (0, ""), "{what}");
        assert_eq!(shown(&out), [case.next, case.next], "{what}");
        assert_eq!(curl_calls(&sb), 1, "{what}: 锁有效期内不应再请求");
    }
}

#[test]
fn retry_after_http_date_sets_backoff() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    let until = now_ms() / SECOND + 600;
    reply(&sb, "", 429, &http_date(until * SECOND));
    assert_rows(&sb, &json!({}), &[(w("weekly-usage", json!({})), "[频率限制]")]);
    // 退避到该日期（向上取整到秒）
    assert_eq!(read_lock(&sb), (until, "rate-limited".to_string()));
}

#[test]
fn huge_retry_after_blocks_indefinitely() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, "", 429, "99999999999999999999999");
    assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "[频率限制]")]);
    // 超出 i64 的秒数饱和到最大值
    assert_eq!(read_lock(&sb), (i64::MAX, "rate-limited".to_string()));
    assert_rows(&sb, &json!({}), &[(w("session-usage", json!({})), "[频率限制]")]);
    assert_eq!(curl_calls(&sb), 1);
}

#[test]
fn missing_curl_is_a_request_failure() {
    let mut sb = Sandbox::new();
    creds(&sb, TOKEN);
    // PATH 只有空的伪造命令目录，找不到 curl
    let bin = sb.bin.display().to_string();
    sb.env("PATH", bin);
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    let out = sb.run(&json!({}));
    assert_eq!(out.code(), 0);
    assert!(out.stderr.starts_with("statusline: 用量 API 请求失败: 无法运行 curl: "), "{:?}", out.stderr);
    assert_eq!(shown(&out), ["[API 错误]"]);
}

#[test]
fn timer_only_errors_are_suppressed() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, "oops", 500, "");
    sb.settings(&rows(&[w("reset-timer", json!({})), w("weekly-reset-timer", json!({ "absolute": "true" }))]));
    let out = sb.run(&json!({}));
    assert_eq!(out.stderr, "statusline: 用量 API 请求失败: HTTP 500，响应体 4 字节\n");
    assert_eq!(shown(&out), ["重置: [加载中]", "周重置: [加载中]"]);
    assert_eq!(curl_calls(&sb), 1);
    // 锁有效期内同样抑制
    let out = sb.run(&json!({}));
    out.ok();
    assert_eq!(shown(&out), ["重置: [加载中]", "周重置: [加载中]"]);
    assert_eq!(curl_calls(&sb), 1);
}

#[test]
fn existing_lock_blocks_or_yields_to_request() {
    let now_s = now_ms() / SECOND;
    let stale_cache = format!(r#"{{"sessionUsage":41.25,"tokenHash":"{TOKEN_HASH}"}}"#);
    /// (说明, 锁内容, 锁年龄（秒）, 过期缓存, widget, 期望显示, 是否请求)
    type LockCase = (&'static str, String, i64, Option<String>, &'static str, &'static str, bool);
    let cases: Vec<LockCase> = vec![
        (
            "rate-limited",
            format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, now_s + 600),
            0,
            None,
            "session-usage",
            "[频率限制]",
            false,
        ),
        ("timeout", format!(r#"{{"blockedUntil":{},"error":"timeout"}}"#, now_s + 600), 0, None, "session-usage", "[超时]", false),
        ("缺省 error 为 timeout", format!(r#"{{"blockedUntil":{}}}"#, now_s + 600), 0, None, "session-usage", "[超时]", false),
        (
            "parse-error",
            format!(r#"{{"blockedUntil":{},"error":"parse-error"}}"#, now_s + 600),
            0,
            None,
            "session-usage",
            "[解析错误]",
            false,
        ),
        // 锁有效期内用过期缓存
        (
            "锁 + 过期缓存",
            format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, now_s + 600),
            0,
            Some(stale_cache.clone()),
            "session-usage",
            "会话: 41.3%",
            false,
        ),
        (
            "锁 + 其他凭据的缓存",
            format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, now_s + 600),
            0,
            Some(stale_cache.replace(TOKEN_HASH, "0000000000000000")),
            "session-usage",
            "[频率限制]",
            false,
        ),
        (
            "锁 + 缺字段的缓存",
            format!(r#"{{"blockedUntil":{},"error":"rate-limited"}}"#, now_s + 600),
            0,
            Some(stale_cache.clone()),
            "weekly-opus-usage",
            "[频率限制]",
            false,
        ),
        ("已过期的锁", format!(r#"{{"blockedUntil":{}}}"#, now_s - 5), 0, None, "session-usage", "会话: 5.0%", true),
        // 无法解析的锁按 mtime + 30 秒判断
        ("旧格式锁", "locked".into(), 0, None, "session-usage", "[超时]", false),
        ("旧格式锁已过 60 秒", "locked".into(), 60, None, "session-usage", "会话: 5.0%", true),
        (
            "未知 error 按 mtime",
            format!(r#"{{"blockedUntil":{},"error":"api-error"}}"#, now_s + 600),
            60,
            None,
            "session-usage",
            "会话: 5.0%",
            true,
        ),
    ];
    for (what, lock, lock_age, cache, widget_type, expected, requested) in cases {
        let sb = usage_sandbox();
        creds(&sb, TOKEN);
        reply(&sb, API_SESSION_5, 200, "");
        write_aged(&sb, &usage_lock(&sb), &lock, lock_age);
        if let Some(cache) = &cache {
            write_aged(&sb, &usage_cache(&sb), cache, 1000);
        }
        sb.settings(&rows(&[w(widget_type, json!({}))]));
        let out = sb.run(&json!({}));
        assert_eq!((out.code(), out.stderr.as_str()), (0, ""), "{what}");
        assert_eq!(shown(&out), [expected], "{what}");
        assert_eq!(curl_calls(&sb), usize::from(requested), "{what}");
        if requested {
            assert!(!usage_lock(&sb).exists(), "{what}: 成功后应删除锁");
        } else {
            assert_eq!(sb.read(usage_lock(&sb)), lock, "{what}: 锁不应被改写");
        }
    }
}

#[test]
fn success_without_required_fields_keeps_lock() {
    // 请求成功但不满足需求：照常写缓存、显示已有数据，保留请求锁，30 秒内不再请求
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, r#"{"five_hour":{"utilization":5},"seven_day_opus":{"utilization":null}}"#, 200, "");
    sb.settings(&rows(&[w("session-usage", json!({})), w("weekly-opus-usage", json!({})), w("extra-usage-used", json!({}))]));
    let out = sb.run(&json!({}));
    out.ok();
    assert_eq!(shown(&out), ["会话: 5.0%", "", ""]);
    assert_eq!(sb.read(usage_cache(&sb)), format!(r#"{{"sessionUsage":5,"tokenHash":"{TOKEN_HASH}"}}"#));
    assert_eq!(read_lock(&sb).1, "timeout");
    let out = sb.run(&json!({}));
    assert_eq!(shown(&out), ["[超时]", "[超时]", "[超时]"]);
    assert_eq!(curl_calls(&sb), 1);
}

#[test]
fn concurrent_renders_request_once() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, API_SESSION_5, 200, "");
    // curl 保持 0.5 秒，让其他进程在请求进行中检查锁
    fs::write(curl_dir(&sb).join("delay"), "0.5").unwrap();
    sb.settings(&rows(&[w("session-usage", json!({}))]));
    let outputs: Vec<Vec<String>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..6)
            .map(|_| {
                s.spawn(|| {
                    let out = sb.run(&json!({}));
                    out.ok();
                    shown(&out)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(curl_calls(&sb), 1);
    // 发出请求的进程显示数据；其余进程遇到请求锁显示超时（或在请求完成后读到新缓存）
    assert!(outputs.iter().all(|o| o == &["会话: 5.0%"] || o == &["[超时]"]), "{outputs:?}");
    assert!(outputs.iter().any(|o| o == &["会话: 5.0%"]), "{outputs:?}");
    wait_until("缓存写入", Duration::from_secs(2), || usage_cache(&sb).exists());
}

// ---------- 超额 ----------

#[test]
fn extra_usage_amounts_and_currencies() {
    // (extra_usage, 期望 [已用, 剩余, 占比])
    let cases: Vec<(Value, [&str; 3])> = vec![
        // 金额单位是分；先各自除 100 再相减；两位小数按最短十进制表示四舍五入（1.005 → 1.01）
        (
            json!({ "is_enabled": true, "monthly_limit": 1_000_000, "used_credits": 100.5, "utilization": 0.25, "currency": "EUR" }),
            ["超额已用: €1.01", "超额剩余: €9,999.00", "超额: 0.3%"],
        ),
        // 没有货币时为 USD；已用超过上限时剩余为 0
        (
            json!({ "is_enabled": true, "monthly_limit": 100, "used_credits": 250, "utilization": 250 }),
            ["超额已用: $2.50", "超额剩余: $0.00", "超额: 100.0%"],
        ),
        (
            json!({ "is_enabled": true, "monthly_limit": 123_456_789, "used_credits": 123_456_789, "currency": "jpy" }),
            ["超额已用: ¥1,234,567.89", "超额剩余: ¥0.00", ""],
        ),
        (
            json!({ "is_enabled": true, "monthly_limit": 3765.5, "used_credits": 3765.5, "currency": "GBP" }),
            ["超额已用: £37.66", "超额剩余: £0.00", ""],
        ),
        // 不认识但格式合法的代码：代码 + NBSP（可见文本中为空格）
        (
            json!({ "is_enabled": true, "monthly_limit": 1, "used_credits": 1, "currency": "XYZ" }),
            ["超额已用: XYZ 0.01", "超额剩余: XYZ 0.00", ""],
        ),
        (
            json!({ "is_enabled": true, "monthly_limit": 150_000, "used_credits": 0, "currency": "XOF" }),
            ["超额已用: F\u{202f}CFA 0.00", "超额剩余: F\u{202f}CFA 1,500.00", ""],
        ),
        (
            json!({ "is_enabled": true, "monthly_limit": 1, "used_credits": 1, "currency": "cad" }),
            ["超额已用: CA$0.01", "超额剩余: CA$0.00", ""],
        ),
        // 不是 3 个字母的代码回退 USD
        (
            json!({ "is_enabled": true, "monthly_limit": 100_001, "used_credits": 1, "currency": "dollars" }),
            ["超额已用: $0.01", "超额剩余: $1,000.00", ""],
        ),
        (
            json!({ "is_enabled": true, "monthly_limit": 100, "used_credits": 1, "currency": "US" }),
            ["超额已用: $0.01", "超额剩余: $0.99", ""],
        ),
        (json!({ "is_enabled": true, "used_credits": -150, "currency": "usd" }), ["超额已用: -$1.50", "", ""]),
        // 未启用：显示 n/a
        (json!({ "is_enabled": false, "monthly_limit": 100, "used_credits": 1 }), ["超额已用: n/a", "超额剩余: n/a", "超额: n/a"]),
        // 是否启用未知：不显示（没有错误）
        (json!({ "monthly_limit": 100, "used_credits": 1, "utilization": 1 }), ["", "", ""]),
        (Value::Null, ["", "", ""]),
    ];
    for (extra, expected) in cases {
        let sb = usage_sandbox();
        creds(&sb, TOKEN);
        reply(&sb, &json!({ "five_hour": { "utilization": 1 }, "extra_usage": extra }).to_string(), 200, "");
        assert_rows(
            &sb,
            &json!({}),
            &[
                (w("extra-usage-used", json!({})), expected[0]),
                (w("extra-usage-remaining", json!({})), expected[1]),
                (w("extra-usage-utilization", json!({})), expected[2]),
            ],
        );
    }
}

#[test]
fn extra_usage_display_options() {
    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(
        &sb,
        r#"{"five_hour":{"utilization":1},"extra_usage":{"is_enabled":true,"monthly_limit":1000,"used_credits":250,"utilization":71.9}}"#,
        200,
        "",
    );
    assert_rows(
        &sb,
        &json!({}),
        &[
            (w("extra-usage-utilization", json!({ "display": "progress" })), &format!("超额: [{}] 71.9%", rep(&[("█", 23), ("░", 9)]))),
            // 超额占比永远没有 cursor
            (raw("extra-usage-utilization", json!({ "display": "slider", "invert": "true", "cursor": "true" })), "▓▓▓░░░░░░░ 28.1%"),
            (w("extra-usage-utilization", json!({ "display": "slider-only" })), "超额: ▓▓▓▓▓▓▓░░░"),
            (w("extra-usage-utilization", json!({ "invert": "true" })), "超额: 28.1%"),
            // 金额类不读 display、invert
            (w("extra-usage-used", json!({ "display": "progress", "invert": "true" })), "超额已用: $2.50"),
            (raw("extra-usage-remaining", json!({})), "$7.50"),
        ],
    );

    let sb = usage_sandbox();
    creds(&sb, TOKEN);
    reply(&sb, r#"{"five_hour":{"utilization":1},"extra_usage":{"is_enabled":false}}"#, 200, "");
    let hide = json!({ "hideIfDisabled": "true" });
    assert_rows(
        &sb,
        &json!({}),
        &[
            (w("extra-usage-used", hide.clone()), ""),
            (w("extra-usage-remaining", hide.clone()), ""),
            (w("extra-usage-utilization", hide), ""),
            (raw("extra-usage-remaining", json!({})), "n/a"),
        ],
    );
}
