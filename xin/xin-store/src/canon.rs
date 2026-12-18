//! Canonical encoding of hashed records (design doc D-24).
//!
//! The encoding is RFC 8785 (JCS) restricted to a subset:
//! - numbers are integers within ±(2^53 − 1); floats are rejected,
//! - object keys are sorted by UTF-16 code units, as JCS requires,
//! - strings are escaped exactly as ECMAScript `JSON.stringify` does,
//! - arbitrary bytes are a string if valid UTF-8, else `{"b64": "<padded base64>"}`
//!   (see [`Value::bytes`] and [`Value::as_bytes`]).
//!
//! A record's id is plain BLAKE3 of its encoded bytes, so `b3sum` on the stored
//! file prints the id's hex.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::hash::{Digest, Id, TypedId};

/// Largest integer magnitude allowed in a record: 2^53 − 1.
pub const MAX_SAFE_INT: i64 = (1 << 53) - 1;

/// Key of the escape object used for bytes that are not valid UTF-8.
pub const B64_KEY: &str = "b64";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CanonError {
    #[error("not valid JSON: {0}")]
    Json(String),
    #[error("floats are not allowed in hashed records: {0}")]
    Float(String),
    #[error("integer {0} is outside ±(2^53 − 1)")]
    IntRange(String),
    #[error("record is valid but not canonical")]
    NotCanonical,
    #[error("expected a bytes value (string or {{\"b64\": …}})")]
    NotBytes,
    #[error("invalid base64 in b64 value")]
    BadBase64,
    #[error("b64 value decodes to valid UTF-8; it must be written as a plain string")]
    NonCanonicalB64,
    /// A record that doesn't fit its type (D-118): where, and why.
    #[error("{}{why}", if at.is_empty() { String::new() } else { format!("{at}: ") })]
    Field { at: String, why: String },
}

/// The value model of hashed records. There is deliberately no float variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<Value>),
    /// Keys are unique; the order here is irrelevant, the encoder sorts.
    Object(BTreeMap<String, Value>),
}

impl Value {
    /// An integer value, rejecting anything outside ±(2^53 − 1).
    pub fn int(i: i64) -> Result<Self, CanonError> {
        if (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&i) {
            Ok(Value::Int(i))
        } else {
            Err(CanonError::IntRange(i.to_string()))
        }
    }

    pub fn str(s: impl Into<String>) -> Self {
        Value::Str(s.into())
    }

    pub fn id(id: impl Into<Id>) -> Self {
        Value::Str(id.into().to_string())
    }

    /// Build an object from `(key, value)` pairs. Later duplicates replace earlier ones.
    pub fn object<K: Into<String>>(pairs: impl IntoIterator<Item = (K, Value)>) -> Self {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    /// Encode arbitrary bytes: a plain string if valid UTF-8, otherwise `{"b64": …}`.
    pub fn bytes(data: &[u8]) -> Self {
        match std::str::from_utf8(data) {
            Ok(s) => Value::Str(s.to_owned()),
            Err(_) => Value::object([(B64_KEY, Value::Str(B64.encode(data)))]),
        }
    }

    /// Decode a bytes value written by [`Value::bytes`]. Rejects the non-canonical
    /// spelling (b64 wrapping valid UTF-8) and non-canonical base64.
    pub fn as_bytes(&self) -> Result<Vec<u8>, CanonError> {
        match self {
            Value::Str(s) => Ok(s.as_bytes().to_vec()),
            Value::Object(m) if m.len() == 1 => {
                let Some(Value::Str(enc)) = m.get(B64_KEY) else {
                    return Err(CanonError::NotBytes);
                };
                let data = B64.decode(enc).map_err(|_| CanonError::BadBase64)?;
                // Base64 itself must be canonical too (padding, no stray bits).
                if B64.encode(&data) != *enc {
                    return Err(CanonError::BadBase64);
                }
                if std::str::from_utf8(&data).is_ok() {
                    return Err(CanonError::NonCanonicalB64);
                }
                Ok(data)
            }
            _ => Err(CanonError::NotBytes),
        }
    }

    /// Canonical bytes of this value.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_into(self, &mut out);
        out
    }

    /// The one way xin writes JSON that isn't content-addressed (D-40): records, the lock
    /// file, files for jobs, command output. Deterministic (keys in canonical order, the
    /// canonical string escaping), two-space indentation, a final newline. Only records
    /// whose id is the hash of the file's bytes (`d/` recipes, `s/` snapshots) stay
    /// canonical ([`Value::encode`]).
    pub fn pretty(&self) -> Vec<u8> {
        let mut out = Vec::new();
        pretty_into(self, 0, &mut out);
        out.push(b'\n');
        out
    }

