// 渲染引擎输出的 ANSI 行转换为 Codex 状态栏的 UI 树（规格见 docs/codex/01-provider.md）。
//
// 每行一个 row（gap 0），多行时外面再包一个 col（gap 0）。行内按背景色分组：无背景的组是一个 text，
// 有背景的组是带 background 的嵌套 row（只占内容宽度），里面一个 text。组内样式相同的相邻片段合并，
// 无样式的片段是裸字符串，有样式的片段是嵌套的 text，同一链接的相邻片段放进一个 link。
// flex-separator 的占位字符换成 spacer，dim 与其他 Codex 没有对应属性的 SGR 不保留。
use crate::claude::ansi::{self, Osc8Action, Run};
use crate::claude::colors;
use crate::claude::gradient::Rgb;
use crate::claude::render::FLEX_PLACEHOLDER;
use serde_json::{Map, Value, json};

// Codex 对 UI 树的限制
const MAX_JSON_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_NODES: usize = 256;
const MAX_DEPTH: usize = 16;
const MAX_HREF_BYTES: usize = 8 * 1024;

// 每行一个 row 的 UI 树；没有行时为 null（清空状态栏）。超出 Codex 的限制（JSON 64 KiB、文字 16 KiB、
// 256 个非空节点、深度 16）时返回 Err，内容是给用户看的超限说明（含实际数量）。
pub(crate) fn ui_tree(lines: &[String]) -> Result<Value, String> {
    let tree = match lines {
        [] => Value::Null,
        [line] => line_row(line),
        _ => json!({"type": "col", "props": {"gap": 0}, "children": lines.iter().map(|l| line_row(l)).collect::<Vec<_>>()}),
    };
    check_limits(&tree)?;
    Ok(tree)
}

// 只含一条红色说明文字的 UI 树，用于超限等无法显示状态栏内容的情况。
pub(crate) fn error_tree(message: &str) -> Value {
    json!({"type": "text", "props": {"color": "red", "preserveWhitespace": true}, "children": [message]})
}

// 8 个标准色用 Codex 的颜色名，其余按 xterm 调色板换算成 #RRGGBB
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Standard(u8),
    Rgb(Rgb),
}

impl Color {
    // 256 色调色板的第 `index` 个颜色；0–7 与 SGR 30–37 是终端的同一组颜色
    fn indexed(index: u8) -> Self {
        if index < 8 { Color::Standard(index) } else { Color::Rgb(colors::xterm_rgb(index)) }
    }

    fn to_value(self) -> Value {
        match self {
            Color::Standard(index) => colors::standard_color_name(index).into(),
            Color::Rgb(Rgb { r, g, b }) => format!("#{r:02x}{g:02x}{b:02x}").into(),
        }
    }
}

// text 节点上的样式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TextStyle {
    color: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

// 扫描到当前位置的 SGR 状态
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SgrState {
    text: TextStyle,
    background: Option<Color>,
}

impl SgrState {
    // 按 `;` 分隔的参数更新状态；无法识别的参数忽略，扩展色参数不完整时忽略本序列余下的参数
    fn apply(&mut self, params: &str) {
        let mut params = params.split(';').map(|p| if p.is_empty() { Some(0) } else { p.parse::<u16>().ok() });
        while let Some(param) = params.next() {
            let Some(code) = param else { continue };
            match code {
                0 => *self = SgrState::default(),
                1 => self.text.bold = true,
                3 => self.text.italic = true,
                4 => self.text.underline = true,
                22 => self.text.bold = false,
                23 => self.text.italic = false,
                24 => self.text.underline = false,
                30..=37 => self.text.color = Some(Color::Standard((code - 30) as u8)),
                39 => self.text.color = None,
                40..=47 => self.background = Some(Color::Standard((code - 40) as u8)),
                49 => self.background = None,
                90..=97 => self.text.color = Some(Color::indexed((code - 90 + 8) as u8)),
                100..=107 => self.background = Some(Color::indexed((code - 100 + 8) as u8)),
                38 | 48 => {
                    let Some(color) = extended_color(&mut params) else { return };
                    if code == 38 {
                        self.text.color = Some(color);
                    } else {
                        self.background = Some(color);
                    }
                }
                _ => {}
            }
        }
    }
}

