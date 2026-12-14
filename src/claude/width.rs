// 显示簇与显示宽度（不含转义序列的可见文本）。
// 簇：基字符加其后的组合符、变体选择符、肤色修饰符、键帽符，以及 ZWJ 连接的下一个字符；一对区旗字符为一簇。
// 簇宽取基字符的东亚宽度（模糊宽度按 1），带 VS16、肤色修饰符、键帽符或区旗对时为 2。

use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_width::UnicodeWidthChar;

const ZWJ: char = '\u{200D}';
const VS15: char = '\u{FE0E}';
const VS16: char = '\u{FE0F}';
const KEYCAP: char = '\u{20E3}';

fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

fn is_emoji_modifier(c: char) -> bool {
    matches!(c as u32, 0x1F3FB..=0x1F3FF)
}

fn is_variation_selector(c: char) -> bool {
    matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
}

fn is_mark(c: char) -> bool {
    !c.is_ascii()
        && matches!(
            get_general_category(c),
            GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark
        )
}

/// 附着在前一个字符上的字符（不单独成簇）
fn is_attached(c: char) -> bool {
    is_variation_selector(c) || c == KEYCAP || is_emoji_modifier(c) || is_mark(c)
}

/// 从字节下标 `start` 开始的显示簇的结束下标（`start` 必须是字符边界且小于 `s.len()`）
pub fn cluster_end(s: &str, start: usize) -> usize {
    let mut iter = s[start..].chars();
    let Some(first) = iter.next() else {
        return start;
    };
    let mut end = start + first.len_utf8();
    if is_regional_indicator(first) {
        if let Some(next) = iter.next().filter(|c| is_regional_indicator(*c)) {
            end += next.len_utf8();
        }
        return end;
    }
    let mut rest = iter.peekable();
    while let Some(&c) = rest.peek() {
        if is_attached(c) {
            rest.next();
            end += c.len_utf8();
        } else if c == ZWJ {
            rest.next();
            end += c.len_utf8();
            match rest.next() {
                Some(joined) => end += joined.len_utf8(),
                None => break,
            }
        } else {
            break;
        }
    }
    end
}

/// 一个显示簇的宽度
pub fn cluster_width(cluster: &str) -> usize {
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    if is_attached(first) || first == ZWJ {
        return 0;
    }
    let base = match first as u32 {
        // 韩文填充符都是默认可忽略字符，原版计 0 宽
        0x115F | 0x1160 | 0x3164 | 0xFFA0 => 0,
        // 韩文字母的中声、终声：unicode-width 视为与前面的初声组成音节而计 0 宽，原版逐个计 1 宽
        0x1161..=0x11FF | 0xD7B0..=0xD7FF => 1,
        _ => first.width().unwrap_or(0),
    };
    if base == 0 {
        return 0;
    }
    let mut width = base;
    for c in chars {
        if c == VS16 || c == KEYCAP || is_emoji_modifier(c) || is_regional_indicator(c) {
            width = 2;
        } else if c == VS15 {
            width = 1;
        }
    }
    width
}

/// 可见文本的显示宽度
pub fn text_width(s: &str) -> usize {
    if s.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        return s.len();
    }
    let mut width = 0;
    let mut pos = 0;
    while pos < s.len() {
        let end = cluster_end(s, pos);
        width += cluster_width(&s[pos..end]);
        pos = end;
    }
    width
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clusters(s: &str) -> impl Iterator<Item = &str> {
        let mut pos = 0;
        std::iter::from_fn(move || {
            if pos >= s.len() {
                return None;
            }
            let end = cluster_end(s, pos);
            let c = &s[pos..end];
            pos = end;
            Some(c)
        })
    }

    #[test]
    fn widths() {
        assert_eq!(text_width("abc"), 3);
        assert_eq!(text_width("中文"), 4);
        assert_eq!(text_width("👍🏽"), 2);
        assert_eq!(text_width("☺"), 1);
        assert_eq!(text_width("☺\u{FE0F}"), 2);
        assert_eq!(text_width("⚠"), 1);
        assert_eq!(text_width("✔"), 1);
        assert_eq!(text_width("e\u{301}"), 1);
        assert_eq!(text_width("\u{301}"), 0);
        assert_eq!(text_width("1\u{FE0F}\u{20E3}"), 2);
        assert_eq!(text_width("🇨🇳"), 2);
        assert_eq!(text_width("👨\u{200D}👩\u{200D}👧"), 2);
        assert_eq!(text_width("\u{FFFD}"), 1);
        assert_eq!(text_width("ｱ"), 1);
        assert_eq!(text_width("Ａ"), 2);
        assert_eq!(text_width("\u{E0B0}"), 1);
        assert_eq!(text_width("█░▓│"), 4);
        assert_eq!(text_width("\u{a0}"), 1);
        assert_eq!(text_width("\t"), 0);
        // 分解形式的韩文音节：初声 2、中声 1、终声 1
        assert_eq!(text_width("\u{1100}\u{1161}\u{11A8}"), 4);
        assert_eq!(text_width("\u{1100}\u{1160}"), 2);
        assert_eq!(text_width("\u{D7B0}\u{D7CB}"), 2);
        assert_eq!(text_width("\u{115F}\u{1160}\u{3164}\u{FFA0}"), 0);
    }

    #[test]
    fn cluster_split() {
        assert_eq!(clusters("ae\u{301}👍🏽🇨🇳🇺").collect::<Vec<_>>(), vec!["a", "e\u{301}", "👍🏽", "🇨🇳", "🇺"]);
    }
}
