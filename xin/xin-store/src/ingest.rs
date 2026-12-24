//! Ingesting user data (D-18, D-62): copy a file or directory tree into a stage and commit
//! it. Never hardlinks user files: an in-place edit of the original would corrupt the
//! object. `fs::copy` uses `copy_file_range`, which reflinks where the filesystem can.
//!
//! Changes are tracked file by file (D-62): a stat cache in `cache/ingest/` keeps, per
//! file, its stat (size, inode, device, mode, mtime, ctime) and `blob_` hash. A run stats
//! everything but reads only files whose stat changed (and new ones). The new object is
//! staged from the previous one: unchanged files are hard links of its (immutable) files,
//! and only changed files are copied from the source.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use fs_err as fs;

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::archive::TreeRec;
use crate::canon::Value;
use crate::codec::{CanonBytes, from_slice, from_value, to_value};
use crate::hash::{Blob, Digest, Oh};
use crate::report::{Pass, Report, io_kind, passed};
use crate::seal::SealError;
use crate::store::{Result, Store, StoreError};
use crate::tree::{Node, TreeError, check_name};

/// How an ingest was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ingested {
    /// Unchanged since the last ingest of this path.
    Cached,
    /// New content for this path: copied into the store (or already there).
    Copied,
    /// New content, found in the attached store `from` and glued in instead of copied (D-42).
    Glued { from: String },
}

/// What is known of one file of a tracked tree: its stat, and its content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    /// Size, inode, device, mode, mtime and ctime (ns), as one comparable string.
    pub stat: String,
    pub blob: Digest,
}

/// Paths relative to a tracked tree's root.
pub type RelPaths = Vec<Vec<u8>>;

