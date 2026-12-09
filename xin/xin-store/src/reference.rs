//! References (D-62): data that stays where it is. The project store holds a stub
//! `o/<sh>/<oh>` → the data (a symlink, like a glue stub, D-10, but pointing outside every
//! store), its manifest in `m/`, and `ext/<sh>/<oh>.json` saying where the data is. The
//! per-file stat list lives in `cache/reference/` (rebuildable: without it, everything is
//! read once). The pin (the OH the user accepted) is the caller's, in `xin.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Digest, Id};
use crate::ingest::{Scan, files_value, read_stat_cache, scan, still_current};
use crate::store::{Result, Store, StoreError, manifest_value, random_hex};

/// How a reference check was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Referenced {
    /// Nothing changed since the last check: no file was read.
    Unchanged,
    /// Some files' stat changed and they were read again, but the content is the pinned one.
    Rehashed,
    /// There was no pin: this content is now pinned.
    Pinned,
}

/// The data of a reference no longer has its pinned content (D-62).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefChanged {
    pub pinned: Id,
    pub now: Id,
    /// Relative paths (`""`: the reference is one file). Empty when what the pinned
    /// content was made of is not known here (no stat list for it).
    pub changed: Vec<Vec<u8>>,
    pub added: Vec<Vec<u8>>,
    pub removed: Vec<Vec<u8>>,
}

impl RefChanged {
    /// A short account: `3 files (changed: a, b; added: c)`, `the file changed`.
    pub fn describe(&self) -> String {
        let root: &[Vec<u8>] = &[vec![]];
        if self.changed == root {
            return "the file changed".to_owned();
        }
        if self.removed == root {
            return "it is gone".to_owned();
        }
        let n = self.changed.len() + self.added.len() + self.removed.len();
        if n == 0 {
            return format!("content {} instead of the pinned {}", self.now, self.pinned);
        }
        let list = |what: &str, v: &[Vec<u8>]| {
            (!v.is_empty()).then(|| {
                let mut names: Vec<String> = v.iter().take(5).map(|r| String::from_utf8_lossy(r).into_owned()).collect();
                if v.len() > 5 {
                    names.push(format!("… {} more", v.len() - 5));
                }
                format!("{what}: {}", names.join(", "))
            })
        };
        let parts: Vec<String> = [list("changed", &self.changed), list("added", &self.added), list("removed", &self.removed)].into_iter().flatten().collect();
        format!("{n} file{} ({})", if n == 1 { "" } else { "s" }, parts.join("; "))
    }
}

fn cache_path(store: &Store, src: &Path) -> PathBuf {
    let key = Digest::of(src.as_os_str().as_bytes()).to_hex();
    store.root().join("cache/reference").join(format!("{key}.json"))
}

impl Store {
    fn ext_path(&self, oh: &Id) -> PathBuf {
        self.root().join("ext").join(format!("{}.json", oh.digest.sharded_path()))
    }

    /// Check the data at `src` against `pin` (or, without one, take its content as the
    /// pin), and make it available as an object (D-62). The data is read only where the
    /// stat of a file differs from what was seen last.
    pub fn reference(&self, src: &Path, pin: Option<&Id>) -> Result<std::result::Result<(Id, Referenced), RefChanged>> {
        if self.header().shared {
            return Err(StoreError::Invalid(format!("{}: a shared store can't hold references (D-62)", self.root().display())));
        }
        let src = fs::canonicalize(src)?;
        let cache_path = cache_path(self, &src);
        let (cached_oh, prev) = read_stat_cache(&cache_path);
        let scan = scan(&src, &prev)?;
        let oh = scan.node.oh();
        if let Some(p) = pin
            && *p != oh
        {
            // The stat list of the pinned content stays, so the next check can tell again
            // what differs (and reads only those files).
            let (changed, added, removed) = match cached_oh == Some(*p) {
                true => scan.changes(&prev),
                false => Default::default(),
            };
            return Ok(Err(RefChanged { pinned: *p, now: oh, changed, added, removed }));
        }
        self.add_reference(&src, &scan)?;
        if cached_oh != Some(oh) || !scan.read.is_empty() {
            let rec = Value::object([
                ("v", Value::Int(2)),
                ("path", Value::bytes(src.as_os_str().as_bytes())),
                ("oh", Value::id(oh)),
                ("files", files_value(&still_current(&src, scan.files))),
            ]);
            self.write_cache_entry(&cache_path, &rec.pretty())?;
        }
        let how = match (pin, scan.read.is_empty()) {
            (None, _) => Referenced::Pinned,
            (Some(_), true) => Referenced::Unchanged,
            (Some(_), false) => Referenced::Rehashed,
        };
        Ok(Ok((oh, how)))
    }

