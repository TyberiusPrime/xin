//! References (D-62): data that stays where it is. The project store holds a stub
//! `o/<sh>/<oh>` → the data (a symlink, like a glue stub, D-10, but pointing outside every
//! store), its manifest in `m/`, and `ext/<sh>/<oh>.json` saying where the data is. The
//! per-file stat list lives in `cache/reference/` (rebuildable: without it, everything is
//! read once). A file is an object that holds it under its name (D-181): its stub leads to a
//! directory `ext/named/<sh>/<oh>/` with a link `<name>` → the data. The pin (the OH the user accepted) is the caller's, in `xin.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fs_err as fs;

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::codec::{CanonBytes, from_slice, to_value};
use crate::hash::{Digest, Oh};
use crate::history::utc;
use crate::ingest::{
    FileStat, Scan, read_stat_cache, scan, stat_cache_value, still_current, under_name,
};
use crate::place::{Content, Opts, place_atomically_overwrite, sibling_tmp};
use crate::report::{Pass, Report, io_kind, passed};
use crate::store::{Result, Store, StoreError, manifest_value};
use crate::tree::Node;

/// The record `ext/<sh>/<hex>.json`: where reference `oh` points.
#[serde_as]
#[derive(Serialize, Deserialize)]
struct ExtRec {
    #[serde(default)]
    v: i64,
    oh: Option<Oh>,
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
    /// The name the object holds the file under (D-181).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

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
    /// Where the data is.
    pub path: PathBuf,
    pub pinned: Oh,
    pub now: Oh,
    /// Relative paths (`""`: the reference is one file). Empty when what the pinned
    /// content was made of is not known here (no stat list for it).
    pub changed: Vec<Vec<u8>>,
    pub added: Vec<Vec<u8>>,
    pub removed: Vec<Vec<u8>>,
    /// What was known of the changed and removed files when the content was pinned…
    pub old: BTreeMap<Vec<u8>, FileStat>,
    /// …and what they are now (changed and added files).
    pub new: BTreeMap<Vec<u8>, FileStat>,
}

/// At most this many files are listed in [`RefChanged::details`].
const MAX_LISTED: usize = 10;

fn mtime(f: &FileStat) -> String {
    f.mtime_ms().map_or_else(|| "?".to_owned(), utc)
}

fn short(id: &Oh) -> String {
    format!("oh_{}", &id.digest.to_hex()[..12])
}

impl RefChanged {
    fn new(
        path: &Path,
        pinned: Oh,
        scan: &Scan,
        prev: Option<&BTreeMap<Vec<u8>, FileStat>>,
    ) -> Self {
        let (changed, added, removed) = prev.map(|p| scan.changes(p)).unwrap_or_default();
        let pick = |m: &BTreeMap<Vec<u8>, FileStat>,
                    keys: &[&Vec<Vec<u8>>]|
         -> BTreeMap<Vec<u8>, FileStat> {
            keys.iter()
                .flat_map(|k| k.iter())
                .filter_map(|r| Some((r.clone(), m.get(r)?.clone())))
                .collect()
        };
        let old = prev
            .map(|p| pick(p, &[&changed, &removed]))
            .unwrap_or_default();
        let new = pick(&scan.files, &[&changed, &added]);
        RefChanged {
            path: path.to_owned(),
            pinned,
            now: scan.node.oh(),
            changed,
            added,
            removed,
            old,
            new,
        }
    }