// `38`/`48` 之后的 `5;n` 或 `2;r;g;b`
fn extended_color(params: &mut impl Iterator<Item = Option<u16>>) -> Option<Color> {
    let mut byte = || params.next().flatten().and_then(|v| u8::try_from(v).ok());
    match byte()? {
        5 => Some(Color::indexed(byte()?)),
        2 => Some(Color::Rgb(Rgb { r: byte()?, g: byte()?, b: byte()? })),
        _ => None,
    }
}

// Codex 只接受无控制字符、不超过 8 KiB 的 http(s) 绝对地址；空白也排除，避免整个状态栏因无效响应停止
fn valid_href(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !matches!(rest.chars().next(), None | Some('/' | '?' | '#'))
        && url.len() <= MAX_HREF_BYTES
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

// 样式、背景与链接都相同的一段文字
struct Span<'a> {
    text: String,
    style: TextStyle,
    background: Option<Color>,
    href: Option<&'a str>,
}

enum Piece<'a> {
    Span(Span<'a>),
    Spacer,
}

// 一行切分为片段与 spacer，相邻且样式相同的片段合并
fn parse_line(line: &str) -> Vec<Piece<'_>> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut sgr = SgrState::default();
    let mut href = None;
    for run in ansi::runs(line) {
        match run {
            Run::Escape(seq, esc) => match esc.osc8 {
                Some((Osc8Action::Open, _)) => href = ansi::osc8_url(seq).filter(|url| valid_href(url)),
                Some((Osc8Action::Close, _)) => href = None,
                None => {
                    if let Some(params) = ansi::sgr_params(seq) {
                        sgr.apply(params);
                    }
                }
            },
            Run::Text(text) => {
                for (i, part) in text.split(FLEX_PLACEHOLDER).enumerate() {
                    if i > 0 {
                        pieces.push(Piece::Spacer);
                    }
                    if part.is_empty() {
                        continue;
                    }
                    match pieces.last_mut() {
                        Some(Piece::Span(last)) if last.style == sgr.text && last.background == sgr.background && last.href == href => {
                            last.text.push_str(part);
                        }
                        _ => pieces.push(Piece::Span(Span { text: part.to_string(), style: sgr.text, background: sgr.background, href })),
                    }
                }
            }
        }
    }
    pieces
}

fn line_row(line: &str) -> Value {
    let mut items = Vec::new();
    let mut group: Vec<Span> = Vec::new();
    for piece in parse_line(line) {
        match piece {
            Piece::Spacer => {
                push_group(&mut items, &mut group);
                items.push(json!({"type": "spacer"}));
            }
            Piece::Span(span) => {
                if group.last().is_some_and(|last| last.background != span.background) {
                    push_group(&mut items, &mut group);
                }
                group.push(span);
            }
        }
    }
    push_group(&mut items, &mut group);
    json!({"type": "row", "props": {"gap": 0}, "children": items})
}

// 背景相同的一组片段：无背景时是一个 text，有背景时是带 background 的嵌套 row
fn push_group(items: &mut Vec<Value>, group: &mut Vec<Span>) {
    let Some(first) = group.first() else {
        return;
    };
    let background = first.background;
    let inline = inline_text(group);
    group.clear();
    items.push(match background {
        Some(bg) => json!({"type": "row", "props": {"gap": 0, "background": bg.to_value()}, "children": [inline]}),
        None => inline,
    });
}

// 一组片段的 text；只有一个带样式的片段时直接用它
fn inline_text(spans: &[Span]) -> Value {
    let mut children = Vec::new();
    let mut i = 0;
    while i < spans.len() {
        match spans[i].href {
            Some(href) => {
                let end = spans[i..].iter().position(|s| s.href != Some(href)).map_or(spans.len(), |n| i + n);
                let linked: Vec<Value> = spans[i..end].iter().map(styled).collect();
                children.push(json!({"type": "link", "props": {"href": href}, "children": linked}));
                i = end;
            }
            None => {
                children.push(styled(&spans[i]));
                i += 1;
            }
        }
    }
    if children.len() == 1 && children[0]["type"] == "text" {
        return children.pop().expect("只有一个子节点");
    }
    text(TextStyle::default(), children)
}

