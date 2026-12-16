//! Python string semantics the reference implementation relies on.
//!
//! The Python version decides what the model reads with `str.strip()`, `str.split()`,
//! `str.splitlines()` and friends. Rust's equivalents differ at the edges (Python counts
//! U+001C..U+001F as whitespace; `splitlines` breaks on more than `\n`), and those edges show up
//! in real pages, so the port uses these instead.
//!
//! It is also the one place for Python's text forms wherever mirage's output shows them: `repr`,
//! `str()` of a JSON value, float spelling, `json.dumps`, `html.escape` and `urllib.parse`'s
//! `quote` and `unquote`. Every crate uses these rather than
//! its own copy, so a model, a judge or a file reads the same spelling whichever path wrote it.

use std::io;

use percent_encoding::percent_decode_str;
use serde::Serialize;
use serde_json::Value;
use serde_json::ser::Formatter;

use self::unprintable::UNPRINTABLE;

mod unprintable;

/// Python's `str.isspace()` for one character.
pub(crate) fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | '\x1c'..='\x1f' | ' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// `s.strip()`.
pub(crate) fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `s.rstrip()`.
pub(crate) fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// `s.strip(chars)`.
pub(crate) fn strip_chars<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_matches(|c| chars.contains(c))
}

/// `s.split()`: runs of whitespace separate words; no empty words.
pub(crate) fn split_ws(s: &str) -> impl Iterator<Item = &str> {
    s.split(is_space).filter(|w| !w.is_empty())
}

/// `" ".join(s.split())`.
pub(crate) fn collapse_ws(s: &str) -> String {
    split_ws(s).collect::<Vec<_>>().join(" ")
}

