// o200k_base 预分词，等同 tiktoken 的正则在 fancy-regex 下的最左优先回溯匹配：
//
//   1. [^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?
//   2. [^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?
//   3. \p{N}{1,3}
//   4.  ?[^\s\p{L}\p{N}]+[\r\n/]*
//   5. \s*[\r\n]+
//   6. \s+(?!\S)
//   7. \s+
//
// 每个位置依次尝试各分支，取第一个成功的。下文 U 指第 1、2 分支的第一个字符类，W 指第二个。

use unicode_general_category::{GeneralCategory as G, get_general_category};

const UPPER: u8 = 1;
const LOWER: u8 = 2;
const LETTER: u8 = 4;
const NUMBER: u8 = 8;
const SPACE: u8 = 16;

// SPACE 是 Unicode White_Space，与 regex-syntax 的 \s 相同。
fn class(c: char) -> u8 {
    if c.is_ascii() {
        return match c {
            'A'..='Z' => UPPER | LETTER,
            'a'..='z' => LOWER | LETTER,
            '0'..='9' => NUMBER,
            '\t'..='\r' | ' ' => SPACE,
            _ => 0,
        };
    }
    let space = if c.is_whitespace() { SPACE } else { 0 };
    space
        | match get_general_category(c) {
            G::UppercaseLetter | G::TitlecaseLetter => UPPER | LETTER,
            G::LowercaseLetter => LOWER | LETTER,
            G::ModifierLetter | G::OtherLetter => UPPER | LOWER | LETTER,
            G::NonspacingMark | G::SpacingMark | G::EnclosingMark => UPPER | LOWER,
            G::DecimalNumber | G::LetterNumber | G::OtherNumber => NUMBER,
            _ => 0,
        }
}

pub struct Pieces<'a> {
    text: &'a str,
    pos: usize,
}

pub fn pieces(text: &str) -> Pieces<'_> {
    Pieces { text, pos: 0 }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.pos == self.text.len() {
            return None;
        }
        let end = self.piece_end(self.pos);
        let piece = &self.text[self.pos..end];
        self.pos = end;
        Some(piece)
    }
}

impl Pieces<'_> {
    fn at(&self, pos: usize) -> Option<(char, u8)> {
        self.text[pos..].chars().next().map(|c| (c, class(c)))
    }

    // 从 pos 起连续满足 accept 的最长串的终点。
    fn run(&self, pos: usize, accept: impl Fn(char, u8) -> bool) -> usize {
        let mut end = pos;
        while let Some((c, k)) = self.at(end) {
            if !accept(c, k) {
                break;
            }
            end += c.len_utf8();
        }
        end
    }

    fn piece_end(&self, pos: usize) -> usize {
        let (c0, k0) = self.at(pos).expect("pos 在文本内");
        let after0 = pos + c0.len_utf8();
        // 可选前缀先尝试"取"，失败再尝试"不取"。
        let prefix = c0 != '\r' && c0 != '\n' && k0 & (LETTER | NUMBER) == 0;
        let starts = [prefix.then_some(after0), Some(pos)];
        for start in starts.into_iter().flatten() {
            if let Some(end) = self.lower_word(start) {
                return end;
            }
        }
        for start in starts.into_iter().flatten() {
            if let Some(end) = self.upper_word(start) {
                return end;
            }
        }
        if k0 & NUMBER != 0 {
            let mut end = pos;
            for _ in 0..3 {
                match self.at(end) {
                    Some((c, k)) if k & NUMBER != 0 => end += c.len_utf8(),
                    _ => break,
                }
            }
            return end;
        }
        let symbol = |k: u8| k & (SPACE | LETTER | NUMBER) == 0;
        let space_symbol = c0 == ' ' && self.at(after0).is_some_and(|(_, k)| symbol(k));
        if space_symbol || symbol(k0) {
            let start = if space_symbol { after0 } else { pos };
            let end = self.run(start, |_, k| symbol(k));
            return self.run(end, |c, _| matches!(c, '\r' | '\n' | '/'));
        }
        debug_assert!(k0 & SPACE != 0);
        // 第 5 至 7 分支都从同一段最长空白串出发。
        let mut end = pos;
        let mut last_start = pos;
        let mut newline_end = None;
        while let Some((c, k)) = self.at(end) {
            if k & SPACE == 0 {
                break;
            }
            last_start = end;
            end += c.len_utf8();
            if c == '\r' || c == '\n' {
                newline_end = Some(end);
            }
        }
        if let Some(newline_end) = newline_end {
            return newline_end;
        }
        if end == self.text.len() || last_start == pos {
            return end;
        }
        last_start
    }

    // 第 1 分支去掉前缀后的部分：U* 从最长往短回退，直到其后 W+ 至少匹配一个字符。
    // U* 已吞下同属 W 的字符，所以 U 串之后的字符不是 W 时，W+ 只能从串内最后一个 W 开始，且只含它。
    fn lower_word(&self, start: usize) -> Option<usize> {
        let mut end = start;
        let mut last_lower = None;
        while let Some((c, k)) = self.at(end) {
            if k & UPPER == 0 {
                break;
            }
            if k & LOWER != 0 {
                last_lower = Some(end + c.len_utf8());
            }
            end += c.len_utf8();
        }
        let end = match self.at(end) {
            Some((_, k)) if k & LOWER != 0 => self.run(end, |_, k| k & LOWER != 0),
            _ => last_lower?,
        };
        Some(self.contraction(end))
    }

    // 第 2 分支去掉前缀后的部分：U+ W*。
    fn upper_word(&self, start: usize) -> Option<usize> {
        let end = self.run(start, |_, k| k & UPPER != 0);
        if end == start {
            return None;
        }
        Some(self.contraction(self.run(end, |_, k| k & LOWER != 0)))
    }

    // (?i:'s|'t|'re|'ve|'m|'ll|'d)?：按简单大小写折叠，ſ（U+017F）与 s 等价。
    fn contraction(&self, pos: usize) -> usize {
        let mut rest = self.text[pos..].chars();
        if rest.next() != Some('\'') {
            return pos;
        }
        match rest.next() {
            Some(c @ ('s' | 'S' | 'ſ' | 't' | 'T' | 'm' | 'M' | 'd' | 'D')) => {
                pos + 1 + c.len_utf8()
            }
            Some('r' | 'R' | 'v' | 'V') if matches!(rest.next(), Some('e' | 'E')) => pos + 3,
            Some('l' | 'L') if matches!(rest.next(), Some('l' | 'L')) => pos + 3,
            _ => pos,
        }
    }
}
