//! Python's `json.dumps(value, ensure_ascii=False)`: `", "` between items and `": "` after keys,
//! so a chat file reads the same whichever version wrote it.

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
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn dumps_matches_python() {
        assert_eq!(super::dumps(&json!({"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}})), r#"{"a": "café «x»\n", "n": [1, 2.5, null, true], "e": {}}"#);
    }
}