/// `s.splitlines()` (without keepends).
pub(crate) fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if is_break {
            lines.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r'
                && let Some(&(_, '\n')) = chars.peek()
            {
                chars.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// The first code point of every run of ten Unicode decimal digits (category Nd), from Python's
/// `unicodedata`.
const DIGIT_ZEROS: &[u32] = &[
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50,
    0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650, 0x116c0, 0x11730,
    0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0, 0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950, 0x1fbf0,
];

/// A decimal digit's value in any script (`unicodedata.decimal`): what Python's `\d` and `int()` accept.
pub(crate) fn decimal(c: char) -> Option<u8> {
    let cp = c as u32;
    let i = DIGIT_ZEROS.partition_point(|&z| z <= cp);
    let zero = *DIGIT_ZEROS.get(i.checked_sub(1)?)?;
    (cp - zero < 10).then(|| (cp - zero) as u8)
}

/// `int(s)` for a string of decimal digits (any script), as ASCII digits without leading zeros,
/// so callers can do arithmetic on numbers of any size. `None` unless every character is a digit.
pub(crate) fn decimal_digits(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let digits: String = s.chars().map(|c| decimal(c).map(|d| char::from(b'0' + d))).collect::<Option<_>>()?;
    let trimmed = digits.trim_start_matches('0');
    Some(if trimmed.is_empty() { "0".into() } else { trimmed.into() })
}

/// `str(int(digits) + n)` for ASCII `digits` of any length.
pub(crate) fn add_decimal(digits: &str, n: u64) -> String {
    let mut out: Vec<u8> = digits.bytes().rev().map(|b| b - b'0').collect();
    let mut carry = n;
    for d in out.iter_mut() {
        if carry == 0 {
            break;
        }
        let v = u64::from(*d) + carry % 10;
        carry = carry / 10 + v / 10;
        *d = (v % 10) as u8;
    }
    while carry > 0 {
        out.push((carry % 10) as u8);
        carry /= 10;
    }
    out.iter().rev().map(|d| char::from(b'0' + d)).collect()
}

/// Python's `str.isprintable()` for one character.
fn printable(c: char) -> bool {
    let cp = c as u32;
    let after = UNPRINTABLE.partition_point(|&(first, _)| first <= cp);
    after.checked_sub(1).is_none_or(|run| UNPRINTABLE[run].1 < cp)
}

/// `repr(s)` for a string: single quotes unless it holds one and no double quote, and
/// unprintable characters escaped as `\xNN`, `\uNNNN` or `\UNNNNNNNN`.
pub fn repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !printable(c) => {
                let cp = c as u32;
                out.push_str(&if cp <= 0xff {
                    format!("\\x{cp:02x}")
                } else if cp <= 0xffff {
                    format!("\\u{cp:04x}")
                } else {
                    format!("\\U{cp:08x}")
                });
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr()` of a float: the shortest digits that read back the same, positional for
/// decimal exponents from -4 to 15 (with `.0` when whole), else `d.ddde±XX`.
pub(crate) fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // `{:e}` gives the shortest round-trip digits, as `1.5e-5` or `-2e16`.
    let sci = format!("{value:e}");
    let (mantissa, exp) = sci.split_once('e').expect("{:e} has an exponent");
    let exp: i32 = exp.parse().expect("an integer exponent");
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if !(-4..16).contains(&exp) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { String::new() } else { format!(".{rest}") };
        let esign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{first}{rest}e{esign}{:02}", exp.abs());
    }
    let point = exp + 1; // digits before the decimal point
    if point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        format!("{sign}{digits}{}.0", "0".repeat(point as usize - digits.len()))
    } else {
        let (int, frac) = digits.split_at(point as usize);
        format!("{sign}{int}.{frac}")
    }
}

fn number_repr(n: &serde_json::Number) -> String {
    if n.is_f64() { float_repr(n.as_f64().unwrap_or_default()) } else { n.to_string() }
}

/// Python's `repr()` of the object `json.loads` gives for `value`.
pub fn value_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => number_repr(n),
        Value::String(s) => repr(s),
        Value::Array(items) => format!("[{}]", items.iter().map(value_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!("{{{}}}", map.iter().map(|(k, v)| format!("{}: {}", repr(k), value_repr(v))).collect::<Vec<_>>().join(", ")),
    }
}

/// Python's `str()` of the object `json.loads` gives for `value` (what an f-string prints): a
/// string as it is, anything else as [`value_repr`].
pub fn value_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => value_repr(other),
    }
}

/// `html.escape(s)` (with its default `quote=True`): `&`, `<`, `>`, `"` and `'` as references.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// `urllib.parse.quote(s, safe)`: the UTF-8 bytes of `s` as `%XX` (upper case), except ASCII
/// letters, digits, `_.-~` and the ASCII characters in `safe` (Python ignores non-ASCII ones there).
/// Python's default `safe` is `"/"`; pass it. (Written out: `percent-encoding` takes only a
/// fixed set of characters to encode.)
pub fn quote(s: &str, safe: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || (b.is_ascii() && safe.as_bytes().contains(&b)) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `urllib.parse.unquote(s)`: each `%` and two hex digits becomes that byte, and the bytes read as
/// UTF-8 with `errors="replace"` (one U+FFFD per invalid sequence). Anything else, a `%` without
/// two hex digits after it included (`%4`, `%zz`, `%+f`), stays as it is.
pub fn unquote(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// `urllib.parse.unquote_plus(s)`: [`unquote`] after `+` becomes a space.
pub fn unquote_plus(s: &str) -> String {
    unquote(&s.replace('+', " "))
}

/// `json.dumps(value, ensure_ascii=False)`: `", "` between items, `": "` after keys, floats as
/// `repr` spells them.
pub fn dumps<T: Serialize + ?Sized>(value: &T) -> String {
    write_json(value, PyFormatter { indent: None, depth: 0, has_value: false })
}

/// `json.dumps(value, ensure_ascii=False, indent=len(indent))`.
pub fn dumps_indented<T: Serialize + ?Sized>(value: &T, indent: &'static [u8]) -> String {
    write_json(value, PyFormatter { indent: Some(indent), depth: 0, has_value: false })
}

fn write_json<T: Serialize + ?Sized>(value: &T, formatter: PyFormatter) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, formatter);
    value.serialize(&mut ser).expect("in-memory JSON serialization doesn't fail");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

/// Python's JSON layout: compact with `", "`/`": "`, or one item per line when indented.
struct PyFormatter {
    indent: Option<&'static [u8]>,
    depth: usize,
    has_value: bool,
}

impl PyFormatter {
    fn newline<W: ?Sized + io::Write>(&self, w: &mut W, indent: &[u8]) -> io::Result<()> {
        w.write_all(b"\n")?;
        for _ in 0..self.depth {
            w.write_all(indent)?;
        }
        Ok(())
    }

    fn open<W: ?Sized + io::Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.depth += 1;
        self.has_value = false;
        w.write_all(bracket)
    }

    fn close<W: ?Sized + io::Write>(&mut self, w: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.depth -= 1;
        if let Some(indent) = self.indent
            && self.has_value
        {
            self.newline(w, indent)?;
        }
        w.write_all(bracket)
    }

    fn item<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        match self.indent {
            Some(indent) => {
                if !first {
                    w.write_all(b",")?;
                }
                self.newline(w, indent)
            }
            None if first => Ok(()),
            None => w.write_all(b", "),
        }
    }
}

impl Formatter for PyFormatter {
    fn begin_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"[")
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"]")
    }

    fn begin_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"{")
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"}")
    }

    fn begin_object_key<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(float_repr(value).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(splitlines("a\r\nb\rc\n\nd\u{2028}e\n"), vec!["a", "b", "c", "", "d", "e"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn strip_counts_python_whitespace() {
        assert_eq!(strip("\x1c a \u{a0}"), "a");
        assert_eq!(collapse_ws(" a\n b\t"), "a b");
    }

    #[test]
    fn decimals_in_any_script() {
        assert_eq!(decimal_digits("\u{663}"), Some("3".into()));
        assert_eq!(decimal_digits("007"), Some("7".into()));
        assert_eq!(decimal_digits("\u{bd}"), None);
        assert_eq!(add_decimal("9223372036854775807", 1), "9223372036854775808");
        assert_eq!(add_decimal("99999999999999999999", 12), "100000000000000000011");
    }

    #[test]
    fn repr_quotes_like_python() {
        assert_eq!(repr("p"), "'p'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("a'\"b"), "'a\\'\"b'");
        assert_eq!(repr("a\nb"), "'a\\nb'");
        // From Python: repr('\x85\xa0\u200b\U000e0041é')
        assert_eq!(repr("\u{85}\u{a0}\u{200b}\u{e0041}é"), "'\\x85\\xa0\\u200b\\U000e0041é'");
        // From Python 3.13: unassigned and private-use code points are escaped, assigned ones aren't.
        assert_eq!(repr("\u{378}\u{530}a\u{1fbfa}\u{e000}\u{323b0}"), "'\\u0378\\u0530a\\U0001fbfa\\ue000\\U000323b0'");
        assert_eq!(repr("\u{2028} \u{3000}\u{fffe}\u{ffff}\u{10ffff}é😀"), "'\\u2028 \\u3000\\ufffe\\uffff\\U0010ffffé😀'");
    }

    #[test]
    fn values_print_as_python_prints_them() {
        use serde_json::json;
        assert_eq!(value_repr(&json!({"a": [1, 2.5, null, true], "b": "it's"})), "{'a': [1, 2.5, None, True], 'b': \"it's\"}");
        assert_eq!(value_str(&json!("as is")), "as is");
        assert_eq!(value_str(&json!(1e16)), "1e+16");
        assert_eq!(value_str(&json!(false)), "False");
        let cases = [
            (json!(null), "None"),
            (json!(true), "True"),
            (json!(false), "False"),
            (json!(7), "7"),
            (json!(-3), "-3"),
            (json!(1.0), "1.0"),
            (json!(0.1), "0.1"),
            (json!(1.5e-7), "1.5e-07"),
            (json!(0.0001), "0.0001"),
            (json!(1e16), "1e+16"),
            (json!(123456789012345.6), "123456789012345.6"),
            (json!(["a", 1, null]), "['a', 1, None]"),
            (json!({"k": "it's", "n": [true]}), "{'k': \"it's\", 'n': [True]}"),
            (json!("plain"), "plain"),
        ];
        for (value, expected) in cases {
            assert_eq!(value_str(&value), expected, "{value}");
        }
    }

    #[test]
    fn escape_matches_python() {
        // From Python: html.escape(...)
        assert_eq!(escape("<a href=\"x\">&'é"), "&lt;a href=&quot;x&quot;&gt;&amp;&#x27;é");
        assert_eq!(escape("&amp;"), "&amp;amp;", "every & again");
    }

    #[test]
    fn quote_matches_python() {
        // From Python: urllib.parse.quote(s, safe=...)
        assert_eq!(quote("https://a.org/x?y=1&z", ""), "https%3A%2F%2Fa.org%2Fx%3Fy%3D1%26z");
        assert_eq!(quote("a b/é~_.-!*()\x00\x7f", ""), "a%20b%2F%C3%A9~_.-%21%2A%28%29%00%7F");
        assert_eq!(quote("/p a%2Fth;x=é", "/%:@!$&'()*+,;=-._~"), "/p%20a%2Fth;x=%C3%A9");
        assert_eq!(quote("ab/é", "é/"), "ab/%C3%A9", "a non-ASCII safe character counts for nothing");
        assert_eq!(quote("", ""), "");
    }

    #[test]
    fn unquote_matches_python() {
        // From Python: (urllib.parse.unquote(s), urllib.parse.unquote_plus(s))
        let cases = [
            ("%41%42", "AB", "AB"),
            ("%+f", "%+f", "% f"),
            ("%4", "%4", "%4"),
            ("%", "%", "%"),
            ("a%zz", "a%zz", "a%zz"),
            ("%C3%A9", "é", "é"),
            ("%e2%82%ac", "€", "€"),
            ("%C3", "\u{fffd}", "\u{fffd}"),
            ("%E2%82", "\u{fffd}", "\u{fffd}"),
            ("%ff%fe", "\u{fffd}\u{fffd}", "\u{fffd}\u{fffd}"),
            ("%f0%80", "\u{fffd}\u{fffd}", "\u{fffd}\u{fffd}"),
            ("é%41", "éA", "éA"),
            ("%C3é", "\u{fffd}é", "\u{fffd}é"),
            ("a+b%2B", "a+b+", "a b+"),
        ];
        for (s, plain, plus) in cases {
            assert_eq!((unquote(s).as_str(), unquote_plus(s).as_str()), (plain, plus), "{s:?}");
        }
    }

    #[test]
    fn dumps_matches_python() {
        use serde_json::json;
        assert_eq!(dumps(&json!({"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}, "l": []})), r#"{"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}, "l": []}"#);
        // From Python: json.dumps(..., ensure_ascii=False, indent=1)
        assert_eq!(dumps_indented(&json!({"a": [1, {"b": 1e16}], "e": {}, "l": []}), b" "), "{\n \"a\": [\n  1,\n  {\n   \"b\": 1e+16\n  }\n ],\n \"e\": {},\n \"l\": []\n}");
    }

    #[test]
    fn floats_are_spelled_as_python_repr_spells_them() {
        // From Python: [repr(x) for x in ...]
        let cases = [
            (1e-05, "1e-05"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00012345, "0.00012345"),
            (123.0, "123.0"),
            (1765843200.123456, "1765843200.123456"),
            (-2.5e-7, "-2.5e-07"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
            (0.1, "0.1"),
            (f64::NAN, "nan"),
        ];
        for (value, python) in cases {
            assert_eq!(float_repr(value), python);
        }
    }
}
