//! Python's `urllib.parse` (`urlsplit`, `urljoin` and the parts mirage uses), and the URL `requests` sends
//! ([`as_requested`]). Not the `url` crate: WHATWG parsing percent-encodes, adds `/` after a bare host and
//! changes case.

use std::net::IpAddr;
use std::sync::LazyLock;

use regex::Regex;

/// A malformed IPv6 host, which `urlsplit` rejects, or a bad port, which `SplitUrl::port` does.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UrlError(pub String);

const USES_RELATIVE: &[&str] = &["", "ftp", "http", "gopher", "nntp", "imap", "wais", "file", "https", "shttp", "mms", "prospero", "rtsp", "rtsps", "rtspu", "sftp", "svn", "svn+ssh", "ws", "wss"];
const USES_NETLOC: &[&str] = &[
    "",
    "ftp",
    "http",
    "gopher",
    "nntp",
    "telnet",
    "imap",
    "wais",
    "file",
    "mms",
    "https",
    "shttp",
    "snews",
    "prospero",
    "rtsp",
    "rtsps",
    "rtspu",
    "rsync",
    "svn",
    "svn+ssh",
    "sftp",
    "nfs",
    "git",
    "git+ssh",
    "ws",
    "wss",
    "itms-services",
];
const USES_PARAMS: &[&str] = &["", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu", "sip", "sips", "mms", "sftp", "tel"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitUrl {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl SplitUrl {
    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        let (hostname, port) = match hostinfo.split_once('[') {
            Some((_, bracketed)) => {
                let (host, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (host, rest.split_once(':').map_or("", |(_, p)| p))
            }
            None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
        };
        (hostname, if port.is_empty() { None } else { Some(port) })
    }

    /// `.hostname`: lowercased, `None` when empty.
    pub fn hostname(&self) -> Option<String> {
        let (host, _) = self.hostinfo();
        if host.is_empty() {
            return None;
        }
        Some(match host.split_once('%') {
            Some((h, zone)) => format!("{}%{zone}", h.to_lowercase()),
            None => host.to_lowercase(),
        })
    }

    /// `.port`: errors like Python's for a non-numeric or out-of-range port.
    pub fn port(&self) -> Result<Option<u16>, UrlError> {
        let (_, port) = self.hostinfo();
        let Some(port) = port else { return Ok(None) };
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(UrlError(format!("Port could not be cast to integer value as {}", crate::py::repr(port))));
        }
        match port.parse::<u32>() {
            Ok(p) if p <= 65535 => Ok(Some(p as u16)),
            _ => Err(UrlError("Port out of range 0-65535".into())),
        }
    }
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

fn split_netloc(url: &str, start: usize) -> (&str, &str) {
    let delim = url[start..].find(['/', '?', '#']).map_or(url.len(), |i| i + start);
    (&url[start..delim], &url[delim..])
}

fn check_bracketed_host(host: &str) -> Result<(), UrlError> {
    if host.starts_with(['v', 'V']) {
        let ok = host.len() > 1 && {
            let rest = &host[1..];
            match rest.split_once('.') {
                Some((hex, tail)) => !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) && !tail.is_empty() && !tail.contains('\n'),
                None => false,
            }
        };
        return if ok { Ok(()) } else { Err(UrlError("IPvFuture address is invalid".into())) };
    }
    let bare = host.split_once('%').map_or(host, |(h, _)| h);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => Ok(()),
        Ok(IpAddr::V4(_)) => Err(UrlError("An IPv4 address cannot be in brackets".into())),
        Err(_) => Err(UrlError(format!("{} does not appear to be an IPv4 or IPv6 address", crate::py::repr(host)))),
    }
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), UrlError> {
    let host_port = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let host = match host_port.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err(UrlError("Invalid IPv6 URL".into()));
            }
            let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err(UrlError("Invalid IPv6 URL".into()));
            }
            host
        }
        None => host_port.split_once(':').map_or(host_port, |(h, _)| h),
    };
    check_bracketed_host(host)
}

/// `urllib.parse.urlsplit(url, scheme)`.
pub fn urlsplit(url: &str, default_scheme: &str) -> Result<SplitUrl, UrlError> {
    let url: String = url.trim_start_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut scheme: String = default_scheme.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut rest = url.as_str();
    if let Some(i) = rest.find(':')
        && i > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..i].chars().all(is_scheme_char)
    {
        scheme = rest[..i].to_ascii_lowercase();
        rest = &rest[i + 1..];
    }
    let mut netloc = "";
    if rest.starts_with("//") {
        let (n, r) = split_netloc(rest, 2);
        netloc = n;
        rest = r;
        if netloc.contains('[') != netloc.contains(']') {
            return Err(UrlError("Invalid IPv6 URL".into()));
        }
        if netloc.contains('[') && netloc.contains(']') {
            check_bracketed_netloc(netloc)?;
        }
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Ok(SplitUrl { scheme, netloc: netloc.to_string(), path: path.to_string(), query: query.to_string(), fragment: fragment.to_string() })
}

