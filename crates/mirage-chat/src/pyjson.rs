//! Python's `json.dumps(value, ensure_ascii=False)`: `", "` between items, `": "` after keys and
//! floats as `repr` spells them, so a chat file reads the same whichever version wrote it.

use std::io;

use serde::Serialize;
use serde_json::ser::Formatter;

/// `value` as Python's `json.dumps(value, ensure_ascii=False)` writes it.
pub fn dumps<T: Serialize + ?Sized>(value: &T) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, Spaced);
    value.serialize(&mut ser).expect("JSON values always serialize");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

struct Spaced;

impl Formatter for Spaced {
    fn begin_array_value<W: ?Sized + io::Write>(&mut self, writer: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { writer.write_all(b", ") }
    }

    fn begin_object_key<W: ?Sized + io::Write>(&mut self, writer: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { writer.write_all(b", ") }
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(float_repr(value).as_bytes())
    }
}

/// Python's `repr` of a finite float: the shortest digits that read back the same, positional
/// for decimal exponents from -4 to 15 (with `.0` when whole), else `d.ddde±XX`.
fn float_repr(value: f64) -> String {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn dumps_matches_python() {
        assert_eq!(super::dumps(&json!({"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}})), r#"{"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}}"#);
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
        ];
        for (value, python) in cases {
            assert_eq!(super::float_repr(value), python);
        }
    }
}
