//! Nix in the store (D-14, D-35, D-106): Nix store paths, the records of imported and
//! archived paths (`n/`), copies of Nix paths as objects, and the indirect GC roots
//! (`roots/nix/`). Nothing here runs Nix: that is `xin_sandbox::nix`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::canon::Value;
use crate::codec::{from_slice, to_value};
use crate::hash::{Log, Oh, SHARD_CHARS};
use crate::report::{Pass, Report, passed};
use crate::seal::ScanSpec;
use crate::store::{Result, Store, StoreError};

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
    pub fn new(s: &str) -> std::result::Result<Self, BadNixPath> {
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

    /// The path of `<hash>-<name>` in `/nix/store`.
    pub fn from_basename(b: &str) -> std::result::Result<Self, BadNixPath> {
        Self::new(&format!("{NIX_STORE}/{b}"))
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

    /// A derivation (`….drv`)?
    pub fn is_drv(&self) -> bool {
        self.0.ends_with(".drv")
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
    Copied(Oh),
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
    #[serde(default)]
    oh: Option<Oh>,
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

    fn try_from(r: NixImportRec) -> std::result::Result<Self, String> {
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

    pub fn from_value(v: &Value) -> std::result::Result<Self, String> {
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
    /// What Nix knows of the flake's source (`""`) and its overridden inputs' beyond their
    /// content: `lastModified`, `rev`, `revCount`, `dir`. A flake can read them (nixpkgs has
    /// them in its version), so evaluating it from the sources needs them (D-193). Empty for a
    /// plain expression, and in records made before.
    pub source_info: BTreeMap<String, BTreeMap<String, Value>>,
    /// Everything archived for `path`: derivations, plain sources, FOD outputs, sources.
    pub paths: Vec<NixPath>,
    /// When (unix ms).
    pub at_ms: i64,
    /// Nix's build log of `path`, in `l/`, if Nix had one (built here, or a binary cache's).
    pub log: Option<Log>,
}

/// The record as written (`drv` is `null` when absent; `log` left out).
#[serde_as]
#[derive(Serialize, Deserialize)]
struct NixArchiveRec {
    #[serde(default)]
    v: i64,
    store_path: NixPath,
    drv: Option<NixPath>,
    sources: BTreeMap<String, NixPath>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    source_info: BTreeMap<String, BTreeMap<String, Value>>,
    paths: Vec<NixPath>,
    at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log: Option<Log>,
}

impl From<NixArchive> for NixArchiveRec {
    fn from(a: NixArchive) -> Self {
        NixArchiveRec {
            v: 1,
            store_path: a.path,
            drv: a.drv,
            sources: a.sources,
            source_info: a.source_info,
            paths: a.paths,
            at_ms: a.at_ms,
            log: a.log,
        }
    }
}

impl From<NixArchiveRec> for NixArchive {
    fn from(r: NixArchiveRec) -> Self {
        NixArchive {
            path: r.store_path,
            drv: r.drv,
            sources: r.sources,
            source_info: r.source_info,
            paths: r.paths,
            at_ms: r.at_ms,
            log: r.log,
        }
    }
}

/// What is wrong with a path of a Nix archive (D-192).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NixFault {
    #[error("not archived")]
    NotArchived,
    #[error("not imported into this store")]
    NotImported,
    #[error("only rooted in this host's /nix/store, not copied")]
    Rooted,
    #[error("its copy {0} is not in the store")]
    Missing(Oh),
    #[error("damaged: its NAR hash is {got}, Nix recorded {want}")]
    Damaged { want: String, got: String },
    #[error("can't be read: {0}")]
    Unreadable(String),
    #[error("its build log {0} is not in the store")]
    NoLog(Log),
    #[error("archived without what evaluating its sources again needs")]
    NoSourceInfo,
    #[error("evaluating the archived sources fails:\n{0}")]
    NotEvaluated(String),
    #[error("the archived sources evaluate to {}", got.iter().map(NixPath::as_str).collect::<Vec<_>>().join(" "))]
    OtherDerivation { got: Vec<NixPath> },
    #[error("a rebuild needs it, and it is not in the archive")]
    NotInArchive,
}

/// Where the indirect Nix GC roots live (D-14).
const NIX_ROOTS: &str = "roots/nix";

impl Store {
    /// `n/<sh>/<basename><suffix>`, sharded by the first characters of the Nix hash.
    fn nix_rec_path(&self, p: &NixPath, suffix: &str) -> PathBuf {
        let b = p.basename();
        self.root()
            .join("n")
            .join(&b[..SHARD_CHARS])
            .join(format!("{b}{suffix}"))
    }

    /// The Nix paths with an import record, as the names of those have it.
    pub fn nix_paths(&self) -> Vec<NixPath> {
        let Ok(shards) = fs::read_dir(self.root().join("n")) else {
            return vec![];
        };
        shards
            .flatten()
            .filter_map(|sh| fs::read_dir(sh.path()).ok())
            .flat_map(|it| it.flatten())
            .filter_map(|e| {
                let name = e.file_name();
                let b = name.to_str()?.strip_suffix(".json")?;
                let b = Some(b).filter(|b| !b.ends_with(".archive"))?;
                NixPath::from_basename(b).ok()
            })
            .collect()
    }

    /// `n/<sh>/<basename>.json`: the import record of `p`.
    pub fn nix_record_path(&self, p: &NixPath) -> PathBuf {
        self.nix_rec_path(p, ".json")
    }

    /// `n/<sh>/<basename>.archive.json`: how an archived Nix path was made (D-106).
    pub fn nix_archive_path(&self, p: &NixPath) -> PathBuf {
        self.nix_rec_path(p, ".archive.json")
    }

    /// Write a record of `n/`, replacing what is there.
    fn put_nix_rec(&self, dst: &Path, rec: &impl Serialize) -> Result<()> {
        self.put_replace(dst, &to_value(rec).pass()?.pretty(), self.file_opts())
    }

    /// Read a record of `n/`; `None` if there is none.
    fn nix_rec<T: DeserializeOwned>(&self, path: PathBuf) -> Result<Option<T>> {
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(passed(e)),
        };
        let rec = from_slice(&data).map_err(|e| StoreError::Corrupt {
            path,
            why: e.to_string(),
        })?;
        Ok(Some(rec))
    }

    /// Record an imported Nix path (D-14). Replaces an existing record, so a path can
    /// move from `rooted` to `copied`.
    pub fn put_nix_import(&self, rec: &NixImport) -> Result<()> {
        self.put_nix_rec(&self.nix_record_path(&rec.path), rec)
    }

    pub fn nix_import(&self, p: &NixPath) -> Result<Option<NixImport>> {
        self.nix_rec(self.nix_record_path(p))
    }

    pub fn put_nix_archive(&self, rec: &NixArchive) -> Result<()> {
        self.put_nix_rec(&self.nix_archive_path(&rec.path), rec)
    }

    pub fn nix_archive(&self, p: &NixPath) -> Result<Option<NixArchive>> {
        self.nix_rec(self.nix_archive_path(p))
    }

    /// The Nix build logs the archive records of this store keep.
    pub(crate) fn nix_archive_logs(&self) -> Result<BTreeSet<Log>> {
        let mut out = BTreeSet::new();
        for e in crate::keep::sharded_entries(self, "n")? {
            if e.file_name().to_string_lossy().ends_with(".archive.json")
                && let Some(a) = self.nix_rec::<NixArchive>(e.path())?
            {
                out.extend(a.log);
            }
        }
        Ok(out)
    }

    /// Copy the Nix path of `rec` into this store as an object and record it as `copied`
    /// (D-106). The copy's NAR hash must be the one Nix reported. Its references must be
    /// imported already (a copied path's closure is copied with it, references first).
    /// Returns the object; a path that is already copied is left as it is.
    pub fn copy_nix_import(&self, rec: &NixImport) -> Result<Oh> {
        if let Some(NixImport {
            mode: ImportMode::Copied(oh),
            ..
        }) = self.nix_import(&rec.path)?
            && self.available(&oh)
        {
            return Ok(oh);
        }
        let st = self.stage()?;
        crate::ingest::copy_tree(rec.path.as_path(), &st.payload())?;
        let oh = self.commit(&st, &ScanSpec::default())?.oh;
        let got = self.object_nar_hash(&oh)?;
        if got != rec.nar_hash {
            return Err(Report::new(StoreError::NixCopyMismatch {
                path: rec.path.clone(),
                expected: rec.nar_hash.clone(),
                got,
            }));
        }
        self.put_nix_import(&NixImport {
            mode: ImportMode::Copied(oh),
            ..rec.clone()
        })?;
        Ok(oh)
    }

    /// The object `p` is copied to (D-106), if it is and the object is here: then it needs
    /// neither the host's Nix nor a root.
    pub fn nix_copy(&self, p: &NixPath) -> Option<Oh> {
        match self.nix_import(p) {
            Ok(Some(NixImport {
                mode: ImportMode::Copied(oh),
                ..
            })) if self.available(&oh) => Some(oh),
            _ => None,
        }
    }

    /// Imported, and its content is where the import mode says.
    pub fn nix_available(&self, p: &NixPath) -> bool {
        match self.nix_import(p) {
            Ok(Some(NixImport {
                mode: ImportMode::Rooted,
                ..
            })) => p.as_path().exists(),
            Ok(Some(NixImport {
                mode: ImportMode::Copied(oh),
                ..
            })) => self.available(&oh),
            _ => false,
        }
    }

    /// Everything the archive of `p` consists of (D-106): `p` and what it was made from, with
    /// all they reference. A path without an import record is in it, but leads nowhere.
    pub fn nix_archive_closure(&self, a: &NixArchive) -> Result<BTreeSet<NixPath>> {
        crate::walk::reach(a.paths.iter().chain([&a.path]).cloned(), |p| {
            Ok(self.nix_import(p)?.map_or(vec![], |rec| rec.refs))
        })
    }

    /// Is `p` archived, with a copy of every path of its archive here? Import records outlive
    /// the objects a GC collects, so the archive record alone doesn't say so (D-192).
    pub fn nix_archived(&self, p: &NixPath) -> Result<bool> {
        let Some(a) = self.nix_archive(p)? else {
            return Ok(false);
        };
        let closure = self.nix_archive_closure(&a)?;
        Ok(closure.iter().all(|p| self.nix_copy(p).is_some()))
    }

    /// Read the copy of `p` again and compare it with the NAR hash Nix recorded (D-192).
    /// `None`: it is as it was. Never answered from `cache/nar/`, which would say what the
    /// copy was when it was made.
    pub fn check_nix_copy(&self, p: &NixPath) -> Result<Option<NixFault>> {
        let Some(rec) = self.nix_import(p)? else {
            return Ok(Some(NixFault::NotImported));
        };
        let ImportMode::Copied(oh) = rec.mode else {
            return Ok(Some(NixFault::Rooted));
        };
        if !self.available(&oh) {
            return Ok(Some(NixFault::Missing(oh)));
        }
        Ok(match crate::nar::nar_hash(&self.mount_source(&oh)?) {
            Ok(got) if got == rec.nar_hash => None,
            Ok(got) => Some(NixFault::Damaged {
                want: rec.nar_hash,
                got,
            }),
            Err(e) => Some(NixFault::Unreadable(e.to_string())),
        })
    }

    /// The host directory to bind-mount at `p` in the sandbox.
    pub fn nix_mount_source(&self, p: &NixPath) -> Result<PathBuf> {
        match self.nix_import(p)? {
            Some(NixImport {
                mode: ImportMode::Copied(oh),
                ..
            }) => self.mount_source(&oh),
            Some(_) => Ok(p.as_path().to_owned()),
            None => Err(Report::new(StoreError::NixNotImported(p.clone()))),
        }
    }

    /// The Nix closure of `roots`, from the import records.
    pub fn nix_closure(
        &self,
        roots: impl IntoIterator<Item = NixPath>,
    ) -> Result<BTreeSet<NixPath>> {
        crate::walk::reach(roots, |p| {
            Ok(self
                .nix_import(p)?
                .ok_or_else(|| StoreError::NixNotImported(p.clone()))?
                .refs)
        })
    }

    /// `roots/nix/`, where the indirect Nix GC roots of this store live (D-14).
    pub fn nix_roots_dir(&self) -> PathBuf {
        self.root().join(NIX_ROOTS)
    }

    /// Where the indirect Nix GC root for `p` lives: `roots/nix/<basename>` (D-14).
    /// Creates `roots/nix/` if needed.
    pub fn nix_root_link(&self, p: &NixPath) -> Result<PathBuf> {
        let dir = self.nix_roots_dir();
        self.ensure_dir(&dir)?;
        Ok(dir.join(p.basename()))
    }

    /// Does this store hold a Nix GC root for `p`?
    pub fn has_nix_root(&self, p: &NixPath) -> bool {
        self.nix_roots_dir().join(p.basename()).exists()
    }

    /// Remove the Nix GC root for `p`, if there is one (a copy replaces it, D-106).
    pub fn remove_nix_root(&self, p: &NixPath) -> Result<()> {
        match fs::remove_file(self.nix_roots_dir().join(p.basename())) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(passed(e)),
            _ => Ok(()),
        }
    }

    /// The indirect Nix GC roots of this store (`roots/nix/<basename>`, D-14): link and path.
    pub fn nix_root_links(&self) -> Result<Vec<(PathBuf, NixPath)>> {
        let mut out = Vec::new();
        let it = match fs::read_dir(self.nix_roots_dir()) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for e in it {
            let e = e.pass()?;
            if let Ok(p) = NixPath::from_basename(&e.file_name().to_string_lossy()) {
                out.push((e.path(), p));
            }
        }
        out.sort();
        Ok(out)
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

    /// D-106: a prune keeps the build logs archive records name.
    #[test]
    fn the_logs_of_archives_are_known() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        assert!(s.nix_archive_logs().unwrap().is_empty());
        let log = s.put_log(b"building").unwrap();
        for (name, log) in [("a", Some(log)), ("b", None)] {
            let path = format!("/nix/store/rcykw2a14017igsv3jnkvd66dyb8krn6-{name}");
            s.put_nix_archive(&NixArchive {
                path: NixPath::new(&path).unwrap(),
                drv: None,
                sources: Default::default(),
                source_info: Default::default(),
                paths: vec![],
                at_ms: 0,
                log,
            })
            .unwrap();
        }
        assert_eq!(s.nix_archive_logs().unwrap(), [log].into());
    }
}
