// jj-* widget：用伪造的 jj 脚本应答各条命令并记录调用（工作目录与参数），覆盖仓库内外、失败、超时与输出解析
mod common;

use common::*;
use std::fs;
use std::time::{Duration, Instant};

/// 一次 jj 调用：工作目录与参数
#[derive(Debug, PartialEq)]
struct Call {
    cwd: String,
    args: Vec<String>,
}

/// 带伪造 jj 的沙箱。jj 按子命令找应答片段 `root/jj/<key>`（sh 片段，被 source），没有片段时退出码 1。
/// key：root、bookmarks、workspace、diff、description、revision。每次调用以 `cwd \x1f arg … \x1e` 追加到日志
struct Jj {
    sb: Sandbox,
}

impl Jj {
    fn new() -> Self {
        let sb = Sandbox::new();
        let dir = sb.root.join("jj");
        fs::create_dir(&dir).unwrap();
        let body = format!(
            r#"d='{dir}'
{{ printf '%s' "$(pwd)"; for a in "$@"; do printf '\037%s' "$a"; done; printf '\036'; }} >> "$d/log"
case "$1" in
  root) k=root ;;
  diff) k=diff ;;
  workspace) k=workspace ;;
  log) case "$*" in
    *bookmarks*) k=bookmarks ;;
    *description*) k=description ;;
    *change_id*) k=revision ;;
    *) k=unknown ;;
  esac ;;
  *) k=unknown ;;
esac
[ -f "$d/$k" ] || exit 1
. "$d/$k"
"#,
            dir = dir.display()
        );
        sb.script("jj", &body);
        Jj { sb }
    }

    /// 仓库内的常规应答
    fn repo() -> Self {
        let jj = Jj::new();
        jj.reply("root", "/srv/code/my-repo\n");
        jj.reply("bookmarks", "main dev*\n");
        jj.reply("workspace", "default\n");
        jj.reply("diff", "f1 | 3 +++\nf2 | 1 +\n2 files changed, 4 insertions(+), 1 deletion(-)\n");
        jj.reply("description", "fix: thing\n");
        jj.reply("revision", "kxyz\n");
        jj
    }

    /// 应答片段（sh）
    fn on(&self, key: &str, snippet: &str) {
        self.sb.write(format!("jj/{key}"), snippet);
    }

    /// 原样输出 bytes，退出码 0
    fn reply(&self, key: &str, bytes: impl AsRef<[u8]>) {
        let out = self.sb.write(format!("jj/{key}.out"), bytes);
        self.on(key, &format!("cat '{}'\n", out.display()));
    }

    fn calls(&self) -> Vec<Call> {
        let log = fs::read_to_string(self.sb.root.join("jj/log")).unwrap_or_default();
        log.split_terminator('\x1e')
            .map(|rec| {
                let mut parts = rec.split('\x1f').map(str::to_string);
                Call { cwd: parts.next().unwrap(), args: parts.collect() }
            })
            .collect()
    }

    fn clear_log(&self) {
        let _ = fs::remove_file(self.sb.root.join("jj/log"));
    }

    fn cwd(&self) -> String {
        self.sb.work.display().to_string()
    }
}

/// 每个 item 单独一行，行首加 `<序号>|`，返回各 item 的可见文本（不显示为空串）
fn table(sb: &Sandbox, stdin: &Value, items: &[Value]) -> Vec<String> {
    let lines: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, it)| json!([widget("custom-text", json!({ "id": format!("p{i}"), "customText": format!("{i}|") })), it]))
        .collect();
    sb.settings(&json!({ "version": 3, "colorLevel": 0, "lines": lines }));
    let out = sb.run(stdin).ok();
    assert_eq!(out.len(), items.len(), "{out:?}");
    out.iter()
        .enumerate()
        .map(|(i, l)| l.strip_prefix(&format!("{i}|")).unwrap_or_else(|| panic!("第 {i} 行: {l:?}")).to_string())
        .collect()
}

/// 逐项比较 table 的结果
fn check(sb: &Sandbox, stdin: &Value, cases: &[(Value, &str)]) {
    let items: Vec<Value> = cases.iter().map(|(item, _)| item.clone()).collect();
    for ((item, want), got) in cases.iter().zip(table(sb, stdin, &items)) {
        assert_eq!(got, *want, "{item}");
    }
}