    /// Canonical bytes and the typed id (plain BLAKE3 of those bytes), e.g.
    /// `encode_with_id::<Ih>()`.
    pub fn encode_with_id<K: TypedId>(&self) -> (Vec<u8>, K) {
        let bytes = self.encode();
        let id = K::new(Digest::of(&bytes));
        (bytes, id)
    }

    /// Parse a record and require that it is already in canonical form, byte for byte.
    pub fn decode_canonical(data: &[u8]) -> Result<Self, CanonError> {
        let v = Self::decode_lenient(data)?;
        if v.encode() != data {
            return Err(CanonError::NotCanonical);
        }
        Ok(v)
    }

    /// Parse any JSON in the allowed subset (no floats, safe integers), in any layout.
    /// Duplicate keys are not detected here; [`Value::decode_canonical`] catches them
    /// through the byte comparison.
    pub fn decode_lenient(data: &[u8]) -> Result<Self, CanonError> {
        let j: serde_json::Value =
            serde_json::from_slice(data).map_err(|e| CanonError::Json(e.to_string()))?;
        from_json(j)
    }
}

pub(crate) fn from_json(j: serde_json::Value) -> Result<Value, CanonError> {
    use serde_json::Value as J;
    Ok(match j {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::int(i)?
            } else if n.is_u64() {
                return Err(CanonError::IntRange(n.to_string()));
            } else {
                return Err(CanonError::Float(n.to_string()));
            }
        }
        J::String(s) => Value::Str(s),
        J::Array(a) => Value::Array(a.into_iter().map(from_json).collect::<Result<_, _>>()?),
        J::Object(m) => Value::Object(
            m.into_iter()
                .map(|(k, v)| Ok((k, from_json(v)?)))
                .collect::<Result<_, CanonError>>()?,
        ),
    })
}

fn encode_into(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Int(i) => {
            debug_assert!((-MAX_SAFE_INT..=MAX_SAFE_INT).contains(i));
            out.extend_from_slice(i.to_string().as_bytes());
        }
        Value::Str(s) => encode_str(s, out),
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                encode_into(x, out);
            }
            out.push(b']');
        }
        Value::Object(m) => {
            out.push(b'{');
            for (i, (k, x)) in sorted_entries(m).into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                encode_str(k, out);
                out.push(b':');
                encode_into(x, out);
            }
            out.push(b'}');
        }
    }
}

/// Object members in canonical order: by UTF-16 code units (RFC 8785 §3.2.3).
fn sorted_entries(m: &BTreeMap<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<(&String, &Value)> = m.iter().collect();
    entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    entries
}

fn pretty_into(v: &Value, depth: usize, out: &mut Vec<u8>) {
    let indent = |out: &mut Vec<u8>, d: usize| out.extend(std::iter::repeat_n(b' ', 2 * d));
    match v {
        Value::Array(a) if !a.is_empty() => {
            out.extend_from_slice(b"[\n");
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b",\n");
                }
                indent(out, depth + 1);
                pretty_into(x, depth + 1, out);
            }
            out.push(b'\n');
            indent(out, depth);
            out.push(b']');
        }
        Value::Object(m) if !m.is_empty() => {
            out.extend_from_slice(b"{\n");
            for (i, (k, x)) in sorted_entries(m).into_iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b",\n");
                }
                indent(out, depth + 1);
                encode_str(k, out);
                out.extend_from_slice(b": ");
                pretty_into(x, depth + 1, out);
            }
            out.push(b'\n');
            indent(out, depth);
            out.push(b'}');
        }
        // Scalars, `[]` and `{}`: as in the canonical form.
        _ => encode_into(v, out),
    }
}