/// `urllib.parse.urlunsplit`.
pub fn urlunsplit(scheme: &str, netloc: &str, path: &str, query: &str, fragment: &str) -> String {
    let mut url = path.to_string();
    if !netloc.is_empty() {
        if !url.is_empty() && !url.starts_with('/') {
            url.insert(0, '/');
        }
        url = format!("//{netloc}{url}");
    } else if url.starts_with("//") || (!scheme.is_empty() && USES_NETLOC.contains(&scheme) && (url.is_empty() || url.starts_with('/'))) {
        url = format!("//{url}");
    }
    if !scheme.is_empty() {
        url = format!("{scheme}:{url}");
    }
    if !query.is_empty() {
        url = format!("{url}?{query}");
    }
    if !fragment.is_empty() {
        url = format!("{url}#{fragment}");
    }
    url
}

struct ParsedUrl {
    scheme: String,
    netloc: String,
    path: String,
    params: String,
    query: String,
    fragment: String,
}

fn urlparse(url: &str, default_scheme: &str) -> Result<ParsedUrl, UrlError> {
    let s = urlsplit(url, default_scheme)?;
    let (path, params) = if USES_PARAMS.contains(&s.scheme.as_str()) && s.path.contains(';') {
        let i = match s.path.rfind('/') {
            Some(slash) => s.path[slash..].find(';').map(|i| i + slash),
            None => s.path.find(';'),
        };
        match i {
            Some(i) => (s.path[..i].to_string(), s.path[i + 1..].to_string()),
            None => (s.path.clone(), String::new()),
        }
    } else {
        (s.path.clone(), String::new())
    };
    Ok(ParsedUrl { scheme: s.scheme, netloc: s.netloc, path, params, query: s.query, fragment: s.fragment })
}

fn urlunparse(p: &ParsedUrl) -> String {
    let path = if p.params.is_empty() { p.path.clone() } else { format!("{};{}", p.path, p.params) };
    urlunsplit(&p.scheme, &p.netloc, &path, &p.query, &p.fragment)
}

/// `urllib.parse.urljoin(base, url)`.
pub fn urljoin(base: &str, url: &str) -> Result<String, UrlError> {
    if base.is_empty() {
        return Ok(url.to_string());
    }
    if url.is_empty() {
        return Ok(base.to_string());
    }
    let b = urlparse(base, "")?;
    let mut u = urlparse(url, &b.scheme)?;
    if u.scheme != b.scheme || !USES_RELATIVE.contains(&u.scheme.as_str()) {
        return Ok(url.to_string());
    }
    if USES_NETLOC.contains(&u.scheme.as_str()) {
        if !u.netloc.is_empty() {
            return Ok(urlunparse(&u));
        }
        u.netloc = b.netloc.clone();
    }
    if u.path.is_empty() && u.params.is_empty() {
        u.path = b.path.clone();
        u.params = b.params.clone();
        if u.query.is_empty() {
            u.query = b.query;
        }
        return Ok(urlunparse(&u));
    }
    let mut base_parts: Vec<&str> = b.path.split('/').collect();
    if base_parts.last() != Some(&"") {
        base_parts.pop();
    }
    let segments: Vec<&str> = if u.path.starts_with('/') {
        u.path.split('/').collect()
    } else {
        let mut all: Vec<&str> = base_parts;
        all.extend(u.path.split('/'));
        // Drop empty middle segments, as Python does, so re-joining doesn't double slashes.
        let n = all.len();
        if n > 2 {
            let first = all[0];
            let last = all[n - 1];
            let mut kept = vec![first];
            kept.extend(all[1..n - 1].iter().copied().filter(|s| !s.is_empty()));
            kept.push(last);
            kept
        } else {
            all
        }
    };
    let mut resolved: Vec<&str> = Vec::new();
    for seg in &segments {
        match *seg {
            ".." => {
                resolved.pop();
            }
            "." => {}
            s => resolved.push(s),
        }
    }
    if matches!(segments.last(), Some(&".") | Some(&"..")) {
        resolved.push("");
    }
    let joined = resolved.join("/");
    u.path = if joined.is_empty() { "/".to_string() } else { joined };
    Ok(urlunparse(&u))
}

