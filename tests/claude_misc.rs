// 杂项与基础 widget：自定义文本与命令、工作目录、链接、会话信息、Claude 设置文件、技能记录、vim 与内存
mod common;

use common::*;
use std::fs;
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// 很宽的终端，避免长输出（最长 1 MiB）被整行截断
fn wide() -> Sandbox {
    let mut sb = Sandbox::new();
    sb.env("CCSTATUSLINE_WIDTH", "100000000");
    sb
}

/// 每个 item 单独一行，行首加 `<序号>|`，返回各 item 的可见文本（不显示为空串）。`extra` 合并到配置顶层
fn table_with(sb: &Sandbox, extra: Value, stdin: &[u8], items: &[Value]) -> Vec<String> {
    let lines: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, it)| json!([widget("custom-text", json!({ "id": format!("p{i}"), "customText": format!("{i}|") })), it]))
        .collect();
    let mut settings = json!({ "version": 3, "colorLevel": 0, "lines": lines });
    for (k, v) in extra.as_object().expect("extra 必须是对象") {
        settings[k] = v.clone();
    }
    sb.settings(&settings);
    let out = sb.run_raw(&[], stdin).ok();
    assert_eq!(out.len(), items.len(), "{out:?}");
    out.iter()
        .enumerate()
        .map(|(i, l)| l.strip_prefix(&format!("{i}|")).unwrap_or_else(|| panic!("第 {i} 行: {l:?}")).to_string())
        .collect()
}

fn table(sb: &Sandbox, stdin: &Value, items: &[Value]) -> Vec<String> {
    table_with(sb, json!({}), stdin.to_string().as_bytes(), items)
}

/// 逐项比较 table 的结果
fn check(sb: &Sandbox, stdin: &Value, cases: &[(Value, &str)]) {
    let items: Vec<Value> = cases.iter().map(|(item, _)| item.clone()).collect();
    for ((item, want), got) in cases.iter().zip(table(sb, stdin, &items)) {
        assert_eq!(got, *want, "{item}");
    }
}

/// 只有一个 item 的配置，返回原始输出
fn single(sb: &Sandbox, item: Value, stdin: &[u8]) -> Output {
    sb.settings(&line(json!([item])));
    sb.run_raw(&[], stdin)
}

fn cmd(command: &str, extra: Value) -> Value {
    let mut item = widget("custom-command", extra);
    item["commandPath"] = json!(command);
    item
}

/// 进程已结束（不存在或已成为僵尸）
fn process_gone(pid: &str) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
    }
}

/// 原子写入 pid 文件的 sh 片段
fn write_pid(pid_expr: &str, path: &Path) -> String {
    format!("echo {pid_expr} > '{0}.tmp' && mv '{0}.tmp' '{0}'", path.display())
}

// ---------- custom-text、custom-symbol ----------

#[test]
fn custom_text_and_symbol() {
    let sb = wide();
    let cases: Vec<(Value, &str)> = vec![
        (widget("custom-text", json!({ "customText": "a b" })), "a b"),
        // 不 trim
        (widget("custom-text", json!({ "customText": " x " })), " x "),
        (widget("custom-text", json!({ "customText": "" })), ""),
        (widget("custom-text", json!({})), ""),
        (widget("custom-text", json!({ "customText": "t", "rawValue": true })), "t"),
        (widget("custom-symbol", json!({ "customSymbol": "★" })), "★"),
        // 渲染时不截断为一个字素
        (widget("custom-symbol", json!({ "customSymbol": "★☆✦" })), "★☆✦"),
        (widget("custom-symbol", json!({})), ""),
        (widget("custom-symbol", json!({ "customSymbol": "◆", "rawValue": true })), "◆"),
    ];
    check(&sb, &json!({}), &cases);

    // 内容中的 ANSI 序列原样输出
    let out = single(&sb, widget("custom-text", json!({ "customText": "\u{1b}[31mR\u{1b}[0m" })), b"{}");
    assert_eq!(out.lines(), ["\x1b[31mR\x1b[0m"]);
    // 唯一的 widget 不显示时整行不输出
    let out = single(&sb, widget("custom-text", json!({ "customText": "" })), b"{}");
    assert_eq!((out.code(), out.stdout.as_str()), (0, ""));
}

// ---------- claude-session-id ----------

#[test]
fn claude_session_id() {
    let sb = wide();
    let items = [widget("claude-session-id", json!({})), widget("claude-session-id", json!({ "rawValue": true }))];
    let items_cases = |stdin: Value, want: [&str; 2]| {
        let cases: Vec<(Value, &str)> = items.iter().cloned().zip(want).collect();
        check(&sb, &stdin, &cases);
    };
    items_cases(json!({ "session_id": "abc-123" }), ["会话 ID: abc-123", "abc-123"]);
    items_cases(json!({ "session_id": "" }), ["", ""]);
    items_cases(json!({}), ["", ""]);
}

#[test]
fn minimalist_mode_forces_raw_value() {
    let sb = wide();
    let items = [
        widget("claude-session-id", json!({})),
        widget("current-working-dir", json!({})),
        widget("link", json!({})),
        widget("skills", json!({})),
        // vim-mode 与 custom-* 不读 rawValue
        widget("vim-mode", json!({})),
        widget("custom-text", json!({ "customText": "T" })),
        cmd("echo x", json!({})),
    ];
    let stdin = json!({ "session_id": "s", "cwd": "/a/b", "vim": { "mode": "NORMAL" } });
    let got = table_with(&sb, json!({ "minimalistMode": true }), stdin.to_string().as_bytes(), &items);
    assert_eq!(got, ["s", "/a/b", "无 URL", "none", "v-N", "T", "x"]);
}

#[test]
fn default_colors() {
    let sb = wide();
    sb.write("home/.claude.json", r#"{"oauthAccount":{"emailAddress":"a@b.c"}}"#);
    sb.write("work/.claude/settings.json", r#"{"sandbox":{"enabled":true},"voice":{"enabled":true}}"#);
    sb.write("home/.claude/sessions/1.json", r#"{"sessionId":"s","bridgeSessionId":"b"}"#);
    let transcript = sb.write("t.jsonl", "{\"type\":\"custom-title\",\"customTitle\":\"T\"}\n");
    let cases = [
        (widget("session-name", json!({ "rawValue": true })), 36, "T"),
        (widget("claude-session-id", json!({ "rawValue": true })), 36, "s"),
        (widget("claude-account-email", json!({ "rawValue": true })), 34, "a@b.c"),
        (widget("skills", json!({ "rawValue": true })), 35, "none"),
        (widget("vim-mode", json!({})), 32, "v-N"),
        (widget("sandbox-status", json!({ "rawValue": true, "metadata": { "format": "text" } })), 32, "ON"),
        (widget("remote-control-status", json!({ "rawValue": true, "metadata": { "format": "text" } })), 34, "on"),
        (widget("voice-status", json!({ "rawValue": true, "metadata": { "format": "text" } })), 35, "on"),
        (widget("current-working-dir", json!({ "rawValue": true })), 34, "/w"),
        (widget("link", json!({ "rawValue": true })), 36, "无 URL"),
        (widget("custom-text", json!({ "customText": "x" })), 37, "x"),
        (widget("custom-symbol", json!({ "customSymbol": "y" })), 37, "y"),
        (cmd("echo z", json!({})), 37, "z"),
        // item.color 覆盖默认色
        (widget("claude-session-id", json!({ "rawValue": true, "color": "red" })), 31, "s"),
    ];
    let lines: Vec<Value> = cases.iter().map(|(item, _, _)| json!([item])).collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 1, "lines": lines }));
    let stdin = json!({ "session_id": "s", "cwd": "/w", "workspace": { "project_dir": sb.work }, "vim": { "mode": "NORMAL" }, "transcript_path": transcript });
    let out = sb.run(&stdin);
    let want: Vec<String> = cases.iter().map(|(_, code, text)| format!("\x1b[{code}m{text}\x1b[39m")).collect();
    assert_eq!(out.lines(), want);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
}

// ---------- current-working-dir ----------

