// Claude Code 状态栏：读取 stdin 状态 JSON，按 ccstatusline 的 settings.json 渲染并输出。

pub mod ansi;
pub mod cache;
pub mod colors;
pub mod context;
pub mod fmt;
pub mod gradient;
pub mod hyperlink;
pub mod json;
pub mod json_check;
pub mod jsonl;
pub mod paths;
pub mod render;
pub mod settings;
pub mod skills;
pub mod status;
pub mod terminal;
pub mod time;
pub mod widgets;
pub mod width;

use crate::sys;
use context::RenderContext;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// 命令行决定的运行方式
#[derive(Debug, PartialEq)]
enum Mode {
    /// git-review 后台刷新子进程，带刷新标志之后的参数
    RefreshReview(Vec<String>),
    Version,
    /// Claude Code hook：记录技能调用
    Hook,
    /// 渲染状态栏；`config` 是 `--config` 给出的配置路径（尚未解析为绝对路径）
    Render {
        config: Option<PathBuf>,
    },
}

/// 按原版的检查顺序解析参数（不含程序名）：内部刷新标志、`--version`、`--config`、`--hook`，
/// 所以 hook 模式同样校验 `--config`。参数含路径，替换无效字节会读错文件，所以非 UTF-8 参数直接报错
fn parse_args(args: Vec<OsString>) -> Result<Mode, String> {
    let mut args = args
        .into_iter()
        .map(|arg| arg.into_string().map_err(|arg| format!("参数不是有效的 UTF-8: {}", arg.to_string_lossy())))
        .collect::<Result<Vec<String>, String>>()?;
    if let Some(i) = args.iter().position(|a| a == widgets::git::REVIEW_REFRESH_FLAG) {
        return Ok(Mode::RefreshReview(args.split_off(i + 1)));
    }
    if args.iter().any(|a| a == "--version") {
        return Ok(Mode::Version);
    }
    let config = match args.iter().position(|a| a == "--config") {
        Some(i) => Some(args.get(i + 1).filter(|p| !p.starts_with("--")).ok_or("--config 需要配置文件路径")?.into()),
        None => None,
    };
    if args.iter().any(|a| a == "--hook") {
        return Ok(Mode::Hook);
    }
    Ok(Mode::Render { config })
}

