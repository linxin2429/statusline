// custom-command：用 `/bin/sh -c` 运行命令，stdin 写入规范化后的状态 JSON，按 Node execSync 的语义处理
// 超时（到进程退出且 stdout EOF 为止，SIGTERM）、1 MiB 输出上限、退出码与信号。stderr 丢弃。

use super::{js_trim, utf16_truncate};
use crate::claude::ansi;
use crate::claude::settings::Item;
use crate::claude::status::StatusJson;
use serde_json::{Map, Value};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// execSync 默认的 maxBuffer
const MAX_BUFFER: usize = 1024 * 1024;

/// 状态 JSON 中声明的键及其子键顺序（原版按 zod schema 顺序序列化）
struct Node {
    key: &'static str,
    children: &'static [Node],
}

const fn leaf(key: &'static str) -> Node {
    Node { key, children: &[] }
}

const PERIOD: &[Node] = &[leaf("used_percentage"), leaf("resets_at")];

const SCHEMA: &[Node] = &[
    leaf("hook_event_name"),
    leaf("session_id"),
    leaf("transcript_path"),
    leaf("cwd"),
    Node { key: "model", children: &[leaf("id"), leaf("display_name")] },
    Node { key: "workspace", children: &[leaf("current_dir"), leaf("project_dir")] },
    leaf("version"),
    Node { key: "output_style", children: &[leaf("name")] },
    Node { key: "effort", children: &[leaf("level")] },
    Node {
        key: "cost",
        children: &[
            leaf("total_cost_usd"),
            leaf("total_duration_ms"),
            leaf("total_api_duration_ms"),
            leaf("total_lines_added"),
            leaf("total_lines_removed"),
        ],
    },
    Node {
        key: "context_window",
        children: &[
            leaf("context_window_size"),
            leaf("total_input_tokens"),
            leaf("total_output_tokens"),
            Node {
                key: "current_usage",
                children: &[
                    leaf("input_tokens"),
                    leaf("output_tokens"),
                    leaf("cache_creation_input_tokens"),
                    leaf("cache_read_input_tokens"),
                ],
            },
            leaf("used_percentage"),
            leaf("remaining_percentage"),
        ],
    },
    Node { key: "vim", children: &[leaf("mode")] },
    Node { key: "worktree", children: &[leaf("name"), leaf("path"), leaf("branch"), leaf("original_cwd"), leaf("original_branch")] },
    Node {
        key: "rate_limits",
        children: &[
            Node { key: "five_hour", children: PERIOD },
            Node { key: "seven_day", children: PERIOD },
            Node { key: "seven_day_sonnet", children: PERIOD },
            Node { key: "seven_day_opus", children: PERIOD },
        ],
    },
];

fn write_key(out: &mut String, first: &mut bool, key: &str) {
    if !*first {
        out.push(',');
    }
    *first = false;
    out.push_str(&serde_json::to_string(key).expect("字符串序列化"));
    out.push(':');
}

/// JS `JSON.stringify` 的数字格式：最短往返表示，指数小于 -6 或不小于 21 时用科学计数法（`1e+21`）
fn js_number(x: f64) -> String {
    if x == 0.0 {
        return "0".to_string();
    }
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').expect("LowerExp 含 e");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().expect("指数") + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(-n as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        let frac = if k == 1 { String::new() } else { format!(".{}", &digits[1..]) };
        format!("{}{frac}e{sign}{}", &digits[..1], e.abs())
    };
    if x < 0.0 { format!("-{body}") } else { body }
}

/// 数字按 JS 格式输出（`1.0` → `1`），声明的子对象按 schema 顺序
fn write_value(out: &mut String, value: &Value, children: &[Node]) {
    match value {
        Value::Object(map) if !children.is_empty() => write_object(out, map, children, false),
        Value::Object(map) => write_object(out, map, &[], true),
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(out, v, &[]);
            }
            out.push(']');
        }
        Value::Number(n) => out.push_str(&js_number(n.as_f64().expect("JSON 数字"))),
        _ => out.push_str(&serde_json::to_string(value).expect("JSON 序列化")),
    }
}

/// 声明的键按 schema 顺序输出；`extra` 为真时其余键追加在后面（只有顶层保留未声明的键）
fn write_object(out: &mut String, map: &Map<String, Value>, schema: &[Node], extra: bool) {
    out.push('{');
    let mut first = true;
    for node in schema {
        if let Some(v) = map.get(node.key) {
            write_key(out, &mut first, node.key);
            write_value(out, v, node.children);
        }
    }
    if extra {
        for (k, v) in map {
            if !schema.iter().any(|n| n.key == k) {
                write_key(out, &mut first, k);
                write_value(out, v, &[]);
            }
        }
    }
    out.push('}');
}

