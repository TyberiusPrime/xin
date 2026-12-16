//! Nix store paths and import records (D-14, D-35).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::canon::Value;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::hash::{Id, Oh};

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
        let base = s
            .strip_prefix(NIX_STORE)
            .and_then(|r| r.strip_prefix('/'))
            .ok_or_else(bad)?;
        let (hash, name) = base.split_at_checked(NIX_HASH_LEN).ok_or_else(bad)?;
        let name = name.strip_prefix('-').ok_or_else(bad)?;
        let name_ok = !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-._?=".contains(&b));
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
        self.basename().as_bytes()[..NIX_HASH_LEN]
            .try_into()
            .expect("validated length")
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NixImportRec", into = "NixImportRec")]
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

/// The record as written: the mode is `mode` and, for `copied`, `oh`.
#[serde_as]
#[derive(Serialize, Deserialize)]
struct NixImportRec {
    #[serde(default)]
    v: i64,
    store_path: NixPath,
    nar_hash: String,
    nar_size: u64,
    nix_refs: Vec<NixPath>,
    sigs: Vec<String>,
    mode: ModeRec,
    #[serde_as(as = "Option<Oh>")]
    #[serde(default)]
    oh: Option<Id>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ModeRec {
    Rooted,
    Copied,
}

impl From<NixImport> for NixImportRec {
    fn from(i: NixImport) -> Self {
        let (mode, oh) = match i.mode {
            ImportMode::Rooted => (ModeRec::Rooted, None),
            ImportMode::Copied(oh) => (ModeRec::Copied, Some(oh)),
        };
        NixImportRec {
            v: 1,
            store_path: i.path,
            nar_hash: i.nar_hash,
            nar_size: i.nar_size,
            nix_refs: i.refs,
            sigs: i.sigs,
            mode,
            oh,
        }
    }
}

impl TryFrom<NixImportRec> for NixImport {
    type Error = String;

    fn try_from(r: NixImportRec) -> Result<Self, String> {
        let mode = match (r.mode, r.oh) {
            (ModeRec::Rooted, _) => ImportMode::Rooted,
            (ModeRec::Copied, Some(oh)) => ImportMode::Copied(oh),
            (ModeRec::Copied, None) => return Err("missing oh".into()),
        };
        Ok(NixImport {
            path: r.store_path,
            nar_hash: r.nar_hash,
            nar_size: r.nar_size,
            refs: r.nix_refs,
            sigs: r.sigs,
            mode,
        })
    }
}

impl NixImport {
    /// The record as a [`Value`] (for the wire).
    pub fn to_value(&self) -> Value {
        crate::to_value(self).expect("NAR size within 2^53")
    }

    pub fn from_value(v: &Value) -> Result<Self, String> {
        crate::from_value(v).map_err(|e| e.to_string())
    }
}

/// The record `n/<sh>/<basename>.archive.json` of an archived Nix path (D-106): how it was
/// made. Every path in `paths` is imported (copied); GC and pruned clones keep them with
/// `path`, jobs don't mount them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "NixArchiveRec", into = "NixArchiveRec")]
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

/// The record as written (`drv` is `null` when absent).
#[derive(Serialize, Deserialize)]
struct NixArchiveRec {
    #[serde(default)]
    v: i64,
    store_path: NixPath,
    drv: Option<NixPath>,
    sources: BTreeMap<String, NixPath>,
    paths: Vec<NixPath>,
    at_ms: i64,
}

impl From<NixArchive> for NixArchiveRec {
    fn from(a: NixArchive) -> Self {
        NixArchiveRec {
            v: 1,
            store_path: a.path,
            drv: a.drv,
            sources: a.sources,
            paths: a.paths,
            at_ms: a.at_ms,
        }
    }
}

impl From<NixArchiveRec> for NixArchive {
    fn from(r: NixArchiveRec) -> Self {
        NixArchive {
            path: r.store_path,
            drv: r.drv,
            sources: r.sources,
            paths: r.paths,
            at_ms: r.at_ms,
        }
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