    /// A short account, one line: `3 files (changed: a, b; added: c)`, `the file changed`.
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
            return format!(
                "content {} instead of the pinned {}",
                short(&self.now),
                short(&self.pinned)
            );
        }
        let list = |what: &str, v: &[Vec<u8>]| {
            (!v.is_empty()).then(|| {
                let mut names: Vec<String> = v
                    .iter()
                    .take(5)
                    .map(|r| String::from_utf8_lossy(r).into_owned())
                    .collect();
                if v.len() > 5 {
                    names.push(format!("… {} more", v.len() - 5));
                }
                format!("{what}: {}", names.join(", "))
            })
        };
        let parts: Vec<String> = [
            list("changed", &self.changed),
            list("added", &self.added),
            list("removed", &self.removed),
        ]
        .into_iter()
        .flatten()
        .collect();
        format!(
            "{n} file{} ({})",
            if n == 1 { "" } else { "s" },
            parts.join("; ")
        )
    }

    /// The details, one line each (indented by two): where the data is, the pinned and the
    /// current content, and per file (at most [`MAX_LISTED`]) its size and mtime, then → now.
    pub fn details(&self) -> Vec<String> {
        let mut out = vec![format!("  data     {}", self.path.display())];
        if self.removed != [Vec::<u8>::new()] {
            out.push(format!(
                "  pinned   {}, now {}",
                short(&self.pinned),
                short(&self.now)
            ));
        } else {
            out.push(format!("  pinned   {}", short(&self.pinned)));
        }
        let name = |r: &[u8]| match r {
            [] => self
                .path
                .file_name()
                .map_or_else(|| ".".to_owned(), |n| n.to_string_lossy().into_owned()),
            r => String::from_utf8_lossy(r).into_owned(),
        };
        let mut lines = Vec::new();
        for r in &self.changed {
            let (o, n) = (self.old.get(r), self.new.get(r));
            let line = match (o, n) {
                (Some(o), Some(n)) => {
                    let size = match (o.size(), n.size()) {
                        (a, b) if a == b => format!("{}, same size", crate::human(b)),
                        (a, b) => format!("{} → {}", crate::human(a), crate::human(b)),
                    };
                    format!("{size}, modified {} → {} UTC", mtime(o), mtime(n))
                }
                _ => String::new(),
            };
            lines.push(format!("  changed  {}  {line}", name(r)));
        }
        for r in &self.added {
            let line = self.new.get(r).map_or_else(String::new, |n| {
                format!("{}, modified {} UTC", crate::human(n.size()), mtime(n))
            });
            lines.push(format!("  added    {}  {line}", name(r)));
        }
        for r in &self.removed {
            let line = self.old.get(r).map_or_else(String::new, |o| {
                format!(
                    "(was {}, modified {} UTC)",
                    crate::human(o.size()),
                    mtime(o)
                )
            });
            lines.push(format!("  removed  {}  {line}", name(r)));
        }
        let n = lines.len();
        out.extend(
            lines
                .into_iter()
                .take(MAX_LISTED)
                .map(|l| l.trim_end().to_owned()),
        );
        if n > MAX_LISTED {
            out.push(format!("  … and {} more file(s)", n - MAX_LISTED));
        }
        if n == 0 {
            out.push(
                "  (which files differ is not known here: no stat list of the pinned content)"
                    .to_owned(),
            );
        }
        out
    }
}

fn cache_path(store: &Store, src: &Path) -> PathBuf {
    let key = Digest::of(src.as_os_str().as_bytes()).to_hex();
    store
        .root()
        .join("cache/reference")
        .join(format!("{key}.json"))
}

/// What the stub of a referenced file (D-181) points to, relative to `o/<sh>/`: the store may
/// move.
fn named_stub(oh: &Oh) -> PathBuf {
    Path::new("../../ext/named").join(oh.digest.sharded_path())
}

impl Store {
    fn ext_path(&self, oh: &Oh) -> PathBuf {
        self.root()
            .join("ext")
            .join(format!("{}.json", oh.digest.sharded_path()))
    }

    /// The directory the stub of the referenced file `oh` leads to (D-181). Its depth differs
    /// from `o/<sh>/<oh>`, so it is never taken for an object of a store.
    fn named_dir(&self, oh: &Oh) -> PathBuf {
        self.root().join("ext/named").join(oh.digest.sharded_path())
    }

    /// Check the data at `src` against `pin` (or, without one, take its content as the
    /// pin), and make it available as an object (D-62). The data is read only where the
    /// stat of a file differs from what was seen last.
    ///
    /// With a `name`, `src` is a file, and the object a directory holding it under that name
    /// (D-181). The pin is of the data alone, so it holds whatever the name.
    pub fn reference(
        &self,
        src: &Path,
        name: Option<&str>,
        pin: Option<&Oh>,
    ) -> Result<std::result::Result<(Oh, Referenced), RefChanged>> {
        self.reference_inner(src, name, pin, true)
    }

    /// What [`Self::reference`] would say, for a dry run (D-147): the source hashed with the
    /// help of the stat cache and compared with `pin`. Nothing is written, the cache neither.
    pub fn reference_hash(
        &self,
        src: &Path,
        name: Option<&str>,
        pin: Option<&Oh>,
    ) -> Result<std::result::Result<(Oh, Referenced), RefChanged>> {
        self.reference_inner(src, name, pin, false)
    }

