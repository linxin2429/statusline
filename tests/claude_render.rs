// 渲染引擎：颜色、padding、分隔符与 merge、覆盖色、flex 与截断、多行、powerline、渐变、Unicode 宽度、OSC 8 链接
mod common;

use common::*;

const PL: &str = "\u{E0B0}";

fn t(s: &str) -> Value {
    widget("custom-text", json!({ "customText": s }))
}

/// custom-text 合并额外字段
fn tw(s: &str, extra: Value) -> Value {
    let mut item = t(s);
    for (k, v) in extra.as_object().unwrap() {
        item[k] = v.clone();
    }
    item
}

fn sep() -> Value {
    json!({ "id": "sep", "type": "separator" })
}

fn sep_with(extra: Value) -> Value {
    let mut item = sep();
    for (k, v) in extra.as_object().unwrap() {
        item[k] = v.clone();
    }
    item
}

fn flex() -> Value {
    json!({ "id": "flex", "type": "flex-separator" })
}

/// 顶层字段 + 多行
fn cfg(lines: Value, extra: Value) -> Value {
    let mut s = json!({ "version": 3, "colorLevel": 0, "lines": lines });
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    s
}

/// 渲染选项：终端宽度与 stdin
struct Opts {
    width: Option<String>,
    stdin: Option<Value>,
}

const DEFAULT: Opts = Opts { width: None, stdin: None };

fn width(w: impl ToString) -> Opts {
    Opts { width: Some(w.to_string()), stdin: None }
}

/// 渲染并返回去掉 `ESC[0m` 前缀、NBSP 还原后的原始行（保留 ANSI）
fn raw_with(settings: &Value, opts: Opts) -> Vec<String> {
    let mut sb = Sandbox::new();
    if let Some(w) = opts.width {
        sb.env("CCSTATUSLINE_WIDTH", w);
    }
    sb.settings(settings);
    let stdin = opts.stdin.unwrap_or_else(|| json!({ "cwd": sb.work }));
    let out = sb.run(&stdin);
    assert_eq!((out.code(), out.stderr.as_str()), (0, ""), "stdout: {:?}", out.stdout);
    for l in out.stdout.split_terminator('\n') {
        assert!(l.starts_with("\x1b[0m") && !l.contains(' '), "输出封装: {l:?}");
    }
    out.lines()
}

fn raw(settings: &Value) -> Vec<String> {
    raw_with(settings, DEFAULT)
}

fn vis_with(settings: &Value, opts: Opts) -> Vec<String> {
    raw_with(settings, opts).iter().map(|l| strip_ansi(l)).collect()
}

fn vis(settings: &Value) -> Vec<String> {
    vis_with(settings, DEFAULT)
}

/// 单行配置（colorLevel 由 level 指定）
fn one(items: Value, level: u8, extra: Value) -> Value {
    let mut s = cfg(json!([items]), extra);
    s["colorLevel"] = json!(level);
    s
}

// ---------- 颜色 ----------

#[test]
fn colors_by_level() {
    // (colorLevel, color, backgroundColor, 期望)；文本固定为 x，Null 表示不设置该键
    let n = Value::Null;
    let cases = [
        // level 0：命名颜色无序列，ansi256 与 hex 照常输出
        (0, json!("red"), json!("bgRed"), "x"),
        (0, json!("ansi256:12"), n.clone(), "\x1b[38;5;12mx\x1b[39m"),
        (0, json!("hex:1A2b3C"), json!("hex:FFFFFF"), "\x1b[48;2;255;255;255m\x1b[38;2;26;43;60mx\x1b[39m\x1b[49m"),
        // level 1：ansi16
        (1, json!("red"), n.clone(), "\x1b[31mx\x1b[39m"),
        (1, json!("brightBlack"), json!("bgBrightWhite"), "\x1b[107m\x1b[90mx\x1b[39m\x1b[49m"),
        (1, n.clone(), n.clone(), "\x1b[37mx\x1b[39m"),
        // level 2：ansi256
        (2, json!("red"), json!("bgBlue"), "\x1b[48;5;26m\x1b[38;5;160mx\x1b[39m\x1b[49m"),
        (2, json!("brightCyan"), n.clone(), "\x1b[38;5;80mx\x1b[39m"),
        (2, n.clone(), n.clone(), "\x1b[38;5;188mx\x1b[39m"),
        // level 3：truecolor
        (3, json!("red"), json!("bgCyan"), "\x1b[48;2;6;152;154m\x1b[38;2;204;0;0mx\x1b[39m\x1b[49m"),
        (3, n.clone(), n.clone(), "\x1b[38;2;211;215;207mx\x1b[39m"),
        (3, json!("ansi256:200"), json!("ansi256:0"), "\x1b[48;5;0m\x1b[38;5;200mx\x1b[39m\x1b[49m"),
        // 不在颜色表中的名字（区分大小写）、越界或格式错误的自定义色：无序列
        (2, json!("gray"), json!("bgGray"), "x"),
        (2, json!("grey"), n.clone(), "x"),
        (2, json!("Red"), n.clone(), "x"),
        (2, json!("ansi256:256"), json!("ansi256:-1"), "x"),
        (2, json!("ansi256:"), n.clone(), "x"),
        (2, json!("hex:12345"), json!("hex:#123456"), "x"),
        (2, json!("hex:GGGGGG"), n.clone(), "x"),
        // parseInt 语义：前导空白与尾随非数字
        (2, json!("ansi256: 7"), json!("ansi256:12abc"), "\x1b[48;5;12m\x1b[38;5;7mx\x1b[39m\x1b[49m"),
        (2, json!("ansi256:-0"), json!("ansi256:+3"), "\x1b[48;5;3m\x1b[38;5;0mx\x1b[39m\x1b[49m"),
        // 空串不回退到默认色
        (2, json!(""), json!(""), "x"),
        // 命名颜色的前景/背景由名字决定：背景位置写前景名仍输出前景序列，后缀仍是 49
        (2, json!(""), json!("red"), "\x1b[38;5;160mx\x1b[49m"),
        (2, json!("bgRed"), n.clone(), "\x1b[48;5;160mx\x1b[39m"),
    ];
    let sb = Sandbox::new();
    for (level, color, bg, expected) in cases {
        let mut item = t("x");
        if !color.is_null() {
            item["color"] = color.clone();
        }
        if !bg.is_null() {
            item["backgroundColor"] = bg.clone();
        }
        sb.settings(&one(json!([item]), level, json!({})));
        let out = sb.run_cwd();
        assert_eq!((out.code(), out.stderr.as_str()), (0, ""));
        assert_eq!(out.lines(), [expected], "level {level} color {color} bg {bg}");
    }
}