// 无样式时是裸字符串，否则是带样式的 text
fn styled(span: &Span) -> Value {
    if span.style == TextStyle::default() {
        Value::String(span.text.clone())
    } else {
        text(span.style, vec![Value::String(span.text.clone())])
    }
}

fn text(style: TextStyle, children: Vec<Value>) -> Value {
    let mut props = Map::new();
    if let Some(color) = style.color {
        props.insert("color".into(), color.to_value());
    }
    if style.bold {
        props.insert("weight".into(), "bold".into());
    }
    if style.italic {
        props.insert("italic".into(), true.into());
    }
    if style.underline {
        props.insert("underline".into(), true.into());
    }
    props.insert("preserveWhitespace".into(), true.into());
    json!({"type": "text", "props": props, "children": children})
}

// 树的规模：非空节点数（含字符串叶子）、字符串叶子的 UTF-8 字节数、最大深度（根为 0）
#[derive(Debug, Default, PartialEq)]
struct Size {
    nodes: usize,
    text_bytes: usize,
    depth: usize,
}

fn measure(node: &Value, depth: usize, size: &mut Size) {
    match node {
        Value::Null => return,
        Value::String(s) => size.text_bytes += s.len(),
        _ => {}
    }
    size.nodes += 1;
    size.depth = size.depth.max(depth);
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            measure(child, depth + 1, size);
        }
    }
}

