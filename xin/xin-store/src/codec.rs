//! serde for xin's JSON (D-118): typed records in and out of [`Value`].
//!
//! Records are Rust types with `#[derive(Serialize, Deserialize)]`; [`to_value`] turns one
//! into a [`Value`] and [`from_value`] back. Encoding stays [`Value`]'s: hashed records go
//! through [`Value::encode`] (D-24), everything else through [`Value::pretty`] (D-40), so a
//! derived type writes exactly the bytes a hand-built `Value` did. serde only replaces the
//! hand-written field handling.
//!
//! The rules of [`Value`] hold here too: integers within ±(2^53 − 1), no floats. A type with
//! an `f64` field fails to serialize, and a float in the input fails to decode.
//!
//! Field conventions for derived records:
//! - `Option<T>` that the record omits when absent: `#[serde(default, skip_serializing_if =
//!   "Option::is_none")]` (`Option` without it writes `null`, which changes a hashed record).
//! - Bytes (`Vec<u8>`) as [`Value::bytes`] writes them (a string if UTF-8, else `{"b64": …}`):
//!   `#[serde_as(as = "CanonBytes")]`, inside containers too (`Vec<CanonBytes>`,
//!   `BTreeMap<_, CanonBytes>`), with `#[serde_with::serde_as]` on the type.
//! - [`Id`] and [`NixPath`] are strings. A field that must be one kind of id checks the kind
//!   itself ([`Id::parse_as`]), e.g. with `#[serde(deserialize_with = …)]`.
//!
//! Decoding errors name the place: `exec.argv[2]: invalid type: …` ([`CanonError::Field`]).

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde::{Deserialize, Serialize};

use crate::canon::{CanonError, MAX_SAFE_INT, Value};
use crate::hash::Id;
use crate::nix::NixPath;

/// A record as a [`Value`]. Fails on floats and integers outside ±(2^53 − 1).
pub fn to_value<T: Serialize + ?Sized>(t: &T) -> Result<Value, CanonError> {
    let j = serde_json::to_value(t).map_err(|e| CanonError::Field {
        at: String::new(),
        why: e.to_string(),
    })?;
    crate::canon::from_json(j)
}

/// A record from a [`Value`]; errors name the field (`a.b[2].c: …`).
pub fn from_value<T: DeserializeOwned>(v: &Value) -> Result<T, CanonError> {
    from_json_value(to_json(v))
}

/// A record from JSON text in the allowed subset, in any layout (as [`Value::decode_lenient`]).
pub fn from_slice<T: DeserializeOwned>(data: &[u8]) -> Result<T, CanonError> {
    from_value(&Value::decode_lenient(data)?)
}

fn from_json_value<T: DeserializeOwned>(j: serde_json::Value) -> Result<T, CanonError> {
    serde_path_to_error::deserialize(j).map_err(|e| {
        let at = e.path().to_string();
        CanonError::Field {
            at: if at == "." { String::new() } else { at },
            why: e.into_inner().to_string(),
        }
    })
}

/// The `serde_json` form of a value: what serde reads [`from_value`] from.
pub(crate) fn to_json(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::from(*i),
        Value::Str(s) => J::String(s.clone()),
        Value::Array(a) => J::Array(a.iter().map(to_json).collect()),
        Value::Object(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => s.serialize_unit(),
            Value::Bool(b) => s.serialize_bool(*b),
            Value::Int(i) => s.serialize_i64(*i),
            Value::Str(x) => s.serialize_str(x),
            Value::Array(a) => {
                let mut seq = s.serialize_seq(Some(a.len()))?;
                for x in a {
                    seq.serialize_element(x)?;
                }
                seq.end()
            }
            Value::Object(m) => {
                let mut map = s.serialize_map(Some(m.len()))?;
                for (k, x) in m {
                    map.serialize_entry(k, x)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON value without floats")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_none<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
                Value::deserialize(d)
            }
            fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
                Ok(Value::Bool(b))
            }
            fn visit_i64<E: de::Error>(self, i: i64) -> Result<Value, E> {
                Value::int(i).map_err(E::custom)
            }
            fn visit_u64<E: de::Error>(self, u: u64) -> Result<Value, E> {
                match i64::try_from(u) {
                    Ok(i) if i <= MAX_SAFE_INT => Ok(Value::Int(i)),
                    _ => Err(E::custom(CanonError::IntRange(u.to_string()))),
                }
            }
            fn visit_f64<E: de::Error>(self, f: f64) -> Result<Value, E> {
                Err(E::custom(CanonError::Float(f.to_string())))
            }
            fn visit_str<E>(self, s: &str) -> Result<Value, E> {
                Ok(Value::Str(s.to_owned()))
            }
            fn visit_string<E>(self, s: String) -> Result<Value, E> {
                Ok(Value::Str(s))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = a.next_element()? {
                    out.push(x);
                }
                Ok(Value::Array(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, x)) = a.next_entry::<String, Value>()? {
                    if out.insert(k.clone(), x).is_some() {
                        return Err(de::Error::custom(format!("duplicate key {k:?}")));
                    }
                }
                Ok(Value::Object(out))
            }
        }
        d.deserialize_any(V)
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Id, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(de::Error::custom)
    }
}

