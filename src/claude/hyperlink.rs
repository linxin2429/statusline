// OSC 8 超链接与 URL 编码。

fn strip_control_chars(value: &str) -> String {
    value.chars().filter(|c| !matches!(*c as u32, 0..=31 | 127..=159)).collect()
}

/// OSC 8 超链接：url 与 text 中的 C0/C1 控制字符被删除
pub fn render_osc8_link(url: &str, text: &str) -> String {
    format!("\x1b]8;;{}\x1b\\{}\x1b]8;;\x1b\\", strip_control_chars(url), strip_control_chars(text))
}

/// JS `encodeURIComponent`
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// 按 `/` 分段做 encodeURIComponent（git ref、文件路径用于 URL 路径）
pub fn encode_path_segments(path: &str) -> String {
    path.split('/').map(encode_uri_component).collect::<Vec<_>>().join("/")
}

/// 在 IDE 中打开文件的 URL，mode 为 `vscode` 或 `cursor`
pub fn build_ide_file_url(file_path: &str, mode: &str) -> String {
    let normalized = file_path.replace('\\', "/");
    // UNC 路径 //host/share
    if let Some(rest) = normalized.strip_prefix("//") {
        let (host, tail) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if !host.is_empty() && !normalized.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
            return format!("{mode}://file//{host}{}", encode_path_segments(tail));
        }
    }
    // Windows 盘符 C:/...
    let b = normalized.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let tail = &normalized[2..];
        if tail.is_empty() || (tail.starts_with('/') && !tail.contains(['\n', '\r', '\u{2028}', '\u{2029}'])) {
            let tail = if tail.is_empty() { "/" } else { tail };
            return format!("{mode}://file/{}{}", &normalized[..2], encode_path_segments(tail));
        }
    }
    format!("{mode}://file{}", encode_path_segments(&normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_encoding() {
        assert_eq!(render_osc8_link("http://x\x07", "a\x1b[35mb"), "\x1b]8;;http://x\x1b\\a[35mb\x1b]8;;\x1b\\");
        assert_eq!(encode_uri_component("a b/中!"), "a%20b%2F%E4%B8%AD!");
        assert_eq!(encode_path_segments("feat/a b"), "feat/a%20b");
        assert_eq!(build_ide_file_url("/home/u/a b.rs", "vscode"), "vscode://file/home/u/a%20b.rs");
        assert_eq!(build_ide_file_url("C:\\x\\y", "cursor"), "cursor://file/C:/x/y");
        assert_eq!(build_ide_file_url("C:", "cursor"), "cursor://file/C:/");
        assert_eq!(build_ide_file_url("//srv/share", "vscode"), "vscode://file//srv/share");
        assert_eq!(build_ide_file_url("//srv", "vscode"), "vscode://file//srv/");
    }
}