fn check_limits(tree: &Value) -> Result<(), String> {
    let mut size = Size::default();
    measure(tree, 0, &mut size);
    let json_bytes = tree.to_string().len();
    let mut over = Vec::new();
    if json_bytes > MAX_JSON_BYTES {
        over.push(format!("JSON {json_bytes} 字节，上限 {MAX_JSON_BYTES}"));
    }
    if size.text_bytes > MAX_TEXT_BYTES {
        over.push(format!("文字 {} 字节，上限 {MAX_TEXT_BYTES}", size.text_bytes));
    }
    if size.nodes > MAX_NODES {
        over.push(format!("节点 {} 个，上限 {MAX_NODES}", size.nodes));
    }
    if size.depth > MAX_DEPTH {
        over.push(format!("嵌套 {} 层，上限 {MAX_DEPTH}", size.depth));
    }
    if over.is_empty() {
        return Ok(());
    }
    Err(format!("状态栏内容超出 Codex 的限制（{}），请减少显示的内容", over.join("；")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::context::{Codex, Source};
    use crate::claude::render::render_lines;
    use crate::claude::widgets::testing::Fixture;

    fn tree(line: &str) -> Value {
        ui_tree(&[line.to_string()]).unwrap()
    }

    fn row(children: Value) -> Value {
        json!({"type": "row", "props": {"gap": 0}, "children": children})
    }

    fn bg_row(background: &str, child: Value) -> Value {
        json!({"type": "row", "props": {"gap": 0, "background": background}, "children": [child]})
    }

    /// 带样式的 text；`props` 不含 preserveWhitespace
    fn txt(props: Value, children: Value) -> Value {
        let mut props = props;
        props.as_object_mut().unwrap().insert("preserveWhitespace".into(), true.into());
        json!({"type": "text", "props": props, "children": children})
    }

    fn color(c: &str, s: &str) -> Value {
        txt(json!({"color": c}), json!([s]))
    }

    #[test]
    fn foreground_colors() {
        assert_eq!(tree("\x1b[31mred\x1b[39m"), row(json!([color("red", "red")])));
        let line = "\x1b[30ma\x1b[37mb\x1b[91mc\x1b[97md\x1b[38;5;3me\x1b[38;5;9mf\x1b[38;5;196mg\x1b[38;5;30mh\x1b[38;5;244mi\x1b[38;2;1;2;255mj\x1b[0mk";
        assert_eq!(
            tree(line),
            row(json!([txt(
                json!({}),
                json!([
                    color("black", "a"),
                    color("white", "b"),
                    color("#ff0000", "c"),
                    color("#ffffff", "d"),
                    color("yellow", "e"),
                    // 38;5;9 与 38;5;196 换算后同色，合并
                    color("#ff0000", "fg"),
                    color("#008787", "h"),
                    color("#808080", "i"),
                    color("#0102ff", "j"),
                    "k"
                ])
            )]))
        );
        // 不完整的扩展色忽略余下参数，无法识别的参数与非 SGR 序列忽略
        assert_eq!(tree("\x1b[31;38;5mx\x1b[38:5:1;9;5;7my\x1b[2K\x1b]0;t\x07z"), row(json!([color("red", "xyz")])));
    }

    #[test]
    fn backgrounds_nest_rows() {
        assert_eq!(
            tree("a\x1b[44mb\x1b[33mc\x1b[49md\x1b[48;5;196;39me\x1b[48;2;0;0;0mf\x1b[0m"),
            row(json!([
                txt(json!({}), json!(["a"])),
                bg_row("blue", txt(json!({}), json!(["b", color("yellow", "c")]))),
                color("yellow", "d"),
                bg_row("#ff0000", txt(json!({}), json!(["e"]))),
                bg_row("#000000", txt(json!({}), json!(["f"]))),
            ]))
        );
        assert_eq!(tree("\x1b[101;30m x \x1b[49m"), row(json!([bg_row("#ff0000", color("black", " x "))])));
    }

    #[test]
    fn text_attributes() {
        assert_eq!(
            tree("\x1b[1;2;3;4mx\x1b[22;23;24my\x1b[2mz\x1b[1m\x1b[31mw"),
            row(json!([txt(
                json!({}),
                json!([
                    txt(json!({"weight": "bold", "italic": true, "underline": true}), json!(["x"])),
                    "yz",
                    txt(json!({"weight": "bold", "color": "red"}), json!(["w"]))
                ])
            )]))
        );
        // `22;1`：先清除再设置粗体
        assert_eq!(tree("\x1b[1ma\x1b[22;1mb"), row(json!([txt(json!({"weight": "bold"}), json!(["ab"]))])));
    }

    #[test]
    fn links() {
        let line = "\x1b]8;;https://e.com/a\x07L\x1b[31mR\x1b]8;;\x07 \x1b]8;;vscode://file/x\x07F\x1b]8;;\x07\u{9d}8;;http://h\u{9c}H\u{9d}8;;\u{9c}";
        assert_eq!(
            tree(line),
            row(json!([txt(
                json!({}),
                json!([
                    {"type": "link", "props": {"href": "https://e.com/a"}, "children": ["L", color("red", "R")]},
                    color("red", " F"),
                    {"type": "link", "props": {"href": "http://h"}, "children": [color("red", "H")]}
                ])
            )]))
        );
        assert!(valid_href("HTTPS://example.com"));
        assert!(valid_href(&format!("http://h/{}", "a".repeat(MAX_HREF_BYTES - 9))));
        assert!(!valid_href(&format!("http://h/{}", "a".repeat(MAX_HREF_BYTES - 8))));
        for bad in [
            "http://",
            "https:///path",
            "http://?q",
            "ftp://h",
            "file:///tmp/x",
            "javascript:alert(1)",
            "http://h/a b",
            "http://h/\u{7f}",
            "h",
        ] {
            assert!(!valid_href(bad), "{bad}");
        }
    }

    #[test]
    fn flex_becomes_spacer() {
        let spacer = json!({"type": "spacer"});
        let line = format!("{FLEX_PLACEHOLDER}a{FLEX_PLACEHOLDER}\x1b[44mb{FLEX_PLACEHOLDER}c\x1b[49m{FLEX_PLACEHOLDER}{FLEX_PLACEHOLDER}");
        assert_eq!(
            tree(&line),
            row(json!([
                spacer,
                txt(json!({}), json!(["a"])),
                spacer,
                bg_row("blue", txt(json!({}), json!(["b"]))),
                spacer,
                bg_row("blue", txt(json!({}), json!(["c"]))),
                spacer,
                spacer
            ]))
        );
    }

    #[test]
    fn lines_and_merging() {
        assert_eq!(ui_tree(&[]).unwrap(), Value::Null);
        assert_eq!(
            ui_tree(&["a".into(), "\x1b[32mb\x1b[39m".into()]).unwrap(),
            json!({"type": "col", "props": {"gap": 0}, "children": [
                row(json!([txt(json!({}), json!(["a"]))])),
                row(json!([color("green", "b")]))
            ]})
        );
        // 样式相同的相邻片段合并，空格保留
        assert_eq!(tree("\x1b[31m a\x1b[39m\x1b[31m  b \x1b[0m"), row(json!([color("red", " a  b ")])));
    }

    #[test]
    fn error_tree_is_red_text() {
        assert_eq!(error_tree("超限"), color("red", "超限"));
    }

    fn sizes(tree: &Value) -> Size {
        let mut size = Size::default();
        measure(tree, 0, &mut size);
        size
    }

    #[test]
    fn limits() {
        // 节点：每个字符换色时一个 text 加一个字符串
        let colored = |n: usize| (0..n).map(|i| format!("\x1b[3{}mx", i % 2 + 1)).collect::<String>();
        // 根 row、包装 text 与 n 个带色 text 及其字符串
        assert_eq!(sizes(&tree(&colored(127))).nodes, 256);
        assert_eq!(ui_tree(&[colored(128)]), Err("状态栏内容超出 Codex 的限制（节点 258 个，上限 256），请减少显示的内容".into()));

        // 文字：按 UTF-8 字节计
        let ok = "中".repeat(MAX_TEXT_BYTES / 3);
        assert_eq!(sizes(&tree(&ok)).text_bytes, MAX_TEXT_BYTES - 1);
        let err = ui_tree(&[format!("{ok}ab")]).unwrap_err();
        assert!(err.contains("文字 16385 字节，上限 16384"), "{err}");

        // JSON：长链接地址不计入文字
        let link = |n: usize| (0..n).map(|i| format!("\x1b]8;;http://h/{i}{}\x07x\x1b]8;;\x07", "a".repeat(8000))).collect::<String>();
        assert!(ui_tree(&[link(8)]).is_ok());
        let err = ui_tree(&[link(9)]).unwrap_err();
        let bytes = tree_json_len(&link(9));
        assert!(bytes > MAX_JSON_BYTES);
        assert_eq!(err, format!("状态栏内容超出 Codex 的限制（JSON {bytes} 字节，上限 65536），请减少显示的内容"));

        // 深度：转换器生成的树最多 5 层，用手工构造的树检查
        let mut deep = json!("x");
        for _ in 0..16 {
            deep = json!({"type": "bold", "children": [deep]});
        }
        assert_eq!(sizes(&deep).depth, 16);
        assert!(check_limits(&deep).is_ok());
        let deeper = json!({"type": "bold", "children": [deep, null]});
        assert_eq!(sizes(&deeper), Size { nodes: 18, text_bytes: 1, depth: 17 });
        assert_eq!(check_limits(&deeper), Err("状态栏内容超出 Codex 的限制（嵌套 17 层，上限 16），请减少显示的内容".into()));

        // 多项同时超限时都列出（末尾的 a 与最后一个 x 同色，合并）
        let err = ui_tree(&[format!("{}{}", colored(200), "a".repeat(MAX_TEXT_BYTES))]).unwrap_err();
        assert_eq!(err, "状态栏内容超出 Codex 的限制（文字 16584 字节，上限 16384；节点 402 个，上限 256），请减少显示的内容");
    }

    /// 不经限额检查的 JSON 长度
    fn tree_json_len(line: &str) -> usize {
        line_row(line).to_string().len()
    }

    fn codex() -> Codex {
        Codex {
            run_state: "ready".into(),
            rate: Ok(None),
            thread_name: None,
            service_tier: None,
            permissions: None,
            tokens: None,
            limits: Vec::new(),
        }
    }

    /// Codex 模式渲染（终端宽度未知）后转成 UI 树
    fn codex_tree(settings: Value) -> Value {
        let mut f = Fixture::with_settings(r#"{"model":"M"}"#, &settings.to_string());
        f.terminal_width = None;
        let codex = codex();
        let mut ctx = f.ctx();
        ctx.source = Source::Codex(&codex);
        ui_tree(&render_lines(&ctx).unwrap()).unwrap()
    }

    fn custom(id: &str, text: &str, extra: Value) -> Value {
        let mut v = json!({"id": id, "type": "custom-text", "customText": text});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    #[test]
    fn powerline_tree() {
        let settings = json!({
            "colorLevel": 1,
            "defaultPadding": " ",
            "powerline": {"enabled": true, "separators": ["\u{E0B0}"], "startCaps": ["\u{E0B6}"], "endCaps": ["\u{E0B4}"]},
            "lines": [
                [custom("a", "A", json!({"color": "white", "backgroundColor": "bgRed", "bold": true})),
                 custom("b", "B", json!({"color": "black", "backgroundColor": "bgBlue"})),
                 {"id": "f", "type": "flex-separator"},
                 custom("c", "C", json!({"color": "yellow"}))],
                [custom("d", "D", json!({"color": "cyan", "backgroundColor": "bgBrightGreen"}))],
            ],
        });
        let cap = |c: &str, s: &str| color(c, s);
        assert_eq!(
            codex_tree(settings),
            json!({"type": "col", "props": {"gap": 0}, "children": [
                row(json!([
                    cap("red", "\u{E0B6}"),
                    bg_row("red", txt(json!({"color": "white", "weight": "bold"}), json!([" A "]))),
                    bg_row("blue", txt(json!({}), json!([
                        txt(json!({"color": "red", "weight": "bold"}), json!(["\u{E0B0}"])),
                        color("black", " B ")
                    ]))),
                    cap("blue", "\u{E0B4}"),
                    {"type": "spacer"},
                    txt(json!({}), json!(["\u{E0B6}", color("yellow", " C "), "\u{E0B4}"]))
                ])),
                row(json!([
                    cap("#00ff00", "\u{E0B6}"),
                    bg_row("#00ff00", color("cyan", " D ")),
                    cap("#00ff00", "\u{E0B4}")
                ]))
            ]})
        );
    }

    #[test]
    fn gradient_trees_fit() {
        let line = || {
            json!([
                custom("a", "Model Opus", json!({"backgroundColor": "bgBlue"})),
                custom("b", "Ctx 42%", json!({"backgroundColor": "bgMagenta"})),
                {"id": "f", "type": "flex-separator"},
                custom("c", "main +3 -1", json!({"backgroundColor": "bgCyan"})),
            ])
        };
        for powerline in [false, true] {
            for level in [2, 3] {
                let settings = json!({
                    "colorLevel": level,
                    "overrideForegroundColor": "gradient:rainbow",
                    "powerline": {"enabled": powerline, "separators": ["\u{E0B0}"], "startCaps": ["\u{E0B6}"], "endCaps": ["\u{E0B4}"]},
                    "lines": [line(), line()],
                });
                let tree = codex_tree(settings);
                assert!(check_limits(&tree).is_ok());
                let rows = tree["children"].as_array().unwrap();
                assert_eq!(rows.len(), 2);
                for r in rows {
                    let items = r["children"].as_array().unwrap();
                    // 每行恰好一个 spacer，背景组都是嵌套 row
                    assert_eq!(items.iter().filter(|i| i["type"] == "spacer").count(), 1, "{r}");
                    let backgrounds: Vec<&Value> = items.iter().filter_map(|i| i["props"].get("background")).collect();
                    assert_eq!(backgrounds.len(), 3, "{r}");
                    // 渐变按列着色，文字逐字保留
                    let mut text = String::new();
                    collect_text(r, &mut text);
                    assert!(text.contains("Model Opus") && text.contains("Ctx 42%") && text.contains("main +3 -1"), "{text}");
                }
                let size = sizes(&tree);
                assert!(size.nodes <= MAX_NODES && size.depth <= 5, "{size:?}");
            }
        }
    }

    fn collect_text(node: &Value, out: &mut String) {
        match node {
            Value::String(s) => out.push_str(s),
            _ => {
                for child in node["children"].as_array().into_iter().flatten() {
                    collect_text(child, out);
                }
            }
        }
    }
}