impl Serialize for NixPath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for NixPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<NixPath, D::Error> {
        let s = String::deserialize(d)?;
        NixPath::new(&s).map_err(de::Error::custom)
    }
}

/// `serde_with` adapter: `Vec<u8>` as [`Value::bytes`] writes it, a string if UTF-8, else
/// `{"b64": "<padded base64>"}`; reading rejects the non-canonical spellings
/// ([`Value::as_bytes`]).
pub struct CanonBytes;

impl serde_with::SerializeAs<Vec<u8>> for CanonBytes {
    fn serialize_as<S: Serializer>(b: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
        Value::bytes(b).serialize(s)
    }
}

impl<'de> serde_with::DeserializeAs<'de, Vec<u8>> for CanonBytes {
    fn deserialize_as<D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        Value::deserialize(d)?.as_bytes().map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::{Digest, HashKind};
    use serde_with::serde_as;

    #[serde_as]
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Rec {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        count: u64,
        id: Id,
        #[serde_as(as = "Vec<CanonBytes>")]
        argv: Vec<Vec<u8>>,
        #[serde_as(as = "BTreeMap<_, CanonBytes>")]
        env: BTreeMap<String, Vec<u8>>,
    }

    fn rec() -> Rec {
        Rec {
            name: "a".into(),
            note: None,
            count: 3,
            id: Id::new(HashKind::Oh, Digest::of(b"x")),
            argv: vec![b"sh".to_vec(), vec![0xff, 0]],
            env: [("K".to_owned(), b"v".to_vec())].into(),
        }
    }

    #[test]
    fn same_bytes_as_a_hand_built_value() {
        let r = rec();
        let hand = Value::object([
            ("name", Value::str("a")),
            ("count", Value::Int(3)),
            ("id", Value::id(r.id)),
            (
                "argv",
                Value::Array(r.argv.iter().map(|a| Value::bytes(a)).collect()),
            ),
            ("env", Value::object([("K", Value::bytes(b"v"))])),
        ]);
        let v = to_value(&r).unwrap();
        assert_eq!(v.encode(), hand.encode());
        assert_eq!(from_value::<Rec>(&v).unwrap(), r);
    }

    #[test]
    fn errors_name_the_field() {
        let with = |k: &str, x: Value| {
            let Value::Object(mut m) = to_value(&rec()).unwrap() else {
                panic!()
            };
            m.insert(k.into(), x);
            from_value::<Rec>(&Value::Object(m))
                .unwrap_err()
                .to_string()
        };
        let e = with("argv", Value::Array(vec![Value::str("sh"), Value::Int(1)]));
        assert!(e.starts_with("argv[1]: "), "{e}");
        assert!(with("nope", Value::Null).contains("unknown field `nope`"));
        assert!(with("id", Value::str("oh_xyz")).starts_with("id: "));
        let b64 = Value::object([("b64", Value::str("YQ=="))]);
        assert!(
            with("argv", Value::Array(vec![b64])).contains("plain string"),
            "b64 of UTF-8 isn't canonical"
        );
    }

    #[test]
    fn floats_and_big_integers_are_refused() {
        #[derive(Serialize)]
        struct F {
            x: f64,
        }
        assert!(matches!(to_value(&F { x: 1.5 }), Err(CanonError::Float(_))));
        assert!(matches!(
            to_value(&(1u64 << 53)),
            Err(CanonError::IntRange(_))
        ));
        assert!(from_slice::<Value>(b"[1.5]").is_err());
        assert_eq!(
            from_slice::<Value>(b"[1, null]").unwrap(),
            Value::Array(vec![Value::Int(1), Value::Null])
        );
    }
}