#[test]
fn bold_and_dim() {
    let items = json!([
        tw("bold", json!({ "color": "red", "bold": true })),
        tw("dim", json!({ "color": "green", "dim": true })),
        tw("bd", json!({ "bold": true, "dim": true })),
        tw("x(p)y", json!({ "color": "cyan", "dim": "parens" })),
        tw("q(p)", json!({ "color": "cyan", "dim": "parens", "bold": true })),
        tw("((a))(b)", json!({ "dim": "parens", "color": "" })),
        tw("n", json!({ "bold": false, "dim": false })),
    ]);
    // level 0：只有加粗与暗化序列
    assert_eq!(
        raw(&one(items.clone(), 0, json!({}))),
        [
            "\x1b[1mbold\x1b[22m\x1b[2mdim\x1b[22m\x1b[1m\x1b[2mbd\x1b[22mx\x1b[2m(p)\x1b[22my\x1b[1mq\x1b[2m(p)\x1b[22;1m\x1b[22m(\x1b[2m(a)\x1b[22m)\x1b[2m(b)\x1b[22mn"
        ]
    );
    // level 1：[1m][2m][fg]文本[39m][22m]
    assert_eq!(
        raw(&one(items, 1, json!({}))),
        [concat!(
            "\x1b[1m\x1b[31mbold\x1b[39m\x1b[22m",
            "\x1b[2m\x1b[32mdim\x1b[39m\x1b[22m",
            "\x1b[1m\x1b[2m\x1b[37mbd\x1b[39m\x1b[22m",
            "\x1b[36mx\x1b[2m(p)\x1b[22my\x1b[39m",
            "\x1b[1m\x1b[36mq\x1b[2m(p)\x1b[22;1m\x1b[39m\x1b[22m",
            "(\x1b[2m(a)\x1b[22m)\x1b[2m(b)\x1b[22m",
            "\x1b[37mn\x1b[39m",
        )]
    );
}

#[test]
fn global_bold() {
    let s = one(json!([t("A"), sep(), t("B")]), 1, json!({ "globalBold": true }));
    assert_eq!(raw(&s), ["\x1b[1m\x1b[37mA\x1b[39m\x1b[22m\x1b[1m | \x1b[22m\x1b[1m\x1b[37mB\x1b[39m\x1b[22m"]);
}

// ---------- padding、分隔符、merge ----------

#[test]
fn padding_sides() {
    let ab = json!([t("A"), t("B")]);
    let cases = [
        (json!({ "defaultPadding": " " }), " A  B "),
        (json!({ "defaultPadding": " ", "defaultPaddingSide": "left" }), " A B"),
        (json!({ "defaultPadding": " ", "defaultPaddingSide": "right" }), "A B "),
        (json!({ "defaultPadding": "<>", "defaultPaddingSide": "both" }), "<>A<><>B<>"),
        (json!({ "defaultPadding": "" }), "AB"),
    ];
    for (extra, expected) in cases {
        assert_eq!(vis(&one(ab.clone(), 0, extra.clone())), [expected], "{extra}");
    }
}

#[test]
fn padding_colors() {
    let pad = json!({ "defaultPadding": " " });
    // 没有背景：chalk.reset 包裹 padding
    assert_eq!(raw(&one(json!([t("A")]), 1, pad.clone())), ["\x1b[0m \x1b[0m\x1b[37mA\x1b[39m\x1b[0m \x1b[0m"]);
    // level 0：chalk 不输出样式
    assert_eq!(raw(&one(json!([t("A")]), 0, pad.clone())), [" A "]);
    // widget 有背景：padding 带同样的背景
    assert_eq!(
        raw(&one(json!([tw("A", json!({ "backgroundColor": "bgRed" }))]), 1, pad.clone())),
        ["\x1b[41m \x1b[49m\x1b[41m\x1b[37mA\x1b[39m\x1b[49m\x1b[41m \x1b[49m"]
    );
    // 前景覆盖：padding 也带覆盖的前景
    assert_eq!(
        raw(&one(json!([t("A")]), 1, json!({ "defaultPadding": " ", "overrideForegroundColor": "yellow" }))),
        ["\x1b[33m \x1b[39m\x1b[33mA\x1b[39m\x1b[33m \x1b[39m"]
    );
}

#[test]
fn separator_widgets() {
    let cases = [
        (json!([t("A"), sep(), t("B")]), json!({}), "A | B"),
        (json!([t("A"), sep_with(json!({ "character": "," })), t("B")]), json!({}), "A, B"),
        (json!([t("A"), sep_with(json!({ "character": "-" })), t("B")]), json!({}), "A - B"),
        (json!([t("A"), sep_with(json!({ "character": " " })), t("B")]), json!({}), "A B"),
        (json!([t("A"), sep_with(json!({ "character": "/" })), t("B")]), json!({}), "A/B"),
        (json!([t("A"), sep_with(json!({ "character": "" })), t("B")]), json!({}), "AB"),
        // 行首、行尾、前一个 widget 为空时的分隔符不输出；未知类型渲染为空
        (json!([sep(), t("A"), sep(), t(""), sep(), widget("no-such", json!({})), sep(), t("B"), sep()]), json!({}), "A | B"),
        // 连续分隔符都向前找到同一个非空 widget，全部保留
        (json!([t("A"), sep(), sep(), t("B")]), json!({}), "A |  | B"),
        // defaultSeparator：自动插入，也作为 separator widget 的默认字符
        (json!([t("A"), t("B"), t("C")]), json!({ "defaultSeparator": "|" }), "A | B | C"),
        (json!([t("A"), t("B"), t("C")]), json!({ "defaultSeparator": "->" }), "A->B->C"),
        (json!([t("A"), t("B")]), json!({ "defaultSeparator": "" }), "AB"),
        (json!([t("A"), sep(), t("B")]), json!({ "defaultSeparator": "|" }), "A |  |  | B"),
        (json!([t("A"), sep(), t("B")]), json!({ "defaultSeparator": "," }), "A, , , B"),
    ];
    for (items, extra, expected) in cases {
        assert_eq!(vis(&one(items.clone(), 0, extra.clone())), [expected], "{items} {extra}");
    }
}