/// 写给命令 stdin 的 JSON（相当于原版的 `JSON.stringify(context.data)`）
pub fn stdin_json(data: &StatusJson) -> String {
    let mut out = String::new();
    write_object(&mut out, &data.normalized, SCHEMA, true);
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

enum Outcome {
    Exited {
        status: ExitStatus,
        stdout: Vec<u8>,
    },
    /// stdout 超过 maxBuffer，已 SIGTERM
    Overflowed(ExitStatus),
    TimedOut,
}

fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open 只创建引用该进程的 fd；成功时 fd 归调用方所有
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd 是刚创建、未被其他对象持有的有效 fd
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: 只修改本进程持有的管道 fd 的标志
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn terminate(pid: u32) {
    // SAFETY: 向自己启动、尚未回收的子进程发送信号
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

/// 运行 `/bin/sh -c <command>`：写完 stdin 后关闭，收集 stdout 直到 EOF 并等待退出。
/// timeout 为 None 时不限时；超时向 sh 发 SIGTERM 并立即返回（不等待孙进程）。
fn execute(command: &str, input: &[u8], timeout: Option<Duration>) -> io::Result<Outcome> {
    let mut child =
        Command::new("/bin/sh").arg("-c").arg(command).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let deadline = timeout.map(|t| Instant::now() + t);
    let pid = child.id();
    let pidfd = pidfd_open(pid)?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    if let Some(s) = &stdin {
        set_nonblocking(s.as_raw_fd())?;
    }
    let mut written = 0;
    if input.is_empty() {
        stdin = None;
    }
    let mut out = Vec::new();
    let mut overflowed = false;
    let mut status: Option<ExitStatus> = None;
    let mut buf = [0u8; 8192];
    while stdout.is_some() || status.is_none() {
        let wait_ms = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    terminate(pid);
                    return Ok(Outcome::TimedOut);
                }
                (d - now).as_millis().min(i32::MAX as u128) as i32 + 1
            }
            None => -1,
        };
        let mut fds = Vec::with_capacity(3);
        if let Some(s) = &stdout {
            fds.push(libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        if status.is_none() {
            fds.push(libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        if let Some(s) = &stdin {
            fds.push(libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLOUT, revents: 0 });
        }
        // SAFETY: fds 是有效的 pollfd 数组
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        for p in &fds {
            if p.revents == 0 {
                continue;
            }
            if stdout.as_ref().is_some_and(|s| s.as_raw_fd() == p.fd) {
                let n = stdout.as_mut().expect("stdout 已打开").read(&mut buf)?;
                if n == 0 {
                    stdout = None;
                } else {
                    out.extend_from_slice(&buf[..n]);
                    if out.len() > MAX_BUFFER {
                        // 超过 maxBuffer：与 Node 相同，SIGTERM 结束 sh，结果按其退出方式报告
                        terminate(pid);
                        stdout = None;
                        out = Vec::new();
                        overflowed = true;
                    }
                }
            } else if p.fd == pidfd.as_raw_fd() {
                status = Some(child.wait()?);
            } else if let Some(s) = &mut stdin {
                match s.write(&input[written..]) {
                    Ok(n) => written += n,
                    // 命令不读 stdin 就退出
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => written = input.len(),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                if written >= input.len() {
                    stdin = None;
                }
            }
        }
    }
    let status = status.expect("已退出");
    Ok(if overflowed { Outcome::Overflowed(status) } else { Outcome::Exited { status, stdout: out } })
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
pub fn render(item: &Item, data: &StatusJson) -> String {
    let Some(command) = item.command_path.as_deref().filter(|c| !c.is_empty()) else {
        return String::new();
    };
    // Node 要求 timeout 为非负整数，否则在启动前报错
    let timeout_ms = item.timeout.unwrap_or(1000.0);
    if !(timeout_ms.is_finite() && timeout_ms >= 0.0 && timeout_ms.fract() == 0.0) {
        return "[错误]".to_string();
    }
    let timeout = (timeout_ms > 0.0).then(|| Duration::from_millis(timeout_ms.min(u64::MAX as f64) as u64));
    let outcome = match execute(command, stdin_json(data).as_bytes(), timeout) {
        Ok(o) => o,
        Err(e) => {
            return match e.kind() {
                io::ErrorKind::NotFound => "[命令未找到]",
                io::ErrorKind::PermissionDenied => "[权限不足]",
                _ => "[错误]",
            }
            .to_string();
        }
    };
    let (status, stdout) = match outcome {
        Outcome::TimedOut => return "[超时]".to_string(),
        // 原版此时抛出 ENOBUFS 错误，按信号或退出码显示（即使退出码为 0）
        Outcome::Overflowed(status) => return failure_text(status),
        Outcome::Exited { status, stdout } => (status, stdout),
    };
    if !status.success() {
        return failure_text(status);
    }
    let text = String::from_utf8_lossy(&stdout);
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

    #[test]
    fn js_numbers() {
        let cases = [
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (-0.0, "0"),
            (1e20, "100000000000000000000"),
            (5e-324, "5e-324"),
            (0.1, "0.1"),
            (2.5, "2.5"),
            (-1.25e-5, "-0.0000125"),
            (1.5e300, "1.5e+300"),
            (123.456, "123.456"),
        ];
        for (x, s) in cases {
            assert_eq!(js_number(x), s);
        }
    }

    fn run(json_item: &str) -> String {
        let it = crate::claude::widgets::testing::item(json_item);
        render(&it, &data(r#"{"session_id":"s1"}"#))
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
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":1.5}"#), "[错误]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":-1}"#), "[错误]");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"echo hi","timeout":0}"#), "hi");
        assert_eq!(run(r#"{"type":"custom-command","commandPath":"head -c 1048576 /dev/zero | tr '\\0' a"}"#).len(), 1048576);
        assert_eq!(
            run(r#"{"type":"custom-command","commandPath":"head -c 1048577 /dev/zero | tr '\\0' a; sleep 1"}"#),
            "[Signal: SIGTERM]"
        );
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
