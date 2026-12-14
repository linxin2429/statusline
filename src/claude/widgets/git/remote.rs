// 远程 URL 解析：scp 风格（user@host:owner/repo.git）与 http/https/ssh/git URL。
// URL 形式按 WHATWG URL 的规则取 host 与 pathname（只实现远程 URL 用得到的部分，不做 IDNA 与 IPv4/IPv6 规范化）。

/// 远程仓库的位置：http(s) 的 host 含非默认端口，ssh/git 只有主机名
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteInfo {
    pub host: String,
    pub owner: String,
    pub repo: String,
}

impl RemoteInfo {
    /// 仓库网页 `https://host/owner/repo`（不论原协议）
    pub fn web_url(&self) -> String {
        format!("https://{}/{}/{}", self.host, self.owner, self.repo)
    }
}

/// JS `String.prototype.trim` 的空白集合
pub fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// 解析远程 URL；不支持的协议、无法解析或缺少 owner/repo 时为 None
pub fn parse_remote_url(url: &str) -> Option<RemoteInfo> {
    let trimmed = url.trim_matches(is_js_space);
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains("://")
        && let Some((host, path)) = scp_match(trimmed)
    {
        // scp 形式匹配成功后不再尝试 URL 解析
        return split_owner_repo(host.to_string(), path);
    }
    let (host, pathname) = parse_url(trimmed)?;
    let path = pathname.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    split_owner_repo(host, path)
}

fn split_owner_repo(host: String, path: &str) -> Option<RemoteInfo> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (repo, owner) = segments.split_last()?;
    let owner = owner.join("/");
    if owner.is_empty() {
        return None;
    }
    Some(RemoteInfo { host, owner, repo: repo.to_string() })
}

/// `/^(?:[^@]+@)?([^:]+):(.+?)(?:\.git)?\/?$/`：返回 (host, path)
fn scp_match(s: &str) -> Option<(&str, &str)> {
    fn try_rest(rest: &str) -> Option<(&str, &str)> {
        let colon = rest.find(':')?;
        let (host, tail) = (&rest[..colon], &rest[colon + 1..]);
        if host.is_empty() || tail.contains(is_line_terminator) {
            return None;
        }
        // 惰性路径：取最长的可去掉后缀，且路径至少保留一个字符
        [".git/", ".git", "/", ""].iter().find_map(|suffix| tail.strip_suffix(suffix).filter(|p| !p.is_empty())).map(|path| (host, path))
    }
    match s.find('@') {
        Some(at) if at > 0 => try_rest(&s[at + 1..]).or_else(|| try_rest(s)),
        _ => try_rest(s),
    }
}

const SUPPORTED: [&str; 4] = ["http", "https", "ssh", "git"];

/// WHATWG URL 解析的子集：返回 (host 或 hostname, pathname)；无法解析或协议不受支持时为 None
fn parse_url(input: &str) -> Option<(String, String)> {
    let cleaned: String = input.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let colon = cleaned.find(':')?;
    let scheme = &cleaned[..colon];
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if !SUPPORTED.contains(&scheme.as_str()) {
        return None;
    }
    let special = scheme == "http" || scheme == "https";
    let rest = &cleaned[colon + 1..];
    let is_sep = |c: char| c == '/' || (special && c == '\\');
    let (authority, path) = if special {
        let rest = rest.trim_start_matches(is_sep);
        let end = rest.find(|c: char| is_sep(c) || c == '?' || c == '#').unwrap_or(rest.len());
        (Some(&rest[..end]), &rest[end..])
    } else if let Some(rest) = rest.strip_prefix("//") {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        (Some(&rest[..end]), &rest[end..])
    } else {
        (None, rest)
    };
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let host = match authority {
        Some(a) => parse_authority(a, &scheme, special)?,
        None => String::new(),
    };
    let pathname = if authority.is_none() { opaque_path(path) } else { hierarchical_path(path, special, is_sep) };
    Some((host, pathname))
}

/// authority 去掉 userinfo，校验端口；http(s) 返回 `host[:非默认端口]`，ssh/git 返回主机名
fn parse_authority(authority: &str, scheme: &str, special: bool) -> Option<String> {
    let host_port = authority.rfind('@').map_or(authority, |at| &authority[at + 1..]);
    let (host, port) = if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        let tail = &host_port[close + 1..];
        let port = if tail.is_empty() { "" } else { tail.strip_prefix(':')? };
        (host_port[..=close].to_ascii_lowercase(), port)
    } else {
        let (h, p) = host_port.split_once(':').unwrap_or((host_port, ""));
        let h = if special { special_host(h)? } else { opaque_host(h)? };
        (h, p)
    };
    let port = if port.is_empty() {
        None
    } else if port.bytes().all(|b| b.is_ascii_digit()) {
        let digits = port.trim_start_matches('0');
        if digits.len() > 5 {
            return None;
        }
        let value: u32 = if digits.is_empty() { 0 } else { digits.parse().ok()? };
        if value > 65535 {
            return None;
        }
        let default = match scheme {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        };
        (Some(value) != default).then_some(value)
    } else {
        return None;
    };
    Some(match (special, port) {
        (true, Some(p)) => format!("{host}:{p}"),
        _ => host,
    })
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