fn w(t: &str) -> Value {
    widget(t, json!({}))
}

fn stdin(jj: &Jj) -> Value {
    json!({ "cwd": jj.cwd() })
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// 进程已结束（不存在或已成为僵尸）
fn process_gone(pid: &str) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
    }
}

#[test]
fn all_widgets_in_repo_and_exact_commands() {
    let jj = Jj::repo();
    let cases: Vec<(Value, &str)> = vec![
        (w("jj-bookmarks"), "🔖 main, dev*"),
        (w("jj-workspace"), "◆ default"),
        (w("jj-root-dir"), "my-repo"),
        (w("jj-changes"), "(+4,-1)"),
        (w("jj-insertions"), "+4"),
        (w("jj-deletions"), "-1"),
        (w("jj-description"), "fix: thing"),
        (w("jj-revision"), "\u{F1FA} kxyz"),
    ];
    check(&jj.sb, &stdin(&jj), &cases);
    // 同一次渲染内按命令缓存：每条命令只执行一次，顺序为各命令首次被用到的顺序
    let template = "if(target.current_working_copy(), name ++ \"\n\")";
    let cwd = jj.cwd();
    let want = [
        args(&["root"]),
        args(&["log", "--no-graph", "-r", "heads(::@ & bookmarks())", "--template", "bookmarks"]),
        args(&["workspace", "list", "--template", template]),
        args(&["diff", "--stat"]),
        args(&["log", "--no-graph", "-r", "@", "-T", "description.first_line()"]),
        args(&["log", "--no-graph", "-r", "@", "-T", "change_id.shortest()"]),
    ];
    let want: Vec<Call> = want.into_iter().map(|args| Call { cwd: cwd.clone(), args }).collect();
    assert_eq!(jj.calls(), want);

    // 不跨渲染缓存：应答变化后下一次渲染立即反映
    jj.clear_log();
    jj.reply("revision", "abc\n");
    check(&jj.sb, &stdin(&jj), &[(w("jj-revision"), "\u{F1FA} abc")]);
    assert_eq!(jj.calls().len(), 2);
}

#[test]
fn options_in_repo() {
    let jj = Jj::repo();
    let cases: Vec<(Value, &str)> = vec![
        (widget("jj-bookmarks", json!({ "rawValue": true })), "main, dev*"),
        (widget("jj-bookmarks", json!({ "character": "B" })), "B main, dev*"),
        (widget("jj-bookmarks", json!({ "character": "" })), "main, dev*"),
        (widget("jj-workspace", json!({ "rawValue": true })), "default"),
        (widget("jj-workspace", json!({ "character": "W" })), "W default"),
        (widget("jj-workspace", json!({ "character": "" })), "default"),
        // jj-revision 的前缀固定，character 不生效
        (widget("jj-revision", json!({ "character": "X" })), "\u{F1FA} kxyz"),
        (widget("jj-revision", json!({ "rawValue": true })), "kxyz"),
        // 其他 widget 忽略 rawValue、character
        (widget("jj-root-dir", json!({ "rawValue": true, "character": "X" })), "my-repo"),
        (widget("jj-changes", json!({ "rawValue": true })), "(+4,-1)"),
        (widget("jj-insertions", json!({ "rawValue": true })), "+4"),
        (widget("jj-deletions", json!({ "rawValue": true })), "-1"),
        (widget("jj-description", json!({ "rawValue": true, "character": "X" })), "fix: thing"),
        // 仓库内成功时 hideNoJj 不影响
        (widget("jj-bookmarks", json!({ "metadata": { "hideNoJj": "true" } })), "🔖 main, dev*"),
    ];
    check(&jj.sb, &stdin(&jj), &cases);
}

