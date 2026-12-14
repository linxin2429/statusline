// jj 组：所有 jj-* 类型（Jujutsu 仓库信息）。功能参考 docs/ccstatusline/08。
// 原版每个 widget 都重新执行 `jj root` 和自身命令；同一次渲染内输出不变，这里按命令缓存，
// 最多启动 6 个 jj 进程。jj 不设超时（与原版一致），stdout 超过 1 MiB 按失败处理（Node maxBuffer）。

use std::cell::OnceCell;
use std::io::Read;
use std::process::{Command, Stdio};

use crate::claude::context::{RenderContext, WidgetResult};
use crate::claude::fmt;
use crate::claude::settings::Item;
use crate::claude::widgets::common;

/// Node `execFileSync` 默认 maxBuffer：stdout 超过此字节数即失败
const MAX_BUFFER: usize = 1024 * 1024;

const WORKSPACE_TEMPLATE: &str = "if(target.current_working_copy(), name ++ \"\n\")";

/// 本组用到的 jj 命令；数组下标即 [`State::outputs`] 的槽位
#[derive(Clone, Copy)]
enum Cmd {
    Root,
    Bookmarks,
    Workspace,
    Description,
    Revision,
}

impl Cmd {
    fn args(self) -> &'static [&'static str] {
        match self {
            Cmd::Root => &["root"],
            Cmd::Bookmarks => &["log", "--no-graph", "-r", "heads(::@ & bookmarks())", "--template", "bookmarks"],
            Cmd::Workspace => &["workspace", "list", "--template", WORKSPACE_TEMPLATE],
            Cmd::Description => &["log", "--no-graph", "-r", "@", "-T", "description.first_line()"],
            Cmd::Revision => &["log", "--no-graph", "-r", "@", "-T", "change_id.shortest()"],
        }
    }
}

const DIFF_ARGS: &[&str] = &["diff", "--stat"];

/// `jj diff --stat` 的两种解析结果（原版 jj-changes 与 jj-insertions/deletions 用法不同）
#[derive(Clone, Debug, Default, PartialEq)]
struct DiffCounts {
    /// jj-changes：只看最后一行，数字与单词间正好一个空格
    summary: (String, String),
    /// jj-insertions / jj-deletions：整个输出中第一个匹配，中间可有任意 JS 空白
    anywhere: (String, String),
}

/// 本次渲染内的 jj 命令输出缓存：值为 trimEnd 后的 stdout，命令失败为 None
#[derive(Default)]
pub struct State {
    outputs: [OnceCell<Option<String>>; 5],
    diff: OnceCell<DiffCounts>,
}

impl State {
    fn output(&self, cmd: Cmd, ctx: &RenderContext) -> Option<&str> {
        self.outputs[cmd as usize].get_or_init(|| run_jj(cmd.args(), resolve_cwd(ctx))).as_deref()
    }

    /// `runJjArgs(args, ctx)`（allowEmpty 为假）：空输出也算失败
    fn non_empty(&self, cmd: Cmd, ctx: &RenderContext) -> Option<&str> {
        self.output(cmd, ctx).filter(|s| !s.is_empty())
    }

    fn diff(&self, ctx: &RenderContext) -> &DiffCounts {
        self.diff.get_or_init(|| {
            let stat = run_jj(DIFF_ARGS, resolve_cwd(ctx)).unwrap_or_default();
            parse_diff(&stat)
        })
    }
}

