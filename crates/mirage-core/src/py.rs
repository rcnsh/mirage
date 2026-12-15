//! Python string semantics the reference implementation relies on.
//!
//! The Python version decides what the model reads with `str.strip()`, `str.split()`,
//! `str.splitlines()` and friends. Rust's equivalents differ at the edges (Python counts
//! U+001C..U+001F as whitespace; `splitlines` breaks on more than `\n`), and those edges show up
//! in real pages, so the port uses these instead.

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

/// `repr(s)` for a string, as Python quotes it in messages.
pub(crate) fn repr(s: &str) -> String {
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
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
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
    }
}
