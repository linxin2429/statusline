// custom-command：用 `/bin/sh -c` 运行命令，stdin 写入规范化后的状态 JSON，按 Node execSync 的语义处理
// 超时（到进程退出且 stdout EOF 为止）、1 MiB 输出上限、退出码与信号。stderr 丢弃。
// 与原版不同，命令在独立进程组中运行，超时与超出上限时结束整个进程组，不留下孙进程。

use crate::claude::ansi;
use crate::claude::fmt::{self, js_trim, utf16_truncate};
use crate::claude::settings::Item;
use crate::claude::status::{Normalized, StatusJson};
use crate::claude::widgets::common::NODE_MAX_BUFFER;
use crate::sys;
use serde_json::Value;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::time::Duration;

/// 对象中第 `i` 个键：前面有键时先写逗号
fn write_key(out: &mut String, i: usize, key: &str) {
    if i > 0 {
        out.push(',');
    }
    out.push_str(&serde_json::to_string(key).expect("字符串序列化"));
    out.push(':');
}

/// 数字按 JS `JSON.stringify` 的格式输出（`1.0` → `1`、`1e+21`）
fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Object(map) => {
            out.push('{');
            for (i, (key, v)) in map.iter().enumerate() {
                write_key(out, i, key);
                write_value(out, v);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(out, v);
            }
            out.push(']');
        }
        Value::Number(n) => out.push_str(&fmt::num(n.as_f64().expect("JSON 数字"))),
        _ => out.push_str(&serde_json::to_string(value).expect("JSON 序列化")),
    }
}

/// 声明的字段按校验时的顺序输出（即原版 schema 顺序），不含外层括号
fn write_fields(out: &mut String, fields: &[(&str, Normalized)]) {
    for (i, (key, value)) in fields.iter().enumerate() {
        write_key(out, i, key);
        match value {
            Normalized::Value(v) => write_value(out, v),
            Normalized::Object(children) => {
                out.push('{');
                write_fields(out, children);
                out.push('}');
            }
        }
    }
}

/// 写给命令 stdin 的 JSON（相当于原版的 `JSON.stringify(context.data)`）：声明的字段在前，未声明的顶层键在后
pub fn stdin_json(data: &StatusJson) -> String {
    let mut out = String::from('{');
    write_fields(&mut out, &data.normalized);
    for (i, (key, value)) in data.extra.iter().enumerate() {
        write_key(&mut out, data.normalized.len() + i, key);
        write_value(&mut out, value);
    }
    out.push('}');
    out
}

/// Node 对信号的命名（Linux）；实时信号没有名字
fn signal_name(sig: i32) -> Option<&'static str> {
    const NAMES: [&str; 31] = [
        "SIGHUP",
        "SIGINT",
        "SIGQUIT",
        "SIGILL",
        "SIGTRAP",
        "SIGABRT",
        "SIGBUS",
        "SIGFPE",
        "SIGKILL",
        "SIGUSR1",
        "SIGSEGV",
        "SIGUSR2",
        "SIGPIPE",
        "SIGALRM",
        "SIGTERM",
        "SIGSTKFLT",
        "SIGCHLD",
        "SIGCONT",
        "SIGSTOP",
        "SIGTSTP",
        "SIGTTIN",
        "SIGTTOU",
        "SIGURG",
        "SIGXCPU",
        "SIGXFSZ",
        "SIGVTALRM",
        "SIGPROF",
        "SIGWINCH",
        "SIGIO",
        "SIGPWR",
        "SIGSYS",
    ];
    usize::try_from(sig).ok().and_then(|s| s.checked_sub(1)).and_then(|i| NAMES.get(i).copied())
}

/// 命令失败时的显示文本：被信号终止为 `[Signal: 名称]`，否则 `[Exit: 退出码]`
fn failure_text(status: ExitStatus) -> String {
    match status.signal() {
        Some(sig) => match signal_name(sig) {
            Some(name) => format!("[Signal: {name}]"),
            // 实时信号：Node 的 signal 为空串、status 为 null
            None => "[Exit: null]".to_string(),
        },
        None => format!("[Exit: {}]", status.code().expect("未被信号终止时有退出码")),
    }
}