pub fn render(item: &Item, ctx: &RenderContext) -> WidgetResult {
    let hide = item.metadata_flag("hideNoJj");
    let or_hidden = |text: &str| if hide { String::new() } else { text.to_string() };
    let st = &ctx.jj;
    // 所有 jj widget 都先确认在 jj 仓库内
    let in_repo = st.non_empty(Cmd::Root, ctx).is_some();
    let out = match item.widget_type.as_str() {
        "jj-bookmarks" => {
            if !in_repo {
                return Ok(or_hidden("🔖 无 JJ"));
            }
            let prefix = common::symbol_prefix(item, "🔖");
            match st.non_empty(Cmd::Bookmarks, ctx).and_then(join_bookmarks) {
                Some(b) if item.raw_value() => b,
                Some(b) => format!("{prefix}{b}"),
                None => or_hidden(&format!("{prefix}(none)")),
            }
        }
        "jj-workspace" => {
            if !in_repo {
                return Ok(or_hidden("◆ 无 JJ"));
            }
            match st.non_empty(Cmd::Workspace, ctx).and_then(first_workspace) {
                Some(w) if item.raw_value() => w.to_string(),
                Some(w) => format!("{}{w}", common::symbol_prefix(item, "◆")),
                None => or_hidden("◆ 无 JJ"),
            }
        }
        "jj-root-dir" => match st.non_empty(Cmd::Root, ctx) {
            Some(root) => root_dir_name(root).to_string(),
            None => or_hidden("无 JJ"),
        },
        "jj-changes" | "jj-insertions" | "jj-deletions" => {
            if !in_repo {
                return Ok(or_hidden("(无 JJ)"));
            }
            let d = st.diff(ctx);
            match item.widget_type.as_str() {
                "jj-changes" => format!("(+{},-{})", d.summary.0, d.summary.1),
                "jj-insertions" => format!("+{}", d.anywhere.0),
                _ => format!("-{}", d.anywhere.1),
            }
        }
        "jj-description" => {
            if !in_repo {
                return Ok(or_hidden("无 JJ"));
            }
            // allowEmpty：空描述显示占位文字，不受 hideNoJj 影响
            match st.output(Cmd::Description, ctx) {
                Some("") => "(无描述)".to_string(),
                Some(d) => d.to_string(),
                None => or_hidden("无 JJ"),
            }
        }
        "jj-revision" => {
            if !in_repo {
                return Ok(or_hidden("\u{F1FA} no jj"));
            }
            match st.non_empty(Cmd::Revision, ctx) {
                Some(id) if item.raw_value() => id.to_string(),
                Some(id) => format!("\u{F1FA} {id}"),
                None => or_hidden("\u{F1FA} no jj"),
            }
        }
        _ => String::new(),
    };
    Ok(out)
}

/// JS `\s` / `trim()` 的空白集合（与 Rust `char::is_whitespace` 不同：含 U+FEFF，不含 U+0085）
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `resolveGitCwd`：cwd、workspace.current_dir、workspace.project_dir 中第一个 trim 后非空的原字符串
fn resolve_cwd<'a>(ctx: &RenderContext<'a>) -> Option<&'a str> {
    let d = ctx.data;
    let ws = d.workspace.as_ref();
    [d.cwd.as_deref(), ws.and_then(|w| w.current_dir.as_deref()), ws.and_then(|w| w.project_dir.as_deref())]
        .into_iter()
        .flatten()
        .find(|c| !js_trim(c).is_empty())
}

/// 执行 `jj <args>`：stderr 丢弃、不设超时；启动失败、非 0 退出、被信号终止或 stdout 超过 maxBuffer 时为 None。
/// 成功时返回 UTF-8 有损解码并去掉末尾 JS 空白的 stdout。
fn run_jj(args: &[&str], cwd: Option<&str>) -> Option<String> {
    run_capped("jj", args, cwd)
}

fn run_capped(program: &str, args: &[&str], cwd: Option<&str>) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().ok()?;
    let mut buf = Vec::new();
    let read = child.stdout.take().expect("stdout 已设为管道").take(MAX_BUFFER as u64 + 1).read_to_end(&mut buf);
    if read.is_err() || buf.len() > MAX_BUFFER {
        // 与 Node 一致：超出 maxBuffer 时结束子进程，按失败处理
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() {
        return None;
    }
    // 合法 UTF-8 时原地转换，避免大输出（如 diff --stat）再复制一份
    let mut text = String::from_utf8(buf).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    text.truncate(text.trim_end_matches(is_js_space).len());
    Some(text)
}

/// `output.split(/\s+/).filter(Boolean).join(", ")`，没有书签为 None
fn join_bookmarks(output: &str) -> Option<String> {
    let names: Vec<&str> = output.split(is_js_space).filter(|s| !s.is_empty()).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// 第一行 trim 后非空的工作区名
fn first_workspace(output: &str) -> Option<&str> {
    output.split('\n').map(js_trim).find(|s| !s.is_empty())
}

/// 根目录最后一段：去掉末尾的 `/`、`\`，取最后一个非空段；没有时用去尾后的串（为空则用原串）
fn root_dir_name(root: &str) -> &str {
    let trimmed = root.trim_end_matches(['/', '\\']);
    let normalized = if trimmed.is_empty() { root } else { trimmed };
    normalized.split(['/', '\\']).rfind(|s| !s.is_empty()).unwrap_or(normalized)
}

/// 正则 `(\d+)<sep>word` 第一个匹配的数字（parseInt 后按 JS 数字输出），没有匹配为 "0"。
/// `\d+` 贪婪且后面必须是分隔符，所以只需检查每段完整数字串之后的内容。
fn first_count(text: &str, word: &str, any_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let rest = &text[i..];
        let after_sep = if any_space {
            let t = rest.trim_start_matches(is_js_space);
            (t.len() < rest.len()).then_some(t)
        } else {
            rest.strip_prefix(' ')
        };
        if after_sep.is_some_and(|t| t.starts_with(word)) {
            let n: f64 = text[start..i].parse().expect("ASCII 数字串");
            return fmt::num(n);
        }
    }
    "0".to_string()
}