#[test]
fn outside_repo() {
    let jj = Jj::new();
    jj.on("root", "echo 'Error: There is no jj repo in \".\"' >&2; exit 1\n");
    let none = [
        ("jj-bookmarks", "🔖 无 JJ"),
        ("jj-workspace", "◆ 无 JJ"),
        ("jj-root-dir", "无 JJ"),
        ("jj-changes", "(无 JJ)"),
        ("jj-insertions", "(无 JJ)"),
        ("jj-deletions", "(无 JJ)"),
        ("jj-description", "无 JJ"),
        ("jj-revision", "\u{F1FA} no jj"),
    ];
    let mut cases: Vec<(Value, &str)> = Vec::new();
    for (t, want) in none {
        // 提示文字不受 character、rawValue 影响；hideNoJj 只认字符串 "true"
        cases.push((widget(t, json!({ "character": "X", "rawValue": true })), want));
        cases.push((widget(t, json!({ "metadata": { "hideNoJj": "true" } })), ""));
        cases.push((widget(t, json!({ "metadata": { "hideNoJj": "TRUE" } })), want));
        cases.push((widget(t, json!({ "metadata": { "hideNoJj": "false" } })), want));
    }
    check(&jj.sb, &stdin(&jj), &cases);
    // 只执行一次 jj root
    assert_eq!(jj.calls(), [Call { cwd: jj.cwd(), args: args(&["root"]) }]);

    // jj root 成功但输出为空白，同样视为不在仓库
    jj.on("root", "printf ' \\n\\t\\n'\n");
    check(&jj.sb, &stdin(&jj), &[(w("jj-root-dir"), "无 JJ"), (w("jj-bookmarks"), "🔖 无 JJ")]);
}

#[test]
fn jj_missing_from_path() {
    let mut sb = Sandbox::new();
    // PATH 只含空的伪造命令目录，主机上的 jj 也找不到
    sb.env("PATH", sb.bin.display().to_string());
    let stdin = json!({ "cwd": sb.work });
    let cases: Vec<(Value, &str)> = vec![
        (w("jj-bookmarks"), "🔖 无 JJ"),
        (w("jj-workspace"), "◆ 无 JJ"),
        (w("jj-root-dir"), "无 JJ"),
        (w("jj-changes"), "(无 JJ)"),
        (w("jj-description"), "无 JJ"),
        (w("jj-revision"), "\u{F1FA} no jj"),
        (widget("jj-insertions", json!({ "metadata": { "hideNoJj": "true" } })), ""),
    ];
    check(&sb, &stdin, &cases);
}

#[test]
fn command_failures_inside_repo() {
    let jj = Jj::new();
    jj.reply("root", "/r/repo\n");
    // 非 0 退出即使有输出也算失败；被信号终止同样算失败
    jj.on("bookmarks", "echo main; exit 2\n");
    jj.on("workspace", "kill -9 $$\n");
    jj.on("diff", "echo '1 file changed, 9 insertions(+), 9 deletions(-)'; exit 1\n");
    jj.on("description", "echo desc; exit 1\n");
    jj.on("revision", "echo kx; exit 1\n");
    let hide = json!({ "metadata": { "hideNoJj": "true" } });
    let cases: Vec<(Value, &str)> = vec![
        (w("jj-bookmarks"), "🔖 (none)"),
        // 无书签的提示不看 rawValue，前缀受 character 影响
        (widget("jj-bookmarks", json!({ "rawValue": true })), "🔖 (none)"),
        (widget("jj-bookmarks", json!({ "character": "B" })), "B (none)"),
        (widget("jj-bookmarks", hide.clone()), ""),
        (w("jj-workspace"), "◆ 无 JJ"),
        // 失败提示固定为默认符号
        (widget("jj-workspace", json!({ "character": "W", "rawValue": true })), "◆ 无 JJ"),
        (widget("jj-workspace", hide.clone()), ""),
        (w("jj-root-dir"), "repo"),
        // diff 失败按 0 处理，不走“无 JJ”分支，hideNoJj 也不隐藏
        (w("jj-changes"), "(+0,-0)"),
        (widget("jj-changes", hide.clone()), "(+0,-0)"),
        (w("jj-insertions"), "+0"),
        (widget("jj-deletions", hide.clone()), "-0"),
        (w("jj-description"), "无 JJ"),
        (widget("jj-description", hide.clone()), ""),
        (widget("jj-revision", json!({ "rawValue": true })), "\u{F1FA} no jj"),
        (widget("jj-revision", hide), ""),
    ];
    check(&jj.sb, &stdin(&jj), &cases);
}