/// `url` as `requests` sends it and reports it (`response.url`): the scheme and host lowercased, a label of
/// the host beyond ASCII in IDNA's form, an empty port dropped, an empty path `/`, dot segments removed and the
/// rest requoted. `Err` is why `requests` refuses the URL, in its words.
pub fn requested(url: &str) -> Result<String, String> {
    let Ok(split) = urlsplit(url, "") else { return Ok(url.to_owned()) };
    let (user, host) = match split.netloc.rsplit_once('@') {
        Some((user, host)) => (format!("{user}@"), host),
        None => (String::new(), split.netloc.as_str()),
    };
    let (host, port) = match host.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') && port.bytes().all(|b| b.is_ascii_digit()) => (host, port),
        _ => (host, ""),
    };
    let labels = host.split('.').map(|label| idna_label(label).ok_or_else(|| format!("Failed to parse: Name '{label}' is not a valid IDNA label")));
    let host = labels.collect::<Result<Vec<_>, _>>()?.join(".");
    if host.starts_with(['*', '.']) {
        return Err("URL has an invalid label.".to_owned());
    }
    let port = if port.is_empty() { String::new() } else { format!(":{port}") };
    let path = if split.path.is_empty() { "/".to_owned() } else { without_dot_segments(&split.path) };
    Ok(requote(&urlunsplit(&split.scheme.to_lowercase(), &format!("{user}{host}{port}"), &path, &split.query, &split.fragment)))
}

/// [`requested`], with a URL `requests` refuses left as written.
pub fn as_requested(url: &str) -> String {
    requested(url).unwrap_or_else(|_| url.to_owned())
}

/// A host's label as urllib3 writes it: lowercased, and one beyond ASCII as `idna.encode(label.lower(),
/// strict=True)` gives it, which is IDNA 2008 with none of UTS 46's mapping. `None` where that refuses the
/// label. IDNA 2008's table of valid code points is taken as the letters, marks and digits that UTS 46 leaves
/// as they are, which is what the table derives from; its few exceptions and its rules for joiners in
/// context aren't here.
fn idna_label(label: &str) -> Option<String> {
    static VALID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{Ll}\p{Lo}\p{Lm}\p{Mn}\p{Mc}\p{Nd}-]+$").expect("valid regex"));
    let lower = label.to_lowercase();
    if label.is_ascii() {
        return Some(lower);
    }
    let (mapped, read) = idna::domain_to_unicode(&lower);
    let encoded = idna::domain_to_ascii_strict(&lower).ok()?;
    (read.is_ok() && mapped == lower && VALID.is_match(&lower)).then_some(encoded)
}

/// RFC 3986's `remove_dot_segments`, as urllib3 applies it to an http(s) path.
fn without_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (i, segment) in segments.iter().enumerate() {
        match *segment {
            "." => {}
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
            }
            s => out.push(s),
        }
        if matches!(*segment, "." | "..") && i == segments.len() - 1 {
            out.push("");
        }
    }
    let joined = out.join("/");
    if path.starts_with('/') && !joined.starts_with('/') { format!("/{joined}") } else { joined }
}