/// Claude Code 模式入口
pub fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1).collect()).and_then(run) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("statusline: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mode: Mode) -> Result<ExitCode, String> {
    // --version 不读写任何文件，主目录无效时也能输出
    let init_home = || paths::init_home().map_err(|e| format!("无法确定主目录: {e}"));
    match mode {
        Mode::Version => println!("{}", env!("CARGO_PKG_VERSION")),
        Mode::RefreshReview(args) => {
            init_home()?;
            return Ok(widgets::git::refresh_from_cli(&args));
        }
        Mode::Hook => {
            init_home()?;
            hook()?;
        }
        Mode::Render { config } => {
            init_home()?;
            let settings = match config {
                Some(path) => paths::absolute(&path).map_err(|e| format!("无法解析配置路径: {e}"))?,
                None => paths::default_settings_path(),
            };
            write_stdout(&render(&settings)?)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// 读取全部字节，非法 UTF-8 替换为 U+FFFD
fn read_text(mut reader: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_stdin() -> Result<String, String> {
    read_text(io::stdin().lock()).map_err(|e| format!("读取 stdin 失败: {e}"))
}

/// hook 模式：stdin 是 hook 事件 JSON；stdin 是终端时什么也不做
fn hook() -> Result<(), String> {
    if sys::is_tty(0) {
        return Ok(());
    }
    let input = read_stdin()?;
    skills::handle_hook_input(&input).map_err(|e| format!("记录技能调用失败: {e}"))
}

/// 渲染模式：校验 stdin 状态 JSON、加载配置并渲染，返回要写到 stdout 的全部内容
fn render(settings_path: &Path) -> Result<String, String> {
    if sys::is_tty(0) {
        return Err(format!(
            "这是 Claude Code 的状态栏命令，从 stdin 读取状态 JSON。编辑配置请运行 ccstatusline-zh（配置文件: {}）",
            settings_path.display()
        ));
    }
    let input = read_stdin()?;
    if fmt::js_trim(&input).is_empty() {
        return Err("stdin 没有输入".into());
    }
    let raw: serde_json::Value = serde_json::from_str(&input).map_err(|e| format!("stdin 不是有效的 JSON: {e}"))?;
    drop(input);
    let data = status::parse_status(&raw).map_err(|e| format!("stdin 状态 JSON 格式无效: {e}"))?;
    drop(raw);
    let loaded = settings::load_settings(settings_path);
    let ctx = RenderContext::new(&data, &loaded.settings, terminal::detect_width(), sys::now_ms(), paths::cache_dir());
    let lines = render::render_lines(&ctx).map_err(|e| e.to_string())?;
    Ok(compose_output(&lines, loaded.error.is_some(), &ctx.colors))
}

/// 写入 stdout；读端已关闭（Claude Code 不再等待输出）不算失败
fn write_stdout(out: &str) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(out.as_bytes()).and_then(|()| stdout.flush()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(format!("写入 stdout 失败: {e}")),
        _ => Ok(()),
    }
}

/// 输出行：前缀 `ESC[0m` 重置终端状态，空格换成 NBSP（Claude Code 会压缩普通空格）
fn output_line(line: &str) -> String {
    format!("\x1b[0m{}\n", line.replace(' ', "\u{a0}"))
}

/// 最终 stdout：配置加载失败时在第一行前加红色 `⚠ invalid config | `（没有任何行时单独输出徽标）
fn compose_output(lines: &[String], config_error: bool, colors: &colors::Colors) -> String {
    let badge = || colors.apply("⚠ invalid config", colors::Style { fg: Some("red"), ..Default::default() });
    let mut out = String::new();
    match (config_error, lines.split_first()) {
        (true, Some((first, rest))) => {
            out.push_str(&output_line(&format!("{} | {first}", badge())));
            rest.iter().for_each(|l| out.push_str(&output_line(l)));
        }
        (true, None) => out.push_str(&output_line(&badge())),
        (false, _) => lines.iter().for_each(|l| out.push_str(&output_line(l))),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Mode, parse_args};
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    fn parse(args: &[&str]) -> Result<Mode, String> {
        parse_args(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn argument_precedence() {
        let render = |config: Option<&str>| Ok(Mode::Render { config: config.map(Into::into) });
        assert_eq!(parse(&[]), render(None));
        assert_eq!(parse(&["--config", "a.json"]), render(Some("a.json")));
        // 内部刷新标志最先检查，其后的参数原样交给刷新进程
        assert_eq!(
            parse(&["--version", "--internal-refresh-git-review-cache", "/w", "checks", "branch:main"]),
            Ok(Mode::RefreshReview(vec!["/w".into(), "checks".into(), "branch:main".into()]))
        );
        assert_eq!(parse(&["--internal-refresh-git-review-cache"]), Ok(Mode::RefreshReview(Vec::new())));
        // --version 早于 --config 校验，不需要主目录
        assert_eq!(parse(&["--config", "--version"]), Ok(Mode::Version));
        assert_eq!(parse(&["--config"]), Err("--config 需要配置文件路径".into()));
        assert_eq!(parse(&["--config", "--hook"]), Err("--config 需要配置文件路径".into()));
        // hook 模式同样先校验 --config
        assert_eq!(parse(&["--hook", "--config"]), Err("--config 需要配置文件路径".into()));
        assert_eq!(parse(&["--hook", "--config", "a.json"]), Ok(Mode::Hook));
        let bad = OsString::from_vec(b"a\xffb".to_vec());
        assert_eq!(parse_args(vec!["--version".into(), bad]), Err("参数不是有效的 UTF-8: a\u{FFFD}b".into()));
    }

    #[test]
    fn output_framing_and_badge() {
        let c = super::colors::Colors::new(2);
        let lines = vec!["a b".to_string(), "c".to_string()];
        assert_eq!(super::compose_output(&lines, false, &c), "\x1b[0ma\u{a0}b\n\x1b[0mc\n");
        assert_eq!(
            super::compose_output(&lines, true, &c),
            "\x1b[0m\x1b[38;5;160m⚠\u{a0}invalid\u{a0}config\x1b[39m\u{a0}|\u{a0}a\u{a0}b\n\x1b[0mc\n"
        );
        assert_eq!(super::compose_output(&[], true, &c), "\x1b[0m\x1b[38;5;160m⚠\u{a0}invalid\u{a0}config\x1b[39m\n");
    }

    #[test]
    fn read_error_is_reported() {
        struct Failing;
        impl std::io::Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        assert_eq!(super::read_text(Failing).unwrap_err().to_string(), "boom");
        assert_eq!(super::read_text(&b"a\xffb"[..]).unwrap(), "a\u{FFFD}b");
    }
}
