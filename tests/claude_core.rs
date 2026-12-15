// Claude Code 模式的入口、输入输出与配置加载
mod common;

use common::*;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::io::FromRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

/// 配置错误徽标（出错时恒用默认配置，即 colorLevel 2），已做 NBSP 替换
const BADGE: &str = "\x1b[38;5;160m⚠\u{a0}invalid\u{a0}config\x1b[39m\u{a0}|\u{a0}";
/// 默认配置在非 git 目录、stdin 只有 cwd 时的第一行（model、context-length 为空，其后的分隔符被丢弃）
const DEFAULT_NO_DATA: &str = "\x1b[38;5;96m⎇\u{a0}无\u{a0}Git\x1b[39m\u{a0}|\u{a0}\x1b[38;5;178m(无\u{a0}Git)\x1b[39m";

fn text(s: &str) -> Value {
    widget("custom-text", json!({ "customText": s }))
}

/// 只含一个 custom-text 的配置
fn text_settings(s: &str) -> Value {
    line(json!([text(s)]))
}

/// 断言失败退出：退出码 1、stdout 为空、stderr 完全等于 `stderr`
fn assert_fails(out: &Output, stderr: &str) {
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (1, "", stderr));
}

/// 配置加载失败：stderr 为 `statusline: <路径>: <原因>，使用默认配置`
fn assert_settings_error(out: &Output, path: &Path) {
    assert_eq!(out.code(), 0, "stderr: {}", out.stderr);
    let prefix = format!("statusline: {}: ", path.display());
    assert!(out.stderr.starts_with(&prefix) && out.stderr.ends_with("，使用默认配置\n"), "stderr: {:?}", out.stderr);
    assert_eq!(out.stderr.lines().count(), 1, "stderr: {:?}", out.stderr);
}

/// Claude Code 最新版本启动一轮后的典型 stdin（字段取自 09 规格的实测）
fn claude_stdin(cwd: &Path) -> Value {
    json!({
        "session_id": "98e4c37d-694c-49aa-837a-ccb9532451c9",
        "cwd": cwd,
        "model": { "id": "claude-opus-5-5", "display_name": "Opus 5.5" },
        "workspace": { "current_dir": cwd, "project_dir": cwd, "added_dirs": [] },
        "version": "2.1.346",
        "output_style": { "name": "default" },
        "effort": { "level": "medium" },
        "cost": { "total_cost_usd": 0.007776, "total_duration_ms": 16781 },
        "context_window": {
            "total_input_tokens": 6434,
            "total_output_tokens": 42,
            "context_window_size": 1_000_000,
            "current_usage": { "input_tokens": 1234, "output_tokens": 42, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 5000 },
            "used_percentage": 2,
            "remaining_percentage": 98
        },
        "exceeds_200k_tokens": false,
        "fast_mode": false,
        "thinking": { "enabled": true }
    })
}

// ---------- 参数 ----------

#[test]
fn version_flag() {
    let sb = Sandbox::new();
    let out = sb.run_raw(&["--version"], b"");
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, concat!(env!("CARGO_PKG_VERSION"), "\n"), ""));
}

#[test]
fn version_flag_anywhere_wins() {
    let mut sb = Sandbox::new();
    // --version 早于 --config 解析与主目录校验：缺值的 --config、无效 HOME 都不影响
    sb.env("HOME", "");
    for args in [&["--config", "--version"][..], &["--hook", "--version"], &["x", "--version", "--config"]] {
        let out = sb.run_raw(args, b"");
        assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, concat!(env!("CARGO_PKG_VERSION"), "\n"), ""), "{args:?}");
    }
}

#[test]
fn config_flag_paths() {
    let sb = Sandbox::new();
    // 默认位置的配置，用来确认 --config 生效时不再读它
    sb.settings(&text_settings("default"));
    let custom = sb.write("custom.json", text_settings("custom").to_string());
    sb.write("work/rel/s.json", text_settings("relative").to_string());
    sb.write("work/s.json", text_settings("normalized").to_string());
    sb.write("work/-x", text_settings("dash").to_string());
    let custom = custom.display().to_string();
    let cases: &[(&[&str], &str)] = &[
        (&[], "default"),
        (&["--config", &custom], "custom"),
        (&["--config", "rel/s.json"], "relative"),
        (&["--config", "./rel/../rel/s.json"], "relative"),
        // `..` 按字面消去前一段，不要求 missing 目录存在
        (&["--config", "missing/../s.json"], "normalized"),
        // 只有以 `--` 开头的值才被当作缺值
        (&["--config", "-x"], "dash"),
        // 不支持 --config=path 写法，按未知参数忽略
        (&[&format!("--config={custom}")], "default"),
        (&["--unknown", "--config", &custom, "extra"], "custom"),
    ];
    for (args, expected) in cases {
        let out = sb.run_raw(args, json!({ "cwd": sb.work }).to_string().as_bytes());
        assert_eq!(out.ok(), [*expected], "{args:?}");
    }
}

#[test]
fn config_flag_without_value() {
    let sb = Sandbox::new();
    for args in [&["--config"][..], &["--config", "--hook"], &["--config", "--x"], &["--hook", "--config"]] {
        let out = sb.run_raw(args, br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"/x"}"#);
        assert_fails(&out, "statusline: --config 需要配置文件路径\n");
    }
    assert!(!sb.home.join(".cache").exists());
}

