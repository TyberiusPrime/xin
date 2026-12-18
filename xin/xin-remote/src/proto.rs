//! The xin server's protocol, version 1 (D-48). JSON bodies, written with
//! `Value::pretty()` and read with `decode_lenient` (D-40).
//!
//! - `GET /v1/info` → `{"v": 1, "store_id", "keys": ["<name>:<base64>"], "xin"}`
//! - `POST /v1/lookup` `{"v": 1, "ihs": [ih, …]}` (at most [`MAX_LOOKUP`]) →
//!   `{"v": 1, "hits": {ih: {"outputs", "conflicted", "sigs": [{"key", "sig"}]}},
//!     "objects": {oh: {"size", "files", "refs", "nix_refs"}}}`.
//!   A hit's outputs are all on the server; `objects` is the runtime closure of all hits'
//!   outputs, each object once. An IH that isn't in `hits` is a miss.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use xin_store::{CanonError, Ih, NixPath, Oh, Value};

use crate::sign::Signature;

/// IHs per lookup request; clients split bigger waves.
pub const MAX_LOOKUP: usize = 10_000;

/// A claim the server has, as sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub outputs: BTreeMap<String, Oh>,
    /// Absent, or anything but `true`, is `false`.
    #[serde(default, deserialize_with = "is_true")]
    pub conflicted: bool,
    /// Signatures that don't parse are skipped.
    #[serde(deserialize_with = "lenient_sigs")]
    pub sigs: Vec<Signature>,
}

fn is_true<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Value::deserialize(d)? == Value::Bool(true))
}

fn lenient_sigs<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Signature>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?
        .iter()
        .filter_map(|v| xin_store::from_value(v).ok())
        .collect())
}

/// What a client needs to plan the download of an object before fetching it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectInfo {
    pub size: u64,
    pub files: u64,
    pub refs: Vec<Oh>,
    pub nix_refs: Vec<NixPath>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupAnswer {
    pub hits: BTreeMap<Ih, Claim>,
    pub objects: BTreeMap<Oh, ObjectInfo>,
}

#[derive(Serialize, Deserialize)]
struct LookupRequest {
    ihs: Vec<Ih>,
}

/// A body with `"v": 1`; the rest as `T`.
fn versioned<T: Serialize + ?Sized>(t: &T) -> Result<Value, CanonError> {
    let Value::Object(mut m) = xin_store::to_value(t)? else {
        unreachable!("a record is an object")
    };
    m.insert("v".into(), Value::Int(1));
    Ok(Value::Object(m))
}

/// `T` from a body that has `"v": 1`.
fn unversioned<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    match v {
        Value::Object(m) if m.get("v") == Some(&Value::Int(1)) => {
            xin_store::from_value(v).map_err(|e| e.to_string())
        }
        Value::Object(_) => Err("unsupported protocol version (expected \"v\": 1)".into()),
        _ => Err("expected an object".into()),
    }
}

pub fn lookup_request(ihs: &[Ih]) -> Result<Value, CanonError> {
    versioned(&LookupRequest { ihs: ihs.to_vec() })
}

pub fn parse_lookup_request(v: &Value) -> Result<Vec<Ih>, String> {
    let ihs = unversioned::<LookupRequest>(v)?.ihs;
    if ihs.len() > MAX_LOOKUP {
        return Err(format!("at most {MAX_LOOKUP} ihs per request"));
    }
    Ok(ihs)
}

impl LookupAnswer {
    pub fn to_value(&self) -> Result<Value, CanonError> {
        versioned(self)
    }

    pub fn from_value(v: &Value) -> Result<LookupAnswer, String> {
        unversioned(v)
    }
}
