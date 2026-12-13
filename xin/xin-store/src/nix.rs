//! Nix store paths and import records (D-14, D-35).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::canon::Value;
use crate::hash::{HashKind, Id};

/// `/nix/store` is fixed: it's what makes absolute Nix paths acceptable (D-9.3).
pub const NIX_STORE: &str = "/nix/store";
/// Length of the hash part of a Nix store path (160 bits in Nix's base32).
pub const NIX_HASH_LEN: usize = 32;
const NIX_BASE32: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

pub fn is_nix_base32(b: u8) -> bool {
    NIX_BASE32.contains(&b)
}

#[derive(Debug, thiserror::Error)]
#[error("not a Nix store path: {0:?}")]
pub struct BadNixPath(pub String);

/// A validated top-level Nix store path, `/nix/store/<hash>-<name>`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NixPath(String);

impl NixPath {
    pub fn new(s: &str) -> Result<Self, BadNixPath> {
        let bad = || BadNixPath(s.to_owned());
        let base = s.strip_prefix(NIX_STORE).and_then(|r| r.strip_prefix('/')).ok_or_else(bad)?;
        let (hash, name) = base.split_at_checked(NIX_HASH_LEN).ok_or_else(bad)?;
        let name = name.strip_prefix('-').ok_or_else(bad)?;
        let name_ok = !name.is_empty()
            && !name.starts_with('.')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-._?=".contains(&b));
        if !hash.bytes().all(is_nix_base32) || !name_ok {
            return Err(bad());
        }
        Ok(NixPath(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    /// `<hash>-<name>`.
    pub fn basename(&self) -> &str {
        &self.0[NIX_STORE.len() + 1..]
    }

    /// `<name>`: the part after the hash, e.g. `perl-5.40.0-man`.
    pub fn name(&self) -> &str {
        &self.basename()[NIX_HASH_LEN + 1..]
    }

    /// The 32-character hash part, which is what references are scanned for.
    pub fn hash_part(&self) -> [u8; NIX_HASH_LEN] {
        self.basename().as_bytes()[..NIX_HASH_LEN].try_into().expect("validated length")
    }
}

impl fmt::Display for NixPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for NixPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NixPath({})", self.0)
    }
}

/// How an imported Nix path is kept alive (D-14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportMode {
    /// A Nix GC root (`roots/nix/<basename>`) keeps it in the host's `/nix/store`.
    Rooted,
    /// A verbatim copy is a xin object.
    Copied(Id),
}

/// The record `n/<sh>/<basename>.json` of one imported Nix path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NixImport {
    pub path: NixPath,
    /// Nix's NAR hash (SRI, `sha256-…`), for verification and placing back into Nix.
    pub nar_hash: String,
    pub nar_size: u64,
    /// Direct references, without the path itself.
    pub refs: Vec<NixPath>,
    /// narinfo signatures: needed to place the path back into Nix without trust.
    pub sigs: Vec<String>,
    pub mode: ImportMode,
}

