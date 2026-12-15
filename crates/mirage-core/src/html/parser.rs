//! A port of Python 3.13's `html.parser.HTMLParser` with `convert_charrefs=False`, the mode
//! Beautiful Soup runs it in. Its regular expressions are hand-written scanners here (they use
//! look-behind), keeping the same greedy-then-backtrack outcomes, including the odd ones at the
//! end of input.

use super::tree::html5_entity;

/// What the tokenizer reports. Mirrors `HTMLParser`'s `handle_*` methods.
pub(crate) trait Sink {
    fn start_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>);
    fn start_end_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>);
    fn end_tag(&mut self, name: &str);
    fn data(&mut self, data: &str);
    fn charref(&mut self, name: &str);
    fn entityref(&mut self, name: &str);
    fn comment(&mut self, data: &str);
    fn decl(&mut self, decl: &str);
    fn unknown_decl(&mut self, data: &str);
    fn pi(&mut self, data: &str);
}

const RAWTEXT: &[&str] = &["script", "style", "xmp", "iframe", "noembed", "noframes"];
const RCDATA: &[&str] = &["textarea", "title"];

fn is_ws(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\r' | b'\x0c' | b' ')
}

/// `[^\t\n\r\f />]`
fn is_name_char(b: u8) -> bool {
    !is_ws(b) && b != b'/' && b != b'>'
}

/// `[^\t\n\r\f /=>]`
fn is_attr_char(b: u8) -> bool {
    is_name_char(b) && b != b'='
}

struct Parser<'a, S: Sink> {
    raw: &'a str,
    s: &'a [u8],
    sink: &'a mut S,
    cdata_elem: Option<String>,
    escapable: bool,
}

pub(crate) fn parse<S: Sink>(raw: &str, sink: &mut S) {
    let mut p = Parser { raw, s: raw.as_bytes(), sink, cdata_elem: None, escapable: true };
    p.goahead();
}

/// The value part of an attribute (`\s*=\s*(value)`), starting right after the name.
/// Returns (raw value range, end of the match) or None when the group doesn't match.
fn attr_value(s: &[u8], start: usize) -> Option<((usize, usize), usize)> {
    let n = s.len();
    let mut p = start;
    while p < n && is_ws(s[p]) {
        p += 1;
    }
    if p >= n || s[p] != b'=' {
        return None;
    }
    let after_eq = p + 1;
    let mut q = after_eq;
    while q < n && is_ws(s[q]) {
        q += 1;
    }
    let value_at = |v: usize| -> Option<(usize, usize)> {
        match s.get(v) {
            Some(&quote @ (b'\'' | b'"')) => s[v + 1..].iter().position(|&b| b == quote).map(|i| (v, v + 1 + i + 1)),
            _ => {
                let mut e = v;
                while e < n && s[e] != b'>' && !is_ws(s[e]) {
                    e += 1;
                }
                Some((v, e))
            }
        }
    };
    if let Some(range) = value_at(q) {
        return Some((range, range.1));
    }
    // An unclosed quote: the regex backtracks the whitespace after `=` by one and takes an empty
    // bare value at that whitespace character.
    if q > after_eq {
        let v = q - 1;
        return Some(((v, v), v));
    }
    None
}

/// `locatetagend.match(rawdata, p).end()`
fn locate_tag_end(s: &[u8], mut p: usize) -> usize {
    let n = s.len();
    p += 1;
    while p < n && is_name_char(s[p]) {
        p += 1;
    }
    while p < n && (is_ws(s[p]) || s[p] == b'/') {
        p += 1;
    }
    loop {
        if p >= n || !matches!(s[p - 1], b'\'' | b'"' | b'\t' | b'\n' | b'\r' | b'\x0c' | b' ' | b'/') || !is_name_char(s[p]) {
            break;
        }
        p += 1;
        while p < n && is_attr_char(s[p]) {
            p += 1;
        }
        if let Some((_, end)) = attr_value(s, p) {
            p = end;
        }
        while p < n && (is_ws(s[p]) || s[p] == b'/') {
            p += 1;
        }
    }
    if p < n && s[p] == b'>' {
        p += 1;
    }
    p
}