/// http(s) 的域名：百分号解码后转小写，含禁止字符时失败
fn special_host(h: &str) -> Option<String> {
    if h.is_empty() {
        return None;
    }
    let decoded = String::from_utf8_lossy(&percent_decode(h)).to_lowercase();
    let forbidden =
        |c: char| c <= ' ' || c == '\u{7f}' || matches!(c, '#' | '%' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|');
    if decoded.is_empty() || decoded.contains(forbidden) {
        return None;
    }
    Some(decoded)
}

/// ssh/git 的不透明主机名：保留大小写，C0 控制字符与非 ASCII 字符按 UTF-8 百分号编码
fn opaque_host(h: &str) -> Option<String> {
    let forbidden =
        |c: char| matches!(c, '\0' | '\t' | '\n' | '\r' | ' ' | '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|');
    if h.contains(forbidden) {
        return None;
    }
    Some(percent_encode(h, control_or_non_ascii))
}

/// C0 控制字符百分号编码集：C0 控制字符、DEL 与非 ASCII
fn control_or_non_ascii(c: char) -> bool {
    !(' '..='~').contains(&c)
}

fn percent_encode(s: &str, encode: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if encode(c) {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn encode_path_segment(s: &str) -> String {
    percent_encode(s, |c| control_or_non_ascii(c) || matches!(c, ' ' | '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}'))
}

fn opaque_path(s: &str) -> String {
    percent_encode(s, control_or_non_ascii)
}

/// 层级路径：按分隔符切分，消去 `.`/`..`（含 `%2e` 写法），逐段百分号编码
fn hierarchical_path(path: &str, special: bool, is_sep: impl Fn(char) -> bool) -> String {
    if path.is_empty() {
        return if special { "/".to_string() } else { String::new() };
    }
    let body = path.strip_prefix(&is_sep).unwrap_or(path);
    let mut segments: Vec<String> = Vec::new();
    let parts: Vec<&str> = body.split(&is_sep).collect();
    let last = parts.len() - 1;
    for (i, seg) in parts.iter().enumerate() {
        let lower = seg.to_ascii_lowercase();
        let single = lower == "." || lower == "%2e";
        let double = matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if double {
            segments.pop();
            if i == last {
                segments.push(String::new());
            }
        } else if single {
            if i == last {
                segments.push(String::new());
            }
        } else {
            segments.push(encode_path_segment(seg));
        }
    }
    format!("/{}", segments.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(url: &str) -> Option<(String, String, String)> {
        parse_remote_url(url).map(|r| (r.host, r.owner, r.repo))
    }

    fn t(host: &str, owner: &str, repo: &str) -> Option<(String, String, String)> {
        Some((host.into(), owner.into(), repo.into()))
    }

    #[test]
    fn scp_style() {
        assert_eq!(p("git@github.com:acme/widgets.git"), t("github.com", "acme", "widgets"));
        assert_eq!(p("  git@host.example:a/b.git/ "), t("host.example", "a", "b"));
        assert_eq!(p("host:group/sub/proj"), t("host", "group/sub", "proj"));
        assert_eq!(p("github.com:acme"), None);
        assert_eq!(p("user@:x/y"), t("user@", "x", "y"));
        assert_eq!(p("../remote.git"), None);
        assert_eq!(p(""), None);
    }

    #[test]
    fn url_style() {
        assert_eq!(p("https://github.com/Acme/Widgets"), t("github.com", "Acme", "Widgets"));
        assert_eq!(p("ssh://git@gitlab.example.com:2222/group/sub/proj.git"), t("gitlab.example.com", "group/sub", "proj"));
        assert_eq!(p("http://user:pw@git.example.com:8080/team/app.git/"), t("git.example.com:8080", "team", "app"));
        assert_eq!(p("git://example.org/a/b"), t("example.org", "a", "b"));
        assert_eq!(p("file:///srv/git/proj.git"), None);
        assert_eq!(p("https://h.example/o x/r%41"), t("h.example", "o%20x", "r%41"));
        assert_eq!(p("https://GitHub.COM:443/a/b"), t("github.com", "a", "b"));
        assert_eq!(p("ssh://Git@GitLab.Ex.com:22/a/./b/../c.git"), t("GitLab.Ex.com", "a", "c"));
        assert_eq!(p("https://h\\a\\b"), t("h", "a", "b"));
        assert_eq!(p("https://h/a?x/y#z"), None);
        assert_eq!(p("https://h/a^b/c?q"), t("h", "a%5Eb", "c"));
        assert_eq!(p("ssh://hö/a/b"), t("h%C3%B6", "a", "b"));
        assert_eq!(p("https://h%41st/a/b"), t("hast", "a", "b"));
        assert_eq!(p("ssh://ho st/a/b"), None);
        assert_eq!(p("https://h:99999/a/b"), None);
        assert_eq!(p("https://h:x/a/b"), None);
        assert_eq!(p("https:///h/a/b"), t("h", "a", "b"));
    }

    #[test]
    fn web_url() {
        let r = parse_remote_url("git@github.com:acme/widgets.git").unwrap();
        assert_eq!(r.web_url(), "https://github.com/acme/widgets");
    }
}