#[test]
fn empty_outputs_inside_repo() {
    let jj = Jj::new();
    jj.reply("root", "/r/repo\n");
    jj.reply("bookmarks", "  \n\u{3000}\n");
    jj.reply("workspace", "\n \r\n\n");
    jj.reply("diff", "");
    jj.reply("description", "\n");
    jj.reply("revision", " \n");
    let hide = json!({ "metadata": { "hideNoJj": "true" } });
    let cases: Vec<(Value, &str)> = vec![
        (w("jj-bookmarks"), "🔖 (none)"),
        (widget("jj-bookmarks", hide.clone()), ""),
        (w("jj-workspace"), "◆ 无 JJ"),
        (widget("jj-workspace", hide.clone()), ""),
        (w("jj-changes"), "(+0,-0)"),
        (w("jj-insertions"), "+0"),
        (w("jj-deletions"), "-0"),
        // 空描述是有效结果：显示占位文字，hideNoJj 不隐藏
        (w("jj-description"), "(无描述)"),
        (widget("jj-description", hide.clone()), "(无描述)"),
        (w("jj-revision"), "\u{F1FA} no jj"),
        (widget("jj-revision", hide), ""),
    ];
    check(&jj.sb, &stdin(&jj), &cases);
}

#[test]
fn output_parsing() {
    let jj = Jj::new();
    jj.reply("root", "/r/repo\n");
    // 书签按任意 JS 空白（含 U+3000、U+FEFF）拆分；jj 的 *、@origin 等标记原样保留
    jj.reply("bookmarks", " main\u{FEFF}dev*\t feat@origin\u{3000}x??\n\n");
    // 工作区：第一行 trim 后非空的内容
    jj.reply("workspace", "  \r\n  ws1 \r\nother\n");
    // 描述：只去掉末尾空白（含 U+3000），开头空白保留；非法 UTF-8 替换为 U+FFFD
    jj.reply("description", b"  fix:\xff thing \xe3\x80\x80\n".as_slice());
    jj.reply("revision", "kx\t\n");
    let cases: Vec<(Value, &str)> = vec![
        (w("jj-bookmarks"), "🔖 main, dev*, feat@origin, x??"),
        (w("jj-workspace"), "◆ ws1"),
        (w("jj-description"), "  fix:\u{FFFD} thing"),
        (w("jj-revision"), "\u{F1FA} kx"),
    ];
    check(&jj.sb, &stdin(&jj), &cases);

    // jj root 的最后一段：去掉末尾的 / 与 \，按两种分隔符拆分
    for (root, want) in
        [("/srv/code/my-repo///\n", "my-repo"), ("/\n", "/"), ("C:\\Users\\me\\proj\\\n", "proj"), ("repo\n", "repo"), ("/a/b c/\n", "b c")]
    {
        jj.reply("root", root);
        check(&jj.sb, &stdin(&jj), &[(w("jj-root-dir"), want)]);
    }
}

#[test]
fn diff_stat_parsing() {
    let jj = Jj::new();
    jj.reply("root", "/r/repo\n");
    let items = [w("jj-changes"), w("jj-insertions"), w("jj-deletions")];
    // jj-changes 只看最后一行且数字与单词间正好一个空格；jj-insertions/deletions 在全文找第一个“数字 + JS 空白 + 单词”
    let cases = [
        ("f1 | 3 +++\nf2 | 1 +\n2 files changed, 4 insertions(+), 1 deletion(-)\n", ["(+4,-1)", "+4", "-1"]),
        ("0 files changed, 0 insertions(+), 0 deletions(-)\n", ["(+0,-0)", "+0", "-0"]),
        ("a | 2 +-\n1 file changed, 1 insertion(+), 1 deletion(-)\n", ["(+1,-1)", "+1", "-1"]),
        // 文件名中的 “7 insertions” 被全文解析先匹配到
        ("7 insertions.txt | 1 +\n1 file changed, 1 insertion(+), 0 deletions(-)\n", ["(+1,-0)", "+7", "-0"]),
        // 全文解析可跨制表符与换行；摘要行中两个空格不匹配；前导零按数字输出
        ("x 12\t\ninsertions\n3  insertions, 007 deletions\n", ["(+0,-7)", "+12", "-7"]),
        // 摘要不在最后一行
        ("2 files changed, 5 insertions(+), 2 deletions(-)\ntrailer\n", ["(+0,-0)", "+5", "-2"]),
        // U+3000 是 JS 空白
        ("1 file changed, 5\u{3000}insertions(+), 6 deletions(-)\n", ["(+0,-6)", "+5", "-6"]),
        // 末尾的 \r\n 被 trimEnd 去掉
        ("1 file changed, 2 insertions(+), 3 deletions(-)\r\n", ["(+2,-3)", "+2", "-3"]),
        // 超过 2^53 的数字按 JS 数字输出
        ("9007199254740993 insertions(+)\n", ["(+9007199254740992,-0)", "+9007199254740992", "-0"]),
    ];
    for (stat, want) in cases {
        jj.reply("diff", stat);
        let got = table(&jj.sb, &stdin(&jj), &items);
        assert_eq!(got, want, "{stat:?}");
    }
}

