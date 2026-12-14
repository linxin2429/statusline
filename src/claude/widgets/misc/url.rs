// link widget 用到的 WHATWG URL 解析子集：只解析 http、https、file 三种 scheme（其他 scheme 在 link 中一律无效），
// 输出与 Node `new URL(s).href` 相同的规范化结果。IDNA 只做小写、全角映射与 punycode，不含完整 UTS46 映射表。

/// 解析结果：规范化后的 href 与 pathname
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub href: String,
    pub pathname: String,
    pub is_file: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Scheme {
    Http,
    Https,
    File,
}

impl Scheme {
    fn name(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
            Scheme::File => "file",
        }
    }

    fn default_port(self) -> Option<u16> {
        match self {
            Scheme::Http => Some(80),
            Scheme::Https => Some(443),
            Scheme::File => None,
        }
    }
}

// ---------- percent-encode 集合 ----------

fn in_c0_set(c: char) -> bool {
    !(' '..='~').contains(&c)
}

fn in_fragment_set(c: char) -> bool {
    in_c0_set(c) || matches!(c, ' ' | '"' | '<' | '>' | '`')
}

fn in_special_query_set(c: char) -> bool {
    in_c0_set(c) || matches!(c, ' ' | '"' | '#' | '<' | '>' | '\'')
}

fn in_path_set(c: char) -> bool {
    in_c0_set(c) || matches!(c, ' ' | '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}')
}

fn in_userinfo_set(c: char) -> bool {
    in_path_set(c) || matches!(c, '/' | ':' | ';' | '=' | '@' | '[' | '\\' | ']' | '|')
}

