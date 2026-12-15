// Claude Code 模式的入口、输入输出与配置加载
mod common;

use common::*;

#[test]
fn version_flag() {
    let sb = Sandbox::new();
    let out = sb.run_raw(&["--version"], b"");
    assert_eq!((out.code(), out.stdout.as_str(), out.stderr.as_str()), (0, concat!(env!("CARGO_PKG_VERSION"), "\n"), ""));
}

#[test]
fn custom_text_line() {
    let sb = Sandbox::new();
    sb.settings(&line(json!([widget("custom-text", json!({ "customText": "a b" }))])));
    let out = sb.run_cwd();
    assert_eq!(out.stdout, "\x1b[0ma\u{a0}b\n");
    assert_eq!(out.ok(), ["a b"]);
}

#[test]
fn harness_iso() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_767_225_600_123), "2026-01-01T00:00:00.123Z");
    assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
}