#[test]
fn working_directory_resolution() {
    let jj = Jj::repo();
    let d1 = jj.sb.root.join("d1");
    let d2 = jj.sb.root.join("d2");
    fs::create_dir(&d1).unwrap();
    fs::create_dir(&d2).unwrap();
    let (d1s, d2s) = (d1.display().to_string(), d2.display().to_string());
    // 依次取 cwd、workspace.current_dir、workspace.project_dir 中第一个 trim 后非空的值；都没有时继承本进程的工作目录
    let cases = [
        (json!({ "cwd": " \u{3000}", "workspace": { "current_dir": d1s, "project_dir": d2s } }), d1s.clone()),
        (json!({ "workspace": { "current_dir": "", "project_dir": d2s } }), d2s.clone()),
        (json!({ "cwd": d2s, "workspace": { "current_dir": d1s } }), d2s.clone()),
        (json!({}), jj.cwd()),
    ];
    for (input, want) in cases {
        jj.clear_log();
        check(&jj.sb, &input, &[(w("jj-revision"), "\u{F1FA} kxyz")]);
        let calls = jj.calls();
        assert_eq!(calls.len(), 2, "{input}");
        assert!(calls.iter().all(|c| c.cwd == want), "{input}: {calls:?}");
    }
    // 工作目录不存在或带首尾空格（原样使用）：jj 无法启动，按不在仓库处理
    let missing = jj.sb.root.join("missing").display().to_string();
    for cwd in [missing, format!(" {d1s}")] {
        jj.clear_log();
        check(&jj.sb, &json!({ "cwd": cwd }), &[(w("jj-revision"), "\u{F1FA} no jj"), (w("jj-changes"), "(无 JJ)")]);
        assert_eq!(jj.calls(), [], "{cwd:?}");
    }
}

#[test]
fn environment_and_stdin() {
    let mut jj = Jj::repo();
    jj.sb.env("JJ_MARK", "marked");
    // 继承本进程的环境变量
    jj.on("root", "printf '/x/%s\\n' \"$JJ_MARK\"\n");
    // stdin 没有内容（不是状态 JSON），读取立即结束
    jj.on("description", "cat\n");
    check(&jj.sb, &stdin(&jj), &[(w("jj-root-dir"), "marked"), (w("jj-description"), "(无描述)")]);
}

#[test]
fn stdout_limit() {
    let jj = Jj::new();
    jj.reply("root", "/r/repo\n");
    let summary = "\n1 file changed, 2 insertions(+), 3 deletions(-)";
    let items = [w("jj-changes"), w("jj-insertions"), w("jj-deletions")];
    // stdout 恰好 1 MiB 正常；多 1 字节按失败处理
    for (extra, want) in [(0, ["(+2,-3)", "+2", "-3"]), (1, ["(+0,-0)", "+0", "-0"])] {
        let pad = 1024 * 1024 - summary.len() + extra;
        jj.on("diff", &format!("head -c {pad} /dev/zero | tr '\\0' x; printf '{}'\n", summary.replace('\n', "\\n")));
        assert_eq!(table(&jj.sb, &stdin(&jj), &items), want, "extra {extra}");
    }
}

#[test]
fn hanging_jj_times_out_and_is_killed() {
    let jj = Jj::new();
    let pid_file = jj.sb.root.join("jj/pid");
    jj.on("root", &format!("echo $$ > '{0}.tmp' && mv '{0}.tmp' '{0}'\nexec sleep 30\n", pid_file.display()));
    let started = Instant::now();
    check(&jj.sb, &stdin(&jj), &[(w("jj-bookmarks"), "🔖 无 JJ"), (w("jj-revision"), "\u{F1FA} no jj")]);
    // 5 秒超时按失败处理，只等一次（root 的结果被缓存）
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(9), "{elapsed:?}");
    let pid = fs::read_to_string(&pid_file).unwrap();
    wait_until("超时的 jj 被结束", Duration::from_secs(5), || process_gone(pid.trim()));
}