impl FileStat {
    /// The size recorded in [`FileStat::stat`].
    pub fn size(&self) -> u64 {
        self.stat
            .split(' ')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    /// The mtime recorded in [`FileStat::stat`], in Unix milliseconds.
    pub fn mtime_ms(&self) -> Option<i64> {
        let (s, ns) = self.stat.split(' ').nth(4)?.split_once('.')?;
        Some(s.parse::<i64>().ok()? * 1000 + ns.parse::<i64>().ok()? / 1_000_000)
    }
}

/// A tracked tree, hashed with the help of what was known of it before ([`scan`]).
#[derive(Debug)]
pub struct Scan {
    pub node: Node,
    /// Every file, by path relative to the root (`""`: the root is a file).
    pub files: BTreeMap<Vec<u8>, FileStat>,
    /// Files that were read: new, or their stat changed.
    pub read: Vec<Vec<u8>>,
}

impl Scan {
    /// Compared with `prev`: files whose content changed, added files and removed files.
    pub fn changes(&self, prev: &BTreeMap<Vec<u8>, FileStat>) -> (RelPaths, RelPaths, RelPaths) {
        let mut changed = Vec::new();
        let mut added = Vec::new();
        for (rel, f) in &self.files {
            match prev.get(rel) {
                Some(p) if p.blob == f.blob => {}
                Some(_) => changed.push(rel.clone()),
                None => added.push(rel.clone()),
            }
        }
        let removed = prev
            .keys()
            .filter(|r| !self.files.contains_key(*r))
            .cloned()
            .collect();
        (changed, added, removed)
    }
}

fn stat_string(m: &std::fs::Metadata) -> String {
    format!(
        "{} {} {} {:o} {}.{:09} {}.{:09}",
        m.size(),
        m.ino(),
        m.dev(),
        m.mode(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

fn hash_file(path: &Path) -> Result<(u64, Digest)> {
    let mut f = fs::File::open(path).pass()?;
    let mut h = blake3::Hasher::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).pass()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, Digest(*h.finalize().as_bytes())))
}

/// Hash the tree at `root` (symlinks inside are kept, never followed), reading only the
/// files whose stat differs from `prev`; the others keep their known hash.
pub fn scan(root: &Path, prev: &BTreeMap<Vec<u8>, FileStat>) -> Result<Scan> {
    fn walk(
        path: &Path,
        rel: &[u8],
        prev: &BTreeMap<Vec<u8>, FileStat>,
        out: &mut Scan,
    ) -> Result<Node> {
        let m = fs::symlink_metadata(path).pass()?;
        let ft = m.file_type();
        if ft.is_symlink() {
            Ok(Node::symlink(
                fs::read_link(path).pass()?.as_os_str().as_bytes(),
            ))
        } else if ft.is_file() {
            let exec = m.mode() & 0o100 != 0;
            let stat = stat_string(&m);
            let (size, blob) = match prev.get(rel) {
                Some(p) if p.stat == stat => (m.size(), p.blob),
                _ => {
                    out.read.push(rel.to_vec());
                    hash_file(path)?
                }
            };
            out.files.insert(rel.to_vec(), FileStat { stat, blob });
            Ok(Node::file_from_parts(exec, size, blob))
        } else if ft.is_dir() {
            let mut entries = BTreeMap::new();
            for e in fs::read_dir(path).pass()? {
                let name = e.pass()?.file_name().as_bytes().to_vec();
                check_name(&name).pass::<SealError>().pass()?;
                let child_rel = if rel.is_empty() {
                    name.clone()
                } else {
                    [rel, b"/", &name].concat()
                };
                let child = walk(
                    &path.join(std::ffi::OsStr::from_bytes(&name)),
                    &child_rel,
                    prev,
                    out,
                )?;
                entries.insert(name, child);
            }
            Ok(Node::dir(entries).pass::<SealError>().pass()?)
        } else {
            Err(passed(passed::<_, SealError>(TreeError::Unsupported(
                path.to_owned(),
            ))))
        }
    }
    let mut out = Scan {
        node: Node::symlink(b""),
        files: BTreeMap::new(),
        read: Vec::new(),
    };
    out.node = walk(root, b"", prev, &mut out)?;
    Ok(out)
}

/// The object of a file seen under a name (D-181): a directory holding `file` as `name`.
/// Without a name, `node` itself.
pub fn under_name(node: Node, name: Option<&str>) -> Result<Node> {
    let Some(name) = name else {
        return Ok(node);
    };
    if !matches!(node, Node::File { .. }) {
        return Err(Report::new(StoreError::Invalid(format!(
            "{name:?}: only a file is stored under a name, this is not one"
        ))));
    }
    check_name(name.as_bytes()).pass::<SealError>().pass()?;
    Node::dir([(name.as_bytes().to_vec(), node)])
        .pass::<SealError>()
        .pass()
}

/// The OH of the tree at `root` if it can be had without reading any file: every file's stat
/// is in `prev` (symlinks are read, they are not data). `None`: a file is new or its stat
/// changed, or the tree can't be walked (gone, unsupported entries).
pub fn oh_from_stats(root: &Path, prev: &BTreeMap<Vec<u8>, FileStat>) -> Option<Oh> {
    fn walk(path: &Path, rel: &[u8], prev: &BTreeMap<Vec<u8>, FileStat>) -> Option<Node> {
        let m = fs::symlink_metadata(path).ok()?;
        let ft = m.file_type();
        if ft.is_symlink() {
            Some(Node::symlink(
                fs::read_link(path).ok()?.as_os_str().as_bytes(),
            ))
        } else if ft.is_file() {
            let p = prev.get(rel).filter(|p| p.stat == stat_string(&m))?;
            Some(Node::file_from_parts(
                m.mode() & 0o100 != 0,
                m.size(),
                p.blob,
            ))
        } else if ft.is_dir() {
            let mut entries = BTreeMap::new();
            for e in fs::read_dir(path).ok()? {
                let name = e.ok()?.file_name().as_bytes().to_vec();
                check_name(&name).ok()?;
                let child_rel = if rel.is_empty() {
                    name.clone()
                } else {
                    [rel, b"/", &name].concat()
                };
                let child = walk(
                    &path.join(std::ffi::OsStr::from_bytes(&name)),
                    &child_rel,
                    prev,
                )?;
                entries.insert(name, child);
            }
            Node::dir(entries).ok()
        } else {
            None
        }
    }
    walk(root, b"", prev).map(|n| n.oh())
}

/// The entries of `files` whose stat is still what was recorded: a file that changed while
/// it was hashed or copied is left out, so it is read again next time.
pub fn still_current(
    root: &Path,
    files: BTreeMap<Vec<u8>, FileStat>,
) -> BTreeMap<Vec<u8>, FileStat> {
    files
        .into_iter()
        .filter(|(rel, f)| {
            fs::symlink_metadata(join_rel(root, rel)).is_ok_and(|m| stat_string(&m) == f.stat)
        })
        .collect()
}

/// `root/rel` (`rel` empty: `root` itself).
pub fn join_rel(root: &Path, rel: &[u8]) -> PathBuf {
    match rel {
        [] => root.to_owned(),
        r => root.join(std::ffi::OsStr::from_bytes(r)),
    }
}

/// A stat cache file as written (`cache/ingest/`, `cache/reference/`): the path, the OH it
/// was for, and the stat list `[[rel, stat, blob_…], …]`.
#[serde_as]
#[derive(Serialize)]
struct StatCacheOut {
    v: i64,
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
    oh: Oh,
    #[serde_as(as = "Vec<(CanonBytes, _, _)>")]
    files: Vec<(Vec<u8>, String, Blob)>,
}

/// The stat cache of `src` (`oh`, `files`) as a [`Value`].
pub(crate) fn stat_cache_value(src: &Path, oh: Oh, files: &BTreeMap<Vec<u8>, FileStat>) -> Value {
    to_value(&StatCacheOut {
        v: 2,
        path: src.as_os_str().as_bytes().to_vec(),
        oh,
        files: files
            .iter()
            .map(|(rel, f)| (rel.clone(), f.stat.clone(), Blob::new(f.blob)))
            .collect(),
    })
    .expect("stat cache")
}

/// A stat cache file (`cache/ingest/`, `cache/reference/`): the OH it was for, and its
/// stat list. Missing or unreadable: nothing known; a damaged entry is skipped (it is
/// read again).
pub(crate) fn read_stat_cache(path: &Path) -> (Option<Oh>, BTreeMap<Vec<u8>, FileStat>) {
    #[derive(Deserialize)]
    struct In {
        #[serde(default)]
        v: i64,
        oh: Option<Value>,
        #[serde(default)]
        files: Vec<Value>,
    }
    let Some(c) = fs::read(path)
        .ok()
        .and_then(|b| from_slice::<In>(&b).ok())
        .filter(|c| c.v == 2)
    else {
        return (None, BTreeMap::new());
    };
    let oh = c.oh.and_then(|o| from_value::<Oh>(&o).ok());
    let files = c
        .files
        .iter()
        .filter_map(|e| {
            let (rel, stat, blob) = from_value::<(Value, String, Blob)>(e).ok()?;
            Some((
                rel.as_bytes().ok()?,
                FileStat {
                    stat,
                    blob: blob.digest,
                },
            ))
        })
        .collect();
    (oh, files)
}

/// The files of a committed object, from its manifest: path → (exec, `blob_` hash).
fn manifest_files(store: &Store, oh: &Oh) -> HashMap<Vec<u8>, (bool, Digest)> {
    fn walk(t: &TreeRec, rel: &[u8], out: &mut HashMap<Vec<u8>, (bool, Digest)>) {
        match t {
            TreeRec::File { x, h: Some(h), .. } => {
                out.insert(rel.to_vec(), (*x, h.digest));
            }
            TreeRec::Dir { e } => {
                for (name, child) in e {
                    let child_rel = if rel.is_empty() {
                        name.clone()
                    } else {
                        [rel, b"/", name].concat()
                    };
                    walk(child, &child_rel, out);
                }
            }
            _ => {}
        }
    }
    let mut out = HashMap::new();
    if let Ok(t) = store
        .tree_value(oh)
        .and_then(|t| from_value::<TreeRec>(&t).pass())
    {
        walk(&t, b"", &mut out);
    }
    out
}

impl Store {
    /// Ingest `src` (a file or directory; a symlink given as `src` is followed, symlinks
    /// inside a tree are kept as symlinks). Returns the object's OH.
    pub fn ingest(&self, src: &Path) -> Result<(Oh, Ingested)> {
        self.ingest_from(src, &[])
    }