    fn reference_inner(
        &self,
        src: &Path,
        name: Option<&str>,
        pin: Option<&Oh>,
        write: bool,
    ) -> Result<std::result::Result<(Oh, Referenced), RefChanged>> {
        if self.header().shared {
            return Err(Report::new(StoreError::Invalid(format!(
                "{}: a shared store can't hold references: it must hold its data itself (use ingest)",
                self.root().display()
            ))));
        }
        let src = fs::canonicalize(src).pass()?;
        let cache_path = cache_path(self, &src);
        let (cached_oh, prev) = read_stat_cache(&cache_path);
        let scan = scan(&src, &prev)?;
        let content = scan.node.oh();
        let oh = under_name(scan.node.clone(), name)?.oh();
        if let Some(p) = pin
            && *p != content
        {
            // The stat list of the pinned content stays, so the next check can tell again
            // what differs (and reads only those files).
            let known = (cached_oh == Some(*p)).then_some(&prev);
            return Ok(Err(RefChanged::new(&src, *p, &scan, known)));
        }
        if write {
            self.add_reference(&src, name, &scan.node)?;
        }
        if write && (cached_oh != Some(content) || !scan.read.is_empty()) {
            let files = still_current(&src, scan.files);
            self.write_cache_entry(
                &cache_path,
                &stat_cache_value(&src, content, &files).pretty(),
            )?;
        }
        let how = match (pin, scan.read.is_empty()) {
            (None, _) => Referenced::Pinned,
            (Some(_), true) => Referenced::Unchanged,
            (Some(_), false) => Referenced::Rehashed,
        };
        Ok(Ok((oh, how)))
    }

    /// Manifest, stub and `ext/` record of the reference to `src` with content `data`, under
    /// `name`.
    fn add_reference(&self, src: &Path, name: Option<&str>, data: &Node) -> Result<()> {
        let node = under_name(data.clone(), name)?;
        let oh = node.oh();
        self.protect([oh])?;
        // A real object with this content (ingested, built) serves as well.
        if self.has_object(&oh) && !self.is_glue(&oh) {
            return Ok(());
        }
        if self.reference_path(&oh).as_deref() != Some(src) {
            if self.is_glue(&oh) && !self.is_reference(&oh) && self.available(&oh) {
                // A glue stub into an attached store that has the content: keep it.
                return Ok(());
            }
            self.place_reference(&oh, src, name)?;
        }
        // Older content of the same path is gone: its stub would show the new data. The same
        // content under another name (D-181) is another reference to it, and stays.
        let mut stale = Vec::new();
        for (o, p) in self.references()? {
            if p != src || o == oh {
                continue;
            }
            let as_named = self.named_reference(&o).map(|(_, n)| n);
            let current = under_name(data.clone(), as_named.as_deref()).is_ok_and(|n| n.oh() == o);
            if !current {
                stale.push(o);
            }
        }
        for o in &stale {
            self.trash_with_manifest(o)?;
        }
        if !stale.is_empty() {
            self.sweep_trash();
        }
        let rec = to_value(&ExtRec {
            v: 1,
            oh: Some(oh),
            path: src.as_os_str().as_bytes().to_vec(),
            name: name.map(str::to_owned),
        })
        .pass()?
        .pretty();
        let ext = self.ext_path(&oh);
        if fs::read(&ext).ok().as_deref() != Some(&rec[..]) {
            self.write_cache_entry(&ext, &rec)?;
        }
        if self.manifest_path(&oh).exists() {
            return Ok(());
        }
        self.write_manifest(
            &oh,
            &manifest_value(&node, &BTreeSet::new(), &BTreeSet::new()),
        )
    }

    /// The stub of reference `oh` to the data at `src`, replacing the one there (not its
    /// `ext/` record).
    pub(crate) fn place_reference(&self, oh: &Oh, src: &Path, name: Option<&str>) -> Result<()> {
        let link = |at: &Path, to: &Path| -> Result<()> {
            self.ensure_dirs(at.parent().expect("in the store"))?;
            let content = Content::Symlink(to);
            place_atomically_overwrite(&sibling_tmp(at), at, content, Opts::default()).pass()
        };
        let stub = self.object_path(oh);
        match name {
            None => link(&stub, src),
            Some(n) => {
                link(&self.named_dir(oh).join(n), src)?;
                link(&stub, &named_stub(oh))
            }
        }
    }

    /// Where the data of reference `oh` is, if `oh` is a reference here: its stub leads
    /// where its `ext/` record says.
    pub fn reference_path(&self, oh: &Oh) -> Option<PathBuf> {
        self.reference_at(oh).map(|(path, _)| path)
    }

    /// Where the data of the referenced file `oh` is, and the name the object holds it under
    /// (D-181). `None`: no reference, or one of a directory (or of a file without a name).
    pub fn named_reference(&self, oh: &Oh) -> Option<(PathBuf, String)> {
        let (path, name) = self.reference_at(oh)?;
        Some((path, name?))
    }