/// `tagfind_tolerant.match(rawdata, p)`: (end of the name, end of the match).
fn tagfind(s: &[u8], p: usize) -> (usize, usize) {
    let n = s.len();
    let mut e = p + 1;
    while e < n && is_name_char(s[e]) {
        e += 1;
    }
    (e, skip_ws_or_slash(s, e))
}

/// `(?:[\t\n\r\f ]|/(?!>))*`
fn skip_ws_or_slash(s: &[u8], mut p: usize) -> usize {
    let n = s.len();
    while p < n && (is_ws(s[p]) || (s[p] == b'/' && s.get(p + 1) != Some(&b'>'))) {
        p += 1;
    }
    p
}

struct AttrMatch {
    name: (usize, usize),
    value: Option<(usize, usize)>,
    end: usize,
}

/// `attrfind_tolerant.match(rawdata, k)`
fn attrfind(s: &[u8], k: usize) -> Option<AttrMatch> {
    let n = s.len();
    if k == 0 || k >= n || !matches!(s[k - 1], b'\'' | b'"' | b'\t' | b'\n' | b'\r' | b'\x0c' | b' ' | b'/') || !is_name_char(s[k]) {
        return None;
    }
    let mut p = k + 1;
    while p < n && is_attr_char(s[p]) {
        p += 1;
    }
    let name = (k, p);
    let value = attr_value(s, p).map(|(range, end)| {
        p = end;
        range
    });
    Some(AttrMatch { name, value, end: skip_ws_or_slash(s, p) })
}

/// `html.unescape` for one numeric reference (`#38`, `#x26`, with any `;` already dropped).
fn unescape_numeric(digits: &str, radix: u32) -> String {
    let num = u64::from_str_radix(digits, radix).unwrap_or(u64::MAX);
    match num {
        0x00 => return "\u{fffd}".into(),
        0x0d => return "\r".into(),
        0x80..=0x9f => {
            let n = num as u32;
            return super::entities::WINDOWS_1252.iter().find(|(k, _)| *k == n).map_or_else(|| char::from_u32(n).map(String::from).unwrap_or_default(), |(_, c)| c.to_string());
        }
        _ => {}
    }
    if (0xd800..=0xdfff).contains(&num) || num > 0x10ffff {
        return "\u{fffd}".into();
    }
    let invalid = matches!(num, 0x1..=0x8 | 0xb | 0xe..=0x1f | 0x7f | 0xfdd0..=0xfdef) || (num & 0xfffe) == 0xfffe;
    if invalid {
        return String::new();
    }
    char::from_u32(num as u32).map(String::from).unwrap_or_default()
}

/// Python's `html.unescape`: every named and numeric character reference in `s`, HTML5 rules.
pub(crate) fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let b = after.as_bytes();
        // `#[0-9]+;?` or `#[xX][0-9a-fA-F]+;?`
        if b.first() == Some(&b'#') {
            let (radix, start) = if matches!(b.get(1), Some(b'x' | b'X')) { (16, 2) } else { (10, 1) };
            let digits = after[start..].bytes().take_while(|c| if radix == 16 { c.is_ascii_hexdigit() } else { c.is_ascii_digit() }).count();
            if digits > 0 {
                let end = start + digits;
                out.push_str(&unescape_numeric(&after[start..end], radix));
                let end = if after[end..].starts_with(';') { end + 1 } else { end };
                rest = &after[end..];
                continue;
            }
            out.push('&');
            rest = after;
            continue;
        }
        // `[^\t\n\f <&#;]{1,32};?`
        let mut end = 0;
        for (n, (i, c)) in after.char_indices().enumerate() {
            if n == 32 || matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';') {
                break;
            }
            end = i + c.len_utf8();
        }
        if end == 0 {
            out.push('&');
            rest = after;
            continue;
        }
        let with_semi = if after[end..].starts_with(';') { end + 1 } else { end };
        let name = &after[..with_semi];
        if let Some(v) = html5_entity(name) {
            out.push_str(v);
        } else {
            // The longest known prefix (at least two characters) decodes; the rest stays text.
            let cuts: Vec<usize> = name.char_indices().map(|(i, _)| i).filter(|&i| i >= 2).collect();
            match cuts.iter().rev().find_map(|&x| html5_entity(&name[..x]).map(|v| (x, v))) {
                Some((x, v)) => {
                    out.push_str(v);
                    out.push_str(&name[x..]);
                }
                None => {
                    out.push('&');
                    out.push_str(name);
                }
            }
        }
        rest = &after[with_semi..];
    }
    out.push_str(rest);
    out
}