#[test]
fn separator_colors() {
    // 默认 gray 不在颜色表中，无序列；指定颜色时与 widget 相同的着色方式
    assert_eq!(raw(&one(json!([t("A"), sep(), t("B")]), 2, json!({}))), ["\x1b[38;5;188mA\x1b[39m | \x1b[38;5;188mB\x1b[39m"]);
    assert_eq!(
        raw(&one(json!([t("A"), sep_with(json!({ "color": "red", "backgroundColor": "bgBlue", "bold": true })), t("B")]), 1, json!({}))),
        ["\x1b[37mA\x1b[39m\x1b[1m\x1b[44m\x1b[31m | \x1b[39m\x1b[49m\x1b[22m\x1b[37mB\x1b[39m"]
    );
}

#[test]
fn merge_options() {
    let p = json!({ "defaultSeparator": "|" });
    let pp = json!({ "defaultSeparator": "|", "defaultPadding": " " });
    let cases = [
        (json!([tw("A", json!({ "merge": true })), t("B"), t("C")]), p.clone(), "AB | C"),
        (json!([tw("A", json!({ "merge": true })), t("B"), t("C")]), pp.clone(), " A  B  |  C "),
        (json!([tw("A", json!({ "merge": "no-padding" })), t("B"), t("C")]), pp.clone(), " AB  |  C "),
        (json!([tw("A", json!({ "merge": false })), t("B")]), p.clone(), "A | B"),
        // 只看前一个元素的 merge，不检查后面是否有内容：被合并的空 widget 之后不插分隔符
        (json!([tw("A", json!({ "merge": true })), t(""), t("B")]), p.clone(), "AB"),
        // no-padding 的后一个是 separator 时保留尾部 padding
        (json!([tw("A", json!({ "merge": "no-padding" })), sep(), t("B")]), json!({ "defaultPadding": " " }), " A  |  B "),
    ];
    for (items, extra, expected) in cases {
        assert_eq!(vis(&one(items.clone(), 0, extra.clone())), [expected], "{items} {extra}");
    }
}

#[test]
fn inherit_separator_colors() {
    let inherit = json!({ "inheritSeparatorColors": true });
    let cases = [
        // 只看紧邻的前一个 item：第二个分隔符前面是分隔符，不继承
        (
            json!([tw("A", json!({ "color": "red" })), sep(), sep(), t("B")]),
            inherit.clone(),
            "\x1b[31mA\x1b[39m\x1b[31m | \x1b[39m | \x1b[37mB\x1b[39m",
        ),
        (
            json!([tw("A", json!({ "color": "red" })), sep(), t("B")]),
            inherit.clone(),
            "\x1b[31mA\x1b[39m\x1b[31m | \x1b[39m\x1b[37mB\x1b[39m",
        ),
        // 前一个 widget 没有 color：取它的默认色，同时继承背景与加粗
        (
            json!([tw("A", json!({ "backgroundColor": "bgBlue", "bold": true })), sep(), t("B")]),
            inherit.clone(),
            "\x1b[1m\x1b[44m\x1b[37mA\x1b[39m\x1b[49m\x1b[22m\x1b[1m\x1b[44m\x1b[37m | \x1b[39m\x1b[49m\x1b[22m\x1b[37mB\x1b[39m",
        ),
        // 分隔符自己有颜色时不继承
        (
            json!([tw("A", json!({ "color": "red" })), sep_with(json!({ "color": "green" })), t("B")]),
            inherit.clone(),
            "\x1b[31mA\x1b[39m\x1b[32m | \x1b[39m\x1b[37mB\x1b[39m",
        ),
        // 自动分隔符同样继承前一个 widget 的颜色
        (
            json!([tw("A", json!({ "color": "green" })), t("B")]),
            json!({ "inheritSeparatorColors": true, "defaultSeparator": "|" }),
            "\x1b[32mA\x1b[39m\x1b[32m | \x1b[39m\x1b[37mB\x1b[39m",
        ),
        // 关闭时自动分隔符不着色
        (
            json!([tw("A", json!({ "color": "green" })), t("B")]),
            json!({ "defaultSeparator": "|" }),
            "\x1b[32mA\x1b[39m | \x1b[37mB\x1b[39m",
        ),
    ];
    for (items, extra, expected) in cases {
        assert_eq!(raw(&one(items.clone(), 1, extra.clone())), [expected], "{items} {extra}");
    }
}

#[test]
fn color_overrides() {
    let a = || tw("A", json!({ "color": "red", "backgroundColor": "bgGreen" }));
    let cases = [
        (
            json!([a()]),
            json!({ "overrideForegroundColor": "yellow", "overrideBackgroundColor": "bgBlue" }),
            "\x1b[44m\x1b[33mA\x1b[39m\x1b[49m",
        ),
        (json!([a()]), json!({ "overrideForegroundColor": "none", "overrideBackgroundColor": "" }), "\x1b[42m\x1b[31mA\x1b[39m\x1b[49m"),
        // 覆盖色也作用于分隔符
        (
            json!([t("A"), sep(), t("B")]),
            json!({ "overrideForegroundColor": "yellow" }),
            "\x1b[33mA\x1b[39m\x1b[33m | \x1b[39m\x1b[33mB\x1b[39m",
        ),
        (
            json!([t("A"), t("B")]),
            json!({ "defaultSeparator": "|", "overrideForegroundColor": "yellow", "overrideBackgroundColor": "bgBlue" }),
            "\x1b[44m\x1b[33mA\x1b[39m\x1b[49m\x1b[44m\x1b[33m | \x1b[39m\x1b[49m\x1b[44m\x1b[33mB\x1b[39m\x1b[49m",
        ),
    ];
    for (items, extra, expected) in cases {
        assert_eq!(raw(&one(items.clone(), 1, extra.clone())), [expected], "{items} {extra}");
    }
}

#[test]
fn minimalist_and_raw_value() {
    let stdin = json!({ "model": "Opus", "cost": { "total_cost_usd": 1.5 } });
    let items =
        |raw: Value| json!([widget("session-cost", json!({ "rawValue": raw })), sep(), widget("model", json!({ "rawValue": raw }))]);
    let cases = [
        (items(json!(false)), json!({}), "费用: $1.50 | 模型: Opus"),
        (items(json!(true)), json!({}), "$1.50 | Opus"),
        // minimalistMode 覆盖显式的 rawValue: false
        (items(json!(false)), json!({ "minimalistMode": true }), "$1.50 | Opus"),
    ];
    for (items, extra, expected) in cases {
        let opts = Opts { width: None, stdin: Some(stdin.clone()) };
        assert_eq!(vis_with(&one(items, 0, extra.clone()), opts), [expected], "{extra}");
    }
}