/// custom-command 的显示文本（空串表示不显示）
pub fn render(item: &Item, data: &StatusJson, cwd: Option<&str>) -> String {
    let Some(command) = item.command_path.as_deref().filter(|c| !c.is_empty()) else {
        return String::new();
    };
    // Node 要求 timeout 为非负整数，否则在启动前报错
    let timeout_ms = item.timeout.unwrap_or(1000.0);
    if !(timeout_ms.is_finite() && timeout_ms >= 0.0 && timeout_ms.fract() == 0.0) {
        return "[错误]".to_string();
    }
    let timeout = (timeout_ms > 0.0).then(|| Duration::from_millis(timeout_ms.min(u64::MAX as f64) as u64));
    let input = stdin_json(data);
    let opts = sys::Options { input: Some(input.as_bytes()), max_stdout: Some(NODE_MAX_BUFFER), timeout, ..sys::Options::default() };
    let mut shell = Command::new("/bin/sh");
    shell.arg("-c").arg(command);
    if let Some(dir) = cwd {
        shell.current_dir(dir);
    }
    let captured = match sys::capture(&mut shell, &opts) {
        Ok(captured) => captured,
        Err(e) => {
            return match e.kind() {
                io::ErrorKind::TimedOut => "[超时]",
                io::ErrorKind::NotFound => "[命令未找到]",
                io::ErrorKind::PermissionDenied => "[权限不足]",
                _ => "[错误]",
            }
            .to_string();
        }
    };
    // 超过 maxBuffer 时原版抛出 ENOBUFS 错误，按信号或退出码显示（即使退出码为 0）
    if captured.overflowed || !captured.status.success() {
        return failure_text(captured.status);
    }
    let text = sys::lossy_text(captured.stdout);
    let mut output = js_trim(&text).to_string();
    if !item.preserve_colors() {
        output = ansi::visible_text(&output).into_owned();
    }
    if let Some(max) = item.max_width.filter(|m| *m != 0.0)
        && (output.encode_utf16().count() as f64) > max
    {
        output = format!("{}...", utf16_truncate(&output, max - 3.0));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::status;

    fn data(json: &str) -> StatusJson {
        status::parse_status(&serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn stdin_json_in_schema_order() {
        let d = data(
            r#"{"zzz_extra":{"keep":true,"n":1.0},"cwd":"/w","session_id":"s1","workspace":{"project_dir":"/w","added_dirs":["/x"],"current_dir":"/w"},"cost":{"total_cost_usd":"1.50","unknown":1,"total_duration_ms":" 12e3 "},"model":{"display_name":"Opus","id":"claude-opus","extra":1},"context_window":{"current_usage":{"input_tokens":"5","foo":2},"used_percentage":null},"rate_limits":{"five_hour":{"used_percentage":"42.5","resets_at":1700000000}},"vim":null,"hook_event_name":"Status"}"#,
        );
        assert_eq!(
            stdin_json(&d),
            r#"{"hook_event_name":"Status","session_id":"s1","cwd":"/w","model":{"id":"claude-opus","display_name":"Opus"},"workspace":{"current_dir":"/w","project_dir":"/w"},"cost":{"total_cost_usd":1.5,"total_duration_ms":12000},"context_window":{"current_usage":{"input_tokens":5},"used_percentage":null},"vim":null,"rate_limits":{"five_hour":{"used_percentage":42.5,"resets_at":1700000000}},"zzz_extra":{"keep":true,"n":1}}"#
        );
        assert_eq!(
            stdin_json(&data(r#"{"model":"opus","context_window":{"current_usage":7}}"#)),
            r#"{"model":"opus","context_window":{"current_usage":7}}"#
        );
    }

    /// 每一层的声明键都出现（输入顺序打乱）、带未知子键与多个未声明的顶层键；nullable 与联合类型的各分支各覆盖一次
    #[test]
    fn stdin_json_full_schema() {
        let full = r#"{"zz_extra":{"b":[1,2.5,{"y":1e21,"x":"s"}],"a":null},"rate_limits":{"seven_day_opus":{"resets_at":"1700000000","used_percentage":"12.5","junk":1},"seven_day_sonnet":{"used_percentage":0.1,"resets_at":1e3},"seven_day":{"resets_at":1700000001,"used_percentage":99},"five_hour":{"used_percentage":"42.50","resets_at":"0x10"},"other":{}},"worktree":{"original_branch":"main","original_cwd":"/o","branch":"feat","path":"/p","name":"n","x":1},"vim":{"mode":"NORMAL","x":2},"context_window":{"remaining_percentage":"60","used_percentage":40.0,"current_usage":{"cache_read_input_tokens":"4","cache_creation_input_tokens":3,"output_tokens":2.0,"input_tokens":" 1 ","x":0},"total_output_tokens":1e21,"total_input_tokens":"1e-7","context_window_size":200000,"extra":true},"cost":{"total_lines_removed":"5","total_lines_added":4,"total_api_duration_ms":"0b11","total_duration_ms":1.5,"total_cost_usd":"0.000001","x":"y"},"effort":{"level":"high","x":1},"output_style":{"name":"default","x":1},"version":"2.1.0","workspace":{"project_dir":"/p","current_dir":"/c","added_dirs":["/x"]},"model":{"display_name":"Opus","id":"claude-opus","x":1},"cwd":"/c","transcript_path":"/t.jsonl","session_id":"s","hook_event_name":"Status","aa_extra":1.0,"text":"\\u00e9\\u0001\"\\"}"#;
        let nulls = r#"{"model":"opus","effort":{"level":null},"context_window":{"context_window_size":null,"total_input_tokens":null,"total_output_tokens":null,"current_usage":null,"used_percentage":null,"remaining_percentage":null},"vim":null,"worktree":null,"rate_limits":{"seven_day_sonnet":null,"seven_day_opus":{"used_percentage":null,"resets_at":null}}}"#;
        let unions = r#"{"effort":null,"context_window":{"current_usage":"7"},"rate_limits":null}"#;
        assert_eq!(
            stdin_json(&data(full)),
            r#"{"hook_event_name":"Status","session_id":"s","transcript_path":"/t.jsonl","cwd":"/c","model":{"id":"claude-opus","display_name":"Opus"},"workspace":{"current_dir":"/c","project_dir":"/p"},"version":"2.1.0","output_style":{"name":"default"},"effort":{"level":"high"},"cost":{"total_cost_usd":0.000001,"total_duration_ms":1.5,"total_api_duration_ms":3,"total_lines_added":4,"total_lines_removed":5},"context_window":{"context_window_size":200000,"total_input_tokens":1e-7,"total_output_tokens":1e+21,"current_usage":{"input_tokens":1,"output_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":4},"used_percentage":40,"remaining_percentage":60},"vim":{"mode":"NORMAL"},"worktree":{"name":"n","path":"/p","branch":"feat","original_cwd":"/o","original_branch":"main"},"rate_limits":{"five_hour":{"used_percentage":42.5,"resets_at":16},"seven_day":{"used_percentage":99,"resets_at":1700000001},"seven_day_sonnet":{"used_percentage":0.1,"resets_at":1000},"seven_day_opus":{"used_percentage":12.5,"resets_at":1700000000}},"aa_extra":1,"text":"\\u00e9\\u0001\"\\","zz_extra":{"a":null,"b":[1,2.5,{"x":"s","y":1e+21}]}}"#
        );
        assert_eq!(
            stdin_json(&data(nulls)),
            r#"{"model":"opus","effort":{"level":null},"context_window":{"context_window_size":null,"total_input_tokens":null,"total_output_tokens":null,"current_usage":null,"used_percentage":null,"remaining_percentage":null},"vim":null,"worktree":null,"rate_limits":{"seven_day_sonnet":null,"seven_day_opus":{"used_percentage":null,"resets_at":null}}}"#
        );
        assert_eq!(stdin_json(&data(unions)), r#"{"effort":null,"context_window":{"current_usage":7},"rate_limits":null}"#);
        assert_eq!(stdin_json(&data(r#"{"context_window":null,"model":{}}"#)), r#"{"model":{},"context_window":null}"#);
    }

    fn run(json_item: &str) -> String {
        let it = crate::claude::widgets::testing::item(json_item);
        render(&it, &data(r#"{"session_id":"s1"}"#), None)
    }

    #[test]
    fn results() {
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf '  hello \\033[31mred\\033[0m \\n\\n'"}"#), "hello red");
        assert_eq!(
            run(r#"{"type":"custom-command","commandPath":"printf '\\033[31mx\\033[0m'","preserveColors":true}"#),
            "\x1b[31mx\x1b[0m"
        );
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"cat"}"#), r#"{"session_id":"s1"}"#);
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo err >&2; printf '  '"}"#), "");
        assert_eq!(run(r#"{"type":"custom-command"}"#), "");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo out; exit 3"}"#), "[Exit: 3]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"kill -9 $$"}"#), "[Signal: SIGKILL]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"kill -s 34 $$"}"#), "[Exit: null]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"sleep 2","timeout":100}"#), "[超时]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"(sleep 2 &); echo bg","timeout":200}"#), "[超时]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"yes; sleep 2","timeout":5000}"#), "[Signal: SIGTERM]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":1.5}"#), "[错误]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":-1}"#), "[错误]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":0}"#), "hi");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"head -c 1048576 /dev/zero | tr '\\0' a"}"#).len(), 1048576);
        assert_eq!(
            run(r#"{"type":"custom-command","commandPath":"head -c 1048577 /dev/zero | tr '\\0' a; sleep 1"}"#),
            "[Signal: SIGTERM]"
        );
    }

    /// 超时立即返回，忽略 SIGTERM 的 sh 与后台孙进程都被结束
    #[test]
    fn timeout_ends_process_group() {
        use crate::testing::{TempDir, read_line_when_ready, wait_stopped};
        let dir = TempDir::new("custom-command-timeout");
        let pid_file = dir.join("pid");
        let command = format!("trap '' TERM; (sleep 30 & echo $! > '{}'); sleep 30", pid_file.display());
        let started = std::time::Instant::now();
        let item = serde_json::json!({ "type": "custom-command", "commandPath": command, "timeout": 300 });
        assert_eq!(run(&item.to_string()), "[超时]");
        assert!(started.elapsed() < Duration::from_secs(2));
        wait_stopped(&read_line_when_ready(&pid_file));
    }

    #[test]
    fn max_width() {
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf abcdefghij","maxWidth":6}"#), "abc...");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf abcdef","maxWidth":6}"#), "abcdef");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf abcdef","maxWidth":2}"#), "...");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf '\\033[32m中文字符测试\\033[0m'","maxWidth":5}"#), "中文...");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"printf 'a😀bcdef'","maxWidth":5}"#), "a\u{FFFD}...");
        assert_eq!(
            run(r#"{"type":"custom-command","commandPath":"printf '\\033[31mredredred\\033[0m'","preserveColors":true,"maxWidth":12}"#),
            "\x1b[31mredr..."
        );
    }
}
