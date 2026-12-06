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

use xin_store::{HashKind, Id, NixPath, Value};

use crate::sign::Signature;

/// IHs per lookup request; clients split bigger waves.
pub const MAX_LOOKUP: usize = 10_000;

/// A claim the server has, as sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub outputs: BTreeMap<String, Id>,
    pub conflicted: bool,
    pub sigs: Vec<Signature>,
}

/// What a client needs to plan the download of an object before fetching it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: u64,
    pub files: u64,
    pub refs: Vec<Id>,
    pub nix_refs: Vec<NixPath>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookupAnswer {
    pub hits: BTreeMap<Id, Claim>,
    pub objects: BTreeMap<Id, ObjectInfo>,
}

fn obj(v: &Value) -> Result<&BTreeMap<String, Value>, String> {
    match v {
        Value::Object(m) => Ok(m),
        _ => Err("expected an object".into()),
    }
}

fn field<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> Result<&'a Value, String> {
    m.get(k).ok_or_else(|| format!("missing {k:?}"))
}

fn id(v: &Value, kind: HashKind) -> Result<Id, String> {
    match v {
        Value::Str(s) => Id::parse_as(kind, s).map_err(|e| e.to_string()),
        _ => Err("expected an id".into()),
    }
}

fn ids(v: &Value, kind: HashKind) -> Result<Vec<Id>, String> {
    match v {
        Value::Array(a) => a.iter().map(|x| id(x, kind)).collect(),
        _ => Err("expected an array of ids".into()),
    }
}

fn count(v: &Value) -> Result<u64, String> {
    match v {
        Value::Int(n) if *n >= 0 => Ok(*n as u64),
        _ => Err("expected a count".into()),
    }
}

fn version(m: &BTreeMap<String, Value>) -> Result<(), String> {
    match m.get("v") {
        Some(Value::Int(1)) => Ok(()),
        _ => Err("unsupported protocol version (expected \"v\": 1)".into()),
    }
}

pub fn lookup_request(ihs: &[Id]) -> Value {
    Value::object([("v", Value::Int(1)), ("ihs", Value::Array(ihs.iter().map(|i| Value::id(*i)).collect()))])
}

pub fn parse_lookup_request(v: &Value) -> Result<Vec<Id>, String> {
    let m = obj(v)?;
    version(m)?;
    let ihs = ids(field(m, "ihs")?, HashKind::Ih)?;
    if ihs.len() > MAX_LOOKUP {
        return Err(format!("at most {MAX_LOOKUP} ihs per request"));
    }
    Ok(ihs)
}

impl LookupAnswer {
    pub fn to_value(&self) -> Value {
        let outputs = |o: &BTreeMap<String, Id>| Value::object(o.iter().map(|(k, v)| (k.clone(), Value::id(*v))));
        Value::object([
            ("v", Value::Int(1)),
            (
                "hits",
                Value::object(self.hits.iter().map(|(ih, c)| {
                    (
                        ih.to_string(),
                        Value::object([
                            ("outputs", outputs(&c.outputs)),
                            ("conflicted", Value::Bool(c.conflicted)),
                            ("sigs", Value::Array(c.sigs.iter().map(Signature::to_value).collect())),
                        ]),
                    )
                })),
            ),
            (
                "objects",
                Value::object(self.objects.iter().map(|(oh, o)| {
                    (
                        oh.to_string(),
                        Value::object([
                            ("size", Value::Int(o.size as i64)),
                            ("files", Value::Int(o.files as i64)),
                            ("refs", Value::Array(o.refs.iter().map(|r| Value::id(*r)).collect())),
                            ("nix_refs", Value::Array(o.nix_refs.iter().map(|p| Value::str(p.as_str())).collect())),
                        ]),
                    )
                })),
            ),
        ])
    }

    pub fn from_value(v: &Value) -> Result<LookupAnswer, String> {
        let m = obj(v)?;
        version(m)?;
        let mut a = LookupAnswer::default();
        for (ih, c) in obj(field(m, "hits")?)? {
            let c = obj(c)?;
            let outputs = obj(field(c, "outputs")?)?
                .iter()
                .map(|(k, v)| Ok((k.clone(), id(v, HashKind::Oh)?)))
                .collect::<Result<_, String>>()?;
            let Value::Array(sigs) = field(c, "sigs")? else { return Err("sigs: expected an array".into()) };
            a.hits.insert(
                Id::parse_as(HashKind::Ih, ih).map_err(|e| e.to_string())?,
                Claim {
                    outputs,
                    conflicted: matches!(c.get("conflicted"), Some(Value::Bool(true))),
                    sigs: sigs.iter().filter_map(Signature::from_value).collect(),
                },
            );
        }
        for (oh, o) in obj(field(m, "objects")?)? {
            let o = obj(o)?;
            let Value::Array(nix) = field(o, "nix_refs")? else { return Err("nix_refs: expected an array".into()) };
            a.objects.insert(
                Id::parse_as(HashKind::Oh, oh).map_err(|e| e.to_string())?,
                ObjectInfo {
                    size: count(field(o, "size")?)?,
                    files: count(field(o, "files")?)?,
                    refs: ids(field(o, "refs")?, HashKind::Oh)?,
                    nix_refs: nix
                        .iter()
                        .map(|p| match p {
                            Value::Str(s) => NixPath::new(s).map_err(|e| e.to_string()),
                            _ => Err("nix_refs: expected strings".into()),
                        })
                        .collect::<Result<_, String>>()?,
                },
            );
        }
        Ok(a)
    }
}