    /// [`Self::ingest`], but data that an attached store already has is glued in from
    /// there instead of copied (D-42).
    pub fn ingest_from(&self, src: &Path, attached: &[(String, Store)]) -> Result<(Oh, Ingested)> {
        self.ingest_named(src, None, attached)
    }

    /// [`Self::ingest_from`]; with a `name`, `src` is a file and the object a directory holding
    /// it under that name (D-181). The stat cache is of the source, whatever its name.
    pub fn ingest_named(
        &self,
        src: &Path,
        name: Option<&str>,
        attached: &[(String, Store)],
    ) -> Result<(Oh, Ingested)> {
        let src = fs::canonicalize(src).pass()?;
        let cache_path = self.ingest_cache_path(&src);
        let (cached_oh, cached_files) = read_stat_cache(&cache_path);
        let scan = scan(&src, &cached_files)?;
        let content = scan.node.oh();
        let oh = under_name(scan.node.clone(), name)?.oh();
        let have = self.protect([oh]).is_ok() && self.available(&oh);
        let how = if have && cached_oh == Some(content) {
            Ingested::Cached
        } else if have {
            Ingested::Copied
        } else if let Some(from) = self.glue_from_attached(attached, &oh)? {
            Ingested::Glued { from }
        } else {
            let committed = self.stage_from_previous(&src, name, &scan.node, cached_oh.as_ref())?;
            // The data may have changed while we copied it: what we committed is what counts.
            if committed != oh {
                self.index_ingest(&committed, &src)?;
                return Ok((committed, Ingested::Copied));
            }
            Ingested::Copied
        };
        self.index_ingest(&oh, &src)?;
        if how != Ingested::Cached || !scan.read.is_empty() {
            let files = still_current(&src, scan.files);
            self.write_cache_entry(
                &cache_path,
                &stat_cache_value(&src, content, &files).pretty(),
            )?;
        }
        Ok((oh, how))
    }

