// 渲染引擎输出的 ANSI 行转换为 Codex 状态栏的 UI 树（规格见 docs/codex/01-provider.md）。
use serde_json::Value;

// 每行一个 row 的 UI 树。超出 Codex 的限制（JSON 64 KiB、文字 16 KiB、256 个非空节点、深度 16）时
// 返回 Err，内容是给用户看的超限说明（含实际数量）。
pub(crate) fn ui_tree(lines: &[String]) -> Result<Value, String> {
    let _ = lines;
    todo!("工作包 u-tree 实现")
}

// 只含一条红色说明文字的 UI 树，用于超限等无法显示状态栏内容的情况。
pub(crate) fn error_tree(message: &str) -> Value {
    let _ = message;
    todo!("工作包 u-tree 实现")
}