/// `requests.utils.requote_uri`: escapes are decoded where they name an unreserved character, then
/// everything that isn't already safe is quoted.
fn requote(uri: &str) -> String {
    let mut parts = uri.split('%');
    let mut unquoted = parts.next().unwrap_or_default().to_owned();
    let mut valid = true;
    for part in parts {
        let hex = part.get(..2).filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric()));
        match hex.map(|h| u8::from_str_radix(h, 16)) {
            Some(Ok(byte)) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                unquoted.push(byte as char);
                unquoted.push_str(&part[2..]);
            }
            Some(Err(_)) => valid = false,
            _ => {
                unquoted.push('%');
                unquoted.push_str(part);
            }
        }
    }
    if valid { crate::py::quote(&unquoted, "!#$%&'()*+,/:;=?@[]~") } else { crate::py::quote(uri, "!#&'()*+,/:;=?@[]~") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_is_reported_as_requests_sends_it() {
        // requests 2.32's `Request("GET", url).prepare().url`, for each.
        assert_eq!(as_requested("https://e.com"), "https://e.com/");
        assert_eq!(as_requested("https://e.com/a"), "https://e.com/a");
        assert_eq!(as_requested("https://e.com?q=1"), "https://e.com/?q=1");
        assert_eq!(as_requested("https://NEWS.example/widget recall"), "https://news.example/widget%20recall");
        assert_eq!(as_requested("HTTPS://e.com/a/./b/../c"), "https://e.com/a/c");
        assert_eq!(as_requested("https://e.com/%7Euser/%2F?q=caf%C3%A9"), "https://e.com/~user/%2F?q=caf%C3%A9");
        assert_eq!(as_requested("https://e.com/café"), "https://e.com/caf%C3%A9");
        assert_eq!(as_requested("https://e.com/a/.."), "https://e.com/");
        assert_eq!(as_requested("https://e.com/a/b/."), "https://e.com/a/b/");
        assert_eq!(as_requested("https://e.com/%zz/x"), "https://e.com/%25zz/x");
    }

    /// deepagents' `_canonical_target` at `144c2f31` on requests 2.34.2, urllib3 and idna 3.18, for each URL.
    #[test]
    fn a_host_beyond_ascii_is_requested_as_idna_writes_it() {
        for (url, sent) in [
            ("https://münchen.de/", "https://xn--mnchen-3ya.de/"),
            ("https://MÜNCHEN.de/Pfad", "https://xn--mnchen-3ya.de/Pfad"),
            ("https://bücher.example/x?q=ü", "https://xn--bcher-kva.example/x?q=%C3%BC"),
            ("https://faß.de/", "https://xn--fa-hia.de/"),
            ("https://日本語.jp/パス", "https://xn--wgv71a119e.jp/%E3%83%91%E3%82%B9"),
            ("https://пример.рф", "https://xn--e1afmkfd.xn--p1ai/"),
            ("https://user:pw@bücher.example:8443/a", "https://user:pw@xn--bcher-kva.example:8443/a"),
            ("https://straße.example/", "https://xn--strae-oqa.example/"),
            ("https://İstanbul.example/", "https://xn--istanbul-o0e.example/"),
            ("https://bü\u{308}cher.example/", "https://xn--bcher-kva287a.example/"),
            ("https://ΒΌΛΟΣ.example/", "https://xn--nxasmm1c.example/"),
            ("https://ë.example", "https://xn--cda.example/"),
            ("https://xn--mnchen-3ya.de/", "https://xn--mnchen-3ya.de/"),
            ("https://a..b/", "https://a..b/"),
            ("https://-bad-.example/", "https://-bad-.example/"),
            ("https://EXAMPLE.com./", "https://example.com./"),
            ("https://ex_ample.com/", "https://ex_ample.com/"),
            ("https://xn--zz.example/", "https://xn--zz.example/"),
            ("https://example.com:443/", "https://example.com:443/"),
            ("https://example.com:/", "https://example.com/"),
            ("http://[::1]/", "http://[::1]/"),
            ("https://0x7f.1/", "https://0x7f.1/"),
        ] {
            assert_eq!(requested(url).as_deref(), Ok(sent), "{url}");
        }
        let long = format!("ö{}", "a".repeat(70));
        for (url, label) in [
            ("https://☃.net/", "☃"),
            ("https://ǅ.example/", "ǅ"),
            ("https://a\u{200d}b.example/", "a\u{200d}b"),
            ("https://ｅｘａｍｐｌｅ.com/", "ｅｘａｍｐｌｅ"),
            ("https://①.example/", "①"),
            (&format!("https://{long}.example/"), long.as_str()),
        ] {
            assert_eq!(requested(url), Err(format!("Failed to parse: Name '{label}' is not a valid IDNA label")), "{url}");
        }
        for url in ["https://*.example.com/", "https://.example.com/"] {
            assert_eq!(requested(url), Err("URL has an invalid label.".to_owned()), "{url}");
        }
    }

    #[test]
    fn urljoin_matches_python() {
        let cases = [
            ("https://site.org/x", "/a", "https://site.org/a"),
            ("https://site.org/x/y", "b", "https://site.org/x/b"),
            ("https://site.org/x/y/", "../b", "https://site.org/x/b"),
            ("https://site.org/x", "https://other.org", "https://other.org"),
            ("https://site.org/x?q=1", "?p=2", "https://site.org/x?p=2"),
            ("https://site.org/x?q=1", "#f", "https://site.org/x?q=1#f"),
            ("https://site.org/x", "//cdn.org/a b", "https://cdn.org/a b"),
            ("https://site.org/a/b", "mailto:me@x.org", "mailto:me@x.org"),
            ("https://site.org/a/b", "javascript:void(0)", "javascript:void(0)"),
            ("https://site.org", "a", "https://site.org/a"),
            ("https://site.org/a/b", ".", "https://site.org/a/"),
            ("https://site.org/a/b", "../../../c", "https://site.org/c"),
            ("https://site.org/a;p/b;q", "c", "https://site.org/a;p/c"),
        ];
        for (base, url, want) in cases {
            assert_eq!(urljoin(base, url).unwrap(), want, "{base} + {url}");
        }
    }

    #[test]
    fn urlsplit_rejects_what_python_rejects() {
        assert!(urlsplit("http://[::1/x", "").is_err());
        assert!(urlsplit("https://example.com:99999/", "").unwrap().port().is_err());
        assert_eq!(urlsplit("https://www.Example.com:8080/a", "").unwrap().hostname().as_deref(), Some("www.example.com"));
    }
}