    /// The OH of the file in `oh` (a bare file, or a directory with just one) stored under
    /// `name` (D-182). `None`: `oh` isn't here, or holds something else.
    pub fn renamed_hash(&self, oh: &Oh, name: &str) -> Result<Option<Oh>> {
        Ok(match self.one_file(oh) {
            Some((_, file)) => Some(under_name(file, Some(name))?.oh()),
            None => None,
        })
    }

    /// Store the file in `oh`, an object of `from`, here under `name` (D-182): a hard link if
    /// `from` is this store and holds the object itself, else a copy. `None` as for
    /// [`Self::renamed_hash`], or if the copy turned out to be something else.
    pub fn store_renamed(&self, from: &Store, oh: &Oh, name: &str) -> Result<Option<Oh>> {
        from.protect([*oh])?;
        let Some((path, file)) = from.one_file(oh) else {
            return Ok(None);
        };
        let Node::File { blob, .. } = &file else {
            unreachable!("one_file gives a file")
        };
        let blob = *blob;
        let want = under_name(file, Some(name))?.oh();
        self.protect([want])?;
        if self.available(&want) {
            return Ok(Some(want));
        }
        let st = self.stage()?;
        let dir = st.payload();
        fs::create_dir(&dir).pass()?;
        let dst = dir.join(name);
        // Never a link to what a stub leads to: another store's file, or the user's own.
        let own = self.root() == from.root() && self.has_object(oh) && !self.is_glue(oh);
        let mut known = HashMap::new();
        if own && fs::hard_link(&path, &dst).is_ok() {
            known.insert(PathBuf::from(name), blob);
        } else {
            fs::copy(&path, &dst).pass()?;
        }
        let got = self.commit_reusing(&st, &known)?.oh;
        Ok((got == want).then_some(got))
    }