    /// Manifest, stub and `ext/` record of the reference to `src` with content `scan`.
    fn add_reference(&self, src: &Path, scan: &Scan) -> Result<()> {
        let oh = scan.node.oh();
        self.protect([oh])?;
        // A real object with this content (ingested, built) serves as well.
        if self.has_object(&oh) && !self.is_glue(&oh) {
            return Ok(());
        }
        let link = self.object_path(&oh);
        let points_here = fs::read_link(&link).is_ok_and(|t| t == src);
        if !points_here {
            if self.is_glue(&oh) && !self.is_reference(&oh) && self.available(&oh) {
                // A glue stub into an attached store that has the content: keep it.
                return Ok(());
            }
            self.ensure_dir(link.parent().expect("sharded path"))?;
            let tmp = link.with_file_name(format!(".ref-{}-{}", oh.digest.to_hex(), random_hex(4)));
            fs_err::os::unix::fs::symlink(src, &tmp)?;
            fs::rename(&tmp, &link)?;
        }
        // Older content of the same path is gone: its stub would show the new data.
        let stale: Vec<Id> = self.references()?.into_iter().filter(|(o, p)| *o != oh && p == src).map(|(o, _)| o).collect();
        for o in &stale {
            self.trash(o)?;
        }
        if !stale.is_empty() {
            self.sweep_trash();
        }
        let rec = Value::object([("v", Value::Int(1)), ("oh", Value::id(oh)), ("path", Value::bytes(src.as_os_str().as_bytes()))]);
        let ext = self.ext_path(&oh);
        if fs::read(&ext).ok().as_deref() != Some(&rec.pretty()[..]) {
            self.write_cache_entry(&ext, &rec.pretty())?;
        }
        self.put_immutable(&self.manifest_path(&oh), &manifest_value(&scan.node, &BTreeSet::new(), &BTreeSet::new()).pretty())
    }

    /// Where the data of reference `oh` is, if `oh` is a reference here: its stub points
    /// where its `ext/` record says.
    pub fn reference_path(&self, oh: &Id) -> Option<PathBuf> {
        let rec = Value::decode_lenient(&fs::read(self.ext_path(oh)).ok()?).ok()?;
        let Value::Object(m) = rec else { return None };
        let path = PathBuf::from(std::ffi::OsString::from(std::ffi::OsStr::from_bytes(&m.get("path")?.as_bytes().ok()?)));
        (fs::read_link(self.object_path(oh)).ok()? == path).then_some(path)
    }

    pub fn is_reference(&self, oh: &Id) -> bool {
        self.reference_path(oh).is_some()
    }

    /// After a job that read reference `oh` finished: does its data still have that content?
    /// `Some(what changed)` if not. Reads only the files whose stat changed.
    pub fn reference_changed(&self, oh: &Id) -> Result<Option<RefChanged>> {
        let Some(src) = self.reference_path(oh) else { return Ok(None) };
        let cache_path = cache_path(self, &src);
        let (cached_oh, prev) = read_stat_cache(&cache_path);
        let scan = match scan(&src, &prev) {
            Ok(s) => s,
            Err(StoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(RefChanged { pinned: *oh, now: *oh, changed: vec![], added: vec![], removed: vec![b"".to_vec()] }));
            }
            Err(e) => return Err(e),
        };
        let now = scan.node.oh();
        if now == *oh {
            return Ok(None);
        }
        let (changed, added, removed) = match cached_oh == Some(*oh) {
            true => scan.changes(&prev),
            false => Default::default(),
        };
        Ok(Some(RefChanged { pinned: *oh, now, changed, added, removed }))
    }

    /// The references in this store: OH → where the data is.
    pub fn references(&self) -> Result<BTreeMap<Id, PathBuf>> {
        let mut out = BTreeMap::new();
        let shards = match fs::read_dir(self.root().join("ext")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for sh in shards {
            for e in fs::read_dir(sh?.path())? {
                let name = e?.file_name();
                let Some(hex) = name.to_str().and_then(|n| n.strip_suffix(".json")) else { continue };
                let Ok(d) = Digest::from_hex(hex) else { continue };
                let oh = Id::new(crate::hash::HashKind::Oh, d);
                if let Some(p) = self.reference_path(&oh) {
                    out.insert(oh, p);
                }
            }
        }
        Ok(out)
    }

    /// Forget the `ext/` record of `oh` (its stub is gone or replaced).
    pub(crate) fn drop_reference_record(&self, oh: &Id) -> Result<()> {
        match fs::remove_file(self.ext_path(oh)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