    /// The hash of the data of reference `oh` itself, which `xin.lock` pins: for a file under a
    /// `name` (D-181), the file's, not its directory's.
    pub fn reference_data(&self, oh: &Oh, name: Option<&str>) -> Oh {
        match name {
            None => *oh,
            Some(_) => self.only_file(oh).map_or(*oh, |(_, file)| file.oh()),
        }
    }

    fn reference_at(&self, oh: &Oh) -> Option<(PathBuf, Option<String>)> {
        let rec: ExtRec = from_slice(&fs::read(self.ext_path(oh)).ok()?).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from(std::ffi::OsStr::from_bytes(
            &rec.path,
        )));
        let stub = fs::read_link(self.object_path(oh)).ok()?;
        let leads_there = match &rec.name {
            None => stub == path,
            Some(n) => {
                stub == named_stub(oh) && fs::read_link(self.named_dir(oh).join(n)).ok()? == path
            }
        };
        leads_there.then_some((path, rec.name))
    }

    pub fn is_reference(&self, oh: &Oh) -> bool {
        self.reference_path(oh).is_some()
    }

    /// After a job that read reference `oh` finished: does its data still have that content?
    /// `Some(what changed)` if not. Reads only the files whose stat changed.
    pub fn reference_changed(&self, oh: &Oh) -> Result<Option<RefChanged>> {
        let Some((src, name)) = self.reference_at(oh) else {
            return Ok(None);
        };
        let pinned = self.reference_data(oh, name.as_deref());
        let cache_path = cache_path(self, &src);
        let (cached_oh, prev) = read_stat_cache(&cache_path);
        let scan = match scan(&src, &prev) {
            Ok(s) => s,
            Err(e)
                if matches!(e.current_context(), StoreError::Io(_))
                    && io_kind(&e) == Some(io::ErrorKind::NotFound) =>
            {
                return Ok(Some(RefChanged {
                    path: src,
                    pinned,
                    now: pinned,
                    changed: vec![],
                    added: vec![],
                    removed: vec![vec![]],
                    old: BTreeMap::new(),
                    new: BTreeMap::new(),
                }));
            }
            Err(e) => return Err(e),
        };
        if scan.node.oh() == pinned {
            return Ok(None);
        }
        let known = (cached_oh == Some(pinned)).then_some(&prev);
        Ok(Some(RefChanged::new(&src, pinned, &scan, known)))
    }

    /// The references in this store: OH → where the data is.
    pub fn references(&self) -> Result<BTreeMap<Oh, PathBuf>> {
        let mut out = BTreeMap::new();
        let shards = match fs::read_dir(self.root().join("ext")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for sh in shards {
            for e in fs::read_dir(sh.pass()?.path()).pass()? {
                let name = e.pass()?.file_name();
                let Some(hex) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                    continue;
                };
                let Ok(d) = Digest::from_hex(hex) else {
                    continue;
                };
                let oh = Oh::new(d);
                if let Some(p) = self.reference_path(&oh) {
                    out.insert(oh, p);
                }
            }
        }
        Ok(out)
    }

    /// Forget the `ext/` record of `oh` (its stub is gone or replaced).
    pub(crate) fn drop_reference_record(&self, oh: &Oh) -> Result<()> {
        // A link to the data and its directory: removing them leaves the data alone.
        match fs::remove_dir_all(self.named_dir(oh)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(passed(e)),
        }
        match fs::remove_file(self.ext_path(oh)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(passed(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_so_many_files_are_listed() {
        let of = |n: usize| {
            let oh = Oh::new(Digest::of(b"x"));
            let added = (0..n).map(|i| format!("f{i}").into_bytes()).collect();
            RefChanged {
                path: "/data".into(),
                pinned: oh,
                now: oh,
                changed: vec![],
                added,
                removed: vec![],
                old: BTreeMap::new(),
                new: BTreeMap::new(),
            }
        };
        // After the path and the hashes.
        let files = |n| of(n).details()[2..].to_vec();
        assert_eq!(files(MAX_LISTED).len(), MAX_LISTED);
        let more = files(MAX_LISTED + 2);
        assert_eq!(more.len(), MAX_LISTED + 1);
        assert_eq!(more[MAX_LISTED], "  … and 2 more file(s)");
        assert_eq!(of(1).describe(), "1 file (added: f0)");
        assert_eq!(of(5).describe(), "5 files (added: f0, f1, f2, f3, f4)");
        assert!(of(7).describe().ends_with("f4, … 2 more)"));
    }
}
