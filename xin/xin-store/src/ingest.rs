//! Ingesting user data (D-18): copy a file or directory tree into a stage and commit
//! it. Never hardlinks user files: an in-place edit of the original would corrupt the
//! object. `fs::copy` uses `copy_file_range`, which reflinks where the filesystem can.
//!
//! A stat cache in `cache/ingest/` avoids re-reading unchanged data on every run: the
//! fingerprint covers path, type, size, mtime, ctime, inode, exec bit and symlink targets
//! of every entry. Any difference means a full re-hash.

use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Digest, HashKind, Id};
use crate::seal::ScanSpec;
use crate::store::{Result, Store, StoreError};
use crate::tree::TreeError;

/// How an ingest was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ingested {
    /// From the stat cache: unchanged since the last ingest.
    Cached,
    /// Hashed and copied into the store.
    Copied,
    /// Hashed, found in the attached store `from` and glued in instead of copied (D-42).
    Glued { from: String },
}

impl Store {
    /// Ingest `src` (a file or directory; a symlink given as `src` is followed, symlinks
    /// inside a tree are kept as symlinks). Returns the object's OH.
    pub fn ingest(&self, src: &Path) -> Result<(Id, Ingested)> {
        self.ingest_from(src, &[])
    }

    /// [`Self::ingest`], but data that an attached store already has is glued in from
    /// there instead of copied (D-42). That needs its hash before the copy, so with
    /// attached stores, changed data is read twice when no attached store has it.
    pub fn ingest_from(&self, src: &Path, attached: &[(String, Store)]) -> Result<(Id, Ingested)> {
        let src = fs::canonicalize(src)?;
        let fp = fingerprint(&src)?;
        let key = Digest::of(src.as_os_str().as_bytes()).to_hex();
        let cache = self.root().join("cache/ingest").join(format!("{key}.json"));
        if let Some(oh) = read_cache(&cache, &fp)
            && self.protect([oh]).is_ok()
            && self.available(&oh)
        {
            self.index_ingest(&oh, &src)?;
            return Ok((oh, Ingested::Cached));
        }
        let glued = match attached {
            [] => None,
            _ => {
                let oh = crate::tree::hash_path(&src).map_err(|e| StoreError::Seal(e.into()))?.oh();
                match self.has_object(&oh) {
                    true => None,
                    false => self.glue_from_attached(attached, &oh)?.map(|from| (oh, from)),
                }
            }
        };
        let (oh, how) = match glued {
            Some((oh, from)) => (oh, Ingested::Glued { from }),
            None => {
                let st = self.stage()?;
                copy_tree(&src, &st.payload())?;
                (self.commit(&st, &ScanSpec::default())?.oh, Ingested::Copied)
            }
        };
        self.index_ingest(&oh, &src)?;
        // The data may have changed while we copied it; then the next run re-hashes.
        if fingerprint(&src)? == fp {
            self.write_cache_entry(
                &cache,
                &Value::object([
                    ("path", Value::bytes(src.as_os_str().as_bytes())),
                    ("fingerprint", Value::str(fp.to_hex())),
                    ("oh", Value::id(oh)),
                ])
                .pretty(),
            )?;
        }
        Ok((oh, how))
    }
}

fn read_cache(path: &Path, fp: &Digest) -> Option<Id> {
    let Value::Object(m) = Value::decode_lenient(&fs::read(path).ok()?).ok()? else { return None };
    match (m.get("fingerprint"), m.get("oh")) {
        (Some(Value::Str(f)), Some(Value::Str(oh))) if *f == fp.to_hex() => Id::parse_as(HashKind::Oh, oh).ok(),
        _ => None,
    }
}

/// Hash of the stat information of every entry under `root`, in sorted order.
///
/// Public for `xin watch` (D-53), which polls it to see sources change.
pub fn fingerprint(root: &Path) -> Result<Digest> {
    let mut h = blake3::Hasher::new();
    fn walk(path: &Path, rel: &[u8], h: &mut blake3::Hasher) -> Result<()> {
        let m = fs::symlink_metadata(path)?;
        h.update(&(rel.len() as u64).to_le_bytes());
        h.update(rel);
        for x in [m.size(), m.ino(), m.dev(), m.mode() as u64] {
            h.update(&x.to_le_bytes());
        }
        for x in [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()] {
            h.update(&x.to_le_bytes());
        }
        if m.file_type().is_symlink() {
            h.update(fs::read_link(path)?.as_os_str().as_bytes());
        } else if m.is_dir() {
            let mut names: Vec<_> = fs::read_dir(path)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<_>>()?;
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
    let m = fs::symlink_metadata(src)?;
    let ft = m.file_type();
    if ft.is_symlink() {
        fs_err::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
    } else if ft.is_file() {
        fs::copy(src, dst)?;
    } else if ft.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        return Err(StoreError::Seal(TreeError::Unsupported(src.to_owned()).into()));
    }
    Ok(())
}