/// `_unescape_attrvalue`: character references in an attribute value, HTML5 attribute rules.
fn unescape_attr(v: &str) -> String {
    if !v.contains('&') {
        return v.to_string();
    }
    let s = v.as_bytes();
    let n = s.len();
    let mut out = String::with_capacity(v.len());
    let mut last = 0;
    let mut i = 0;
    while i < n {
        if s[i] != b'&' {
            i += 1;
            continue;
        }
        let mut p = i + 1;
        let kind = if p < n && s[p] == b'#' {
            if p + 1 < n && (s[p + 1] == b'x' || s[p + 1] == b'X') && p + 2 < n && s[p + 2].is_ascii_hexdigit() {
                p += 2;
                while p < n && s[p].is_ascii_hexdigit() {
                    p += 1;
                }
                Some(16)
            } else if p + 1 < n && s[p + 1].is_ascii_digit() {
                p += 1;
                while p < n && s[p].is_ascii_digit() {
                    p += 1;
                }
                Some(10)
            } else {
                None
            }
        } else if p < n && s[p].is_ascii_alphabetic() {
            while p < n && s[p].is_ascii_alphanumeric() {
                p += 1;
            }
            Some(0)
        } else {
            None
        };
        let Some(kind) = kind else {
            i += 1;
            continue;
        };
        let body_end = p;
        if p < n && (s[p] == b';' || s[p] == b'=') {
            p += 1;
        }
        let reference = &v[i..p];
        let replacement = match kind {
            0 => {
                let name = &reference[1..];
                if !reference.ends_with('=') && html5_entity(name).is_some() { html5_entity(name).map(str::to_string) } else { None }
            }
            radix => {
                let digits = &v[i + if radix == 16 { 3 } else { 2 }..body_end];
                let tail = if p > body_end && s[body_end] == b'=' { "=" } else { "" };
                Some(unescape_numeric(digits, radix) + tail)
            }
        };
        if let Some(r) = replacement {
            out.push_str(&v[last..i]);
            out.push_str(&r);
            last = p;
        }
        i = p;
    }
    out.push_str(&v[last..]);
    out
}

