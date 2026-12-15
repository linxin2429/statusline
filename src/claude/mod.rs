// Claude Code 状态栏：读取 stdin 状态 JSON，按 ccstatusline 的 settings.json 渲染并输出。

pub mod ansi;
pub mod cache;
pub mod colors;
pub mod context;
pub mod fmt;
pub mod gradient;
pub mod hyperlink;
pub mod json;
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

use context::RenderContext;
use std::io::{self, Read, Write};
use std::path::PathBuf;

/// 读取全部字节，非法 UTF-8 替换为 U+FFFD
fn read_text(mut reader: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 读取 stdin；出错时报告原因，返回 None
fn read_stdin() -> Option<String> {
    read_text(io::stdin().lock()).inspect_err(|e| eprintln!("statusline: 读取 stdin 失败: {e}")).ok()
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

/// Claude Code 模式入口，`args` 不含程序名。返回退出码
pub fn run(mut args: Vec<String>) -> i32 {
    if let Err(e) = paths::init_home() {
        eprintln!("statusline: 无法确定主目录: {e}");
        return 1;
    }
    if let Some(i) = args.iter().position(|a| a == widgets::git::REVIEW_REFRESH_FLAG) {
        return widgets::git::refresh_review_cache_from_cli(&args[i + 1..]);
    }
    let settings_path = match args.iter().position(|a| a == "--config") {
        Some(i) => {
            let Some(path) = args.get(i + 1).filter(|p| !p.starts_with("--")).cloned() else {
                eprintln!("statusline: --config 需要配置文件路径");
                return 1;
            };
            args.drain(i..i + 2);
            match paths::absolute(&PathBuf::from(path)) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("statusline: 无法解析配置路径: {e}");
                    return 1;
                }
            }
        }
        None => paths::default_settings_path(),
    };
    let stdin_is_tty = crate::sys::is_tty(0);
    if args.iter().any(|a| a == "--hook") {
        if stdin_is_tty {
            return 0;
        }
        let Some(input) = read_stdin() else {
            return 1;
        };
        return match skills::handle_hook_input(&input) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("statusline: 记录技能调用失败: {e}");
                1
            }
        };
    }
    if stdin_is_tty {
        eprintln!(
            "statusline 是 Claude Code 的状态栏命令，从 stdin 读取状态 JSON。编辑配置请运行 ccstatusline-zh（配置文件: {}）",
            settings_path.display()
        );
        return 1;
    }
    let Some(input) = read_stdin() else {
        return 1;
    };
    if fmt::js_trim(&input).is_empty() {
        eprintln!("statusline: stdin 没有输入");
        return 1;
    }
    let raw: serde_json::Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("statusline: stdin 不是有效的 JSON: {e}");
            return 1;
        }
    };
    drop(input);
    let data = match status::parse_status(&raw) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("statusline: stdin 状态 JSON 格式无效: {e}");
            return 1;
        }
    };
    drop(raw);
    let loaded = settings::load_settings(&settings_path);
    let ctx = RenderContext::new(&data, &loaded.settings, terminal::detect_width(), crate::sys::now_ms(), paths::cache_dir());
    let lines = match render::render_lines(&ctx) {
        Ok(lines) => lines,
        Err(e) => {
            eprintln!("statusline: {e}");
            return 1;
        }
    };
    let out = compose_output(&lines, loaded.error.is_some(), &ctx.colors);
    let mut stdout = io::stdout().lock();
    if let Err(e) = stdout.write_all(out.as_bytes()).and_then(|()| stdout.flush())
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("statusline: 写入 stdout 失败: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::render;
    use super::widgets::testing::Fixture;

    fn lines(settings: &str) -> Vec<String> {
        let f = Fixture::with_settings("{}", settings);
        render::render_lines(&f.ctx()).unwrap()
    }

    fn visible(settings: &str) -> Vec<String> {
        lines(settings).iter().map(|l| super::ansi::visible_text(l).into_owned()).collect()
    }

    fn text(id: &str, s: &str) -> String {
        format!(r#"{{"id":"{id}","type":"custom-text","customText":"{s}"}}"#)
    }

    #[test]
    fn separators_and_colors() {
        let s = format!(r#"{{"colorLevel":0,"lines":[[{},{{"id":"s","type":"separator"}},{}],[]]}}"#, text("a", "A"), text("b", "B"));
        assert_eq!(lines(&s), vec!["A | B"]);
        let s = format!(r#"{{"lines":[[{},{{"id":"s","type":"separator"}},{}]]}}"#, text("a", "A"), text("b", "B"));
        assert_eq!(lines(&s), vec!["\x1b[38;5;188mA\x1b[39m | \x1b[38;5;188mB\x1b[39m"]);
        // 前面没有内容的分隔符与结尾的分隔符不输出
        let s =
            format!(r#"{{"colorLevel":0,"lines":[[{{"id":"s","type":"separator"}},{},{{"id":"t","type":"separator"}}]]}}"#, text("a", "A"));
        assert_eq!(lines(&s), vec!["A"]);
    }

    #[test]
    fn default_separator_padding_and_merge() {
        let s = format!(
            r#"{{"colorLevel":0,"defaultSeparator":"|","defaultPadding":" ","lines":[[{},{},{}]]}}"#,
            text("a", "A").replace('}', r#","merge":"no-padding"}"#),
            text("b", "B"),
            text("c", "C")
        );
        assert_eq!(lines(&s), vec![" AB  |  C "]);
    }

    #[test]
    fn flex_and_truncate() {
        let s = format!(
            r#"{{"colorLevel":0,"flexMode":"full","lines":[[{},{{"id":"f","type":"flex-separator"}},{}]]}}"#,
            text("a", "A"),
            text("b", "B")
        );
        let mut f = Fixture::with_settings("{}", &s);
        f.terminal_width = Some(16);
        assert_eq!(render::render_lines(&f.ctx()).unwrap(), vec!["A        B"]);
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}]]}}"#, text("a", &"x".repeat(80)));
        f = Fixture::with_settings("{}", &s);
        f.terminal_width = Some(60);
        assert_eq!(render::render_lines(&f.ctx()).unwrap(), vec![format!("{}...", "x".repeat(17))]);
        f.terminal_width = None;
        assert_eq!(render::render_lines(&f.ctx()).unwrap()[0].len(), 80);
    }

    #[test]
    fn minimalist_and_empty_lines() {
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}],[{}],[]]}}"#, text("a", ""), text("b", "B"));
        assert_eq!(lines(&s), vec!["B"]);
        // 按 JS trim 判断空行：只含 U+FEFF 的行不输出，只含 U+0085 的行输出
        let s = format!(r#"{{"colorLevel":0,"lines":[[{}],[{}]]}}"#, text("a", "\u{FEFF}"), text("b", "\u{85}"));
        assert_eq!(lines(&s), vec!["\u{85}"]);
    }

    #[test]
    fn powerline_theme_and_caps() {
        let s = format!(
            r#"{{"colorLevel":1,"powerline":{{"enabled":true,"theme":"nord","startCaps":["<"],"endCaps":[">"]}},"lines":[[{},{}]]}}"#,
            text("a", "A"),
            text("b", "B")
        );
        let out = &lines(&s)[0];
        assert_eq!(super::ansi::visible_text(out), "<A\u{E0B0}B>");
        assert!(out.starts_with("\x1b[96m<\x1b[39m\x1b[30m\x1b[106mA"));
    }

    #[test]
    fn powerline_separator_index_continues_across_lines() {
        let s = format!(
            r#"{{"colorLevel":0,"powerline":{{"enabled":true,"separators":["1","2","3"]}},"lines":[[{},{}],[{},{}]]}}"#,
            text("a", "A"),
            text("b", "B"),
            text("c", "C"),
            text("d", "D")
        );
        assert_eq!(visible(&s), vec!["A1B", "C2D"]);
    }

    #[test]
    fn powerline_auto_align_pads_columns() {
        let s = format!(
            r#"{{"colorLevel":0,"powerline":{{"enabled":true,"separators":["|"],"autoAlign":true}},"lines":[[{},{}],[{},{}]]}}"#,
            text("a", "AAAA"),
            text("b", "B"),
            text("c", "C"),
            text("d", "DD")
        );
        assert_eq!(visible(&s), vec!["AAAA|B ", "C   |DD"]);
    }

    #[test]
    fn inherit_separator_colors_and_overrides() {
        let s = format!(
            r#"{{"colorLevel":1,"inheritSeparatorColors":true,"lines":[[{},{{"id":"s","type":"separator"}},{}]]}}"#,
            text("a", "A").replace('}', r#","color":"red"}"#),
            text("b", "B")
        );
        assert_eq!(lines(&s), vec!["\x1b[31mA\x1b[39m\x1b[31m | \x1b[39m\x1b[37mB\x1b[39m"]);
        let s = format!(
            r#"{{"colorLevel":1,"overrideForegroundColor":"yellow","overrideBackgroundColor":"bgBlue","lines":[[{}]]}}"#,
            text("a", "A")
        );
        assert_eq!(lines(&s), vec!["\x1b[44m\x1b[33mA\x1b[39m\x1b[49m"]);
        let s = format!(r#"{{"colorLevel":1,"globalBold":true,"lines":[[{}]]}}"#, text("a", "A").replace('}', r#","dim":"parens"}"#));
        assert_eq!(lines(&s), vec!["\x1b[1m\x1b[37mA\x1b[39m\x1b[22m"]);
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

    #[test]
    fn gradient_override() {
        let s = format!(r#"{{"colorLevel":3,"overrideForegroundColor":"gradient:ff0000,0000ff","lines":[[{}]]}}"#, text("a", "AB"));
        assert_eq!(lines(&s), vec!["\x1b[38;2;255;0;0mA\x1b[38;2;0;0;255mB\x1b[39m"]);
    }
}