    /// The file in `oh`, bare or alone in its directory, and where it is.
    fn one_file(&self, oh: &Oh) -> Option<(PathBuf, Node)> {
        if !self.available(oh) {
            return None;
        }
        let at = self.object_path(oh);
        let (path, file) = match self.tree(oh).ok()? {
            file @ Node::File { .. } => (at, file),
            _ => {
                let (name, file) = self.only_file(oh)?;
                (at.join(name), file)
            }
        };
        Some((fs::canonicalize(path).ok()?, file))
    }

    /// What [`Self::ingest_named`] would give `src`, for a dry run (D-147): its OH, hashed with
    /// the help of the stat cache (only files whose stat changed are read), and whether it is
    /// unchanged since the last ingest of this path. Nothing is written, the cache neither.
    pub fn ingest_hash(&self, src: &Path, name: Option<&str>) -> Result<(Oh, bool)> {
        let src = fs::canonicalize(src).pass()?;
        let (cached_oh, cached_files) = read_stat_cache(&self.ingest_cache_path(&src));
        let node = scan(&src, &cached_files)?.node;
        let unchanged = cached_oh == Some(node.oh());
        Ok((under_name(node, name)?.oh(), unchanged))
    }

    /// The stat cache file of the (canonical) source path `src`.
    fn ingest_cache_path(&self, src: &Path) -> PathBuf {
        let key = Digest::of(src.as_os_str().as_bytes()).to_hex();
        self.root().join("cache/ingest").join(format!("{key}.json"))
    }

    /// Whether `src` (a path `oh` was ingested from, as recorded) still holds `oh`, judged by
    /// the stat cache alone: nothing is read, so a source whose stat changed counts as
    /// changed even when its content didn't.
    pub fn ingest_source_holds(&self, src: &Path, oh: &Oh) -> bool {
        let (_, files) = read_stat_cache(&self.ingest_cache_path(src));
        if files.is_empty() {
            return false;
        }
        let Some(now) = oh_from_stats(src, &files) else {
            return false;
        };
        // Ingested under a name (D-181), the object holds the source's file.
        now == *oh || self.only_file(oh).is_some_and(|(_, f)| f.oh() == now)
    }

    /// Stage `node` (the hashed tree at `src`) and commit it. Files `prev` (a committed
    /// object of this store, not a glue stub) has at the same path with the same content
    /// are hard-linked from it; the others are copied from `src`. With a `name`, `src` is a file,
    /// staged under it (D-181). Returns the committed OH.
    fn stage_from_previous(
        &self,
        src: &Path,
        name: Option<&str>,
        node: &Node,
        prev: Option<&Oh>,
    ) -> Result<Oh> {
        // Where `src` goes in a stage.
        let at = |st: &crate::store::Stage| -> Result<PathBuf> {
            let p = st.payload();
            Ok(match name {
                None => p,
                Some(n) => {
                    fs::create_dir(&p).pass()?;
                    p.join(n)
                }
            })
        };
        let prev = prev.filter(|p| self.has_object(p) && !self.is_glue(p));
        let reuse = prev.map(|p| manifest_files(self, p)).unwrap_or_default();
        let prev_root = prev.map(|p| self.object_path(p));
        let st = self.stage()?;
        let mut known = HashMap::new();
        fn place(
            node: &Node,
            src: &Path,
            dst: &Path,
            rel: &[u8],
            reuse: &HashMap<Vec<u8>, (bool, Digest)>,
            prev_root: Option<&Path>,
            known: &mut HashMap<PathBuf, Digest>,
        ) -> Result<()> {
            match node {
                Node::Symlink { target, .. } => {
                    fs_err::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), dst)
                        .pass()?
                }
                Node::File { exec, blob, .. } => {
                    let linked = match (prev_root, reuse.get(rel)) {
                        (Some(root), Some((x, b))) if x == exec && b == blob => {
                            match fs::hard_link(join_rel(root, rel), dst) {
                                Ok(()) => true,
                                // Another filesystem, too many links, …: copy instead.
                                Err(_) => false,
                            }
                        }
                        _ => false,
                    };
                    if linked {
                        known.insert(PathBuf::from(std::ffi::OsStr::from_bytes(rel)), *blob);
                    } else {
                        fs::copy(src, dst).pass()?;
                    }
                }
                Node::Dir { entries, .. } => {
                    fs::create_dir(dst).pass()?;
                    for (name, child) in entries {
                        let n = std::ffi::OsStr::from_bytes(name);
                        let child_rel = if rel.is_empty() {
                            name.clone()
                        } else {
                            [rel, b"/", name].concat()
                        };
                        place(
                            child,
                            &src.join(n),
                            &dst.join(n),
                            &child_rel,
                            reuse,
                            prev_root,
                            known,
                        )?;
                    }
                }
            }
            Ok(())
        }
        match place(
            node,
            src,
            &at(&st)?,
            b"",
            &reuse,
            prev_root.as_deref(),
            &mut known,
        ) {
            Ok(()) => {}
            // The tree changed since it was hashed (an entry went away): stage it plainly.
            Err(e)
                if matches!(e.current_context(), StoreError::Io(_))
                    && io_kind(&e) == Some(io::ErrorKind::NotFound) =>
            {
                let st = self.stage()?;
                copy_tree(src, &at(&st)?)?;
                return Ok(self.commit(&st, &Default::default())?.oh);
            }
            Err(e) => return Err(e),
        }
        if let Some(n) = name {
            // The one file, at the source's root (`""`).
            known = known.into_values().map(|b| (n.into(), b)).collect();
        }
        Ok(self.commit_reusing(&st, &known)?.oh)
    }
}