#[test]
fn internal_refresh_flag_with_bad_arguments_does_nothing() {
    let sb = Sandbox::new();
    let work = sb.work.display().to_string();
    // 后台刷新入口早于 --config 与 stdin 处理；参数不全或 mode 无效时只在 stderr 说明原因，以 0 退出
    let cases: &[&[&str]] = &[
        &["--internal-refresh-git-review-cache"],
        &["--internal-refresh-git-review-cache", &work, "metadata"],
        &["--internal-refresh-git-review-cache", &work, "bogus", "branch:main"],
        &["--config", "--internal-refresh-git-review-cache", &work, "checks"],
    ];
    for args in cases {
        let out = sb.run_raw(args, b"");
        assert_eq!((out.code(), out.stdout.as_str()), (0, ""), "{args:?}");
        assert!(out.stderr.starts_with("statusline: PR 刷新参数无效: "), "{args:?}: {}", out.stderr);
    }
    assert!(!sb.home.join(".cache").exists());
}

#[test]
fn config_flag_missing_file_uses_defaults_without_writing() {
    let sb = Sandbox::new();
    let path = sb.root.join("nope/settings.json");
    let out = sb.run_raw(&["--config", &path.display().to_string()], json!({ "cwd": sb.work }).to_string().as_bytes());
    assert_eq!(out.ok(), ["⎇ 无 Git | (无 Git)"]);
    assert!(!sb.root.join("nope").exists());
}