/// String escaping as in ECMAScript `JSON.stringify` (RFC 8785 §3.2.2.2): only `"`,
/// `\` and control characters below U+0020 are escaped; everything else is literal UTF-8.
fn encode_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{08}' => out.extend_from_slice(b"\\b"),
            '\u{09}' => out.extend_from_slice(b"\\t"),
            '\u{0A}' => out.extend_from_slice(b"\\n"),
            '\u{0C}' => out.extend_from_slice(b"\\f"),
            '\u{0D}' => out.extend_from_slice(b"\\r"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Ih;

    fn canon(json: &str) -> String {
        String::from_utf8(Value::decode_lenient(json.as_bytes()).unwrap().encode()).unwrap()
    }

    #[test]
    fn pretty_is_deterministic_and_parses_back() {
        let v = Value::decode_lenient(br#"{"b":[1,{"y":null,"x":"a\nb"}],"a":{},"c":[]}"#).unwrap();
        let p = String::from_utf8(v.pretty()).unwrap();
        assert_eq!(
            p,
            "{\n  \"a\": {},\n  \"b\": [\n    1,\n    {\n      \"x\": \"a\\nb\",\n      \"y\": null\n    }\n  ],\n  \"c\": []\n}\n"
        );
        assert_eq!(Value::decode_lenient(p.as_bytes()).unwrap(), v);
        assert_eq!(Value::Int(3).pretty(), b"3\n");
    }

    #[test]
    fn rfc8785_key_sorting_example() {
        // RFC 8785 §3.2.3: sorted by UTF-16 code units. U+1F600 (a surrogate pair
        // starting 0xD83D) sorts *before* U+FB33, unlike UTF-8 byte order.
        let input = r#"{
          "\u20ac": "Euro Sign",
          "\r": "Carriage Return",
          "\ufb33": "Hebrew Letter Dalet With Dagesh",
          "1": "One",
          "\ud83d\ude00": "Emoji: Grinning Face",
          "\u0080": "Control",
          "\u00f6": "Latin Small Letter O With Diaeresis"
        }"#;
        let expected = concat!(
            "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",",
            "\"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",",
            "\"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}"
        );
        assert_eq!(canon(input), expected);
    }

    #[test]
    fn string_escaping() {
        assert_eq!(
            canon(r#""\u0000\u001f\b\t\n\f\r\"\\/\u007f\u00e9""#),
            "\"\\u0000\\u001f\\b\\t\\n\\f\\r\\\"\\\\/\u{7f}\u{e9}\""
        );
    }

    #[test]
    fn whitespace_and_nesting() {
        assert_eq!(
            canon(" { \"b\" : [ 1 , -2 , true , null ] , \"a\" : { } } "),
            r#"{"a":{},"b":[1,-2,true,null]}"#
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(canon("9007199254740991"), "9007199254740991");
        assert_eq!(canon("-9007199254740991"), "-9007199254740991");
        assert!(matches!(
            Value::decode_lenient(b"9007199254740992"),
            Err(CanonError::IntRange(_))
        ));
        assert!(matches!(
            Value::decode_lenient(b"18446744073709551615"),
            Err(CanonError::IntRange(_))
        ));
        for f in ["1.0", "1e2", "0.1", "-0.0"] {
            assert!(
                matches!(
                    Value::decode_lenient(f.as_bytes()),
                    Err(CanonError::Float(_))
                ),
                "{f}"
            );
        }
        assert!(Value::int(MAX_SAFE_INT + 1).is_err());
    }

    #[test]
    fn decode_canonical_is_strict() {
        assert!(Value::decode_canonical(br#"{"a":1,"b":2}"#).is_ok());
        for bad in [
            &br#"{"b":2,"a":1}"#[..], // wrong order
            br#"{"a": 1}"#,           // whitespace
            br#"{"a":1,"a":1}"#,      // duplicate key
            br#""\u0041""#,           // unnecessary escape
            br#""\/""#,               // unnecessary escape
            b"{\"a\":1}\n",           // trailing newline
        ] {
            assert_eq!(
                Value::decode_canonical(bad),
                Err(CanonError::NotCanonical),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn bytes_roundtrip_and_strictness() {
        let utf8 = Value::bytes("h\u{e9}llo".as_bytes());
        assert_eq!(utf8, Value::str("h\u{e9}llo"));

        let raw = [0x66, 0x6f, 0xff, 0x00];
        let v = Value::bytes(&raw);
        assert_eq!(v.encode(), br#"{"b64":"Zm//AA=="}"#);
        assert_eq!(v.as_bytes().unwrap(), raw);

        // b64 wrapping valid UTF-8 has a canonical plain spelling: reject.
        let fake = Value::object([(B64_KEY, Value::str("aGk="))]);
        assert_eq!(fake.as_bytes(), Err(CanonError::NonCanonicalB64));
        // Unpadded or stray-bit base64 is rejected.
        let unpadded = Value::object([(B64_KEY, Value::str("Zm//AA"))]);
        assert_eq!(unpadded.as_bytes(), Err(CanonError::BadBase64));
        let stray = Value::object([(B64_KEY, Value::str("Zm//AB=="))]);
        assert_eq!(stray.as_bytes(), Err(CanonError::BadBase64));
        // Extra keys: not a bytes value.
        let extra = Value::object([(B64_KEY, Value::str("Zm//AA==")), ("x", Value::Null)]);
        assert_eq!(extra.as_bytes(), Err(CanonError::NotBytes));
    }

    #[test]
    fn record_id_is_plain_blake3_of_bytes() {
        let v = Value::object([("v", Value::Int(1))]);
        let (bytes, id) = v.encode_with_id::<Ih>();
        assert_eq!(bytes, br#"{"v":1}"#);
        assert_eq!(id.digest, Digest::of(br#"{"v":1}"#));
    }
}