/// Hash of the stat information of every entry under `root`, in sorted order.
///
/// Public for `xin watch` (D-53), which polls it to see sources change.
pub fn fingerprint(root: &Path) -> Result<Digest> {
    let mut h = blake3::Hasher::new();
    fn walk(path: &Path, rel: &[u8], h: &mut blake3::Hasher) -> Result<()> {
        let m = fs::symlink_metadata(path).pass()?;
        h.update(&(rel.len() as u64).to_le_bytes());
        h.update(rel);
        for x in [m.size(), m.ino(), m.dev(), m.mode() as u64] {
            h.update(&x.to_le_bytes());
        }
        for x in [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()] {
            h.update(&x.to_le_bytes());
        }
        if m.file_type().is_symlink() {
            h.update(fs::read_link(path).pass()?.as_os_str().as_bytes());
        } else if m.is_dir() {
            let mut names: Vec<_> = fs::read_dir(path)
                .pass()?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<_>>()
                .pass()?;
            names.sort();
            for n in names {
                let child_rel = [rel, b"/", n.as_bytes()].concat();
                walk(&path.join(&n), &child_rel, h)?;
            }
        }
        Ok(())
    }
    walk(root, b"", &mut h)?;
    Ok(Digest(*h.finalize().as_bytes()))
}

/// Copy a file or tree (reflink/copy, never hardlink). Keeps the exec bit and symlinks.
pub(crate) fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let m = fs::symlink_metadata(src).pass()?;
    let ft = m.file_type();
    if ft.is_symlink() {
        fs_err::os::unix::fs::symlink(fs::read_link(src).pass()?, dst).pass()?;
    } else if ft.is_file() {
        fs::copy(src, dst).pass()?;
    } else if ft.is_dir() {
        fs::create_dir(dst).pass()?;
        for e in fs::read_dir(src).pass()? {
            let e = e.pass()?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        return Err(passed(passed::<_, SealError>(TreeError::Unsupported(
            src.to_owned(),
        ))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_has_a_size_and_a_time() {
        let of = |mtime: &str| FileStat {
            stat: format!("12 1 2 100644 {mtime} 9.000000000"),
            blob: Digest::of(b""),
        };
        let f = of("3.045999999");
        assert_eq!((f.size(), f.mtime_ms()), (12, Some(3045)));
        // Before 1970: -0.5 s.
        assert_eq!(of("-1.500000000").mtime_ms(), Some(-500));
        assert_eq!(of("?").mtime_ms(), None);
    }
}