fn parse_diff(stat: &str) -> DiffCounts {
    let last = stat.rsplit('\n').next().unwrap_or_default();
    DiffCounts {
        summary: (first_count(last, "insertion", false), first_count(last, "deletion", false)),
        anywhere: (first_count(stat, "insertion", true), first_count(stat, "deletion", true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::testing::{Fixture, item};

    const STDIN: &str = r#"{"cwd":"/w/repo"}"#;

    fn set(ctx: &RenderContext, cmd: Cmd, out: Option<&str>) {
        ctx.jj.outputs[cmd as usize].set(out.map(str::to_string)).unwrap();
    }

    fn r(ctx: &RenderContext, json: &str) -> String {
        crate::claude::widgets::render(&item(json), ctx).unwrap()
    }

    /// 不在 jj 仓库时各 widget 的提示，以及 hideNoJj 时隐藏
    #[test]
    fn outside_repo() {
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, None);
        let cases = [
            ("jj-bookmarks", "🔖 无 JJ"),
            ("jj-workspace", "◆ 无 JJ"),
            ("jj-root-dir", "无 JJ"),
            ("jj-changes", "(无 JJ)"),
            ("jj-insertions", "(无 JJ)"),
            ("jj-deletions", "(无 JJ)"),
            ("jj-description", "无 JJ"),
            ("jj-revision", "\u{F1FA} no jj"),
        ];
        for (t, want) in cases {
            // 不在仓库时的提示不受 character、rawValue 影响
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}","character":"X","rawValue":true}}"#)), want, "{t}");
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}","metadata":{{"hideNoJj":"true"}}}}"#)), "", "{t}");
            assert_eq!(r(&ctx, &format!(r#"{{"type":"{t}","metadata":{{"hideNoJj":"TRUE"}}}}"#)), want, "{t}");
        }
        // 空的 root 输出同样视为不在仓库
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some(""));
        assert_eq!(r(&ctx, r#"{"type":"jj-root-dir"}"#), "无 JJ");
    }

    #[test]
    fn bookmarks() {
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Bookmarks, Some(" main\u{FEFF}dev*\t feat@origin"));
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks"}"#), "🔖 main, dev*, feat@origin");
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","rawValue":true}"#), "main, dev*, feat@origin");
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","character":"B"}"#), "B main, dev*, feat@origin");
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","character":""}"#), "main, dev*, feat@origin");

        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Bookmarks, Some("\u{3000}"));
        // 无书签时不看 rawValue，前缀仍受 character 影响
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","rawValue":true}"#), "🔖 (none)");
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","character":"B"}"#), "B (none)");
        assert_eq!(r(&ctx, r#"{"type":"jj-bookmarks","metadata":{"hideNoJj":"true"}}"#), "");
    }

    #[test]
    fn workspace() {
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Workspace, Some("  \r\n  ws1 \r\nother"));
        assert_eq!(r(&ctx, r#"{"type":"jj-workspace"}"#), "◆ ws1");
        assert_eq!(r(&ctx, r#"{"type":"jj-workspace","rawValue":true}"#), "ws1");
        assert_eq!(r(&ctx, r#"{"type":"jj-workspace","character":"W"}"#), "W ws1");

        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Workspace, None);
        // 失败时的提示固定为默认符号
        assert_eq!(r(&ctx, r#"{"type":"jj-workspace","character":"W"}"#), "◆ 无 JJ");
        assert_eq!(r(&ctx, r#"{"type":"jj-workspace","metadata":{"hideNoJj":"true"}}"#), "");
    }

    #[test]
    fn root_dir() {
        assert_eq!(root_dir_name("/srv/code/my-repo///"), "my-repo");
        assert_eq!(root_dir_name("/"), "/");
        assert_eq!(root_dir_name("//\\"), "//\\");
        assert_eq!(root_dir_name("C:\\Users\\me\\proj\\"), "proj");
        assert_eq!(root_dir_name("repo"), "repo");
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/my-repo/"));
        assert_eq!(r(&ctx, r#"{"type":"jj-root-dir","rawValue":true}"#), "my-repo");
    }

    #[test]
    fn diff_parsing() {
        let stat = "f1 | 3 +++\nf2 | 1 +\n2 files changed, 4 insertions(+), 1 deletion(-)";
        let d = parse_diff(stat);
        assert_eq!(d.summary, ("4".into(), "1".into()));
        assert_eq!(d.anywhere, ("4".into(), "1".into()));
        // 文件名干扰：全文解析先匹配文件行，摘要解析只看最后一行
        let d = parse_diff("7 insertions.txt | 1 +\n1 file changed, 1 insertion(+), 0 deletions(-)");
        assert_eq!(d.summary, ("1".into(), "0".into()));
        assert_eq!(d.anywhere, ("7".into(), "0".into()));
        // 多个空白：摘要解析不匹配，全文解析可跨制表符、换行
        let d = parse_diff("x 12\t\ninsertions\n3  insertions, 007 deletions");
        assert_eq!(d.summary, ("0".into(), "7".into()));
        assert_eq!(d.anywhere, ("12".into(), "7".into()));
        assert_eq!(parse_diff(""), DiffCounts { summary: ("0".into(), "0".into()), anywhere: ("0".into(), "0".into()) });
        // 超出 2^53 按 JS 数字输出
        assert_eq!(first_count("9007199254740993 insertions", "insertion", true), "9007199254740992");
    }

    #[test]
    fn changes_widgets() {
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        ctx.jj.diff.set(parse_diff("a 2 insertions\n1 file changed, 5 insertions(+), 3 deletions(-)")).unwrap();
        assert_eq!(r(&ctx, r#"{"type":"jj-changes"}"#), "(+5,-3)");
        assert_eq!(r(&ctx, r#"{"type":"jj-insertions"}"#), "+2");
        assert_eq!(r(&ctx, r#"{"type":"jj-deletions","metadata":{"hideNoJj":"true"}}"#), "-3");
    }

    #[test]
    fn description_and_revision() {
        let f = Fixture::new(STDIN);
        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Description, Some("  fix: thing"));
        set(&ctx, Cmd::Revision, Some("kx"));
        assert_eq!(r(&ctx, r#"{"type":"jj-description"}"#), "  fix: thing");
        assert_eq!(r(&ctx, r#"{"type":"jj-revision","character":"X"}"#), "\u{F1FA} kx");
        assert_eq!(r(&ctx, r#"{"type":"jj-revision","rawValue":true}"#), "kx");

        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Description, Some(""));
        set(&ctx, Cmd::Revision, Some(""));
        let hide = r#""metadata":{"hideNoJj":"true"}"#;
        assert_eq!(r(&ctx, &format!(r#"{{"type":"jj-description",{hide}}}"#)), "(无描述)");
        assert_eq!(r(&ctx, r#"{"type":"jj-revision","rawValue":true}"#), "\u{F1FA} no jj");
        assert_eq!(r(&ctx, &format!(r#"{{"type":"jj-revision",{hide}}}"#)), "");

        let ctx = f.ctx();
        set(&ctx, Cmd::Root, Some("/w/repo"));
        set(&ctx, Cmd::Description, None);
        assert_eq!(r(&ctx, r#"{"type":"jj-description"}"#), "无 JJ");
        assert_eq!(r(&ctx, &format!(r#"{{"type":"jj-description",{hide}}}"#)), "");
    }

    #[test]
    fn cwd_priority() {
        let f = Fixture::new(r#"{"cwd":" \u3000","workspace":{"current_dir":"","project_dir":"/p"}}"#);
        assert_eq!(resolve_cwd(&f.ctx()), Some("/p"));
        let f = Fixture::new(r#"{"cwd":" /a ","workspace":{"current_dir":"/c"}}"#);
        assert_eq!(resolve_cwd(&f.ctx()), Some(" /a "));
        let f = Fixture::new("{}");
        assert_eq!(resolve_cwd(&f.ctx()), None);
    }

    #[test]
    fn runner() {
        let sh = |script: &str, cwd: Option<&str>| run_capped("sh", &["-c", script], cwd);
        assert_eq!(sh("printf 'a b\\n\\n'", None).as_deref(), Some("a b"));
        assert_eq!(sh("pwd", Some("/tmp")).as_deref(), Some("/tmp"));
        assert_eq!(sh("printf x; exit 3", None), None);
        assert_eq!(sh("kill -9 $$", None), None);
        assert_eq!(sh("true", Some("/nonexistent-jj-cwd")), None);
        assert_eq!(run_capped("statusline-no-such-program", &[], None), None);
        assert_eq!(sh("printf '\\377ok'", None).as_deref(), Some("\u{FFFD}ok"));
        // maxBuffer 边界：恰好 1 MiB 正常，多 1 字节失败
        let exact = sh("head -c 1048576 /dev/zero | tr '\\0' x", None).unwrap();
        assert_eq!(exact.len(), MAX_BUFFER);
        assert_eq!(sh("head -c 1048577 /dev/zero | tr '\\0' x", None), None);
        // 超出后子进程仍在写也不会卡住
        assert_eq!(sh("yes", None), None);
    }
}