// ---------- flex 与截断 ----------

fn spaces(n: usize) -> String {
    " ".repeat(n)
}

#[test]
fn flex_modes() {
    let ab = json!([t("A"), flex(), t("B")]);
    let ctx = |pct: Value| Some(json!({ "context_window": { "used_percentage": pct } }));
    // 宽度 120：full 为 114，full-minus-40 为 80
    let full = format!("A{}B", spaces(112));
    let minus = format!("A{}B", spaces(78));
    let cases = [
        (json!({ "flexMode": "full" }), None, &full),
        (json!({ "flexMode": "full-minus-40" }), None, &minus),
        (json!({}), None, &minus),
        // full-until-compact：上下文百分比 ≥ compactThreshold（默认 60）时减 40，否则减 6
        (json!({ "flexMode": "full-until-compact" }), ctx(json!(70)), &minus),
        (json!({ "flexMode": "full-until-compact" }), ctx(json!(60)), &minus),
        (json!({ "flexMode": "full-until-compact" }), ctx(json!(59.9)), &full),
        (json!({ "flexMode": "full-until-compact" }), None, &full),
        (json!({ "flexMode": "full-until-compact", "compactThreshold": 25 }), ctx(json!(30)), &minus),
        (json!({ "flexMode": "full-until-compact", "compactThreshold": 25 }), ctx(json!("20")), &full),
        // 没有 used_percentage 时由 current_usage / context_window_size 计算（75%）
        (
            json!({ "flexMode": "full-until-compact" }),
            Some(json!({ "context_window": { "context_window_size": 200_000, "current_usage": { "input_tokens": 150_000 } } })),
            &minus,
        ),
    ];
    for (extra, stdin, expected) in cases {
        let opts = Opts { width: None, stdin: stdin.clone() };
        assert_eq!(vis_with(&one(ab.clone(), 0, extra.clone()), opts), [expected.as_str()], "{extra} {stdin:?}");
    }
}

#[test]
fn flex_distribution() {
    let full = json!({ "flexMode": "full" });
    // 宽度 50 → 有效 44；余数从左往右分配
    assert_eq!(
        vis_with(&one(json!([t("A"), flex(), t("B"), flex(), t("C")]), 0, full.clone()), width("50")),
        [format!("A{}B{}C", spaces(21), spaces(20))]
    );
    // 行首的 flex 与分隔符后的 flex
    assert_eq!(vis_with(&one(json!([flex(), t("A")]), 0, full.clone()), width("50")), [format!("{}A", spaces(43))]);
    assert_eq!(vis_with(&one(json!([t("A"), sep(), flex(), t("B")]), 0, full.clone()), width("50")), [format!("A | {}B", spaces(39))]);
    // 内容恰好是 FLEX 的元素也被当作 flex 位置（仅当存在 flex-separator 时）
    assert_eq!(
        vis_with(&one(json!([t("A"), flex(), t("FLEX"), t("B")]), 0, full.clone()), width("50")),
        [format!("A{}{}B", spaces(21), spaces(21))]
    );
    assert_eq!(vis_with(&one(json!([t("A"), t("FLEX")]), 0, full.clone()), width("50")), ["AFLEX"]);
    // 内容超出宽度时 flex 为 0 宽，随后截断
    assert_eq!(
        vis_with(&one(json!([t(&"x".repeat(50)), flex(), t("B")]), 0, full.clone()), width("50")),
        [format!("{}...", "x".repeat(41))]
    );
}

#[test]
fn flex_with_degenerate_width() {
    let long = "x".repeat(60);
    // full-minus-40 且宽度 30：有效宽度 -10，flex 宽 0，且不截断
    assert_eq!(vis_with(&one(json!([t("A"), flex(), t(&long)]), 0, json!({})), width("30")), [format!("A{long}")]);
    // full 且宽度 6：有效宽度 0，flex 显示为灰色 " | "，不截断
    assert_eq!(vis_with(&one(json!([t("A"), flex(), t(&long)]), 0, json!({ "flexMode": "full" })), width("6")), [format!("A | {long}")]);
    assert_eq!(
        raw_with(&one(json!([t("A"), flex(), t("B")]), 1, json!({ "flexMode": "full" })), width("6")),
        ["\x1b[37mA\x1b[39m\x1b[90m | \x1b[39m\x1b[37mB\x1b[39m"]
    );
}