#[test]
fn current_working_dir_options() {
    let sb = wide();
    let cwd = |extra: Value| widget("current-working-dir", extra);
    let seg = |s: &str| cwd(json!({ "rawValue": true, "metadata": { "segments": s } }));
    let cases: Vec<(Value, &str)> = vec![
        (cwd(json!({})), "cwd: /a/b/c/d"),
        (cwd(json!({ "rawValue": true })), "/a/b/c/d"),
        (cwd(json!({ "character": "📁" })), "📁 cwd: /a/b/c/d"),
        (cwd(json!({ "character": "📁", "rawValue": true })), "📁 /a/b/c/d"),
        (cwd(json!({ "character": "" })), "cwd: /a/b/c/d"),
        (cwd(json!({ "metadata": { "segments": "2" } })), "cwd: .../c/d"),
        (seg("1"), ".../d"),
        (seg("3"), ".../b/c/d"),
        // parseInt 语义：前导空白、正号、数字前缀、小数取整
        (seg("2x"), ".../c/d"),
        (seg(" 2"), ".../c/d"),
        (seg("+1"), ".../d"),
        (seg("2.9"), ".../c/d"),
        // 段数不超过、无效或非正数时不变
        (seg("4"), "/a/b/c/d"),
        (seg("9"), "/a/b/c/d"),
        (seg("0"), "/a/b/c/d"),
        (seg("-1"), "/a/b/c/d"),
        (seg("abc"), "/a/b/c/d"),
        (seg(""), "/a/b/c/d"),
        // 开关只认字符串 "true"
        (cwd(json!({ "rawValue": true, "metadata": { "fishStyle": "TRUE", "segments": "1" } })), ".../d"),
        (cwd(json!({ "rawValue": true, "metadata": { "abbreviateHome": "true" } })), "/a/b/c/d"),
    ];
    check(&sb, &json!({ "cwd": "/a/b/c/d" }), &cases);

    // 重复与结尾的 `/`：截取时忽略空段，不截取时保留原样
    check(&sb, &json!({ "cwd": "/a//b/c/" }), &[(seg("2"), ".../b/c"), (seg("3"), "/a//b/c/")]);
    // 字面的 `~` 开头：保留 `~/` 前缀，`~` 本身也算一段
    check(&sb, &json!({ "cwd": "~/a/b/c" }), &[(seg("2"), "~/.../b/c"), (seg("3"), "~/.../a/b/c"), (seg("4"), "~/a/b/c")]);
    // 只有反斜杠时用 `\` 连接
    check(&sb, &json!({ "cwd": "C:\\x\\y\\z" }), &[(seg("1"), "...\\z")]);
}

#[test]
fn current_working_dir_home_and_fish_style() {
    let sb = wide();
    let home = sb.home.display().to_string();
    let raw = |meta: Value| widget("current-working-dir", json!({ "rawValue": true, "metadata": meta }));
    let abbr = || raw(json!({ "abbreviateHome": "true" }));
    let fish = || raw(json!({ "fishStyle": "true" }));
    let deep = format!("{home}/projects/.config/my-app/src");
    let cases: Vec<(String, Vec<(Value, String)>)> = vec![
        (home.clone(), vec![(abbr(), "~".into()), (fish(), "~".into())]),
        (
            deep.clone(),
            vec![
                (abbr(), "~/projects/.config/my-app/src".into()),
                (raw(json!({ "abbreviateHome": "true", "segments": "2" })), "~/.../my-app/src".into()),
                // `~` 也算一段，截取结果可能比原路径更长
                (raw(json!({ "abbreviateHome": "true", "segments": "4" })), "~/.../projects/.config/my-app/src".into()),
                (raw(json!({ "abbreviateHome": "true", "segments": "5" })), "~/projects/.config/my-app/src".into()),
                (raw(json!({ "segments": "2" })), ".../my-app/src".into()),
                (fish(), "~/p/.c/m/src".into()),
                // fishStyle 优先，忽略 abbreviateHome 与 segments
                (raw(json!({ "fishStyle": "true", "abbreviateHome": "true", "segments": "1" })), "~/p/.c/m/src".into()),
                (widget("current-working-dir", json!({})), format!("cwd: {deep}")),
            ],
        ),
        // 与 HOME 共享前缀的兄弟目录：abbreviateHome 检查边界，fishStyle 不检查
        (format!("{home}x/aa/bb"), vec![(abbr(), format!("{home}x/aa/bb")), (fish(), "~x/a/bb".into())]),
        ("/usr/local/share/doc".into(), vec![(fish(), "/usr/l/s/doc".into())]),
        ("/".into(), vec![(fish(), "/".into())]),
        ("rel/aa/bb".into(), vec![(fish(), "rel/a/bb".into())]),
        // 首字符按 UTF-16 code unit 取：emoji 只剩孤立的高代理项，输出为 U+FFFD；中文正常
        ("/a/😀x/.😀y/中文/z".into(), vec![(fish(), "/a/\u{FFFD}/.\u{FFFD}/中/z".into())]),
        ("C:\\Users\\dev\\Documents\\proj".into(), vec![(fish(), "C:\\U\\d\\D\\proj".into())]),
    ];
    for (cwd, items) in cases {
        let items: Vec<(Value, &str)> = items.iter().map(|(i, w)| (i.clone(), w.as_str())).collect();
        check(&sb, &json!({ "cwd": cwd }), &items);
    }
}

#[test]
fn current_working_dir_missing() {
    let sb = wide();
    let item = widget("current-working-dir", json!({ "character": "📁" }));
    // 只用 stdin 的 cwd，不看 workspace
    for stdin in [json!({ "cwd": "" }), json!({}), json!({ "workspace": { "current_dir": "/w", "project_dir": "/p" } })] {
        check(&sb, &stdin, &[(item.clone(), "")]);
    }
}

// ---------- link ----------

#[test]
fn link_osc8_output() {
    let sb = wide();
    let link = |url: &str, text: Option<&str>, raw: bool| {
        let mut meta = json!({ "url": url });
        if let Some(t) = text {
            meta["text"] = json!(t);
        }
        widget("link", json!({ "rawValue": raw, "metadata": meta }))
    };
    let osc = |href: &str, text: &str| format!("\x1b]8;;{href}\x1b\\{text}\x1b]8;;\x1b\\");
    let cases = [
        (link("https://Example.COM", Some("Docs"), false), osc("https://example.com/", "🔗 Docs")),
        // url 与 text 先 trim；没有 text 时用 trim 后的原始 url 作标签
        (link("  https://example.com/a b  ", None, true), osc("https://example.com/a%20b", "https://example.com/a b")),
        (link("https://example.com", Some("  T  "), true), osc("https://example.com/", "T")),
        (link("https://example.com", Some("   "), true), osc("https://example.com/", "https://example.com")),
        (link("HTTP://example.com:80/x/../y", Some("T"), true), osc("http://example.com/y", "T")),
        (link("https://example.com:443", Some("T"), true), osc("https://example.com/", "T")),
        (link("http://example.com:8080", Some("T"), true), osc("http://example.com:8080/", "T")),
        (link("https://例子.测试/", Some("T"), true), osc("https://xn--fsqu00a.xn--0zwm56d/", "T")),
        (link("https://ＥＸＡＭＰＬＥ．com/", Some("T"), true), osc("https://example.com/", "T")),
        (link("https://example.com/?q=a b'#f g`", Some("T"), true), osc("https://example.com/?q=a%20b%27#f%20g%60", "T")),
        (link("https://user:pa ss@example.com", Some("T"), true), osc("https://user:pa%20ss@example.com/", "T")),
        (link("http://0x7f.1/", Some("T"), true), osc("http://127.0.0.1/", "T")),
        (link("https:\\\\example.com\\a", Some("T"), true), osc("https://example.com/a", "T")),
        (link("http://[::1]:8080/", Some("T"), true), osc("http://[::1]:8080/", "T")),
        (link("http:example.com/p", Some("T"), true), osc("http://example.com/p", "T")),
        (link("file:///tmp/a b", Some("T"), true), osc("file:///tmp/a%20b", "T")),
        (link("file://host/x", Some("T"), true), osc("file://host/x", "T")),
        // 有效链接时删除文本中的 C0/C1 控制字符
        (link("https://example.com", Some("a\u{7}b\u{9b}c"), false), osc("https://example.com/", "🔗 abc")),
    ];
    let lines: Vec<Value> = cases.iter().map(|(item, _)| json!([item])).collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 0, "lines": lines }));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    let want: Vec<String> = cases.iter().map(|(_, w)| w.clone()).collect();
    assert_eq!(out.lines(), want);
}

#[test]
fn link_without_valid_url() {
    let sb = wide();
    let link = |meta: Value, raw: bool| widget("link", json!({ "rawValue": raw, "metadata": meta }));
    let cases = [
        (widget("link", json!({})), "🔗 无 URL"),
        (widget("link", json!({ "rawValue": true })), "无 URL"),
        (link(json!({ "url": "  ", "text": "T" }), false), "🔗 T"),
        (link(json!({ "url": "ftp://example.com/x" }), false), "🔗 ftp://example.com/x"),
        // file: 的路径为 `/` 时无效
        (link(json!({ "url": "file:///" }), false), "🔗 file:///"),
        (link(json!({ "url": "not a url", "text": "  " }), false), "🔗 not a url"),
        (link(json!({ "url": "javascript:alert(1)", "text": "JS" }), false), "🔗 JS"),
        (link(json!({ "url": "mailto:a@b.c" }), true), "mailto:a@b.c"),
        (link(json!({ "url": "http://exa mple.com" }), true), "http://exa mple.com"),
        (link(json!({ "url": "https://" }), true), "https://"),
        (link(json!({ "url": "http://1.2.3.256/" }), true), "http://1.2.3.256/"),
        (link(json!({ "url": "https://a.b:65536/" }), true), "https://a.b:65536/"),
        // 无效链接时控制字符原样保留
        (link(json!({ "url": "nope", "text": "a\u{7}b" }), true), "a\u{7}b"),
    ];
    let lines: Vec<Value> = cases.iter().map(|(item, _)| json!([item])).collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 0, "lines": lines }));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    // 不输出 OSC 8：原始输出与可见文本相同
    let want: Vec<&str> = cases.iter().map(|(_, w)| *w).collect();
    assert_eq!(out.lines(), want);
}

// ---------- custom-command：stdin JSON ----------

