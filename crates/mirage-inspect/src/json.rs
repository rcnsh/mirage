//! JSON the way Inspect writes it.
//!
//! Inspect serialises with pydantic, which writes non-finite floats as the bare tokens `NaN`,
//! `Infinity` and `-Infinity`. Those aren't JSON, so the reader turns them into sentinel strings
//! (`"\u0000NaN"` and so on) and the writer turns the sentinels back into tokens. Typed `f64`
//! fields that can be non-finite (metric values) use [`nonfinite`], so they hold a real NaN;
//! inside free-form [`serde_json::Value`]s a non-finite number shows up as its sentinel string
//! (so a real string equal to a sentinel would be written as the token).

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The sentinel string a `NaN` token is read as.
pub const NAN: &str = "\u{0}NaN";
/// The sentinel string an `Infinity` token is read as.
pub const INFINITY: &str = "\u{0}Infinity";
/// The sentinel string a `-Infinity` token is read as.
pub const NEG_INFINITY: &str = "\u{0}-Infinity";

const TOKENS: [(&[u8], &[u8]); 3] = [(b"-Infinity", br#""\u0000-Infinity""#), (b"Infinity", br#""\u0000Infinity""#), (b"NaN", br#""\u0000NaN""#)];

/// Parse JSON Inspect wrote, accepting its non-finite float tokens.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    match serde_json::from_slice(bytes) {
        Ok(value) => Ok(value),
        Err(err) => match tokens_to_sentinels(bytes) {
            Some(clean) => serde_json::from_slice(&clean),
            None => Err(err),
        },
    }
}

/// Serialise compactly, as Inspect does inside `.eval` files, writing sentinels as bare tokens.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Vec<u8>> {
    Ok(sentinels_to_tokens(serde_json::to_vec(value)?))
}

/// Serialise with two-space indents, as Inspect writes `.json` logs.
pub fn to_vec_pretty<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Vec<u8>> {
    Ok(sentinels_to_tokens(serde_json::to_vec_pretty(value)?))
}

/// Rewrite bare non-finite tokens outside strings as sentinel strings; `None` if there were none.
fn tokens_to_sentinels(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len() + 64);
    let (mut in_string, mut escaped, mut changed) = (false, false, false);
    let mut i = 0;
    'scan: while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        } else if matches!(b, b'N' | b'I' | b'-') {
            for (token, sentinel) in TOKENS {
                if bytes[i..].starts_with(token) {
                    out.extend_from_slice(sentinel);
                    i += token.len();
                    changed = true;
                    continue 'scan;
                }
            }
        }
        out.push(b);
        i += 1;
    }
    changed.then_some(out)
}

fn sentinels_to_tokens(bytes: Vec<u8>) -> Vec<u8> {
    const MARK: &[u8] = br#""\u0000"#;
    if !bytes.windows(MARK.len()).any(|w| w == MARK) {
        return bytes;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let (mut in_string, mut escaped) = (false, false);
    let mut i = 0;
    'scan: while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            // a sentinel is a whole string, so only a string's opening quote can start one
            for (token, sentinel) in TOKENS {
                if bytes[i..].starts_with(sentinel) {
                    out.extend_from_slice(token);
                    i += sentinel.len();
                    continue 'scan;
                }
            }
            in_string = true;
        }
        out.push(b);
        i += 1;
    }
    out
}

/// `#[serde(with = "nonfinite")]` for an `f64` Inspect may write as `NaN` or `Infinity`.
pub mod nonfinite {
    use serde::{Deserialize, Deserializer, Serializer, de};
    use serde_json::Value;

    use super::{INFINITY, NAN, NEG_INFINITY};

    /// Write a finite value as a number and a non-finite one as its sentinel.
    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        match *value {
            v if v.is_nan() => serializer.serialize_str(NAN),
            f64::INFINITY => serializer.serialize_str(INFINITY),
            f64::NEG_INFINITY => serializer.serialize_str(NEG_INFINITY),
            v => serializer.serialize_f64(v),
        }
    }

    /// Read a number, a sentinel, or `null` (which serde_json writes for NaN) as NaN.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Number(n) => n.as_f64().ok_or_else(|| de::Error::custom("number out of range")),
            Value::Null => Ok(f64::NAN),
            Value::String(s) if s == NAN => Ok(f64::NAN),
            Value::String(s) if s == INFINITY => Ok(f64::INFINITY),
            Value::String(s) if s == NEG_INFINITY => Ok(f64::NEG_INFINITY),
            other => Err(de::Error::custom(format!("expected a number, got {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn non_finite_tokens_round_trip_outside_strings_only() {
        let raw = br#"{"a":NaN,"b":[Infinity,-Infinity,-1.5],"c":"NaN and Infinity","d":"q\"NaN"}"#;
        let value: Value = from_slice(raw).unwrap();
        assert_eq!(value["a"], json!(NAN));
        assert_eq!(value["b"], json!([INFINITY, NEG_INFINITY, -1.5]));
        assert_eq!(value["c"], json!("NaN and Infinity"));
        assert_eq!(value["d"], json!("q\"NaN"));
        assert_eq!(to_vec(&value).unwrap(), raw.to_vec());
    }

    #[test]
    fn sentinel_text_inside_a_longer_string_is_left_alone() {
        let value = json!({"k": "\"\u{0}NaN", "j": "x\u{0}NaN"});
        let written = to_vec(&value).unwrap();
        assert_eq!(from_slice::<Value>(&written).unwrap(), value);
    }

    #[test]
    fn nonfinite_fields_hold_real_floats() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct M {
            #[serde(with = "nonfinite")]
            v: f64,
        }
        let m: M = from_slice(br#"{"v":NaN}"#).unwrap();
        assert!(m.v.is_nan());
        assert_eq!(to_vec(&m).unwrap(), br#"{"v":NaN}"#.to_vec());
        let m: M = from_slice(br#"{"v":0.25}"#).unwrap();
        assert_eq!(m.v, 0.25);
    }
}