fn encode_into(out: &mut String, s: &str, in_set: fn(char) -> bool) {
    for c in s.chars() {
        if in_set(c) {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
}

fn encode(s: &str, in_set: fn(char) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    encode_into(&mut out, s, in_set);
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

// ---------- host ----------

fn is_forbidden_domain_char(c: char) -> bool {
    c <= '\u{1F}' || c == '\u{7F}' || matches!(c, ' ' | '#' | '%' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|')
}

/// RFC 3492 punycode 编码（输入为一个 label 的码点）
fn punycode(input: &[char]) -> Option<String> {
    const BASE: u32 = 36;
    const T_MIN: u32 = 1;
    const T_MAX: u32 = 26;
    fn digit(d: u32) -> char {
        (if d < 26 { b'a' + d as u8 } else { b'0' + (d - 26) as u8 }) as char
    }
    fn adapt(mut delta: u32, num_points: u32, first: bool) -> u32 {
        delta = if first { delta / 700 } else { delta / 2 };
        delta += delta / num_points;
        let mut k = 0;
        while delta > ((BASE - T_MIN) * T_MAX) / 2 {
            delta /= BASE - T_MIN;
            k += BASE;
        }
        k + (BASE - T_MIN + 1) * delta / (delta + 38)
    }
    let mut out: String = input.iter().filter(|c| c.is_ascii()).collect();
    let basic = out.len() as u32;
    if basic > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias, mut h) = (128u32, 0u32, 72u32, basic);
    let total = input.len() as u32;
    while h < total {
        let m = input.iter().map(|&c| c as u32).filter(|&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in input {
            let c = c as u32;
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        T_MIN
                    } else if k >= bias + T_MAX {
                        T_MAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == basic);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

/// domain to ASCII 的近似：ASCII 域名转小写；非 ASCII 先做小写与全角映射，再逐 label 做 punycode
fn domain_to_ascii(domain: &str) -> Option<String> {
    if domain.is_ascii() {
        return Some(domain.to_ascii_lowercase());
    }
    let mapped: String = domain
        .chars()
        .map(|c| match c {
            '\u{3002}' | '\u{FF0E}' | '\u{FF61}' => '.',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).expect("全角 ASCII 映射"),
            _ => c,
        })
        .flat_map(char::to_lowercase)
        .collect();
    let labels: Option<Vec<String>> = mapped
        .split('.')
        .map(|label| {
            if label.is_ascii() {
                Some(label.to_string())
            } else {
                punycode(&label.chars().collect::<Vec<_>>()).map(|p| format!("xn--{p}"))
            }
        })
        .collect();
    Some(labels?.join("."))
}

/// IPv4 number：`0x` 十六进制（可为空）、前导 `0` 八进制、否则十进制；超过 u64 的视为极大值
fn ipv4_number(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let (digits, radix) = if s.len() >= 2 && (s.starts_with("0x") || s.starts_with("0X")) {
        (&s[2..], 16)
    } else if s.len() >= 2 && s.starts_with('0') {
        (&s[1..], 8)
    } else {
        (s, 10)
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    Some(u64::from_str_radix(digits, radix).unwrap_or(u64::MAX))
}

fn ends_in_number(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let last = parts.last().copied().unwrap_or("");
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())) || ipv4_number(last).is_some()
}

fn parse_ipv4(host: &str) -> Option<String> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let numbers: Vec<u64> = parts.iter().map(|p| ipv4_number(p)).collect::<Option<_>>()?;
    let (last, init) = numbers.split_last()?;
    if init.iter().any(|&n| n > 255) || *last >= 256u64.pow(5 - numbers.len() as u32) {
        return None;
    }
    let mut ipv4 = *last;
    for (i, &n) in init.iter().enumerate() {
        ipv4 += n << (8 * (3 - i));
    }
    Some(format!("{}.{}.{}.{}", ipv4 >> 24, (ipv4 >> 16) & 255, (ipv4 >> 8) & 255, ipv4 & 255))
}

fn parse_ipv6(input: &str) -> Option<[u16; 8]> {
    let c: Vec<char> = input.chars().collect();
    let mut address = [0u16; 8];
    let mut piece_index = 0usize;
    let mut compress: Option<usize> = None;
    let mut p = 0usize;
    if c.first() == Some(&':') {
        if c.get(1) != Some(&':') {
            return None;
        }
        p += 2;
        piece_index += 1;
        compress = Some(piece_index);
    }
    while p < c.len() {
        if piece_index == 8 {
            return None;
        }
        if c[p] == ':' {
            if compress.is_some() {
                return None;
            }
            p += 1;
            piece_index += 1;
            compress = Some(piece_index);
            continue;
        }
        let (mut value, mut length) = (0u32, 0);
        while length < 4 && p < c.len() && c[p].is_ascii_hexdigit() {
            value = value * 16 + c[p].to_digit(16).expect("十六进制");
            p += 1;
            length += 1;
        }
        if p < c.len() && c[p] == '.' {
            // 内嵌 IPv4
            if length == 0 {
                return None;
            }
            p -= length;
            if piece_index > 6 {
                return None;
            }
            let mut numbers_seen = 0;
            while p < c.len() {
                let mut ipv4_piece: Option<u32> = None;
                if numbers_seen > 0 {
                    if c[p] == '.' && numbers_seen < 4 {
                        p += 1;
                    } else {
                        return None;
                    }
                }
                if p >= c.len() || !c[p].is_ascii_digit() {
                    return None;
                }
                while p < c.len() && c[p].is_ascii_digit() {
                    let n = c[p].to_digit(10).expect("数字");
                    ipv4_piece = match ipv4_piece {
                        None => Some(n),
                        Some(0) => return None,
                        Some(v) => Some(v * 10 + n),
                    };
                    if ipv4_piece > Some(255) {
                        return None;
                    }
                    p += 1;
                }
                address[piece_index] = (address[piece_index] as u32 * 256 + ipv4_piece.expect("至少一位数字")) as u16;
                numbers_seen += 1;
                if numbers_seen == 2 || numbers_seen == 4 {
                    piece_index += 1;
                }
            }
            if numbers_seen != 4 {
                return None;
            }
            break;
        } else if p < c.len() && c[p] == ':' {
            p += 1;
            if p >= c.len() {
                return None;
            }
        } else if p < c.len() {
            return None;
        }
        address[piece_index] = value as u16;
        piece_index += 1;
    }
    if let Some(comp) = compress {
        let mut swaps = piece_index - comp;
        piece_index = 7;
        while piece_index != 0 && swaps > 0 {
            address.swap(piece_index, comp + swaps - 1);
            piece_index -= 1;
            swaps -= 1;
        }
    } else if piece_index != 8 {
        return None;
    }
    Some(address)
}

fn serialize_ipv6(a: &[u16; 8]) -> String {
    // 最长的连续 0（至少两段）压缩为 ::，长度相同取第一个
    let (mut best, mut best_len) = (None, 1);
    let mut i = 0;
    while i < 8 {
        if a[i] == 0 {
            let start = i;
            while i < 8 && a[i] == 0 {
                i += 1;
            }
            if i - start > best_len {
                best = Some(start);
                best_len = i - start;
            }
        } else {
            i += 1;
        }
    }
    let mut out = String::from("[");
    let mut i = 0;
    while i < 8 {
        if Some(i) == best {
            out.push_str(if i == 0 { "::" } else { ":" });
            i += best_len;
            continue;
        }
        out.push_str(&format!("{:x}", a[i]));
        if i != 7 {
            out.push(':');
        }
        i += 1;
    }
    out.push(']');
    out
}

/// 特殊 scheme 的 host 解析；失败为 None
fn parse_host(input: &str) -> Option<String> {
    if let Some(rest) = input.strip_prefix('[') {
        let inner = rest.strip_suffix(']')?;
        return parse_ipv6(inner).map(|a| serialize_ipv6(&a));
    }
    let decoded = String::from_utf8_lossy(&percent_decode(input)).into_owned();
    let ascii = domain_to_ascii(&decoded)?;
    if ascii.is_empty() || ascii.chars().any(is_forbidden_domain_char) {
        return None;
    }
    if ends_in_number(&ascii) {
        return parse_ipv4(&ascii);
    }
    Some(ascii)
}

// ---------- path ----------

fn is_slash(c: char) -> bool {
    c == '/' || c == '\\'
}

fn is_windows_drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && (b[1] == b':' || b[1] == b'|')
}

fn is_single_dot(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}

fn is_double_dot(s: &str) -> bool {
    matches!(s.to_ascii_lowercase().as_str(), ".." | ".%2e" | "%2e." | "%2e%2e")
}

fn parse_path(input: &str, scheme: Scheme) -> Vec<String> {
    let body = input.strip_prefix(['/', '\\']).unwrap_or(input);
    let mut path: Vec<String> = Vec::new();
    let mut segments = body.split(is_slash).peekable();
    while let Some(raw) = segments.next() {
        let is_last = segments.peek().is_none();
        let segment = encode(raw, in_path_set);
        if is_double_dot(&segment) {
            let keep_drive = scheme == Scheme::File
                && path.len() == 1
                && path[0].len() == 2
                && path[0].as_bytes()[0].is_ascii_alphabetic()
                && path[0].as_bytes()[1] == b':';
            if !keep_drive {
                path.pop();
            }
            if is_last {
                path.push(String::new());
            }
        } else if is_single_dot(&segment) {
            if is_last {
                path.push(String::new());
            }
        } else if scheme == Scheme::File && path.is_empty() && is_windows_drive_letter(&segment) {
            path.push(format!("{}:", &segment[..1]));
        } else {
            path.push(segment);
        }
    }
    path
}

// ---------- 入口 ----------

/// 解析 http、https、file URL；其他 scheme 或解析失败为 None
pub fn parse(input: &str) -> Option<Parsed> {
    // 去掉首尾的 C0 控制字符与空格，删除所有 tab 与换行
    let trimmed = input.trim_matches(|c: char| c <= ' ');
    let cleaned: String = trimmed.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();

    let colon = cleaned.find(':')?;
    let scheme_str = &cleaned[..colon];
    let mut sc = scheme_str.chars();
    if !sc.next().is_some_and(|c| c.is_ascii_alphabetic()) || !sc.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    let scheme = match scheme_str.to_ascii_lowercase().as_str() {
        "http" => Scheme::Http,
        "https" => Scheme::Https,
        "file" => Scheme::File,
        _ => return None,
    };
    let rest = &cleaned[colon + 1..];

    // 拆出 fragment 与 query
    let (rest, fragment) = match rest.find('#') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (rest, query) = match rest.find('?') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };

    let mut authority = String::new();
    let path_input: String;
    if scheme == Scheme::File {
        let mut chars = rest.chars();
        let two_slashes = chars.next().is_some_and(is_slash) && chars.next().is_some_and(is_slash);
        if two_slashes {
            let after = &rest[2..];
            let end = after.find(is_slash).unwrap_or(after.len());
            let host_buf = &after[..end];
            if is_windows_drive_letter(host_buf) {
                path_input = after.to_string();
            } else {
                if !host_buf.is_empty() {
                    let host = parse_host(host_buf)?;
                    if host != "localhost" {
                        authority = host;
                    }
                }
                path_input = after[end..].to_string();
            }
        } else {
            path_input = rest.to_string();
        }
    } else {
        let after = rest.trim_start_matches(is_slash);
        let end = after.find(is_slash).unwrap_or(after.len());
        let auth = &after[..end];
        path_input = after[end..].to_string();
        let (userinfo, hostport) = match auth.rfind('@') {
            Some(i) => (Some(&auth[..i]), &auth[i + 1..]),
            None => (None, auth),
        };
        if hostport.is_empty() {
            return None;
        }
        // host 与 port 以方括号外的 `:` 分隔
        let mut in_brackets = false;
        let mut split = None;
        for (i, c) in hostport.char_indices() {
            match c {
                '[' => in_brackets = true,
                ']' => in_brackets = false,
                ':' if !in_brackets => {
                    split = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let (host_str, port_str) = match split {
            Some(i) => (&hostport[..i], Some(&hostport[i + 1..])),
            None => (hostport, None),
        };
        if host_str.is_empty() {
            return None;
        }
        let host = parse_host(host_str)?;
        let mut port = None;
        if let Some(p) = port_str.filter(|p| !p.is_empty()) {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let digits = p.trim_start_matches('0');
            if digits.len() > 5 {
                return None;
            }
            let n: u32 = if digits.is_empty() { 0 } else { digits.parse().expect("数字") };
            if n > 65535 {
                return None;
            }
            if Some(n as u16) != scheme.default_port() {
                port = Some(n as u16);
            }
        }
        if let Some(info) = userinfo {
            let (user, pass) = match info.find(':') {
                Some(i) => (&info[..i], Some(&info[i + 1..])),
                None => (info, None),
            };
            let user = encode(user, in_userinfo_set);
            let pass = pass.map(|p| encode(p, in_userinfo_set)).unwrap_or_default();
            if !user.is_empty() || !pass.is_empty() {
                authority.push_str(&user);
                if !pass.is_empty() {
                    authority.push(':');
                    authority.push_str(&pass);
                }
                authority.push('@');
            }
        }
        authority.push_str(&host);
        if let Some(p) = port {
            authority.push_str(&format!(":{p}"));
        }
    }

    let pathname: String = parse_path(&path_input, scheme).iter().map(|s| format!("/{s}")).collect();
    let mut href = format!("{}://{authority}{pathname}", scheme.name());
    if let Some(q) = query {
        href.push('?');
        encode_into(&mut href, q, in_special_query_set);
    }
    if let Some(f) = fragment {
        href.push('#');
        encode_into(&mut href, f, in_fragment_set);
    }
    Some(Parsed { href, pathname, is_file: scheme == Scheme::File })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn href(s: &str) -> Option<String> {
        parse(s).map(|p| p.href)
    }

    #[test]
    fn matches_node_url() {
        // 期望值取自 Node v24 `new URL(s).href`
        let cases: &[(&str, Option<&str>)] = &[
            ("https://Example.COM", Some("https://example.com/")),
            ("  https://example.com/a b?q=1#f  ", Some("https://example.com/a%20b?q=1#f")),
            ("http://a/b^c{d}`e|f", Some("http://a/b%5Ec%7Bd%7D%60e|f")),
            ("http://a/?q='x'\"<>^`{}", Some("http://a/?q=%27x%27%22%3C%3E^`{}")),
            ("http://a/#\"<>`^{} x", Some("http://a/#%22%3C%3E%60^{}%20x")),
            ("http://u:p@a/", Some("http://u:p@a/")),
            ("http://u:p:q@a/", Some("http://u:p%3Aq@a/")),
            ("http://@a/", Some("http://a/")),
            ("http://u@/", None),
            ("http:\\\\a\\b\\..\\c", Some("http://a/c")),
            ("http:example.com", Some("http://example.com/")),
            ("http:///x", Some("http://x/")),
            ("http://a:080/", Some("http://a/")),
            ("http://a:443/", Some("http://a:443/")),
            ("https://a:443/", Some("https://a/")),
            ("https://a:80/", Some("https://a:80/")),
            ("http://a:65536/", None),
            ("http://a:/", Some("http://a/")),
            ("http://0x7f.1/", Some("http://127.0.0.1/")),
            ("http://1.2.3/", Some("http://1.2.0.3/")),
            ("http://256.1/", None),
            ("http://1.2.3.4.5/", None),
            ("http://a.1/", None),
            ("http://[::1]/", Some("http://[::1]/")),
            ("http://[2001:DB8:0:0:1:0:0:1]/", Some("http://[2001:db8::1:0:0:1]/")),
            ("http://[::ffff:1.2.3.4]/", Some("http://[::ffff:102:304]/")),
            ("http://[1:0:0:2:0:0:0:3]/", Some("http://[1:0:0:2::3]/")),
            ("http://例子.com/", Some("http://xn--fsqu00a.com/")),
            ("http://ÉX.com/", Some("http://xn--x-9fa.com/")),
            ("http://EX%41mple.com/", Some("http://example.com/")),
            ("http://a b/", None),
            ("http://a%20b/", None),
            ("http://a%/", None),
            ("file:///tmp/x.txt", Some("file:///tmp/x.txt")),
            ("file:///", Some("file:///")),
            ("file://", Some("file:///")),
            ("file:", Some("file:///")),
            ("file:tmp/x", Some("file:///tmp/x")),
            ("file:/tmp/x", Some("file:///tmp/x")),
            ("file://localhost/x", Some("file:///x")),
            ("file://LOCALHOST/", Some("file:///")),
            ("file://host/x", Some("file://host/x")),
            ("file:///C|/x", Some("file:///C:/x")),
            ("file:///c:/x/../..", Some("file:///c:/")),
            ("http://a/%2e/b/%2E%2e/c", Some("http://a/c")),
            ("http://a/./", Some("http://a/")),
            ("http://a/b/..", Some("http://a/")),
            ("http://a/é", Some("http://a/%C3%A9")),
            ("http://a/?é#é", Some("http://a/?%C3%A9#%C3%A9")),
            ("javascript:alert(1)", None),
            ("ftp://x", None),
            ("not a url", None),
            ("HTTPS://A.COM:443", Some("https://a.com/")),
            ("http://a/b?c#d#e", Some("http://a/b?c#d#e")),
            ("http://a..b/", Some("http://a..b/")),
            ("http://1.2.3.4./", Some("http://1.2.3.4/")),
            ("http://09/", None),
            ("http://0x/", Some("http://0.0.0.0/")),
            ("http://a/b%zz", Some("http://a/b%zz")),
            ("HTTP://example.com:80/x/../y", Some("http://example.com/y")),
        ];
        for (input, expected) in cases {
            assert_eq!(href(input).as_deref(), *expected, "{input}");
        }
        assert_eq!(parse("file:///").unwrap().pathname, "/");
    }
}