#[test]
fn non_utf8_argument_is_rejected() {
    let sb = Sandbox::new();
    for bad in [&b"\xff"[..], b"--config\xfe"] {
        let mut run = sb.command(&[]);
        run.cmd.arg(OsStr::from_bytes(bad));
        let out = run.run(br#"{}"#);
        let lossy = String::from_utf8_lossy(bad);
        assert_fails(&out, &format!("statusline: 参数不是有效的 UTF-8: {lossy}\n"));
    }
}

// ---------- stdin ----------

#[test]
fn stdin_without_content() {
    let sb = Sandbox::new();
    // JS trim 的空白集合：含 NBSP、U+FEFF、U+3000，不含 U+0085
    for input in ["", " ", "\n", " \t\r\n\x0b\x0c", "\u{a0}\u{feff}\u{3000}\u{2028}"] {
        assert_fails(&sb.run_raw(&[], input.as_bytes()), "statusline: stdin 没有输入\n");
    }
}

#[test]
fn stdin_invalid_json() {
    let sb = Sandbox::new();
    let inputs: &[&[u8]] = &[
        b"{",
        b"not json",
        b"{} {}",
        // U+0085 不是 JS 空白，进入 JSON 解析
        "\u{85}".as_bytes(),
        // BOM 不被剥离
        b"\xef\xbb\xbf{}",
        // 非法 UTF-8 在字符串之外：替换成 U+FFFD 后仍不是 JSON
        b"{\xff}",
        // 本程序有意拒绝超出 f64 的数字与孤立代理项（10 号规格中原版接受）
        br#"{"x":1e400}"#,
        br#"{"x":"\ud800"}"#,
    ];
    for input in inputs {
        let out = sb.run_raw(&[], input);
        assert_eq!((out.code(), out.stdout.as_str()), (1, ""), "{input:?}");
        assert!(out.stderr.starts_with("statusline: stdin 不是有效的 JSON: ") && out.stderr.ends_with('\n'), "{:?}", out.stderr);
    }
}

#[test]
fn stdin_schema_violations() {
    let sb = Sandbox::new();
    // 即使配置无效也不显示徽标：stdin 校验早于加载配置
    sb.write(sb.home.join(".config/ccstatusline/settings.json"), "{");
    let cases = [
        ("[]", "status: expected object"),
        ("null", "status: expected object"),
        ("\"x\"", "status: expected object"),
        ("1", "status: expected object"),
        (r#"{"cwd":1}"#, "status.cwd: expected string"),
        (r#"{"session_id":null}"#, "status.session_id: expected string"),
        (r#"{"model":5}"#, "status.model: invalid union"),
        (r#"{"model":null}"#, "status.model: invalid union"),
        (r#"{"model":{"id":1}}"#, "status.model.id: expected string"),
        (r#"{"workspace":{"current_dir":false}}"#, "status.workspace.current_dir: expected string"),
        (r#"{"cost":null}"#, "status.cost: expected object"),
        (r#"{"cost":{"total_cost_usd":true}}"#, "status.cost.total_cost_usd: expected number"),
        (r#"{"cost":{"total_cost_usd":"abc"}}"#, "status.cost.total_cost_usd: expected number, received string"),
        (r#"{"cost":{"total_cost_usd":"  "}}"#, "status.cost.total_cost_usd: expected number, received string"),
        (r#"{"cost":{"total_cost_usd":"1_0"}}"#, "status.cost.total_cost_usd: expected number, received string"),
        (r#"{"context_window":{"used_percentage":[]}}"#, "status.context_window.used_percentage: expected number"),
        (r#"{"context_window":{"current_usage":"x"}}"#, "status.context_window.current_usage: invalid union"),
        (
            r#"{"context_window":{"current_usage":{"input_tokens":null}}}"#,
            "status.context_window.current_usage.input_tokens: expected number",
        ),
        (r#"{"effort":{"level":3}}"#, "status.effort.level: expected string"),
        (r#"{"vim":{"mode":1}}"#, "status.vim.mode: expected string"),
        (r#"{"worktree":{"branch":1}}"#, "status.worktree.branch: expected string"),
        (r#"{"rate_limits":{"five_hour":null}}"#, "status.rate_limits.five_hour: expected object"),
        (
            r#"{"rate_limits":{"seven_day":{"resets_at":"soon"}}}"#,
            "status.rate_limits.seven_day.resets_at: expected number, received string",
        ),
    ];
    for (input, message) in cases {
        assert_fails(&sb.run_raw(&[], input.as_bytes()), &format!("statusline: stdin 状态 JSON 格式无效: {message}\n"));
    }
    // "Infinity" 被解析成非有限数，同样无效
    let out = sb.run_raw(&[], br#"{"cost":{"total_cost_usd":"Infinity"}}"#);
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.starts_with("statusline: stdin 状态 JSON 格式无效: status.cost.total_cost_usd: "), "{}", out.stderr);
}

#[test]
fn stdin_accepted_shapes() {
    let sb = Sandbox::new();
    sb.settings(&line(json!([widget("session-cost", json!({})), widget("model", json!({}))])));
    let cases = [
        // 可为 null 的字段与未知键（顶层与嵌套）都不影响校验
        (json!({"effort": null, "context_window": null, "vim": null, "worktree": null, "rate_limits": null, "extra": {"a": [1e300]}}), ""),
        (json!({"rate_limits": {"seven_day_sonnet": null, "five_hour": {"used_percentage": null, "x": 1}}}), ""),
        // 数字字符串按 JS Number() 转换
        (json!({"cost": {"total_cost_usd": " 1.5 ", "unknown": true}}), "费用: $1.50"),
        (json!({"cost": {"total_cost_usd": "0x10"}}), "费用: $16.00"),
        (json!({"cost": {"total_cost_usd": "\u{feff}.5"}}), "费用: $0.50"),
        (json!({"cost": {"total_cost_usd": "1e3"}}), "费用: $1000.00"),
        // model 可以是字符串，或只有 id 的对象
        (json!({"model": "Sonnet"}), "模型: Sonnet"),
        (json!({"model": {"id": "claude-x", "unknown": 1}}), "模型: claude-x"),
    ];
    for (input, expected) in cases {
        let out = sb.run(&input);
        let want: Vec<&str> = if expected.is_empty() { vec![] } else { vec![expected] };
        assert_eq!(out.ok(), want, "{input}");
    }
}

#[test]
fn stdin_invalid_utf8_is_replaced() {
    let sb = Sandbox::new();
    sb.settings(&line(json!([widget("model", json!({ "rawValue": true }))])));
    let out = sb.run_raw(&[], b"{\"model\":{\"display_name\":\"a\xffb\xed\xa0\x80c\"}}");
    // 与 from_utf8_lossy 相同：\xff 一个 U+FFFD，代理项编码 ED A0 80 三个
    assert_eq!(out.ok(), ["a\u{FFFD}b\u{FFFD}\u{FFFD}\u{FFFD}c"]);
}

/// 以指定文件作为 stdin 运行（不经 harness 的管道）
fn run_with_stdin_file(sb: &Sandbox, args: &[&str], stdin: fs::File) -> Output {
    let out = Command::new(BINARY)
        .args(args)
        .current_dir(&sb.work)
        .env_clear()
        .envs(sb.vars().iter().map(|(k, v)| (k, v)))
        .stdin(stdin)
        .output()
        .unwrap();
    Output { status: out.status, stdout: String::from_utf8(out.stdout).unwrap(), stderr: String::from_utf8(out.stderr).unwrap() }
}

#[test]
fn stdin_read_error() {
    let sb = Sandbox::new();
    // stdin 是目录：read 返回 EISDIR，渲染与 --hook 都报错退出
    for args in [&[][..], &["--hook"]] {
        let out = run_with_stdin_file(&sb, args, fs::File::open(&sb.work).unwrap());
        assert_eq!((out.code(), out.stdout.as_str()), (1, ""), "{args:?}");
        assert!(out.stderr.starts_with("statusline: 读取 stdin 失败: "), "{}", out.stderr);
    }
}

#[test]
fn stdin_is_terminal() {
    let sb = Sandbox::new();
    // pty 主设备也是终端（isatty 为真），不需要控制终端
    let pty = || fs::File::options().read(true).write(true).open("/dev/ptmx").unwrap();
    let out = run_with_stdin_file(&sb, &[], pty());
    let path = sb.home.join(".config/ccstatusline/settings.json");
    assert_fails(
        &out,
        &format!(
            "statusline: 这是 Claude Code 的状态栏命令，从 stdin 读取状态 JSON。编辑配置请运行 ccstatusline-zh（配置文件: {}）\n",
            path.display()
        ),
    );
    // --hook：stdin 是终端时什么都不做
    let out = run_with_stdin_file(&sb, &["--hook"], pty());
    assert_silent(&out);
    assert!(!sb.home.join(".cache").exists() && !sb.home.join(".config").exists());
}

// ---------- 配置加载 ----------

#[test]
fn missing_settings_render_defaults_without_writing() {
    let sb = Sandbox::new();
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(out.stdout, format!("\x1b[0m{DEFAULT_NO_DATA}\n"));
    assert!(!sb.home.join(".config").exists(), "不写默认配置");
}

#[test]
fn default_settings_outside_git() {
    let sb = Sandbox::new();
    let out = sb.run(&claude_stdin(&sb.work));
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(
        out.stdout,
        "\x1b[0m\x1b[38;5;30m模型:\u{a0}Opus\u{a0}5.5\x1b[39m\u{a0}|\u{a0}\x1b[38;5;59m上下文:\u{a0}6.4k\x1b[39m\u{a0}|\u{a0}\
         \x1b[38;5;96m⎇\u{a0}无\u{a0}Git\x1b[39m\u{a0}|\u{a0}\x1b[38;5;178m(无\u{a0}Git)\x1b[39m\n"
    );
}

#[test]
fn default_settings_in_git_repo() {
    let sb = Sandbox::new();
    sb.git_repo();
    let stdin = claude_stdin(&sb.work);
    assert_eq!(sb.run(&stdin).ok(), ["模型: Opus 5.5 | 上下文: 6.4k | ⎇ main | (+0,-0)"]);
    sb.sh("printf 'a\\nb\\n' >> README && git checkout -q -b feature/x");
    let out = sb.run(&stdin);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(
        out.stdout,
        "\x1b[0m\x1b[38;5;30m模型:\u{a0}Opus\u{a0}5.5\x1b[39m\u{a0}|\u{a0}\x1b[38;5;59m上下文:\u{a0}6.4k\x1b[39m\u{a0}|\u{a0}\
         \x1b[38;5;96m⎇\u{a0}feature/x\x1b[39m\u{a0}|\u{a0}\x1b[38;5;178m(+2,-0)\x1b[39m\n"
    );
}

#[test]
fn invalid_settings_show_badge_and_defaults() {
    let sb = Sandbox::new();
    let path = sb.home.join(".config/ccstatusline/settings.json");
    let cases: &[&[u8]] = &[
        b"{",
        b"",
        // BOM 不被剥离，JSON 解析失败
        b"\xef\xbb\xbf{\"version\":3}",
        // 根不是对象
        b"[]",
        b"null",
        b"3",
        // v3 校验失败：配置中的 colorLevel 等一律不生效
        br#"{"version":3,"colorLevel":7}"#,
        br#"{"version":3,"colorLevel":0,"lines":[]}"#,
        br#"{"version":3,"colorLevel":0,"lines":[[{"id":"a"}]]}"#,
        br#"{"version":3,"colorLevel":0,"lines":[[{"id":"a","type":"custom-text","metadata":{"k":1}}]]}"#,
        br#"{"version":3,"compactThreshold":0.5}"#,
        br#"{"version":3,"gitCacheTtlSeconds":61}"#,
        br#"{"version":3,"powerline":null}"#,
        br#"{"version":3,"installation":{"method":"x"}}"#,
        br#"{"version":3,"updatemessage":{"remaining":"x"}}"#,
        br#"{"version":3,"flexMode":"wide"}"#,
        br#"{"version":3,"lines":[[{"id":"a","type":"custom-text","dim":"yes"}]]}"#,
        // 未知键中的非有限数字同样让 JSON 解析失败（本程序有意拒绝）
        br#"{"version":3,"x":1e400}"#,
        // v1（无 version 键）校验失败
        br#"{"colorLevel":9}"#,
        br#"{"lines":[[{"type":"custom-text"}]]}"#,
    ];
    for content in cases {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        let out = sb.run_cwd();
        assert_settings_error(&out, &path);
        assert_eq!(out.stdout, format!("\x1b[0m{BADGE}{DEFAULT_NO_DATA}\n"), "{:?}", String::from_utf8_lossy(content));
        assert_eq!(fs::read(&path).unwrap(), *content, "配置文件不变");
    }
}

#[test]
fn unreadable_settings_show_badge() {
    let sb = Sandbox::new();
    // 路径是目录：读取失败
    let dir = sb.root.join("dir.json");
    fs::create_dir(&dir).unwrap();
    let out = sb.run_raw(&["--config", &dir.display().to_string()], json!({ "cwd": sb.work }).to_string().as_bytes());
    assert_settings_error(&out, &dir);
    assert_eq!(out.stdout, format!("\x1b[0m{BADGE}{DEFAULT_NO_DATA}\n"));
    // 没有读权限（root 可读任何文件，跳过）
    if unsafe { libc::geteuid() } != 0 {
        let file = sb.write("locked.json", text_settings("x").to_string());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        let out = sb.run_raw(&["--config", &file.display().to_string()], json!({ "cwd": sb.work }).to_string().as_bytes());
        assert_settings_error(&out, &file);
        assert_eq!(out.stdout, format!("\x1b[0m{BADGE}{DEFAULT_NO_DATA}\n"));
    }
}

#[test]
fn badge_joins_first_output_line_only() {
    let sb = Sandbox::new();
    sb.settings(&json!({"version": 3, "lines": "bad"}));
    // 默认配置渲染后第一行有内容，徽标只出现一次
    let out = sb.run(&claude_stdin(&sb.work));
    assert_eq!(out.code(), 0);
    let lines = out.visible();
    assert_eq!(lines, ["⚠ invalid config | 模型: Opus 5.5 | 上下文: 6.4k | ⎇ 无 Git | (无 Git)"]);
}

#[test]
fn settings_invalid_utf8_is_replaced() {
    let sb = Sandbox::new();
    let path = sb.home.join(".config/ccstatusline/settings.json");
    sb.write(&path, b"{\"version\":3,\"colorLevel\":0,\"lines\":[[{\"id\":\"a\",\"type\":\"custom-text\",\"customText\":\"x\xffy\"}]]}");
    assert_eq!(sb.run_cwd().ok(), ["x\u{FFFD}y"]);
}

#[test]
fn old_versions_migrate_in_memory_only() {
    let sb = Sandbox::new();
    let path = sb.home.join(".config/ccstatusline/settings.json");
    let cost = |extra: Value| -> Value {
        let mut item = widget("session-cost", json!({}));
        for (k, v) in extra.as_object().unwrap() {
            item[k] = v.clone();
        }
        item
    };
    let sep = json!({ "id": "s", "type": "separator" });
    let cases = [
        // v1：defaultSeparator 非空时去掉 separator item；v1 之外的字段（minimalistMode）被丢弃
        (
            json!({"colorLevel": 0, "defaultSeparator": "/", "minimalistMode": true, "lines": [[text("A"), sep, cost(json!({}))]]}),
            vec!["A/费用: $1.50"],
        ),
        // powerline 不是 v1 字段，迁移后按普通模式渲染
        (json!({"colorLevel": 0, "lines": [[], [text("B"), text("C")]], "powerline": {"enabled": true}}), vec!["BC"]),
        // v2 → v3 保留全部字段
        (json!({"version": 2, "colorLevel": 0, "minimalistMode": true, "lines": [[cost(json!({}))]]}), vec!["$1.50"]),
        // version 不是数字：按 v1 迁移（跳过 v1 校验），minimalistMode 被丢弃
        (json!({"version": "3", "colorLevel": 0, "minimalistMode": true, "lines": [[cost(json!({}))]]}), vec!["费用: $1.50"]),
        (json!({"version": null, "colorLevel": 0, "minimalistMode": true, "lines": [[cost(json!({}))]]}), vec!["费用: $1.50"]),
        // 找不到对应迁移（0、2.5）：原样按 v3 校验
        (json!({"version": 0, "colorLevel": 0, "minimalistMode": true, "lines": [[cost(json!({}))]]}), vec!["$1.50"]),
        (json!({"version": 2.5, "colorLevel": 0, "minimalistMode": true, "lines": [[cost(json!({}))]]}), vec!["$1.50"]),
    ];
    let stdin = json!({ "cwd": sb.work, "cost": { "total_cost_usd": 1.5 } });
    for (settings, expected) in cases {
        // 带缩进与结尾换行，确认文件字节不被改写
        let content = format!("{}\n", serde_json::to_string_pretty(&settings).unwrap());
        sb.write(&path, &content);
        assert_eq!(sb.run(&stdin).ok(), expected, "{settings}");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
}

#[test]
fn updatemessage_is_ignored() {
    let sb = Sandbox::new();
    let path = sb.home.join(".config/ccstatusline/settings.json");
    for message in [json!({"message": "hello", "remaining": 3}), json!({"message": null, "remaining": null}), json!({})] {
        let content = line_with(json!([text("A")]), json!({ "updatemessage": message })).to_string();
        sb.write(&path, &content);
        // 只输出状态行；不打印 message、不写回配置、不改 Claude settings
        let out = sb.run_cwd();
        assert_eq!(out.stdout, "\x1b[0mA\n");
        assert_eq!(out.stderr, "");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert!(!sb.home.join(".claude").exists());
    }
}

// ---------- HOME 与 CLAUDE_CONFIG_DIR ----------

#[test]
fn home_unset_falls_back_to_passwd() {
    let mut sb = Sandbox::new();
    let uid = unsafe { libc::getuid() }.to_string();
    let passwd = fs::read_to_string("/etc/passwd").unwrap();
    let Some(home) =
        passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() >= 7 && f[2] == uid).map(|f| f[5].to_string())
    else {
        eprintln!("跳过：/etc/passwd 中没有 uid {uid}");
        return;
    };
    sb.unset("HOME");
    // 用 --config 指定沙箱内的配置，只读取路径、不触碰真实主目录下的文件
    let config = sb.write(
        "s.json",
        line(json!([widget("current-working-dir", json!({ "rawValue": true, "metadata": { "abbreviateHome": "true" } }))])).to_string(),
    );
    let out = sb.run_raw(&["--config", &config.display().to_string()], json!({ "cwd": format!("{home}/proj") }).to_string().as_bytes());
    assert_eq!(out.ok(), ["~/proj"]);
}

#[test]
fn home_set_is_used_verbatim() {
    let sb = Sandbox::new();
    sb.settings(&line(json!([widget("current-working-dir", json!({ "rawValue": true, "metadata": { "abbreviateHome": "true" } }))])));
    let out = sb.run(&json!({ "cwd": sb.home.join("a/b") }));
    assert_eq!(out.ok(), ["~/a/b"]);
}

#[test]
fn home_empty_or_relative_is_an_error() {
    for (home, reason) in [("", "HOME 为空"), ("rel/home", "HOME 不是绝对路径: rel/home")] {
        let mut sb = Sandbox::new();
        sb.env("HOME", home);
        let expected = format!("statusline: 无法确定主目录: {reason}\n");
        assert_fails(&sb.run_cwd(), &expected);
        let hook = br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"/x"}"#;
        assert_fails(&sb.run_raw(&["--hook"], hook), &expected);
        // 不在工作目录下创建任何文件
        assert_eq!(fs::read_dir(&sb.work).unwrap().count(), 0);
    }
}

#[test]
fn claude_config_dir_selects_claude_json() {
    let email = |addr: &str| json!({ "oauthAccount": { "emailAddress": addr } }).to_string();
    let mut sb = Sandbox::new();
    sb.settings(&line(json!([widget("claude-account-email", json!({ "rawValue": true }))])));
    sb.write(sb.home.join(".claude.json"), email("home@x"));
    sb.write("cfg/.claude.json", email("env@x"));
    sb.write("work/rel/.claude.json", email("rel@x"));
    sb.write("plain-file", "x");
    let cfg = sb.root.join("cfg").display().to_string();
    let file = sb.root.join("plain-file").display().to_string();
    let missing = sb.root.join("missing").display().to_string();
    let dotted = format!("{cfg}/../cfg/");
    let cases = [
        (None, Some("home@x")),
        (Some(""), Some("home@x")),
        (Some(cfg.as_str()), Some("env@x")),
        (Some(dotted.as_str()), Some("env@x")),
        // 相对路径按进程工作目录解析
        (Some("rel"), Some("rel@x")),
        // 不存在的目录照样采用（其中没有 .claude.json）
        (Some(missing.as_str()), None),
        // 已存在但不是目录：回退到 $HOME/.claude，.claude.json 在其上一级
        (Some(file.as_str()), Some("home@x")),
    ];
    for (value, expected) in cases {
        match value {
            Some(v) => sb.env("CLAUDE_CONFIG_DIR", v),
            None => sb.unset("CLAUDE_CONFIG_DIR"),
        };
        let want: Vec<&str> = expected.into_iter().collect();
        assert_eq!(sb.run_cwd().ok(), want, "CLAUDE_CONFIG_DIR={value:?}");
    }
}

// ---------- --hook ----------

fn skills_dir(sb: &Sandbox) -> PathBuf {
    sb.home.join(".cache/ccstatusline/skills")
}

/// 以 umask 022 运行 --hook
fn run_hook(sb: &Sandbox, input: &[u8]) -> Output {
    let mut run = sb.command(&["--hook"]);
    // SAFETY: umask 是 async-signal-safe 的系统调用
    unsafe {
        run.cmd.pre_exec(|| {
            libc::umask(0o022);
            Ok(())
        });
    }
    run.run(input)
}

fn assert_silent(out: &Output) {
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
}

/// 读取技能记录文件的各行（每行一个 JSON 对象）
fn records(path: &Path) -> Vec<Value> {
    let content = fs::read_to_string(path).unwrap();
    assert!(content.ends_with('\n'), "{content:?}");
    content.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn hook_records_skill_invocations() {
    let mut sb = Sandbox::new();
    // hook 模式不读取 ccstatusline 配置；记录目录只取决于 HOME，与 CLAUDE_CONFIG_DIR 无关
    sb.write(sb.home.join(".config/ccstatusline/settings.json"), "{");
    let config_dir = sb.root.join("claude-config").display().to_string();
    sb.env("CLAUDE_CONFIG_DIR", config_dir);
    let before = iso(now_ms());
    let inputs = [
        (
            json!({"session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Skill", "tool_input": {"skill": "deploy"}}),
            json!("deploy"),
        ),
        (json!({"session_id": "s1", "hook_event_name": "UserPromptSubmit", "prompt": "/review:deep now"}), json!("review:deep")),
        (json!({"session_id": "s1", "hook_event_name": "UserPromptSubmit", "prompt": "/x_y-1"}), json!("x_y-1")),
        (json!({"session_id": "s1", "hook_event_name": "UserPromptSubmit", "prompt": "/x\u{3000}tail"}), json!("x")),
        // 非字符串的 skill 照样写入
        (json!({"session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Skill", "tool_input": {"skill": 7}}), json!(7)),
    ];
    for (input, _) in &inputs {
        assert_silent(&run_hook(&sb, input.to_string().as_bytes()));
    }
    let after = iso(now_ms());
    let recs = records(&skills_dir(&sb).join("skills-s1.jsonl"));
    assert_eq!(recs.len(), inputs.len());
    for (rec, (input, skill)) in recs.iter().zip(&inputs) {
        let ts = rec["timestamp"].as_str().unwrap();
        assert!(ts.len() == 24 && ts.ends_with('Z') && before.as_str() <= ts && ts <= after.as_str(), "{ts}");
        let mut expected = json!({"session_id": "s1", "skill": skill, "source": input["hook_event_name"]});
        expected["timestamp"] = json!(ts);
        assert_eq!(rec, &expected);
    }
    // 数字 session_id 直接拼进文件名，记录中保留原值
    assert_silent(&run_hook(&sb, br#"{"session_id":7,"hook_event_name":"UserPromptSubmit","prompt":"/x"}"#));
    let recs = records(&skills_dir(&sb).join("skills-7.jsonl"));
    assert_eq!((recs.len(), &recs[0]["session_id"], &recs[0]["skill"]), (1, &json!(7), &json!("x")));
}

#[test]
fn hook_ignores_other_events() {
    let sb = Sandbox::new();
    let inputs: &[&[u8]] = &[
        b"",
        b"not json",
        b"[]",
        br#"{"hook_event_name":"UserPromptSubmit","prompt":"/x"}"#,
        br#"{"session_id":"","hook_event_name":"UserPromptSubmit","prompt":"/x"}"#,
        br#"{"session_id":0,"hook_event_name":"UserPromptSubmit","prompt":"/x"}"#,
        br#"{"session_id":"s","hook_event_name":"Stop"}"#,
        br#"{"session_id":"s","prompt":"/x"}"#,
        br#"{"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"skill":"x"}}"#,
        br#"{"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Skill"}"#,
        br#"{"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Skill","tool_input":{"skill":""}}"#,
        br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"hello"}"#,
        br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"/a.b"}"#,
        br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":" /x"}"#,
        br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":"/"}"#,
        br#"{"session_id":"s","hook_event_name":"UserPromptSubmit","prompt":7}"#,
    ];
    for input in inputs {
        let out = run_hook(&sb, input);
        assert_silent(&out);
        assert!(!sb.home.join(".cache").exists(), "{:?}", String::from_utf8_lossy(input));
    }
}

#[test]
fn hook_rejects_session_ids_with_path_separators() {
    let sb = Sandbox::new();
    for id in ["a/b", "/../../x", "../escaped", "a\u{0}b"] {
        let input = json!({"session_id": id, "hook_event_name": "UserPromptSubmit", "prompt": "/review"});
        let out = run_hook(&sb, input.to_string().as_bytes());
        assert_eq!(
            (out.code(), out.stdout.as_str(), out.stderr.as_str()),
            (0, "", "statusline: session_id 含路径分隔符，不记录技能调用\n")
        );
        assert!(!sb.home.join(".cache").exists(), "{id:?}");
    }
}

#[test]
fn hook_tightens_existing_permissions() {
    let sb = Sandbox::new();
    let input = br#"{"session_id":"demo","hook_event_name":"UserPromptSubmit","prompt":"/review"}"#;
    let path = skills_dir(&sb).join("skills-demo.jsonl");
    // 已存在且权限更宽的目录与文件：写入后收紧到 0700/0600，原有内容保留
    fs::create_dir_all(skills_dir(&sb)).unwrap();
    fs::write(&path, "{\"skill\":\"old\",\"session_id\":\"demo\"}\n").unwrap();
    fs::set_permissions(skills_dir(&sb), fs::Permissions::from_mode(0o777)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert_silent(&run_hook(&sb, input));
    assert_eq!((mode(&skills_dir(&sb)), mode(&path)), (0o700, 0o600));
    let recs = records(&path);
    assert_eq!((recs[0]["skill"].as_str(), recs[1]["skill"].as_str()), (Some("old"), Some("review")));
}

#[test]
fn hook_refuses_symlinked_record() {
    let sb = Sandbox::new();
    let target = sb.write("target.txt", "keep");
    fs::create_dir_all(skills_dir(&sb)).unwrap();
    symlink(&target, skills_dir(&sb).join("skills-demo.jsonl")).unwrap();
    let out = run_hook(&sb, br#"{"session_id":"demo","hook_event_name":"UserPromptSubmit","prompt":"/review"}"#);
    // 写入失败（O_NOFOLLOW）时报错退出（原版吞掉全部异常）
    assert_eq!((out.code(), out.stdout.as_str()), (1, ""));
    assert!(out.stderr.starts_with("statusline: 记录技能调用失败: "), "{}", out.stderr);
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
}

/// 迁移自 regression_test.py 的 test_private_hook_and_stdout_errors
#[test]
fn private_hook_and_stdout_errors() {
    let sb = Sandbox::new();
    let data = br#"{"session_id":"demo","hook_event_name":"UserPromptSubmit","prompt":"/review"}"#;
    let path = skills_dir(&sb).join("skills-demo.jsonl");
    for existing in [false, true] {
        if existing {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::set_permissions(skills_dir(&sb), fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_silent(&run_hook(&sb, data));
        assert_eq!((mode(&skills_dir(&sb)), mode(&path)), (0o700, 0o600));
    }
    let config =
        sb.write("settings.json", line_with(json!([widget("git-branch", json!({}))]), json!({ "gitCacheTtlSeconds": 60 })).to_string());
    let config = config.display().to_string();
    let stdin = json!({ "cwd": sb.work }).to_string();
    let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let out = sb.command(&["--config", &config]).stdout_to(full).run(stdin.as_bytes());
    assert_ne!(out.code(), 0);
    assert!(out.stderr.contains("stdout"), "{}", out.stderr);
    let out = sb.command(&["--config", &config]).stdout_to(closed_pipe()).run(stdin.as_bytes());
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
}

/// 读端已关闭的管道写端
fn closed_pipe() -> fs::File {
    let mut fds = [0; 2];
    // SAFETY: fds 有两个元素；读端随即关闭，写端交给 File 管理
    unsafe {
        assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
        libc::close(fds[0]);
        fs::File::from_raw_fd(fds[1])
    }
}

#[test]
fn stdout_errors() {
    let sb = Sandbox::new();
    sb.settings(&text_settings("A"));
    let stdin = json!({ "cwd": sb.work }).to_string();
    let full = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let out = sb.command(&[]).stdout_to(full).run(stdin.as_bytes());
    assert_eq!(out.code(), 1);
    assert!(out.stderr.starts_with("statusline: 写入 stdout 失败: "), "{}", out.stderr);
    let out = sb.command(&[]).stdout_to(closed_pipe()).run(stdin.as_bytes());
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
}

// ---------- 输出封装 ----------

#[test]
fn output_framing() {
    let sb = Sandbox::new();
    sb.settings(&json!({
        "version": 3,
        "colorLevel": 2,
        "lines": [
            [text("  a  b  ")],
            [text("")],
            [],
            [text("\t1\u{a0}2\t")],
            // 只有空白（含 U+FEFF）或只有颜色序列的行不输出
            [text(" \u{feff}\u{3000} ")],
            [widget("custom-text", json!({ "customText": "   ", "color": "red", "backgroundColor": "bgRed" }))],
            // U+0085 不是 JS 空白，照常输出
            [text("\u{85}")],
            // widget 文本中的换行把一行拆成两行物理输出，第二行没有 ESC[0m 前缀
            [widget("custom-text", json!({ "customText": "x y\nz w", "color": "green" }))],
        ]
    }));
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
    assert_eq!(
        out.stdout,
        "\x1b[0m\x1b[38;5;188m\u{a0}\u{a0}a\u{a0}\u{a0}b\u{a0}\u{a0}\x1b[39m\n\
         \x1b[0m\x1b[38;5;188m\t1\u{a0}2\t\x1b[39m\n\
         \x1b[0m\x1b[38;5;188m\u{85}\x1b[39m\n\
         \x1b[0m\x1b[38;5;70mx\u{a0}y\nz\u{a0}w\x1b[39m\n"
    );
}

#[test]
fn all_lines_empty_prints_nothing() {
    let sb = Sandbox::new();
    sb.settings(
        &json!({ "version": 3, "lines": [[], [text("")], [widget("no-such-widget", json!({}))], [{"id": "s", "type": "separator"}]] }),
    );
    let out = sb.run_cwd();
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, "", ""));
}

#[test]
fn hyperlink_spaces_become_nbsp() {
    let sb = Sandbox::new();
    sb.settings(&text_settings("\x1b]8;;http://h/a b\x1b\\l k\x1b]8;;\x1b\\"));
    let out = sb.run_cwd();
    // 所有 U+0020 都替换，包括 OSC 8 的 URL 部分
    assert_eq!(out.stdout, "\x1b[0m\x1b]8;;http://h/a\u{a0}b\x1b\\l\u{a0}k\x1b]8;;\x1b\\\n");
}

// ---------- 终端宽度 ----------

#[test]
fn width_override_parsing() {
    let mut sb = Sandbox::new();
    sb.settings(&line(json!([widget("terminal-width", json!({}))])));
    for (value, expected) in [("90abc", "终端: 90"), (" 77", "终端: 77"), ("+50", "终端: 50"), ("120", "终端: 120"), ("1", "终端: 1")]
    {
        sb.env("CCSTATUSLINE_WIDTH", value);
        assert_eq!(sb.run_cwd().ok(), [expected], "CCSTATUSLINE_WIDTH={value:?}");
    }
}

/// 在新会话中运行（没有控制终端），并在其中间父进程退出、自身被收养后才写入 stdin，
/// 使宽度探测时进程链上没有任何祖先有终端。收养它的进程（init 或 subreaper）若有终端，返回 None。
fn run_detached(sb: &Sandbox, stdin: &[u8]) -> Option<Output> {
    let code_file = sb.root.join("detached-code");
    let pid_file = sb.root.join("detached-pid");
    let script = r#"code=$1 pidf=$2; shift 2; exec 3<&0; ( "$@" <&3 3<&-; echo $? > "$code" ) & echo $! > "$pidf""#;
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script, "sh"])
        .arg(&code_file)
        .arg(&pid_file)
        .arg(BINARY)
        .current_dir(&sb.work)
        .env_clear()
        .envs(sb.vars().iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid 是 async-signal-safe 的系统调用
    unsafe {
        cmd.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    assert!(child.wait().unwrap().success());
    let pid: i64 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    if ancestors_have_tty(pid) {
        eprintln!("跳过：收养后台进程的祖先有控制终端");
        return None;
    }
    input.write_all(stdin).unwrap();
    drop(input);
    let err = thread::spawn(move || {
        let mut s = String::new();
        stderr.read_to_string(&mut s).unwrap();
        s
    });
    let mut out = String::new();
    stdout.read_to_string(&mut out).unwrap();
    let stderr = err.join().unwrap();
    wait_until("后台进程写入退出码", Duration::from_secs(5), || fs::read_to_string(&code_file).is_ok_and(|s| s.ends_with('\n')));
    let code: i32 = fs::read_to_string(&code_file).unwrap().trim().parse().unwrap();
    Some(Output { status: ExitStatus::from_raw(code << 8), stdout: out, stderr })
}

/// pid 自身及其祖先中是否有进程拥有控制终端（/proc/<pid>/stat 第 7 字段非 0）
fn ancestors_have_tty(mut pid: i64) -> bool {
    while pid > 0 {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
        let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
        if fields[4] != "0" {
            return true;
        }
        pid = fields[1].parse().unwrap();
    }
    false
}

#[test]
fn width_from_columns_without_tty() {
    let mut sb = Sandbox::new();
    // 宽度未知时不截断：custom-text 比任何候选宽度都长
    let long = "x".repeat(150);
    sb.settings(&line(json!([widget("terminal-width", json!({})), {"id": "s", "type": "separator"}, text(&long)])));
    let stdin = json!({ "cwd": sb.work }).to_string();
    // full-minus-40：有效宽度为探测宽度减 40；"终端: NN | " 宽 11，其余截断成 x… 加 "..."
    let truncated = |width: usize| format!("终端: {width} | {}...", "x".repeat(width - 40 - 11 - 3));
    let cases = [
        // CCSTATUSLINE_WIDTH 无效时回退到 COLUMNS
        (None, Some("66"), truncated(66)),
        (Some("0"), Some("66"), truncated(66)),
        (Some("abc"), Some("66"), truncated(66)),
        (Some("-5"), Some("66"), truncated(66)),
        (Some(""), Some("66px"), truncated(66)),
        (Some("70"), Some("66"), truncated(70)),
        // 都没有：宽度未知，terminal-width 不输出，长行不截断
        (None, None, long.clone()),
        (None, Some("abc"), long.clone()),
        (None, Some("0"), long.clone()),
    ];
    for (width, columns, expected) in cases {
        match width {
            Some(w) => sb.env("CCSTATUSLINE_WIDTH", w),
            None => sb.unset("CCSTATUSLINE_WIDTH"),
        };
        match columns {
            Some(c) => sb.env("COLUMNS", c),
            None => sb.unset("COLUMNS"),
        };
        let Some(out) = run_detached(&sb, stdin.as_bytes()) else { return };
        assert_eq!(out.ok(), [expected.as_str()], "CCSTATUSLINE_WIDTH={width:?} COLUMNS={columns:?}");
    }
}

#[test]
fn harness_iso() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_767_225_600_123), "2026-01-01T00:00:00.123Z");
    assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
}

#[test]
fn custom_text_line() {
    let sb = Sandbox::new();
    sb.settings(&line(json!([widget("custom-text", json!({ "customText": "a b" }))])));
    let out = sb.run_cwd();
    assert_eq!(out.stdout, "\x1b[0ma\u{a0}b\n");
    assert_eq!(out.ok(), ["a b"]);
}