impl NixImport {
    pub fn to_value(&self) -> Value {
        let (mode, oh) = match &self.mode {
            ImportMode::Rooted => ("rooted", Value::Null),
            ImportMode::Copied(oh) => ("copied", Value::id(*oh)),
        };
        Value::object([
            ("v", Value::Int(1)),
            ("store_path", Value::str(self.path.as_str())),
            ("nar_hash", Value::str(&self.nar_hash)),
            ("nar_size", Value::Int(i64::try_from(self.nar_size).expect("NAR size within 2^53"))),
            ("nix_refs", Value::Array(self.refs.iter().map(|r| Value::str(r.as_str())).collect())),
            ("sigs", Value::Array(self.sigs.iter().map(Value::str).collect())),
            ("mode", Value::str(mode)),
            ("oh", oh),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self, String> {
        let Value::Object(m) = v else { return Err("not an object".into()) };
        let s = |k: &str| match m.get(k) {
            Some(Value::Str(s)) => Ok(s.clone()),
            _ => Err(format!("missing {k}")),
        };
        let strs = |k: &str| match m.get(k) {
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| match x {
                    Value::Str(s) => Ok(s.clone()),
                    _ => Err(format!("{k}: not a string")),
                })
                .collect::<Result<Vec<_>, _>>(),
            _ => Err(format!("missing {k}")),
        };
        let path = |s: &str| NixPath::new(s).map_err(|e| e.to_string());
        let mode = match (s("mode")?.as_str(), m.get("oh")) {
            ("rooted", _) => ImportMode::Rooted,
            ("copied", Some(Value::Str(oh))) => {
                ImportMode::Copied(Id::parse_as(HashKind::Oh, oh).map_err(|e| e.to_string())?)
            }
            (other, _) => return Err(format!("bad mode {other:?}")),
        };
        Ok(NixImport {
            path: path(&s("store_path")?)?,
            nar_hash: s("nar_hash")?,
            nar_size: match m.get("nar_size") {
                Some(Value::Int(n)) if *n >= 0 => *n as u64,
                _ => return Err("missing nar_size".into()),
            },
            refs: strs("nix_refs")?.iter().map(|r| path(r)).collect::<Result<_, _>>()?,
            sigs: strs("sigs")?,
            mode,
        })
    }
}

/// The record `n/<sh>/<basename>.archive.json` of an archived Nix path (D-106): how it was
/// made. Every path in `paths` is imported (copied); GC and pruned clones keep them with
/// `path`, jobs don't mount them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NixArchive {
    pub path: NixPath,
    /// The derivation that has `path` as an output; `None` for a path that is no
    /// derivation's output (`builtins.toFile`, a source).
    pub drv: Option<NixPath>,
    /// What evaluation read: the flake's source (`""`) and its inputs' by input path
    /// (`nixpkgs`, `a/b`).
    pub sources: BTreeMap<String, NixPath>,
    /// Everything archived for `path`: derivations, plain sources, FOD outputs, sources.
    pub paths: Vec<NixPath>,
    /// When (unix ms).
    pub at_ms: i64,
}

impl NixArchive {
    pub fn to_value(&self) -> Value {
        Value::object([
            ("v", Value::Int(1)),
            ("store_path", Value::str(self.path.as_str())),
            ("drv", self.drv.as_ref().map_or(Value::Null, |d| Value::str(d.as_str()))),
            ("sources", Value::object(self.sources.iter().map(|(k, p)| (k.clone(), Value::str(p.as_str()))))),
            ("paths", Value::Array(self.paths.iter().map(|p| Value::str(p.as_str())).collect())),
            ("at_ms", Value::Int(self.at_ms)),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self, String> {
        let Value::Object(m) = v else { return Err("not an object".into()) };
        let path = |v: Option<&Value>, k: &str| match v {
            Some(Value::Str(s)) => NixPath::new(s).map_err(|e| format!("{k}: {e}")),
            _ => Err(format!("missing {k}")),
        };
        Ok(NixArchive {
            path: path(m.get("store_path"), "store_path")?,
            drv: match m.get("drv") {
                None | Some(Value::Null) => None,
                d => Some(path(d, "drv")?),
            },
            sources: match m.get("sources") {
                Some(Value::Object(s)) => s.iter().map(|(k, v)| Ok((k.clone(), path(Some(v), "sources")?))).collect::<Result<_, String>>()?,
                _ => return Err("missing sources".into()),
            },
            paths: match m.get("paths") {
                Some(Value::Array(a)) => a.iter().map(|v| path(Some(v), "paths")).collect::<Result<_, _>>()?,
                _ => return Err("missing paths".into()),
            },
            at_ms: match m.get("at_ms") {
                Some(Value::Int(n)) => *n,
                _ => return Err("missing at_ms".into()),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nix_paths() {
        let p = NixPath::new("/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-greet-1.0").unwrap();
        assert_eq!(p.basename(), "rcykw2a14017igsv3jnkvd66dyb8krn6-greet-1.0");
        assert_eq!(&p.hash_part(), b"rcykw2a14017igsv3jnkvd66dyb8krn6");
        for bad in [
            "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6",
            "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-",
            "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krne-x", // 'e' is not nix base32
            "/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-a/b",
            "/usr/store/rcykw2a14017igsv3jnkvd66dyb8krn6-a",
        ] {
            assert!(NixPath::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn record_roundtrip() {
        let p = |s: &str| NixPath::new(&format!("/nix/store/{s}")).unwrap();
        let r = NixImport {
            path: p("rcykw2a14017igsv3jnkvd66dyb8krn6-greet"),
            nar_hash: "sha256-pkv78WPwsl5mDhA9a2ZCIVMj0ZnqxRMEjfqsmu7sbXM=".into(),
            nar_size: 560,
            refs: vec![p("shlmbv0gl2pdannqp2ngdpjh3i69isma-msg")],
            sigs: vec![],
            mode: ImportMode::Rooted,
        };
        let v = Value::decode_canonical(&r.to_value().encode()).unwrap();
        assert_eq!(NixImport::from_value(&v).unwrap(), r);
    }
}