/// 以原始 stdin 字节运行 `cat`，返回命令看到的输入
fn command_stdin(stdin: &str) -> Output {
    let sb = wide();
    single(&sb, cmd("cat", json!({})), stdin.as_bytes())
}

#[test]
fn custom_command_stdin_json() {
    // 声明的键按 schema 顺序，嵌套对象删除未知键，数值字符串转为数字，未知顶层键保留在后
    let input = r#"{"zzz_extra":{"keep":true,"n":1.0},"cwd":"/work","session_id":"s1","workspace":{"project_dir":"/work","added_dirs":["/x"],"current_dir":"/work"},"cost":{"total_cost_usd":"1.50","unknown":1,"total_duration_ms":" 12e3 "},"model":{"display_name":"Opus","id":"claude-opus","extra":1},"context_window":{"current_usage":{"input_tokens":"5","foo":2},"used_percentage":null},"rate_limits":{"five_hour":{"used_percentage":"42.5","resets_at":1700000000}},"vim":null,"hook_event_name":"Status"}"#;
    let want = r#"{"hook_event_name":"Status","session_id":"s1","cwd":"/work","model":{"id":"claude-opus","display_name":"Opus"},"workspace":{"current_dir":"/work","project_dir":"/work"},"cost":{"total_cost_usd":1.5,"total_duration_ms":12000},"context_window":{"current_usage":{"input_tokens":5},"used_percentage":null},"vim":null,"rate_limits":{"five_hour":{"used_percentage":42.5,"resets_at":1700000000}},"zzz_extra":{"keep":true,"n":1}}"#;
    assert_eq!(command_stdin(input).ok(), [want]);

    // 全部声明字段倒序输入
    let input = r#"{"rate_limits":{"x":1,"seven_day_opus":null,"seven_day_sonnet":{"resets_at":2,"used_percentage":1},"seven_day":{"resets_at":3,"used_percentage":4},"five_hour":{"resets_at":5,"used_percentage":6}},"worktree":{"x":1,"original_branch":"ob","original_cwd":"/oc","branch":"b","path":"/wp","name":"n"},"vim":{"x":1,"mode":"NORMAL"},"context_window":{"remaining_percentage":1,"used_percentage":2,"current_usage":{"x":1,"cache_read_input_tokens":1,"cache_creation_input_tokens":2,"output_tokens":3,"input_tokens":4},"total_output_tokens":5,"total_input_tokens":6,"context_window_size":7},"cost":{"total_lines_removed":5,"total_lines_added":"4","total_api_duration_ms":3,"total_duration_ms":2,"total_cost_usd":1},"effort":{"x":1,"level":"high"},"output_style":{"x":1,"name":"d"},"version":"1","workspace":{"added_dirs":[],"project_dir":"/p","current_dir":"/c"},"model":{"extra":1,"display_name":"O","id":"i"},"cwd":"/w","transcript_path":"/t","session_id":"s","hook_event_name":"Status"}"#;
    let want = r#"{"hook_event_name":"Status","session_id":"s","transcript_path":"/t","cwd":"/w","model":{"id":"i","display_name":"O"},"workspace":{"current_dir":"/c","project_dir":"/p"},"version":"1","output_style":{"name":"d"},"effort":{"level":"high"},"cost":{"total_cost_usd":1,"total_duration_ms":2,"total_api_duration_ms":3,"total_lines_added":4,"total_lines_removed":5},"context_window":{"context_window_size":7,"total_input_tokens":6,"total_output_tokens":5,"current_usage":{"input_tokens":4,"output_tokens":3,"cache_creation_input_tokens":2,"cache_read_input_tokens":1},"used_percentage":2,"remaining_percentage":1},"vim":{"mode":"NORMAL"},"worktree":{"name":"n","path":"/wp","branch":"b","original_cwd":"/oc","original_branch":"ob"},"rate_limits":{"five_hour":{"used_percentage":6,"resets_at":5},"seven_day":{"used_percentage":4,"resets_at":3},"seven_day_sonnet":{"used_percentage":1,"resets_at":2},"seven_day_opus":null}}"#;
    assert_eq!(command_stdin(input).ok(), [want]);

    // model 为字符串、current_usage 为数字的形式原样保留
    assert_eq!(
        command_stdin(r#"{"context_window":{"current_usage":"7"},"model":"opus"}"#).ok(),
        [r#"{"model":"opus","context_window":{"current_usage":7}}"#]
    );
}

#[test]
fn custom_command_stdin_numbers_and_strings() {
    // JS Number.prototype.toString 的格式
    let input = r#"{"zzz":[1.0,-0.0,1e21,1e-7,1e20,5e-324,1.2345678901234569e+23,0.1,123456789012345678901234567890,9007199254740993,-1.25e-5,1.5e300]}"#;
    let want = r#"{"zzz":[1,0,1e+21,1e-7,100000000000000000000,5e-324,1.2345678901234569e+23,0.1,1.2345678901234568e+29,9007199254740992,-0.0000125,1.5e+300]}"#;
    assert_eq!(command_stdin(input).ok(), [want]);
    // 控制字符用短转义或小写 \u00XX；`/`、U+2028、DEL 与非 ASCII 原样输出
    let input = r#"{"s":"\u0001\b\f\n\r\t\u001F\/\u2028é\"\\\u007f<>&'"}"#;
    let want = "{\"s\":\"\\u0001\\b\\f\\n\\r\\t\\u001f/\u{2028}é\\\"\\\\\u{7f}<>&'\"}";
    assert_eq!(command_stdin(input).ok(), [want]);
}

#[test]
fn custom_command_stdin_float_roundtrip() {
    // 小数解析后按最短形式写回，数值不变
    let input = r#"{"zzz":[9.502008466758083,7.609624449125756e+206,2.550690257394217e-237]}"#;
    assert_eq!(command_stdin(input).ok(), [input]);
}

#[test]
fn custom_command_ignores_large_unread_stdin() {
    let sb = wide();
    // 远超管道缓冲的 stdin，命令不读或提前关闭 stdin 都不影响结果
    let stdin = format!(r#"{{"zzz":"{}"}}"#, "a".repeat(300_000));
    let items = [cmd("echo hi", json!({})), cmd("exec 0<&-; echo closed", json!({})), cmd("head -c 9", json!({}))];
    assert_eq!(table_with(&sb, json!({}), stdin.as_bytes(), &items), ["hi", "closed", r#"{"zzz":"a"#]);
}

// ---------- custom-command：执行结果 ----------

#[test]
fn custom_command_exit_codes_and_errors() {
    let sb = wide();
    let noexec = sb.write("noexec.sh", "echo hi\n");
    let cases: Vec<(Value, &str)> = vec![
        (cmd("echo out; exit 3", json!({})), "[Exit: 3]"),
        (cmd("statusline-no-such-command-xyz", json!({})), "[Exit: 127]"),
        (cmd(&noexec.display().to_string(), json!({})), "[Exit: 126]"),
        (cmd("kill -TERM $$", json!({})), "[Signal: SIGTERM]"),
        (cmd("kill -9 $$", json!({})), "[Signal: SIGKILL]"),
        (cmd("kill -USR1 $$", json!({})), "[Signal: SIGUSR1]"),
        // 实时信号没有名字：Node 的 signal 为空串、status 为 null
        (cmd("kill -s 34 $$", json!({})), "[Exit: null]"),
        // stderr 丢弃
        (cmd("echo err >&2; echo out", json!({})), "out"),
        (cmd("printf '  \\n\\n'", json!({})), ""),
        (cmd("", json!({})), ""),
        (widget("custom-command", json!({})), ""),
        // timeout 必须是非负整数，0 表示不限时
        (cmd("echo hi", json!({ "timeout": 1.5 })), "[错误]"),
        (cmd("echo hi", json!({ "timeout": -1 })), "[错误]"),
        (cmd("echo hi", json!({ "timeout": 0 })), "hi"),
        // rawValue 不生效
        (cmd("echo hi", json!({ "rawValue": true })), "hi"),
    ];
    check(&sb, &json!({}), &cases);
}

#[test]
fn custom_command_output_processing() {
    let sb = wide();
    let cases: Vec<(Value, &str)> = vec![
        // JS trim：NBSP、U+3000、BOM 都是空白，U+0085 不是
        (cmd(r"printf '\302\240 x \343\200\200\n\n'", json!({})), "x"),
        (cmd(r"printf '\357\273\277x'", json!({})), "x"),
        (cmd(r"printf '\302\205x'", json!({})), "\u{85}x"),
        (cmd(r"printf '\377ok'", json!({})), "\u{FFFD}ok"),
        // 删除 CSI、OSC（BEL 或 ST 结束）、ESC 加单个字符、C1 的 CSI 与 OSC
        (cmd(r"printf '\033[31mred\033[0m \033]8;;http://x\007link\033]8;;\007'", json!({})), "red link"),
        (cmd(r"printf '\033]0;title\033\\t\033(Bu'", json!({})), "tBu"),
        (cmd(r"printf 'x\302\23331my\302\2350;t\302\234z'", json!({})), "xyz"),
        // 先 trim 再删除转义序列，删除后不再 trim
        (cmd(r"printf ' \033[0m x'", json!({})), " x"),
    ];
    check(&sb, &json!({}), &cases);
}

#[test]
fn custom_command_max_width() {
    let sb = wide();
    let mw = |command: &str, max: Value| cmd(command, json!({ "maxWidth": max }));
    let cases: Vec<(Value, &str)> = vec![
        (mw("printf abcdefghij", json!(6)), "abc..."),
        (mw("printf abcdef", json!(6)), "abcdef"),
        (mw("printf abcdefghij", json!(2)), "..."),
        (mw("printf abcdefghij", json!(1)), "..."),
        (mw("printf abcdefghij", json!(6.9)), "abc..."),
        (mw("printf abcdefghij", json!(0)), "abcdefghij"),
        (mw("printf abcdefghij", json!(-1)), "..."),
        // 按 UTF-16 code unit 计长度与截取
        (mw("printf '中文字符测试'", json!(5)), "中文..."),
        (mw("printf 'a😀bcdef'", json!(5)), "a\u{FFFD}..."),
        // 非 preserveColors 时先删除转义序列再计长度
        (mw(r"printf '\033[32m中文字符测试\033[0m'", json!(5)), "中文..."),
    ];
    check(&sb, &json!({}), &cases);
}

#[test]
fn custom_command_preserve_colors() {
    let sb = wide();
    let keep = |command: &str, extra: Value| {
        let mut item = cmd(command, extra);
        item["preserveColors"] = json!(true);
        item
    };
    let cases = [
        (keep(r"printf '\033[31mred\033[0m'", json!({})), "\x1b[31mred\x1b[0m"),
        // 不加颜色、背景与粗体
        (keep(r"printf '\033[31mX y'", json!({ "color": "red", "backgroundColor": "bgBlue", "bold": true })), "\x1b[31mX y"),
        // 先按含转义序列的 UTF-16 长度截断，渲染器再按显示宽度截断（不加省略号）
        (keep(r"printf '\033[31mredredred\033[0m'", json!({ "maxWidth": 12 })), "\x1b[31mredr..."),
        (keep("printf '中文字符测试'", json!({ "maxWidth": 5 })), "中文."),
    ];
    let lines: Vec<Value> = cases.iter().map(|(item, _)| json!([item])).collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 2, "lines": lines }));
    let out = sb.run(&json!({}));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    let want: Vec<&str> = cases.iter().map(|(_, w)| *w).collect();
    assert_eq!(out.lines(), want);
}

#[test]
fn custom_command_output_limit() {
    let sb = wide();
    let items = [
        cmd(r"head -c 1048576 /dev/zero | tr '\0' a", json!({})),
        // 超过 1 MiB：进程组收到 SIGTERM
        cmd(r"head -c 1048577 /dev/zero | tr '\0' a; sleep 5", json!({ "timeout": 5000 })),
        // 忽略 SIGTERM 并正常退出时按退出码显示，即使是 0
        cmd(r"trap '' TERM; head -c 1048577 /dev/zero | tr '\0' a; exit 0", json!({ "timeout": 5000 })),
    ];
    let got = table(&sb, &json!({}), &items);
    assert_eq!(got[0], "a".repeat(1024 * 1024));
    assert_eq!(got[1..], ["[Signal: SIGTERM]", "[Exit: 0]"]);
}

#[test]
fn custom_command_runs_once_per_item() {
    let sb = wide();
    let counter = sb.root.join("count");
    let command = format!("echo x >> '{0}'; wc -l < '{0}'", counter.display());
    // 相同的 item 各执行一次，不合并
    let items = [cmd(&command, json!({})), cmd(&command, json!({}))];
    assert_eq!(table(&sb, &json!({}), &items), ["1", "2"]);
}

#[test]
fn custom_command_multiline_output() {
    let sb = wide();
    sb.settings(&line(json!([cmd(r"printf 'a\nb'", json!({})), widget("custom-text", json!({ "customText": "Z" }))])));
    let out = sb.run(&json!({}));
    // 内部换行原样进入状态行，第二段前没有 ESC[0m
    assert_eq!((out.code(), out.stdout.as_str()), (0, "\x1b[0ma\nbZ\n"));
}

#[test]
fn custom_command_environment_and_cwd() {
    let mut sb = wide();
    sb.env("MY_VAR", "v 1");
    let other = sb.root.join("elsewhere");
    fs::create_dir(&other).unwrap();
    // 继承完整环境；工作目录是本进程的工作目录，不是 stdin 的 cwd
    let item = cmd(r#"printf '%s|%s|%s' "$MY_VAR" "$HOME" "$(pwd)""#, json!({}));
    let want = format!("v 1|{}|{}", sb.home.display(), fs::canonicalize(&sb.work).unwrap().display());
    check(&sb, &json!({ "cwd": other }), &[(item, &want)]);
}

#[test]
fn custom_command_timeout_kills_process_group() {
    let sb = wide();
    let (p1, p2) = (sb.root.join("p1"), sb.root.join("p2"));
    let items = [
        // sh 忽略 SIGTERM，后台孙进程也在运行
        cmd(&format!("trap '' TERM; ({} ) ; sleep 30", format_args!("sleep 30 & {}", write_pid("$!", &p1))), json!({ "timeout": 300 })),
        // sh 已退出，但后台进程仍占用 stdout
        cmd(&format!("(sleep 30 & {}); echo bg", write_pid("$!", &p2)), json!({ "timeout": 300 })),
    ];
    let started = Instant::now();
    assert_eq!(table(&sb, &json!({}), &items), ["[超时]", "[超时]"]);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(600) && elapsed < Duration::from_secs(3), "{elapsed:?}");
    // 超时时整个进程组被结束，不留下孙进程
    for p in [p1, p2] {
        let pid = fs::read_to_string(&p).unwrap();
        wait_until("孙进程被结束", Duration::from_secs(5), || process_gone(pid.trim()));
    }
}

#[test]
fn custom_command_receives_forwarded_sigterm() {
    let sb = wide();
    let pid_file = sb.root.join("pid");
    let command = format!("{}; exec sleep 30", write_pid("$$", &pid_file));
    sb.settings(&line(json!([cmd(&command, json!({ "timeout": 20000 }))])));
    let mut run = sb.command(&[]);
    run.cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = run.cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    wait_until("命令启动", Duration::from_secs(5), || pid_file.exists());
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    // 状态栏进程收到 SIGTERM 时先转发给命令所在的进程组
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let mut status = None;
    wait_until("状态栏退出", Duration::from_secs(5), || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    assert_eq!(status.unwrap().signal(), Some(libc::SIGTERM));
    let gone = Instant::now() + Duration::from_secs(5);
    while !process_gone(&pid) && Instant::now() < gone {
        std::thread::sleep(Duration::from_millis(20));
    }
    let killed = process_gone(&pid);
    // 失败时也清理掉命令进程
    unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    assert!(killed, "命令进程 {pid} 没有收到转发的 SIGTERM");
}

// ---------- claude-account-email ----------

fn email_items() -> [Value; 2] {
    [widget("claude-account-email", json!({})), widget("claude-account-email", json!({ "rawValue": true }))]
}

#[test]
fn claude_account_email_contents() {
    let ok = ["账户: a@b.c", "a@b.c"];
    let none = ["", ""];
    let cases: Vec<(Option<&str>, [&str; 2])> = vec![
        (Some(r#"{"oauthAccount":{"emailAddress":"a@b.c"}}"#), ok),
        (Some(" \n{\"projects\":{\"x\":[1,2,{\"y\":null}]},\"oauthAccount\":{\"emailAddress\":\"a@b.c\",\"other\":1}}\n"), ok),
        // 重复键以最后一次为准
        (Some(r#"{"oauthAccount":{"emailAddress":"old@x"},"oauthAccount":{"emailAddress":"a@b.c"}}"#), ok),
        (Some(r#"{"oauthAccount":{"emailAddress":"x@x","emailAddress":"a@b.c"}}"#), ok),
        (None, none),
        (Some("not json"), none),
        (Some(r#"{"oauthAccount":{"emailAddress":"a@b.c"}} x"#), none),
        (Some("\u{FEFF}{\"oauthAccount\":{\"emailAddress\":\"a@b.c\"}}"), none),
        (Some("null"), none),
        (Some("[]"), none),
        (Some("{}"), none),
        (Some(r#"{"oauthAccount":null}"#), none),
        (Some(r#"{"oauthAccount":"a@b.c"}"#), none),
        (Some(r#"{"oauthAccount":{"emailAddress":""}}"#), none),
        (Some(r#"{"oauthAccount":{"emailAddress":5}}"#), none),
        (Some(r#"{"oauthAccount":{"emailAddress":["a@b.c"]}}"#), none),
    ];
    for (content, want) in cases {
        let sb = wide();
        if let Some(c) = content {
            sb.write("home/.claude.json", c);
        }
        assert_eq!(table(&sb, &json!({}), &email_items()), want, "{content:?}");
    }
    // .claude.json 是目录
    let sb = wide();
    fs::create_dir(sb.home.join(".claude.json")).unwrap();
    assert_eq!(table(&sb, &json!({}), &email_items()), none);
}

#[test]
fn claude_account_email_config_dir() {
    let email = |e: &str| format!(r#"{{"oauthAccount":{{"emailAddress":"{e}"}}}}"#);
    // (CLAUDE_CONFIG_DIR 的取值，`{root}` 换成沙箱根目录, 期望)；HOME、cfg、work/rel 下各有一份 .claude.json
    let cases = [
        (None, "home@x"),
        (Some(""), "home@x"),
        // 存在的目录：读目录内的 .claude.json
        (Some("{root}/cfg"), "env@x"),
        // 词法规范化 `..`、`.` 与末尾 `/`
        (Some("{root}/x/../cfg/./"), "env@x"),
        // 相对路径按进程工作目录解析
        (Some("rel"), "rel@x"),
        // 不存在的路径照样使用，不回退到 HOME
        (Some("{root}/missing"), ""),
        // 存在但不是目录：回退到 $HOME/.claude，读 $HOME/.claude.json
        (Some("{root}/file"), "home@x"),
        // 判断时跟随符号链接：指向目录的链接按目录使用，悬空链接按不存在使用
        (Some("{root}/cfg-link"), "env@x"),
        (Some("{root}/dangling"), ""),
    ];
    for (dir, want) in cases {
        let mut sb = wide();
        sb.write("home/.claude.json", email("home@x"));
        sb.write("home/.claude/.claude.json", email("inner@x"));
        sb.write("cfg/.claude.json", email("env@x"));
        sb.write("work/rel/.claude.json", email("rel@x"));
        sb.write("file", "");
        std::os::unix::fs::symlink(sb.root.join("cfg"), sb.root.join("cfg-link")).unwrap();
        std::os::unix::fs::symlink(sb.root.join("nowhere"), sb.root.join("dangling")).unwrap();
        let value = dir.map(|d| d.replace("{root}", &sb.root.display().to_string()));
        if let Some(v) = &value {
            sb.env("CLAUDE_CONFIG_DIR", v);
        }
        let got = table(&sb, &json!({}), &[widget("claude-account-email", json!({ "rawValue": true }))]);
        assert_eq!(got, [want], "CLAUDE_CONFIG_DIR={value:?}");
    }
}

#[test]
fn claude_account_email_follows_file_changes() {
    let sb = wide();
    let item = [widget("claude-account-email", json!({ "rawValue": true }))];
    sb.write("home/.claude.json", r#"{"oauthAccount":{"emailAddress":"a@b.c"}}"#);
    assert_eq!(table(&sb, &json!({}), &item), ["a@b.c"]);
    assert_eq!(table(&sb, &json!({}), &item), ["a@b.c"]);
    sb.write("home/.claude.json", r#"{"oauthAccount":{"emailAddress":"longer@b.c"}}"#);
    assert_eq!(table(&sb, &json!({}), &item), ["longer@b.c"]);
    fs::remove_file(sb.home.join(".claude.json")).unwrap();
    assert_eq!(table(&sb, &json!({}), &item), [""]);
}

// ---------- sandbox-status、voice-status：分层 Claude settings ----------

/// 按文件布置渲染 sandbox-status（默认格式），路径相对 root
fn sandbox_with(files: &[(&str, &str)], stdin: impl Fn(&Sandbox) -> Value) -> String {
    let sb = wide();
    for (path, content) in files {
        sb.write(path, content);
    }
    table(&sb, &stdin(&sb), &[widget("sandbox-status", json!({}))]).remove(0)
}

#[test]
fn sandbox_status_layers() {
    const ON: &str = r#"{"sandbox":{"enabled":true}}"#;
    const OFF: &str = r#"{"sandbox":{"enabled":false}}"#;
    const P_LOCAL: &str = "work/.claude/settings.local.json";
    const P: &str = "work/.claude/settings.json";
    const U_LOCAL: &str = "home/.claude/settings.local.json";
    const U: &str = "home/.claude/settings.json";
    let cwd = |sb: &Sandbox| json!({ "cwd": sb.work });
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![], ""),
        (vec![(U, ON)], "SB: ●"),
        (vec![(U, OFF)], "SB: ○"),
        // 优先级：项目 local > 项目 > 用户 local > 用户
        (vec![(U, ON), (U_LOCAL, OFF)], "SB: ○"),
        (vec![(U_LOCAL, ON), (P, OFF)], "SB: ○"),
        (vec![(P, OFF), (P_LOCAL, ON)], "SB: ●"),
        // 没有布尔值的层不决定结果，继续看下一层
        (vec![(P_LOCAL, "{}"), (P, r#"{"sandbox":{"enabled":null}}"#), (U, ON)], "SB: ●"),
        (vec![(P_LOCAL, "{"), (U, ON)], "SB: ●"),
        (vec![(P_LOCAL, "\u{FEFF}{\"sandbox\":{\"enabled\":false}}"), (U, ON)], "SB: ●"),
        // 只有不含布尔值的文件存在时为关闭
        (vec![(P, r#"{"other":1}"#)], "SB: ○"),
        (vec![(P, "{")], "SB: ○"),
        (vec![(P, "null")], "SB: ○"),
        (vec![(P, r#"{"sandbox":{"enabled":"true"}}"#)], "SB: ○"),
        (vec![(P, r#"{"sandbox":true}"#)], "SB: ○"),
        (vec![(P, r#"{"sandbox":[{"enabled":true}]}"#)], "SB: ○"),
        (vec![(P, r#"{"sandbox":{"enabled":true,"extra":1}}"#)], "SB: ●"),
        // 重复键以最后一次为准
        (vec![(P, r#"{"sandbox":{"enabled":true},"sandbox":{"enabled":false}}"#)], "SB: ○"),
        // `<cwd>/.claude` 是普通文件（ENOTDIR）也算文件存在
        (vec![("work/.claude", "")], "SB: ○"),
        // voice 的设置不影响 sandbox
        (vec![(U, r#"{"voice":{"enabled":true}}"#)], "SB: ○"),
    ];
    for (files, want) in cases {
        assert_eq!(sandbox_with(&files, cwd), want, "{files:?}");
    }
    // 设置文件是目录（EISDIR）也算文件存在
    let sb = wide();
    fs::create_dir_all(sb.work.join(".claude/settings.json")).unwrap();
    assert_eq!(table(&sb, &cwd(&sb), &[widget("sandbox-status", json!({}))]), ["SB: ○"]);
}

#[test]
fn sandbox_status_project_dir_source() {
    const ON: &str = r#"{"sandbox":{"enabled":true}}"#;
    const OFF: &str = r#"{"sandbox":{"enabled":false}}"#;
    let files = [("p/.claude/settings.json", ON), ("w/.claude/settings.json", OFF), ("c/.claude/settings.json", ON)];
    // 依次取 workspace.project_dir、cwd、workspace.current_dir 中第一个 trim 后非空的值（`{root}` 换成沙箱根目录）
    let cases = [
        (r#"{"workspace":{"project_dir":"{root}/p","current_dir":"{root}/c"},"cwd":"{root}/w"}"#, "SB: ●"),
        (r#"{"workspace":{"project_dir":" 　","current_dir":"{root}/c"},"cwd":"{root}/w"}"#, "SB: ○"),
        (r#"{"workspace":{"current_dir":"{root}/c"},"cwd":""}"#, "SB: ●"),
        // 都没有时用本进程的工作目录（work 下没有设置文件）
        ("{}", ""),
    ];
    for (stdin, want) in cases {
        let got = sandbox_with(&files, |sb| serde_json::from_str(&stdin.replace("{root}", &sb.root.display().to_string())).unwrap());
        assert_eq!(got, want, "{stdin}");
    }
    // 本进程工作目录下的项目设置
    assert_eq!(sandbox_with(&[("work/.claude/settings.json", ON)], |_| json!({})), "SB: ●");
    // 用户层随 CLAUDE_CONFIG_DIR
    let mut sb = wide();
    sb.write("home/.claude/settings.json", OFF);
    sb.write("cfg/settings.json", ON);
    sb.env("CLAUDE_CONFIG_DIR", sb.root.join("cfg").display().to_string());
    assert_eq!(table(&sb, &json!({ "cwd": sb.work }), &[widget("sandbox-status", json!({}))]), ["SB: ●"]);
}

#[test]
fn sandbox_status_formats() {
    let s = |raw: bool, meta: Value| widget("sandbox-status", json!({ "rawValue": raw, "metadata": meta }));
    let cases: Vec<(Value, [&str; 2])> = vec![
        (s(false, json!({})), ["SB: ●", "SB: ○"]),
        (s(true, json!({})), ["●", "○"]),
        (s(false, json!({ "nerdFont": "true" })), ["SB: \u{F023}", "SB: \u{F09C}"]),
        (s(true, json!({ "nerdFont": "true" })), ["\u{F023}", "\u{F09C}"]),
        (s(false, json!({ "nerdFont": "TRUE" })), ["SB: ●", "SB: ○"]),
        (s(false, json!({ "format": "text" })), ["SB: 启用", "SB: 关闭"]),
        (s(true, json!({ "format": "text" })), ["ON", "OFF"]),
        // nerdFont 只对 glyph 生效
        (s(false, json!({ "format": "text", "nerdFont": "true" })), ["SB: 启用", "SB: 关闭"]),
        (s(false, json!({ "format": "word" })), ["沙箱: 启用", "沙箱: 关闭"]),
        (s(true, json!({ "format": "word" })), ["ON", "OFF"]),
        (s(false, json!({ "format": "bogus" })), ["SB: ●", "SB: ○"]),
    ];
    for (i, enabled) in [true, false].into_iter().enumerate() {
        let sb = wide();
        sb.write("home/.claude/settings.json", format!(r#"{{"sandbox":{{"enabled":{enabled}}}}}"#));
        let items: Vec<(Value, &str)> = cases.iter().map(|(item, want)| (item.clone(), want[i])).collect();
        check(&sb, &json!({ "cwd": sb.work }), &items);
    }
}

#[test]
fn voice_status() {
    let v = |raw: bool, meta: Value| widget("voice-status", json!({ "rawValue": raw, "metadata": meta }));
    let cases: Vec<(Value, [&str; 2])> = vec![
        (v(false, json!({})), ["🎤 ◉", "🎤 ○"]),
        (v(true, json!({})), ["◉", "○"]),
        (v(false, json!({ "nerdFont": "true" })), ["\u{F130}", "\u{F131}"]),
        (v(true, json!({ "nerdFont": "true" })), ["\u{F130}", "\u{F131}"]),
        (v(false, json!({ "format": "icon-text" })), ["🎤 启用", "🎤 关闭"]),
        (v(true, json!({ "format": "icon-text" })), ["on", "off"]),
        (v(false, json!({ "format": "icon-text", "nerdFont": "true" })), ["\u{F130} 启用", "\u{F131} 关闭"]),
        (v(true, json!({ "format": "icon-text", "nerdFont": "true" })), ["on", "off"]),
        (v(false, json!({ "format": "text", "nerdFont": "true" })), ["启用", "关闭"]),
        (v(true, json!({ "format": "text" })), ["on", "off"]),
        (v(false, json!({ "format": "word" })), ["语音 启用", "语音 关闭"]),
        (v(true, json!({ "format": "word" })), ["on", "off"]),
        (v(false, json!({ "format": "bogus" })), ["🎤 ◉", "🎤 ○"]),
    ];
    for (i, enabled) in [true, false].into_iter().enumerate() {
        let sb = wide();
        // 读 voice 键；项目层优先于用户层
        sb.write("home/.claude/settings.json", format!(r#"{{"voice":{{"enabled":{}}}}}"#, !enabled));
        sb.write("work/.claude/settings.json", format!(r#"{{"sandbox":{{"enabled":{}}},"voice":{{"enabled":{enabled}}}}}"#, !enabled));
        let items: Vec<(Value, &str)> = cases.iter().map(|(item, want)| (item.clone(), want[i])).collect();
        check(&sb, &json!({ "cwd": sb.work }), &items);
    }
    // 没有任何设置文件时不显示；只有不含 voice 的文件时为关闭
    let sb = wide();
    check(&sb, &json!({ "cwd": sb.work }), &[(v(false, json!({})), "")]);
    sb.write("home/.claude/settings.json", r#"{"sandbox":{"enabled":true}}"#);
    check(&sb, &json!({ "cwd": sb.work }), &[(v(false, json!({})), "🎤 ○")]);
}

// ---------- remote-control-status ----------

#[test]
fn remote_control_status_formats() {
    let r = |raw: bool, meta: Value| widget("remote-control-status", json!({ "rawValue": raw, "metadata": meta }));
    let cases: Vec<(Value, [&str; 2])> = vec![
        (r(false, json!({})), ["📡 ◉", "📡 ○"]),
        (r(true, json!({})), ["◉", "○"]),
        (r(false, json!({ "nerdFont": "true" })), ["\u{F1EB}", "\u{F6AC}"]),
        (r(true, json!({ "nerdFont": "true" })), ["\u{F1EB}", "\u{F6AC}"]),
        (r(false, json!({ "format": "icon-text" })), ["📡 启用", "📡 关闭"]),
        (r(false, json!({ "format": "icon-text", "nerdFont": "true" })), ["\u{F1EB} 启用", "\u{F6AC} 关闭"]),
        (r(true, json!({ "format": "icon-text", "nerdFont": "true" })), ["on", "off"]),
        (r(false, json!({ "format": "text" })), ["启用", "关闭"]),
        (r(true, json!({ "format": "text" })), ["on", "off"]),
        (r(false, json!({ "format": "word" })), ["远程 启用", "远程 关闭"]),
        (r(true, json!({ "format": "word" })), ["on", "off"]),
        (r(false, json!({ "format": "label-check", "nerdFont": "true" })), ["远程 ✅", "远程 ❌"]),
        (r(true, json!({ "format": "label-check" })), ["✅", "❌"]),
        (r(false, json!({ "format": "label-mark" })), ["远程 ✓", "远程 ✗"]),
        (r(true, json!({ "format": "label-mark" })), ["✓", "✗"]),
        (r(false, json!({ "format": "bogus" })), ["📡 ◉", "📡 ○"]),
    ];
    for (i, bridge) in ["\"br-1\"", "\"\""].into_iter().enumerate() {
        let sb = wide();
        sb.write("home/.claude/sessions/1.json", format!(r#"{{"sessionId":"sess-1","bridgeSessionId":{bridge}}}"#));
        let items: Vec<(Value, &str)> = cases.iter().map(|(item, want)| (item.clone(), want[i])).collect();
        check(&sb, &json!({ "session_id": "sess-1" }), &items);
    }
}

#[test]
fn remote_control_status_session_files() {
    let session = |sid: &str, bridge: &str| format!(r#"{{"sessionId":{sid},"bridgeSessionId":{bridge},"pid":1}}"#);
    let on = "远程 启用";
    let off = "远程 关闭";
    let cases: Vec<(Vec<(&str, String)>, &str)> = vec![
        (vec![], ""),
        (vec![("1.json", session("\"sess-1\"", "\"b\""))], on),
        (vec![("1.json", session("\"sess-1\"", "\"\""))], off),
        (vec![("1.json", session("\"sess-1\"", "null"))], off),
        (vec![("1.json", r#"{"sessionId":"sess-1"}"#.into())], off),
        (vec![("1.json", session("\"other\"", "\"b\""))], ""),
        // 字段类型不符的文件跳过
        (vec![("1.json", session("\"sess-1\"", "5"))], ""),
        (vec![("1.json", session("5", "\"b\""))], ""),
        // 按文件名字节序取第一个匹配：10.json 排在 9.json 前
        (vec![("9.json", session("\"sess-1\"", "\"b\"")), ("10.json", session("\"sess-1\"", "\"\""))], off),
        // 跳过非 .json、非法 JSON、非对象的文件
        (
            vec![
                ("0.txt", session("\"sess-1\"", "\"\"")),
                ("1.json", "{".into()),
                ("2.json", "[]".into()),
                ("3.json", "null".into()),
                ("4.json", session("\"sess-1\"", "\"b\"")),
            ],
            on,
        ),
    ];
    for (files, want) in cases {
        let sb = wide();
        fs::create_dir_all(sb.home.join(".claude/sessions")).unwrap();
        for (name, content) in &files {
            sb.write(sb.home.join(".claude/sessions").join(name), content);
        }
        let item = widget("remote-control-status", json!({ "metadata": { "format": "word" } }));
        check(&sb, &json!({ "session_id": "sess-1" }), &[(item, want)]);
    }

    let item = widget("remote-control-status", json!({ "metadata": { "format": "word" } }));
    let mut sb = wide();
    sb.write("home/.claude/sessions/1.json", session("\"sess-1\"", "\"b\""));
    // 名为 x.json 的目录被跳过
    fs::create_dir_all(sb.home.join(".claude/sessions/0.json")).unwrap();
    check(&sb, &json!({ "session_id": "sess-1" }), &[(item.clone(), on)]);
    // stdin 没有 session_id 时不显示
    check(&sb, &json!({}), &[(item.clone(), "")]);
    check(&sb, &json!({ "session_id": "" }), &[(item.clone(), "")]);
    // sessions 目录随 CLAUDE_CONFIG_DIR
    sb.write("cfg/sessions/a.json", session("\"sess-1\"", "\"\""));
    sb.env("CLAUDE_CONFIG_DIR", sb.root.join("cfg").display().to_string());
    check(&sb, &json!({ "session_id": "sess-1" }), &[(item, off)]);
}

// ---------- session-name ----------

fn title(t: &str) -> String {
    format!(r#"{{"type":"custom-title","customTitle":{t}}}"#)
}

#[test]
fn session_name_from_transcript() {
    let first = title("\"First\"");
    let cases: Vec<(String, &str)> = vec![
        (format!("{first}\n{{\"type\":\"user\"}}\n{}\n", title("\"Second\"")), "Second"),
        // 从后往前找第一条 customTitle 为真值的记录
        (format!("{first}\n{}\n{}\n{}\n{}\n", title("\"\""), title("0"), title("false"), title("null")), "First"),
        (format!("{first}\n{{bad json\nnull\n[]\n"), "First"),
        (
            format!("{first}\n{{\"type\":\"user\",\"text\":\"custom-title\"}}\n{{\"type\":\"Custom-Title\",\"customTitle\":\"X\"}}\n"),
            "First",
        ),
        // 每行先 trim：CRLF、首尾空白、文件开头的 BOM
        (format!("{first}\r\n"), "First"),
        (format!("  {first}  \n"), "First"),
        (format!("\u{FEFF}{first}\n"), "First"),
        // 最后一行没有换行
        (format!("{first}\n{}", title("\"Tail\"")), "Tail"),
        // 非字符串标题按 JS String() 转换
        (title("42"), "42"),
        (title("1.50"), "1.5"),
        (title("true"), "true"),
        (title(r#"{"a":1}"#), "[object Object]"),
        (title(r#"[1,"x",null]"#), "1,x,"),
        (String::new(), ""),
        ("{\"type\":\"user\"}\n".to_string(), ""),
    ];
    for (content, want) in cases {
        let sb = wide();
        let t = sb.write("t.jsonl", &content);
        let items = [widget("session-name", json!({})), widget("session-name", json!({ "rawValue": true }))];
        let want = if want.is_empty() { [String::new(), String::new()] } else { [format!("会话: {want}"), want.to_string()] };
        assert_eq!(table(&sb, &json!({ "transcript_path": t }), &items), want, "{content:?}");
    }
    // 空数组为真值但转成空串：带标签时显示 `会话: `，raw 时不显示
    let sb = wide();
    let t = sb.write("t.jsonl", title("[]"));
    let items = [widget("session-name", json!({})), widget("session-name", json!({ "rawValue": true }))];
    assert_eq!(table(&sb, &json!({ "transcript_path": t }), &items), ["会话: ", ""]);
}

#[test]
fn session_name_missing_or_unreadable_transcript() {
    let sb = wide();
    let item = widget("session-name", json!({}));
    let missing = sb.root.join("missing.jsonl");
    for stdin in [json!({}), json!({ "transcript_path": "" }), json!({ "transcript_path": missing })] {
        check(&sb, &stdin, &[(item.clone(), "")]);
    }
    // 不是“文件不存在”的读取错误不当作没有标题：本程序报错退出（有意与原版不同）
    let dir = sb.root.join("dir.jsonl");
    fs::create_dir(&dir).unwrap();
    sb.settings(&line(json!([item, widget("custom-text", json!({ "customText": "x" }))])));
    let out = sb.run(&json!({ "transcript_path": dir }));
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(!out.stderr.is_empty());
}

#[test]
fn session_name_follows_transcript_changes() {
    let sb = wide();
    let t = sb.write("t.jsonl", format!("{}\n", title("\"A\"")));
    let item = [widget("session-name", json!({ "rawValue": true }))];
    let stdin = json!({ "transcript_path": t });
    let append = |s: &str| fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(s.as_bytes()).unwrap();
    assert_eq!(table(&sb, &stdin, &item), ["A"]);
    append(&format!("{}\n", title("\"B\"")));
    assert_eq!(table(&sb, &stdin, &item), ["B"]);
    append("{\"type\":\"user\"}\n");
    assert_eq!(table(&sb, &stdin, &item), ["B"]);
    // 未写完的最后一行先显示，补全后仍然有效
    append(&title("\"Partial\"")[..20]);
    assert_eq!(table(&sb, &stdin, &item), ["B"]);
    append(&format!("{}\n", &title("\"Partial\"")[20..]));
    assert_eq!(table(&sb, &stdin, &item), ["Partial"]);
    // 改写：更短、等长、清空
    sb.write("t.jsonl", format!("{}\n", title("\"C\"")));
    assert_eq!(table(&sb, &stdin, &item), ["C"]);
    sb.write("t.jsonl", format!("{}\n", title("\"D\"")));
    assert_eq!(table(&sb, &stdin, &item), ["D"]);
    sb.write("t.jsonl", "");
    assert_eq!(table(&sb, &stdin, &item), [""]);
}

// ---------- free-memory ----------

/// `<数字>G`（一位小数）、`<整数>M`、`<整数>K` 或 `<整数>B`
fn is_size(s: &str) -> bool {
    let Some((num, unit)) = s.char_indices().last().map(|(i, c)| (&s[..i], c)) else { return false };
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    match unit {
        'G' => num.split_once('.').is_some_and(|(a, b)| digits(a) && b.len() == 1 && digits(b)),
        'M' | 'K' | 'B' => digits(num),
        _ => false,
    }
}

#[test]
fn free_memory_format() {
    let sb = wide();
    let got = table(&sb, &json!({}), &[widget("free-memory", json!({})), widget("free-memory", json!({ "rawValue": true }))]);
    let labeled = got[0].strip_prefix("内存: ").unwrap_or_else(|| panic!("{got:?}"));
    for text in [labeled, got[1].as_str()] {
        let (used, total) = text.split_once('/').unwrap_or_else(|| panic!("{text}"));
        assert!(is_size(used) && is_size(total), "{text}");
    }
    // 总量是 MemTotal：G 保留一位小数，恰好一半时进位
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap();
    let kb: u128 = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:")).unwrap().trim().trim_end_matches("kB").trim().parse().unwrap();
    let bytes = kb * 1024;
    if bytes >= 1 << 30 {
        let n = (20 * bytes + (1 << 30)) / (1 << 31);
        assert_eq!(got[1].split_once('/').unwrap().1, format!("{}.{}G", n / 10, n % 10));
    }
}

// ---------- skills ----------

fn skills_file(sb: &Sandbox, session: &str) -> std::path::PathBuf {
    sb.home.join(format!(".cache/ccstatusline/skills/skills-{session}.jsonl"))
}

fn hook(sb: &Sandbox, input: &str) -> Output {
    sb.run_raw(&["--hook"], input.as_bytes())
}

fn pre_tool(session: &str, skill: &str) -> String {
    json!({ "session_id": session, "hook_event_name": "PreToolUse", "tool_name": "Skill", "tool_input": { "skill": skill } }).to_string()
}

fn prompt(session: &str, text: &str) -> String {
    json!({ "session_id": session, "hook_event_name": "UserPromptSubmit", "prompt": text }).to_string()
}

#[test]
fn hook_records_skill_invocations() {
    let sb = wide();
    let before = now_ms();
    let inputs = [
        pre_tool("s1", "pdf"),
        prompt("s1", "/review:deep now"),
        prompt("s1", "/x_y-z"),
        // JS 的 \s 含 U+3000
        prompt("s1", "/x\u{3000}y"),
    ];
    for input in &inputs {
        let out = hook(&sb, input);
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""), "{input}");
    }
    // --config 先被消费，仍然进入 hook 模式，不读也不创建配置文件
    let cfg = sb.root.join("cfg/settings.json");
    let out = sb.run_raw(&["--config", &cfg.display().to_string(), "--hook"], pre_tool("s1", "cfg").as_bytes());
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
    assert!(!cfg.exists());
    let after = now_ms();

    let path = skills_file(&sb, "s1");
    let content = fs::read_to_string(&path).unwrap();
    let records: Vec<Value> = content.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let skills: Vec<&str> = records.iter().map(|r| r["skill"].as_str().unwrap()).collect();
    assert_eq!(skills, ["pdf", "review:deep", "x_y-z", "x", "cfg"]);
    let sources: Vec<&str> = records.iter().map(|r| r["source"].as_str().unwrap()).collect();
    assert_eq!(sources, ["PreToolUse", "UserPromptSubmit", "UserPromptSubmit", "UserPromptSubmit", "PreToolUse"]);
    for r in &records {
        let mut keys: Vec<&String> = r.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["session_id", "skill", "source", "timestamp"]);
        assert_eq!(r["session_id"], "s1");
        let ts = r["timestamp"].as_str().unwrap();
        assert!(ts.len() == 24 && (iso(before).as_str()..=iso(after).as_str()).contains(&ts), "{ts}");
    }
    assert!(content.ends_with('\n'));
    // 记录目录与文件只允许本人访问
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&path), 0o600);

    // 渲染时读取同一份记录：最近使用的在前
    let item = widget("skills", json!({ "metadata": { "mode": "list" } }));
    check(&sb, &json!({ "session_id": "s1" }), &[(item, "技能: cfg, x, x_y-z, review:deep, pdf")]);
}

#[test]
fn hook_ignores_unrecognized_input() {
    let sb = wide();
    let inputs = [
        String::new(),
        "not json".into(),
        "[]".into(),
        json!({ "session_id": "s", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "skill": "x" } }).to_string(),
        json!({ "session_id": "s", "hook_event_name": "PreToolUse", "tool_name": "Skill", "tool_input": {} }).to_string(),
        json!({ "session_id": "s", "hook_event_name": "PreToolUse", "tool_name": "Skill" }).to_string(),
        pre_tool("s", ""),
        prompt("s", "hello"),
        prompt("s", " /x"),
        prompt("s", "/a.b"),
        prompt("s", "/"),
        // U+0085 不是 JS 空白
        prompt("s", "/x\u{85}y"),
        prompt("", "/x"),
        json!({ "hook_event_name": "UserPromptSubmit", "prompt": "/x" }).to_string(),
        json!({ "session_id": "s", "hook_event_name": "Stop", "prompt": "/x" }).to_string(),
    ];
    for input in &inputs {
        let out = hook(&sb, input);
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""), "{input}");
    }
    assert!(!sb.home.join(".cache").exists());
}

#[test]
fn hook_session_id_stays_in_skills_dir() {
    let sb = wide();
    // 含 `/` 的 session_id 不拼接路径（有意与原版不同），什么都不写
    for session in ["../../escape", "/../../x", "a/b"] {
        let out = hook(&sb, &prompt(session, "/x"));
        assert_eq!((out.code(), out.stdout.as_str()), (0, ""), "{session}");
    }
    assert!(!sb.home.join(".cache").exists());
    // `..` 只是文件名的一部分
    assert_eq!(hook(&sb, &prompt("..", "/dots")).code(), 0);
    assert!(skills_file(&sb, "..").exists());
    // 数字 session_id 为真值：照样写入，但读取时 session_id 不是字符串，记录无效
    assert_eq!(hook(&sb, &json!({ "session_id": 123, "hook_event_name": "UserPromptSubmit", "prompt": "/n" }).to_string()).code(), 0);
    let line = fs::read_to_string(skills_file(&sb, "123")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["session_id"], 123);

    let item = widget("skills", json!({}));
    check(&sb, &json!({ "session_id": ".." }), &[(item.clone(), "技能: dots")]);
    check(&sb, &json!({ "session_id": "123" }), &[(item.clone(), "技能: 无")]);
    // 渲染时同样不读含 `/` 的路径，即使规范化后的文件存在
    sb.write("home/.cache/ccstatusline/x.jsonl", "{\"skill\":\"a\",\"session_id\":\"s\"}\n");
    check(&sb, &json!({ "session_id": "/../../x" }), &[(item, "技能: 无")]);
}

#[test]
fn skills_display_modes() {
    let sb = wide();
    let rec = |skill: &str, session: &str| format!("{{\"skill\":\"{skill}\",\"session_id\":\"{session}\"}}\n");
    // session_id 不要求等于当前会话
    let content = [rec("a", "s1"), rec("b", "s1"), rec("a", "other"), rec("c", "s1"), rec("b", "s1")].concat();
    sb.write(skills_file(&sb, "s1"), content);
    let s = |raw: bool, meta: Value| widget("skills", json!({ "rawValue": raw, "metadata": meta }));
    let list = |limit: &str| s(false, json!({ "mode": "list", "listLimit": limit }));
    let hide = "hideWhenEmpty";
    let cases: Vec<(Value, &str, &str, &str)> = vec![
        // (item, 有记录, 无记录文件, stdin 没有 session_id)
        (s(false, json!({})), "技能: b", "技能: 无", "技能: 无"),
        (s(true, json!({})), "b", "none", "none"),
        (s(false, json!({ "mode": "bogus" })), "技能: b", "技能: 无", "技能: 无"),
        (s(false, json!({ hide: "true" })), "技能: b", "", ""),
        (s(false, json!({ hide: "TRUE" })), "技能: b", "技能: 无", "技能: 无"),
        (s(false, json!({ "mode": "count" })), "技能: 5", "技能: 0", "技能: 0"),
        (s(true, json!({ "mode": "count" })), "5", "0", "0"),
        (s(false, json!({ "mode": "count", hide: "true" })), "技能: 5", "", ""),
        (s(false, json!({ "mode": "list" })), "技能: b, c, a", "技能: 无", "技能: 无"),
        (s(true, json!({ "mode": "list" })), "b, c, a", "none", "none"),
        (s(false, json!({ "mode": "list", hide: "true" })), "技能: b, c, a", "", ""),
        // listLimit 按 parseInt 解析，非正数或无效时不限制
        (list("2"), "技能: b, c", "技能: 无", "技能: 无"),
        (list("2abc"), "技能: b, c", "技能: 无", "技能: 无"),
        (list(" 1"), "技能: b", "技能: 无", "技能: 无"),
        (list("9"), "技能: b, c, a", "技能: 无", "技能: 无"),
        (list("0"), "技能: b, c, a", "技能: 无", "技能: 无"),
        (list("-1"), "技能: b, c, a", "技能: 无", "技能: 无"),
        (list("x"), "技能: b, c, a", "技能: 无", "技能: 无"),
        // listLimit 只在 list 模式生效
        (s(false, json!({ "listLimit": "1" })), "技能: b", "技能: 无", "技能: 无"),
    ];
    for (col, stdin) in [json!({ "session_id": "s1" }), json!({ "session_id": "s2" }), json!({})].into_iter().enumerate() {
        let items: Vec<(Value, &str)> = cases.iter().map(|c| (c.0.clone(), [c.1, c.2, c.3][col])).collect();
        check(&sb, &stdin, &items);
    }
}

#[test]
fn skills_record_parsing() {
    let sb = wide();
    let rec = |skill: &str| format!("{{\"skill\":\"{skill}\",\"session_id\":\"s\"}}");
    let content = [
        // 整个文件先 trim：第一行开头的 BOM、最后一行结尾的 NBSP 被去掉
        format!("\u{FEFF}{}\n", rec("a")),
        "not json\n".into(),
        "{\"skill\":1,\"session_id\":\"s\"}\n".into(),
        "{\"skill\":\"x\"}\n".into(),
        "{\"skill\":\"y\",\"session_id\":5}\n".into(),
        "null\n[]\n\n".into(),
        // 其余行只允许 JSON 空白：中间行开头的 NBSP 使解析失败
        format!(" {}\r\n", rec("d")),
        format!("\u{a0}{}\n", rec("n")),
        format!("{}\u{a0}\n  \n", rec("e")),
    ]
    .concat();
    sb.write(skills_file(&sb, "s"), content);
    let cases: Vec<(Value, &str)> = vec![
        (widget("skills", json!({ "metadata": { "mode": "count" } })), "技能: 3"),
        (widget("skills", json!({ "metadata": { "mode": "list" } })), "技能: e, d, a"),
        (widget("skills", json!({})), "技能: e"),
    ];
    check(&sb, &json!({ "session_id": "s" }), &cases);

    // 空名计入总数，不计入列表；最后一条为空名时 current 视为没有技能
    sb.write(skills_file(&sb, "t"), "{\"skill\":\"a\",\"session_id\":\"t\"}\n{\"skill\":\"\",\"session_id\":\"t\"}\n");
    let cases: Vec<(Value, &str)> = vec![
        (widget("skills", json!({})), "技能: 无"),
        (widget("skills", json!({ "metadata": { "hideWhenEmpty": "true" } })), ""),
        (widget("skills", json!({ "metadata": { "mode": "count", "hideWhenEmpty": "true" } })), "技能: 2"),
        (widget("skills", json!({ "metadata": { "mode": "list" } })), "技能: a"),
    ];
    check(&sb, &json!({ "session_id": "t" }), &cases);

    // 记录路径是目录：按没有记录显示
    fs::create_dir_all(skills_file(&sb, "d")).unwrap();
    sb.settings(&line(json!([widget("skills", json!({ "metadata": { "mode": "count" } }))])));
    let out = sb.run(&json!({ "session_id": "d" }));
    assert_eq!((out.code(), out.visible()), (0, vec!["技能: 0".to_string()]));
}

// ---------- vim-mode ----------

#[test]
fn vim_mode() {
    let sb = wide();
    let v = |meta: Value| widget("vim-mode", json!({ "metadata": meta }));
    let nerd = |format: &str| v(json!({ "format": format, "nerdFont": "true" }));
    let fmt = |format: &str| v(json!({ "format": format }));
    let normal: Vec<(Value, &str)> = vec![
        (v(json!({})), "v-N"),
        (v(json!({ "nerdFont": "true" })), "\u{E62B}-N"),
        (v(json!({ "nerdFont": "TRUE" })), "v-N"),
        (fmt("icon-letter"), "v N"),
        (nerd("icon-letter"), "\u{E62B} N"),
        (fmt("icon"), "v"),
        (nerd("icon"), "\u{E62B}"),
        // nerdFont 只对带图标的格式生效
        (nerd("letter"), "N"),
        (nerd("word"), "NORMAL"),
        (fmt("bogus"), "v-N"),
        (nerd("bogus"), "\u{E62B}-N"),
        // rawValue 不生效
        (widget("vim-mode", json!({ "rawValue": true })), "v-N"),
    ];
    check(&sb, &json!({ "vim": { "mode": "NORMAL" } }), &normal);
    let cases: Vec<(&str, Vec<(Value, &str)>)> = vec![
        ("INSERT", vec![(v(json!({})), "v-I"), (fmt("word"), "INSERT")]),
        ("VISUAL", vec![(v(json!({})), "v-V"), (fmt("letter"), "V"), (fmt("word"), "VISUAL")]),
        ("normal", vec![(fmt("letter"), "n")]),
        // 第一个 UTF-16 code unit：emoji 只剩高代理项，输出为 U+FFFD
        ("😀x", vec![(fmt("letter"), "\u{FFFD}"), (fmt("word"), "😀x")]),
        // 空模式：letter、word 为空串不显示
        ("", vec![(v(json!({})), "v-"), (fmt("icon"), "v"), (fmt("letter"), ""), (fmt("word"), "")]),
    ];
    for (mode, items) in cases {
        check(&sb, &json!({ "vim": { "mode": mode } }), &items);
    }
    for stdin in [json!({}), json!({ "vim": null }), json!({ "vim": {} })] {
        check(&sb, &stdin, &[(v(json!({})), "")]);
    }
}