impl<S: Sink> Parser<'_, S> {
    fn starts(&self, i: usize, prefix: &str) -> bool {
        self.s[i..].starts_with(prefix.as_bytes())
    }

    fn find_byte(&self, b: u8, from: usize) -> Option<usize> {
        self.s.get(from..)?.iter().position(|&c| c == b).map(|p| p + from)
    }

    fn starttag_open(&self, i: usize) -> bool {
        self.s[i] == b'<' && self.s.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
    }

    fn endtag_open(&self, i: usize) -> bool {
        self.starts(i, "</") && self.s.get(i + 2).is_some_and(u8::is_ascii_alphabetic)
    }

    /// The next position `interesting` matches at, from `i`.
    fn interesting(&self, i: usize) -> Option<usize> {
        let Some(elem) = &self.cdata_elem else {
            return self.s[i..].iter().position(|&b| b == b'&' || b == b'<').map(|p| p + i);
        };
        if elem == "plaintext" {
            return Some(self.s.len());
        }
        let e = elem.as_bytes();
        let mut p = i;
        while p < self.s.len() {
            let b = self.s[p];
            if b == b'&' && self.escapable {
                return Some(p);
            }
            if b == b'<' && self.s.get(p + 1) == Some(&b'/') {
                let name_end = p + 2 + e.len();
                if self.s.get(p + 2..name_end).is_some_and(|n| n.eq_ignore_ascii_case(e)) && self.s.get(name_end).is_some_and(|&c| is_ws(c) || c == b'/' || c == b'>') {
                    return Some(p);
                }
            }
            p += 1;
        }
        None
    }

    fn goahead(&mut self) {
        let n = self.s.len();
        let mut i = 0;
        while i < n {
            let j = match self.interesting(i) {
                Some(j) => j,
                None if self.cdata_elem.is_some() => break,
                None => n,
            };
            if i < j {
                self.sink.data(&self.raw[i..j]);
            }
            i = j;
            if i == n {
                break;
            }
            if self.s[i] == b'<' {
                let k = if self.starttag_open(i) {
                    self.parse_starttag(i)
                } else if self.starts(i, "</") {
                    self.parse_endtag(i)
                } else if self.starts(i, "<!--") {
                    self.parse_comment(i)
                } else if self.starts(i, "<?") {
                    self.parse_pi(i)
                } else if self.starts(i, "<!") {
                    self.parse_html_declaration(i)
                } else {
                    self.sink.data("<");
                    Some(i + 1)
                };
                i = match k {
                    Some(k) => k,
                    None => {
                        self.unterminated(i);
                        n
                    }
                };
            } else if self.starts(i, "&#") {
                if let Some((name_end, term)) = self.charref(i) {
                    self.sink.charref(&self.raw[i + 2..name_end]);
                    i = if self.s[term] == b';' { term + 1 } else { term };
                    continue;
                }
                let incomplete = match self.s.get(i + 2) {
                    Some(b) if b.is_ascii_digit() => true,
                    Some(b'x' | b'X') => self.s.get(i + 3).is_some_and(u8::is_ascii_hexdigit),
                    _ => false,
                };
                if incomplete {
                    self.sink.charref(&self.raw[i + 2..]);
                    i = n;
                    break;
                } else if i + 3 < n {
                    self.sink.data("&#");
                    i += 2;
                } else {
                    break;
                }
            } else {
                // '&'
                if let Some((name_end, term)) = self.entityref(i) {
                    self.sink.entityref(&self.raw[i + 1..name_end]);
                    i = if self.s[term] == b';' { term + 1 } else { term };
                    continue;
                }
                if self.s.get(i + 1).is_some_and(|&b| b.is_ascii_alphabetic() || b == b'#') {
                    self.sink.entityref(&self.raw[i + 1..]);
                    i = n;
                    break;
                } else if i + 1 < n {
                    self.sink.data("&");
                    i += 1;
                } else {
                    break;
                }
            }
        }
        if i < n {
            self.sink.data(&self.raw[i..n]);
        }
    }

    /// `charref.match`: (end of the number, position of the terminating character).
    fn charref(&self, i: usize) -> Option<(usize, usize)> {
        let s = self.s;
        let mut p = i + 2;
        if matches!(s.get(p), Some(b'x' | b'X')) && s.get(p + 1).is_some_and(u8::is_ascii_hexdigit) {
            p += 1;
            while p < s.len() && s[p].is_ascii_hexdigit() {
                p += 1;
            }
            return (p < s.len()).then_some((p, p));
        }
        let start = p;
        while p < s.len() && s[p].is_ascii_digit() {
            p += 1;
        }
        if p == start || p >= s.len() || s[p].is_ascii_hexdigit() {
            return None;
        }
        Some((p, p))
    }

    /// `entityref.match`: (end of the name, position of the terminating character).
    fn entityref(&self, i: usize) -> Option<(usize, usize)> {
        let s = self.s;
        let start = i + 1;
        if !s.get(start).is_some_and(u8::is_ascii_alphabetic) {
            return None;
        }
        let mut q = start + 1;
        while q < s.len() && (s[q].is_ascii_alphanumeric() || s[q] == b'-' || s[q] == b'.') {
            q += 1;
        }
        if q < s.len() {
            return Some((q, q));
        }
        // At the end of input the name backtracks to its last `-` or `.`, which then terminates it.
        (start + 1..q).rev().find(|&e| !s[e].is_ascii_alphanumeric()).map(|e| (e, e))
    }

    fn unterminated(&mut self, i: usize) {
        let raw = self.raw;
        let n = raw.len();
        if self.starttag_open(i) {
        } else if self.starts(i, "</") {
            if i + 2 == n {
                self.sink.data("</");
            } else if !self.endtag_open(i) {
                self.sink.comment(&raw[i + 2..]);
            }
        } else if self.starts(i, "<!--") {
            let tail = &raw[i + 4..];
            let cut = ["--!", "--", "-"].iter().find(|s| tail.ends_with(*s)).map_or(0, |s| s.len());
            self.sink.comment(&tail[..tail.len() - cut]);
        } else if self.starts(i, "<![CDATA[") {
            self.sink.unknown_decl(&raw[i + 3..]);
        } else if self.s.get(i..i + 9).is_some_and(|p| p.eq_ignore_ascii_case(b"<!doctype")) {
            self.sink.decl(&raw[i + 2..]);
        } else if self.starts(i, "<!") {
            self.sink.comment(&raw[i + 2..]);
        } else if self.starts(i, "<?") {
            self.sink.pi(&raw[i + 2..]);
        }
    }

    fn parse_html_declaration(&mut self, i: usize) -> Option<usize> {
        if self.starts(i, "<!--") {
            self.parse_comment(i)
        } else if self.starts(i, "<![CDATA[") {
            let j = self.raw[i + 9..].find("]]>")? + i + 9;
            self.sink.unknown_decl(&self.raw[i + 3..j]);
            Some(j + 3)
        } else if self.s.get(i..i + 9).is_some_and(|p| p.eq_ignore_ascii_case(b"<!doctype")) {
            let gt = self.find_byte(b'>', i + 9)?;
            self.sink.decl(&self.raw[i + 2..gt]);
            Some(gt + 1)
        } else {
            self.parse_bogus_comment(i)
        }
    }

    fn parse_comment(&mut self, i: usize) -> Option<usize> {
        let start = i + 4;
        let s = self.s;
        // An empty comment closes at the first `>` or `->`.
        let abrupt = if s.get(start) == Some(&b'>') {
            Some((start, start + 1))
        } else if s.get(start) == Some(&b'-') && s.get(start + 1) == Some(&b'>') {
            Some((start, start + 2))
        } else {
            None
        };
        let (j, end) = match abrupt {
            Some(m) => m,
            None => {
                let mut p = start;
                loop {
                    let at = self.raw[p..].find("--")? + p;
                    if s.get(at + 2) == Some(&b'>') {
                        break (at, at + 3);
                    }
                    if s.get(at + 2) == Some(&b'!') && s.get(at + 3) == Some(&b'>') {
                        break (at, at + 4);
                    }
                    p = at + 1;
                }
            }
        };
        self.sink.comment(&self.raw[start..j]);
        Some(end)
    }

    fn parse_bogus_comment(&mut self, i: usize) -> Option<usize> {
        let pos = self.find_byte(b'>', i + 2)?;
        self.sink.comment(&self.raw[i + 2..pos]);
        Some(pos + 1)
    }

    fn parse_pi(&mut self, i: usize) -> Option<usize> {
        let j = self.find_byte(b'>', i + 2)?;
        self.sink.pi(&self.raw[i + 2..j]);
        Some(j + 1)
    }

    fn parse_starttag(&mut self, i: usize) -> Option<usize> {
        let s = self.s;
        let endpos = locate_tag_end(s, i + 1);
        if s[endpos - 1] != b'>' {
            return None;
        }
        let (name_end, mut k) = tagfind(s, i + 1);
        let tag = self.raw[i + 1..name_end].to_lowercase();
        let mut attrs = Vec::new();
        while k < endpos {
            let Some(m) = attrfind(s, k) else { break };
            let name = self.raw[m.name.0..m.name.1].to_lowercase();
            let value = m.value.map(|(a, b)| {
                let mut v = &self.raw[a..b];
                if v.len() >= 2 && ((v.starts_with('\'') && v.ends_with('\'')) || (v.starts_with('"') && v.ends_with('"'))) {
                    v = &v[1..v.len() - 1];
                }
                unescape_attr(v)
            });
            attrs.push((name, value));
            k = m.end;
        }
        let rest = if k <= endpos { crate::py::strip(&self.raw[k..endpos]) } else { "" };
        if rest != ">" && rest != "/>" {
            self.sink.data(&self.raw[i..endpos]);
            return Some(endpos);
        }
        if rest == "/>" {
            self.sink.start_end_tag(&tag, attrs);
        } else {
            self.sink.start_tag(&tag, attrs);
            if RAWTEXT.contains(&tag.as_str()) || tag == "plaintext" {
                self.cdata_elem = Some(tag);
                self.escapable = false;
            } else if RCDATA.contains(&tag.as_str()) {
                self.cdata_elem = Some(tag);
                self.escapable = true;
            }
        }
        Some(endpos)
    }

    fn parse_endtag(&mut self, i: usize) -> Option<usize> {
        let s = self.s;
        self.find_byte(b'>', i + 2)?;
        if !self.endtag_open(i) {
            if s.get(i + 2) == Some(&b'>') {
                return Some(i + 3);
            }
            return self.parse_bogus_comment(i);
        }
        let j = locate_tag_end(s, i + 2);
        if s[j - 1] != b'>' {
            return None;
        }
        let (name_end, _) = tagfind(s, i + 2);
        let tag = self.raw[i + 2..name_end].to_lowercase();
        self.sink.end_tag(&tag);
        self.cdata_elem = None;
        self.escapable = true;
        Some(j)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<String>);

    impl Sink for Log {
        fn start_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>) {
            self.0.push(format!("start {name} {attrs:?}"));
        }
        fn start_end_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>) {
            self.0.push(format!("startend {name} {attrs:?}"));
        }
        fn end_tag(&mut self, name: &str) {
            self.0.push(format!("end {name}"));
        }
        fn data(&mut self, data: &str) {
            self.0.push(format!("data {data:?}"));
        }
        fn charref(&mut self, name: &str) {
            self.0.push(format!("charref {name}"));
        }
        fn entityref(&mut self, name: &str) {
            self.0.push(format!("entityref {name}"));
        }
        fn comment(&mut self, data: &str) {
            self.0.push(format!("comment {data:?}"));
        }
        fn decl(&mut self, decl: &str) {
            self.0.push(format!("decl {decl:?}"));
        }
        fn unknown_decl(&mut self, data: &str) {
            self.0.push(format!("unknown_decl {data:?}"));
        }
        fn pi(&mut self, data: &str) {
            self.0.push(format!("pi {data:?}"));
        }
    }

    fn events(html: &str) -> Vec<String> {
        let mut log = Log::default();
        parse(html, &mut log);
        log.0
    }

    #[test]
    fn attributes_follow_python() {
        // A bare value takes a trailing slash, so this is a start tag, not a self-closing one.
        assert_eq!(events("<a href='x' B=\"y\" c d=e/>"), vec![r#"start a [("href", Some("x")), ("b", Some("y")), ("c", None), ("d", Some("e/"))]"#]);
        assert_eq!(events("<br/><img src=x />"), vec!["startend br []", r#"startend img [("src", Some("x"))]"#]);
        assert_eq!(events("<p title=\"a&amp;b&notit;&#38;\">"), vec![r#"start p [("title", Some("a&b&notit;&"))]"#]);
    }

    #[test]
    fn unescape_matches_python() {
        assert_eq!(unescape("a &amp; b &lt;c&gt; &#39;x&#x27; &copy2024 &notit; &bogus; &"), "a & b <c> 'x' ©2024 ¬it; &bogus; &");
    }

    #[test]
    fn script_is_raw_text() {
        assert_eq!(events("<script>a<b</script >x"), vec!["start script []", "data \"a<b\"", "end script", "data \"x\""]);
    }

    #[test]
    fn references_and_comments() {
        assert_eq!(events("a&amp;b&#38;c<!---->"), vec!["data \"a\"", "entityref amp", "data \"b\"", "charref 38", "data \"c\"", "comment \"\""]);
        assert_eq!(events("<!DOCTYPE html><?xml v?>"), vec!["decl \"DOCTYPE html\"", "pi \"xml v?\""]);
    }
}