#[test]
fn truncation_widths() {
    let x = |n: usize| "x".repeat(n);
    // (CCSTATUSLINE_WIDTH, flexMode, 文本长度, 期望)；full-minus-40 的有效宽度为宽度减 40
    let cases: [(&'static str, &str, usize, String); 9] = [
        ("120", "full-minus-40", 80, x(80)),
        ("120", "full-minus-40", 81, format!("{}...", x(77))),
        ("44", "full-minus-40", 10, "x...".into()),
        ("43", "full-minus-40", 10, "...".into()),
        ("42", "full-minus-40", 10, "..".into()),
        ("41", "full-minus-40", 10, ".".into()),
        // 有效宽度 0：不截断
        ("40", "full-minus-40", 81, x(81)),
        ("20", "full", 20, format!("{}...", x(11))),
        ("20", "full", 14, x(14)),
    ];
    for (w, mode, len, expected) in cases {
        let s = one(json!([t(&x(len))]), 0, json!({ "flexMode": mode }));
        assert_eq!(vis_with(&s, width(w)), [expected.as_str()], "width {w} {mode} len {len}");
    }
}

#[test]
fn truncation_keeps_preceding_escapes_only() {
    let x = |n: usize| "x".repeat(n);
    // 截断点之前的序列保留，之后的全部丢弃，不补复位序列
    let s = one(json!([tw(&x(81), json!({ "color": "red" }))]), 2, json!({}));
    assert_eq!(raw(&s), [format!("\x1b[38;5;160m{}...", x(77))]);
    // 有效宽度 ≤ 3：只输出点，不保留任何序列
    assert_eq!(raw_with(&s, width("42")), [".."]);
    // 两个 widget：截断发生在第二个中间
    let s = one(json!([tw("ab", json!({ "color": "red" })), tw(&x(10), json!({ "color": "blue" }))]), 2, json!({}));
    assert_eq!(raw_with(&s, width("48")), ["\x1b[38;5;160mab\x1b[39m\x1b[38;5;26mxxx..."]);
}

// ---------- 多行与 powerline ----------

fn pl(lines: Value, level: u8, powerline: Value, extra: Value) -> Value {
    let mut p = json!({ "enabled": true });
    for (k, v) in powerline.as_object().unwrap() {
        p[k] = v.clone();
    }
    let mut s = cfg(lines, extra);
    s["colorLevel"] = json!(level);
    s["powerline"] = p;
    s
}

#[test]
fn multiple_lines() {
    let s = cfg(json!([[t("one")], [], [t("")], [t("two"), sep(), t("2")], [t("three")]]), json!({}));
    assert_eq!(vis(&s), ["one", "two | 2", "three"]);
}

#[test]
fn powerline_basic() {
    // 默认分隔符 E0B0；元素顺序 [fg][bg]文本[49m][39m]
    assert_eq!(
        raw(&pl(json!([[t("A"), t("B")]]), 2, json!({}), json!({}))),
        [format!("\x1b[38;5;188mA\x1b[49m\x1b[39m{PL}\x1b[38;5;188mB\x1b[49m\x1b[39m")]
    );
    // separator widget 不输出，只作为边界；flex 在没有宽度时为一个空格（这里宽度足够）
    assert_eq!(vis(&pl(json!([[t("A"), sep(), t("B")]]), 0, json!({ "separators": [">"] }), json!({}))), ["A>B"]);
    // separators 为空数组：不输出分隔符
    assert_eq!(vis(&pl(json!([[t("A"), t("B")]]), 0, json!({ "separators": [] }), json!({}))), ["AB"]);
    // overrideBackgroundColor 在 powerline 中不使用
    assert_eq!(raw(&pl(json!([[t("A")]]), 1, json!({}), json!({ "overrideBackgroundColor": "bgRed" }))), ["\x1b[37mA\x1b[49m\x1b[39m"]);
}

#[test]
fn powerline_separator_colors() {
    let gt = json!({ "separators": [">"] });
    let inv = json!({ "separators": [">"], "separatorInvertBackground": [true] });
    let el = |text: &str, fg: &str, bg: &str| format!("{fg}{bg}{text}\x1b[49m\x1b[39m");
    let cases = [
        // 两侧背景不同：前景取左侧背景色，背景取右侧
        (
            json!([tw("A", json!({ "backgroundColor": "bgRed" })), tw("B", json!({ "backgroundColor": "bgBlue" }))]),
            gt.clone(),
            format!("{}\x1b[31m\x1b[44m>\x1b[39m\x1b[49m{}", el("A", "\x1b[37m", "\x1b[41m"), el("B", "\x1b[37m", "\x1b[44m")),
        ),
        (
            json!([tw("A", json!({ "backgroundColor": "bgRed" })), tw("B", json!({ "backgroundColor": "bgBlue" }))]),
            inv.clone(),
            format!("{}\x1b[34m\x1b[41m>\x1b[39m\x1b[49m{}", el("A", "\x1b[37m", "\x1b[41m"), el("B", "\x1b[37m", "\x1b[44m")),
        ),
        // 两侧背景相同：前景取左侧（反色时取右侧）元素的前景
        (
            json!([
                tw("A", json!({ "backgroundColor": "bgRed", "color": "yellow" })),
                tw("B", json!({ "backgroundColor": "bgRed", "color": "green" }))
            ]),
            gt.clone(),
            format!("{}\x1b[33m\x1b[41m>\x1b[39m\x1b[49m{}", el("A", "\x1b[33m", "\x1b[41m"), el("B", "\x1b[32m", "\x1b[41m")),
        ),
        (
            json!([
                tw("A", json!({ "backgroundColor": "bgRed", "color": "yellow" })),
                tw("B", json!({ "backgroundColor": "bgRed", "color": "green" }))
            ]),
            inv.clone(),
            format!("{}\x1b[32m\x1b[41m>\x1b[39m\x1b[49m{}", el("A", "\x1b[33m", "\x1b[41m"), el("B", "\x1b[32m", "\x1b[41m")),
        ),
        // 只有一侧有背景：前景取该背景色
        (
            json!([tw("A", json!({ "backgroundColor": "bgRed" })), t("B")]),
            inv.clone(),
            format!("{}\x1b[31m>\x1b[39m{}", el("A", "\x1b[37m", "\x1b[41m"), el("B", "\x1b[37m", "")),
        ),
        (
            json!([t("A"), tw("B", json!({ "backgroundColor": "bgBlue" }))]),
            gt.clone(),
            format!("{}\x1b[34m>\x1b[39m{}", el("A", "\x1b[37m", ""), el("B", "\x1b[37m", "\x1b[44m")),
        ),
        // ansi256 背景按原样作为分隔符前景
        (
            json!([tw("A", json!({ "backgroundColor": "ansi256:73" })), t("B")]),
            gt.clone(),
            format!("{}\x1b[38;5;73m>\x1b[39m{}", el("A", "\x1b[37m", "\x1b[48;5;73m"), el("B", "\x1b[37m", "")),
        ),
    ];
    for (items, powerline, expected) in cases {
        assert_eq!(raw(&pl(json!([items]), 1, powerline.clone(), json!({}))), [expected], "{items} {powerline}");
    }
}

#[test]
fn powerline_themes() {
    let ab = json!([[t("A"), t("B")]]);
    let nord = json!({ "theme": "nord" });
    // level 1：nord 表 1，端帽前景取相邻元素的背景色
    assert_eq!(
        raw(&pl(ab.clone(), 1, json!({ "theme": "nord", "startCaps": ["<"], "endCaps": [">"] }), json!({}))),
        [format!(
            "\x1b[96m<\x1b[39m\x1b[30m\x1b[106mA\x1b[49m\x1b[39m\x1b[96m\x1b[100m{PL}\x1b[39m\x1b[49m\x1b[97m\x1b[100mB\x1b[49m\x1b[39m\x1b[90m>\x1b[39m"
        )]
    );
    // level 2：ansi256 表
    assert_eq!(
        raw(&pl(ab.clone(), 2, nord.clone(), json!({}))),
        [format!(
            "\x1b[38;5;16m\x1b[48;5;73mA\x1b[49m\x1b[39m\x1b[38;5;73m\x1b[48;5;239m{PL}\x1b[39m\x1b[49m\x1b[38;5;254m\x1b[48;5;239mB\x1b[49m\x1b[39m"
        )]
    );
    // level 3：hex 表；主题色覆盖 widget 自身的颜色
    assert_eq!(
        raw(&pl(json!([[tw("A", json!({ "color": "red", "backgroundColor": "bgRed" }))]]), 3, nord.clone(), json!({}))),
        ["\x1b[38;2;46;52;64m\x1b[48;2;136;192;208mA\x1b[49m\x1b[39m"]
    );
    // level 0：命名色为空序列，但复位后缀照常输出
    assert_eq!(raw(&pl(ab.clone(), 0, nord.clone(), json!({}))), [format!("A\x1b[49m\x1b[39m{PL}\x1b[39m\x1b[49mB\x1b[49m\x1b[39m")]);
    // 未知主题与 custom：不用主题
    for theme in ["nope", "custom", "Nord"] {
        assert_eq!(
            raw(&pl(ab.clone(), 1, json!({ "theme": theme, "separators": [">"] }), json!({}))),
            ["\x1b[37mA\x1b[49m\x1b[39m>\x1b[37mB\x1b[49m\x1b[39m"],
            "{theme}"
        );
    }
    // 主题色按 5 个循环
    let six = json!([[t("1"), t("2"), t("3"), t("4"), t("5"), t("6")]]);
    let line = &raw(&pl(six, 1, json!({ "theme": "nord", "separators": [] }), json!({})))[0];
    assert!(line.ends_with("\x1b[30m\x1b[106m6\x1b[49m\x1b[39m"), "{line:?}");
}

#[test]
fn powerline_theme_across_lines_and_merge() {
    let lines = json!([[t("A"), t("B")], [t("C")]]);
    let el = |text: &str, fg: u8, bg: u8| format!("\x1b[{fg}m\x1b[{bg}m{text}\x1b[49m\x1b[39m");
    // 不延续：每行从主题第 0 色开始
    assert_eq!(raw(&pl(lines.clone(), 1, json!({ "theme": "nord", "separators": [] }), json!({})))[1], el("C", 30, 106));
    // 延续：第二行接着用第 2 色
    assert_eq!(
        raw(&pl(lines, 1, json!({ "theme": "nord", "separators": [], "continueThemeAcrossLines": true }), json!({})))[1],
        el("C", 97, 44)
    );
    // 合并的元素共用一个主题色，中间没有分隔符
    let merged = json!([[tw("A", json!({ "merge": true })), t("B"), t("C")]]);
    assert_eq!(
        raw(&pl(merged, 1, json!({ "theme": "nord", "separators": [">"] }), json!({}))),
        [format!("{}{}\x1b[96m\x1b[100m>\x1b[39m\x1b[49m{}", el("A", 30, 106), el("B", 30, 106), el("C", 97, 100))]
    );
    // no-padding 合并：合并处两侧都不加 padding
    let merged = json!([[tw("A", json!({ "merge": "no-padding" })), t("B"), t("C")]]);
    assert_eq!(vis(&pl(merged, 0, json!({ "separators": [">"] }), json!({ "defaultPadding": " " }))), [" AB > C "]);
}

#[test]
fn powerline_separator_index_across_lines() {
    let p = json!({ "separators": ["1", "2", "3"] });
    let cases = [
        (json!([[t("A"), t("B"), t("C")], [t("D"), t("E")]]), vec!["A1B2C", "D3E"]),
        // 没有输出的行不推进序号
        (json!([[t("A"), t("B")], [t(""), t("")], [], [t("C"), t("D")]]), vec!["A1B", "C2D"]),
        // 只有一个 widget 的行没有分隔符位
        (json!([[t("A")], [t("B"), t("C")]]), vec!["A", "B1C"]),
        // 合并的元素之间不占分隔符位
        (json!([[tw("A", json!({ "merge": true })), t("B"), t("C")], [t("D"), t("E")]]), vec!["AB1C", "D2E"]),
    ];
    for (lines, expected) in cases {
        assert_eq!(vis(&pl(lines.clone(), 0, p.clone(), json!({}))), expected, "{lines}");
    }
}

#[test]
fn powerline_caps_and_flex_segments() {
    let caps = json!({ "separators": [">"], "startCaps": ["[", "("], "endCaps": ["]", ")"] });
    let s = pl(json!([[t("A"), flex(), t("B")], [t("C")]]), 0, caps, json!({ "flexMode": "full" }));
    // 宽度 26 → 有效 20；每段各有首尾端帽，第二行的端帽序号接着第一行的段数
    let lines = raw_with(&s, width("26"));
    assert_eq!(lines, [format!("[A\x1b[49m\x1b[39m]{}(B\x1b[49m\x1b[39m)", spaces(14)), "[C\x1b[49m\x1b[39m]".to_string()]);
    // 有效宽度为负：每个 flex 一个空格，不截断
    let s = pl(json!([[t("A"), flex(), t(&"x".repeat(30))]]), 0, json!({}), json!({}));
    assert_eq!(vis_with(&s, width("30")), [format!("A {}", "x".repeat(30))]);
    // 有效宽度为正：超出时截断
    let s = pl(json!([[t(&"x".repeat(30))]]), 0, json!({}), json!({ "flexMode": "full" }));
    assert_eq!(raw_with(&s, width("26")), [format!("{}...", "x".repeat(17))]);
}

#[test]
fn powerline_bold_and_dim() {
    let gt = json!({ "separators": [">"] });
    assert_eq!(
        raw(&pl(json!([[t("A"), t("B")]]), 1, gt.clone(), json!({ "globalBold": true }))),
        ["\x1b[1m\x1b[37mA\x1b[49m\x1b[39m>\x1b[22m\x1b[1m\x1b[37mB\x1b[49m\x1b[39m\x1b[22m"]
    );
    // dim 在元素后复位；dim 与 bold 同时且后面有分隔符时恢复 bold
    assert_eq!(
        raw(&pl(json!([[tw("A", json!({ "dim": true })), tw("B", json!({ "dim": true, "bold": true })), t("C")]]), 1, gt, json!({}))),
        [
            "\x1b[2m\x1b[37mA\x1b[49m\x1b[39m\x1b[22m>\x1b[22m\x1b[1m\x1b[2m\x1b[37mB\x1b[49m\x1b[39m\x1b[22;1m>\x1b[22m\x1b[37mC\x1b[49m\x1b[39m"
        ]
    );
    // 加粗延续到 flex 前与行尾的端帽，之后复位
    let s = pl(json!([[t("A"), flex(), t("B")]]), 0, json!({ "endCaps": [")"] }), json!({ "flexMode": "full", "globalBold": true }));
    assert_eq!(raw_with(&s, width(26)), [format!("\x1b[1mA\x1b[49m\x1b[39m)\x1b[22m{}\x1b[1mB\x1b[49m\x1b[39m)\x1b[22m", spaces(16))]);
}

#[test]
fn powerline_foreground_override() {
    // 非渐变的前景覆盖取代主题前景
    assert_eq!(
        raw(&pl(json!([[t("A")]]), 1, json!({ "theme": "nord" }), json!({ "overrideForegroundColor": "red" }))),
        ["\x1b[31m\x1b[106mA\x1b[49m\x1b[39m"]
    );
    // widget 自身的渐变前景在 powerline 中取第一个色标
    assert_eq!(
        raw(&pl(json!([[tw("AB", json!({ "color": "gradient:ff0000,0000ff" }))]]), 3, json!({}), json!({}))),
        [format!("{RED_TC}AB\x1b[49m\x1b[39m")]
    );
}

#[test]
fn powerline_auto_align() {
    let p = json!({ "separators": ["|"], "autoAlign": true });
    let cases = [
        (json!([[t("AAAA"), t("B")], [t("C"), t("DD")]]), json!({}), vec!["AAAA|B ", "C   |DD"]),
        // excludeFromAutoAlign：该行在此停止对齐
        (json!([[t("AAAA"), tw("B", json!({ "excludeFromAutoAlign": true }))], [t("C"), t("DD")]]), json!({}), vec!["AAAA|B", "C   |DD"]),
        // 合并的元素算作一列，空格补在合并组最后一个元素
        (json!([[tw("A", json!({ "merge": true })), t("A"), t("B")], [t("CCC"), t("D")]]), json!({}), vec!["AA |B", "CCC|D"]),
        // padding 计入列宽（按显示宽度）
        (json!([[t("AAAA")], [t("B")]]), json!({ "defaultPadding": "中" }), vec!["中AAAA中", "中B中   "]),
    ];
    for (lines, extra, expected) in cases {
        assert_eq!(vis(&pl(lines.clone(), 0, p.clone(), extra.clone())), expected, "{lines} {extra}");
    }
}

// ---------- 渐变 ----------

const RED_TC: &str = "\x1b[38;2;255;0;0m";
const BLUE_TC: &str = "\x1b[38;2;0;0;255m";

#[test]
fn widget_gradient_color() {
    let g = |spec: &str, text: &str| json!([tw(text, json!({ "color": spec }))]);
    let cases = [
        (3, g("gradient:ff0000,0000ff", "AB"), format!("{RED_TC}A{BLUE_TC}B\x1b[39m")),
        (2, g("gradient:ff0000,0000ff", "AB"), "\x1b[38;5;196mA\x1b[38;5;21mB\x1b[39m".to_string()),
        // ansi16 与 level 0：不着色
        (1, g("gradient:ff0000,0000ff", "AB"), "AB".to_string()),
        (0, g("gradient:ff0000,0000ff", "AB"), "AB".to_string()),
        // 空白不占色标位置
        (3, g("gradient:ff0000,0000ff", "A B"), format!("{RED_TC}A {BLUE_TC}B\x1b[39m")),
        // 按码点着色：组合字符单独取色；文本内的转义序列原样保留、不占色标
        (3, g("gradient:ff0000,0000ff", "e\u{301}"), format!("{RED_TC}e{BLUE_TC}\u{301}\x1b[39m")),
        (3, g("gradient:ff0000,0000ff", "A\x1b[1mB"), format!("{RED_TC}A\x1b[1m{BLUE_TC}B\x1b[39m")),
        // 预设名不区分大小写、两侧空白被去掉；"-" 分隔与 #/hex: 前缀
        (3, g("gradient: RAINBOW ", "AB"), format!("{RED_TC}A{RED_TC}B\x1b[39m")),
        (3, g("gradient:#ff0000-hex:0000ff", "AB"), format!("{RED_TC}A{BLUE_TC}B\x1b[39m")),
        // 少于两个有效色标：无效，不着色
        (3, g("gradient:ff0000", "AB"), "AB".to_string()),
        (3, g("gradient:ff0000,zzzzzz", "AB"), "AB".to_string()),
        // 加粗包在渐变外层
        (
            3,
            json!([tw("AB", json!({ "color": "gradient:ff0000,0000ff", "bold": true }))]),
            format!("\x1b[1m{RED_TC}A{BLUE_TC}B\x1b[39m\x1b[22m"),
        ),
        // 背景色为渐变时取第一个色标
        (
            3,
            json!([tw("AB", json!({ "color": "", "backgroundColor": "gradient:ff0000,0000ff" }))]),
            "\x1b[48;2;255;0;0mAB\x1b[49m".to_string(),
        ),
    ];
    for (level, items, expected) in cases {
        assert_eq!(raw(&one(items.clone(), level, json!({}))), [expected], "level {level} {items}");
    }
}

#[test]
fn line_gradient_override() {
    // 色标相同的渐变：每个显示簇（含空格与分隔符）都带同一个颜色序列
    let green = |level: u8| if level == 3 { "\x1b[38;2;0;255;0m" } else { "\x1b[38;5;46m" };
    let uniform = json!({ "overrideForegroundColor": "gradient:00ff00,00ff00" });
    for level in [2, 3] {
        let g = green(level);
        assert_eq!(
            raw(&one(json!([tw("A", json!({ "color": "red" })), sep(), t("B")]), level, uniform.clone())),
            [format!("{g}A{g} {g}|{g} {g}B\x1b[39m")],
            "level {level}"
        );
    }
    // 两个色标：首尾列分别取两端颜色
    assert_eq!(
        raw(&one(json!([t("AB")]), 3, json!({ "overrideForegroundColor": "gradient:ff0000,0000ff" }))),
        [format!("{RED_TC}A{BLUE_TC}B\x1b[39m")]
    );
    // 整行渐变按显示簇和列着色：组合字符随前一个字符，宽字符占两列
    for (text, expected) in [("e\u{301}x", format!("{RED_TC}e\u{301}{BLUE_TC}x\x1b[39m")), ("中A", format!("{RED_TC}中{BLUE_TC}A\x1b[39m"))]
    {
        assert_eq!(raw(&one(json!([t(text)]), 3, json!({ "overrideForegroundColor": "gradient:ff0000,0000ff" }))), [expected], "{text:?}");
    }
    // 截断之后再着色，省略号也着色
    let g = green(3);
    assert_eq!(raw_with(&one(json!([t(&"x".repeat(10))]), 3, uniform.clone()), width("46")), [format!("{g}x{g}x{g}x{g}.{g}.{g}.\x1b[39m")]);
    // ansi16：渐变覆盖不生效，widget 保留自己的颜色
    assert_eq!(
        raw(&one(json!([tw("A", json!({ "color": "red" }))]), 1, json!({ "overrideForegroundColor": "gradient:ff0000,0000ff" }))),
        ["\x1b[31mA\x1b[39m"]
    );
    // 无效渐变：前景被清空，整行也不着色
    assert_eq!(raw(&one(json!([tw("A", json!({ "color": "red" }))]), 2, json!({ "overrideForegroundColor": "gradient:zz" }))), ["A"]);
}

#[test]
fn powerline_gradient_override() {
    let g = "\x1b[38;2;0;255;0m";
    let uniform = json!({ "overrideForegroundColor": "gradient:00ff00,00ff00" });
    // 按跨元素连续的列着色，分隔符不着色
    assert_eq!(
        raw(&pl(json!([[t("A"), t("B")]]), 3, json!({ "separators": [">"] }), uniform.clone())),
        [format!("{g}A\x1b[49m\x1b[39m>{g}B\x1b[49m\x1b[39m")]
    );
    // 总宽度不超过 1 列时退回元素自己的前景
    assert_eq!(raw(&pl(json!([[t("A")]]), 3, json!({}), uniform)), ["\x1b[38;2;211;215;207mA\x1b[49m\x1b[39m"]);
}

// ---------- Unicode 宽度 ----------

#[test]
fn unicode_display_widths() {
    // flex 把行补到有效宽度 20：空格数 = 20 - 文本宽度 - 1
    let cases = [
        ("abc", 3),
        ("中文", 4),
        ("ｶ", 1),
        ("한글", 4),
        ("é", 1),
        ("e\u{301}", 1),
        ("a\u{200B}b", 2),
        ("👍", 2),
        ("👍🏽", 2),
        ("👨\u{200D}👩\u{200D}👧", 2),
        ("🇨🇳", 2),
        ("1\u{FE0F}\u{20E3}", 2),
        ("☺", 1),
        ("☺\u{FE0F}", 2),
        ("✔", 1),
        ("©", 1),
        ("🔗", 2),
    ];
    for (text, w) in cases {
        let s = one(json!([t(text), flex(), t("|")]), 0, json!({ "flexMode": "full" }));
        assert_eq!(vis_with(&s, width("26")), [format!("{text}{}|", spaces(20 - w - 1))], "{text:?} 宽 {w}");
    }
}

#[test]
fn truncation_keeps_clusters_whole() {
    // (有效宽度, 文本, 期望)；full-minus-40，保留宽度为有效宽度减 3
    let family = "👨\u{200D}👩\u{200D}👧";
    let cases = [
        (9, "中文字符测试".to_string(), "中文字...".to_string()),
        (8, "中文字符测试".to_string(), "中文...".to_string()),
        (7, format!("ab{family}cdefgh"), format!("ab{family}...")),
        (6, format!("ab{family}cdefgh"), "ab...".to_string()),
        (4, "e\u{301}".repeat(6), "e\u{301}...".to_string()),
        (5, "🇨🇳🇯🇵🇺🇸".to_string(), "🇨🇳...".to_string()),
        (6, "👍🏽👍🏽👍🏽👍🏽".to_string(), "👍🏽...".to_string()),
    ];
    for (effective, text, expected) in cases {
        assert_eq!(
            vis_with(&one(json!([t(&text)]), 0, json!({})), width(effective + 40)),
            [expected.as_str()],
            "{text:?} 宽度 {effective}"
        );
    }
}

// ---------- OSC 8 链接 ----------

#[test]
fn hyperlinks_survive_truncation() {
    let link = json!([widget("link", json!({ "metadata": { "url": "https://example.com", "text": "Documentation" } }))]);
    let open = "\x1b]8;;https://example.com/\x1b\\";
    let close = "\x1b]8;;\x1b\\";
    // "🔗 Documentation" 宽 16：恰好放下时原样输出
    assert_eq!(raw_with(&one(link.clone(), 0, json!({})), width("56")), [format!("{open}🔗 Documentation{close}")]);
    // 截断时补上关闭序列（结束符与打开时一致），再接省略号
    assert_eq!(raw_with(&one(link.clone(), 0, json!({})), width("50")), [format!("{open}🔗 Docu{close}...")]);
    assert_eq!(raw_with(&one(link.clone(), 2, json!({})), width("50")), [format!("\x1b[38;5;30m{open}🔗 Docu{close}...")]);
    // 宽度 ≤ 3：只有点
    assert_eq!(raw_with(&one(link, 0, json!({})), width("43")), ["..."]);
    // BEL 结束的链接用 BEL 关闭
    let bel = json!([t("\x1b]8;;http://x\x07abcdefghij\x1b]8;;\x07")]);
    assert_eq!(raw_with(&one(bel, 0, json!({})), width("46")), ["\x1b]8;;http://x\x07abc\x1b]8;;\x07..."]);
    // 截断点在链接之前：不输出任何链接序列
    let before = json!([t("0123456789\x1b]8;;http://x\x07ab\x1b]8;;\x07")]);
    assert_eq!(raw_with(&one(before, 0, json!({})), width("46")), ["012..."]);
    // 截断点在链接关闭之后：不重复关闭
    let after = json!([t("\x1b]8;;http://x\x1b\\ab\x1b]8;;\x1b\\0123456789")]);
    assert_eq!(raw_with(&one(after, 0, json!({})), width("47")), ["\x1b]8;;http://x\x1b\\ab\x1b]8;;\x1b\\01..."]);
}
