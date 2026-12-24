//! Moving a whole store to another path (`xin store mv`, D-168): a rename on one filesystem,
//! else a copy that keeps what the store relies on (modes, mtimes, hard links between objects,
//! D-26, D-164), checked against the original, which is removed only then.

use std::collections::{BTreeMap, HashMap};
use std::fs::{FileTimes, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fs_err as fs;

use crate::gc::GC_LOCK;
use crate::report::{Pass, Report, passed};
use crate::store::{Result, Store, StoreError, force_remove};

/// How a store got to its new path.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    /// One filesystem: renamed.
    Renamed,
    /// Another filesystem: copied (`files` regular files, `bytes` their size; a hard-linked
    /// file once), then the original removed.
    Copied { files: u64, bytes: u64 },
}

impl Store {
    /// Move the whole store to `to`, which must not exist (its parent must). Needs the store
    /// to itself: other processes' leases refuse it, and the GC lock makes those that open it
    /// meanwhile wait (then they find nothing at the old path). `stop` is asked between files
    /// while copying: a stopped or failed copy is removed and the store stays where it was.
    /// Nothing outside the store is touched: links to it are the caller's.
    pub fn relocate(self, to: &Path, stop: &dyn Fn() -> bool) -> Result<Moved> {
        self.relocate_as(to, stop, false)
    }

    /// [`Self::relocate`] by copying, also on one filesystem: what a move to another one does
    /// (for tests).
    #[doc(hidden)]
    pub fn relocate_copying(self, to: &Path, stop: &dyn Fn() -> bool) -> Result<Moved> {
        self.relocate_as(to, stop, true)
    }

    fn relocate_as(mut self, to: &Path, stop: &dyn Fn() -> bool, copy: bool) -> Result<Moved> {
        if !self.writable() {
            return Err(Report::new(StoreError::ReadOnly));
        }
        let from = fs::canonicalize(self.root()).pass()?;
        if fs::symlink_metadata(to).is_ok() {
            return Err(invalid(format!(
                "{} exists: give the store's new path, which must not exist yet",
                to.display()
            )));
        }
        let parent = to.parent().filter(|p| !p.as_os_str().is_empty());
        let parent = fs::canonicalize(parent.unwrap_or(Path::new("."))).pass()?;
        let to =
            parent.join(to.file_name().ok_or_else(|| {
                invalid(format!("{}: not a path to move a store to", to.display()))
            })?);
        if to.starts_with(&from) {
            return Err(invalid(format!(
                "{} is inside the store {}",
                to.display(),
                from.display()
            )));
        }
        let lock = self.take_gc_lock()?;
        let others = self.other_leases();
        if others > 0 {
            return Err(invalid(format!(
                "the store is in use by {others} other process(es); move it when nothing else uses it"
            )));
        }
        // Our lease goes now (nothing of it moves along); the GC lock stays until we're done.
        self.drop_lease();
        let renamed = if copy {
            Err(io::Error::from(io::ErrorKind::CrossesDevices))
        } else {
            fs::rename(&from, &to)
        };
        let moved = match renamed {
            Ok(()) => {
                let _ = fs::remove_file(to.join(GC_LOCK));
                Moved::Renamed
            }
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                let copied = copy_store(&from, &to, stop).and_then(|n| {
                    check_copy(&from, &to)?;
                    Ok(n)
                });
                let (files, bytes) = match copied {
                    Ok(n) => n,
                    Err(e) => {
                        let _ = force_remove(&to);
                        return Err(e);
                    }
                };
                // The header first: whatever opens the old path now finds no store there,
                // not half of one.
                let gone = fs::remove_file(from.join(crate::store::HEADER))
                    .and_then(|()| force_remove(&from));
                drop(lock);
                gone.map_err(|e| {
                    invalid(format!(
                        "the store is now at {}, but what is left at {} could not be removed \
                         ({e}): remove it with `chmod -R u+w {} && rm -rf {}`",
                        to.display(),
                        from.display(),
                        from.display(),
                        from.display()
                    ))
                })?;
                return Ok(Moved::Copied { files, bytes });
            }
            Err(e) => return Err(passed(e)),
        };
        drop(lock);
        Ok(moved)
    }
}

fn invalid(why: String) -> Report<StoreError> {
    Report::new(StoreError::Invalid(why))
}

/// Copy the store at `from` to `to` (new): regular files, directories and symlinks, with modes
/// and mtimes, hard links kept as hard links. Not the GC lock. Every file must be ours: a copy
/// would be (a shared store's other users would lose theirs). Returns (files, bytes).
fn copy_store(from: &Path, to: &Path, stop: &dyn Fn() -> bool) -> Result<(u64, u64)> {
    let uid = unsafe { libc::getuid() };
    let mut linked: HashMap<(u64, u64), PathBuf> = HashMap::new();
    let mut n = (0, 0);
    copy_dir(from, to, true, uid, &mut linked, &mut n, stop)?;
    Ok(n)
}

fn copy_dir(
    src: &Path,
    dst: &Path,
    top: bool,
    uid: u32,
    linked: &mut HashMap<(u64, u64), PathBuf>,
    n: &mut (u64, u64),
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    let m = fs::symlink_metadata(src).pass()?;
    owned(src, &m, uid)?;
    fs::create_dir(dst).pass()?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .pass()?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<_>>()
        .pass()?;
    entries.sort();
    for name in entries {
        if stop() {
            return Err(invalid("stopped: the store stays where it was".into()));
        }
        if top && name == GC_LOCK {
            continue;
        }
        let (s, d) = (src.join(&name), dst.join(&name));
        let em = fs::symlink_metadata(&s).pass()?;
        let ft = em.file_type();
        if ft.is_dir() {
            copy_dir(&s, &d, false, uid, linked, n, stop)?;
        } else if ft.is_symlink() {
            fs_err::os::unix::fs::symlink(fs::read_link(&s).pass()?, &d).pass()?;
        } else if ft.is_file() {
            owned(&s, &em, uid)?;
            let key = (em.dev(), em.ino());
            if em.nlink() > 1
                && let Some(first) = linked.get(&key)
            {
                fs::hard_link(first, &d).pass()?;
                continue;
            }
            let mut r = fs::File::open(&s).pass()?;
            let mut w = fs::File::create_new(&d).pass()?;
            io::copy(&mut r, &mut w).pass()?;
            w.file()
                .set_times(FileTimes::new().set_modified(em.modified().pass()?))
                .pass()?;
            w.file()
                .set_permissions(Permissions::from_mode(em.mode() & 0o7777))
                .pass()?;
            if em.nlink() > 1 {
                linked.insert(key, d);
            }
            n.0 += 1;
            n.1 += em.len();
        } else {
            return Err(invalid(format!(
                "{}: not a file, directory or symlink; a store holds none",
                s.display()
            )));
        }
    }
    // Last: a read-only directory takes no entries.
    let dir = fs::File::open(dst).pass()?;
    dir.file()
        .set_times(FileTimes::new().set_modified(m.modified().pass()?))
        .pass()?;
    dir.file()
        .set_permissions(Permissions::from_mode(m.mode() & 0o7777))
        .pass()?;
    Ok(())
}

fn owned(p: &Path, m: &std::fs::Metadata, uid: u32) -> Result<()> {
    if m.uid() == uid {
        return Ok(());
    }
    Err(invalid(format!(
        "{} belongs to another user (uid {}): copying would make it yours, so a store of several \
         users moves to another filesystem only as root (`cp -a`, then `xin store attach` in \
         each project)",
        p.display(),
        m.uid()
    )))
}

/// One entry of a tree, as a copy must keep it: what it is, its mode and size or target, and
/// which entry it is a hard link of (the first path with its inode).
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    kind: &'static str,
    mode: u32,
    size: u64,
    target: Option<PathBuf>,
    link_of: Option<PathBuf>,
}

fn survey(root: &Path) -> Result<BTreeMap<PathBuf, Seen>> {
    fn walk(
        root: &Path,
        rel: &Path,
        inodes: &mut HashMap<(u64, u64), PathBuf>,
        out: &mut BTreeMap<PathBuf, Seen>,
    ) -> Result<()> {
        let mut names: Vec<_> = fs::read_dir(root.join(rel))
            .pass()?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<_>>()
            .pass()?;
        names.sort();
        for name in names {
            let r = rel.join(&name);
            if rel.as_os_str().is_empty() && name == GC_LOCK {
                continue;
            }
            let m = fs::symlink_metadata(root.join(&r)).pass()?;
            let ft = m.file_type();
            let (kind, target, link_of) = if ft.is_dir() {
                ("dir", None, None)
            } else if ft.is_symlink() {
                ("symlink", Some(fs::read_link(root.join(&r)).pass()?), None)
            } else {
                let first = inodes
                    .entry((m.dev(), m.ino()))
                    .or_insert_with(|| r.clone());
                ("file", None, (*first != r).then(|| first.clone()))
            };
            out.insert(
                r.clone(),
                Seen {
                    kind,
                    mode: m.mode() & 0o7777,
                    size: if ft.is_file() { m.len() } else { 0 },
                    target,
                    link_of,
                },
            );
            if ft.is_dir() {
                walk(root, &r, inodes, out)?;
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(root, Path::new(""), &mut HashMap::new(), &mut out)?;
    Ok(out)
}

/// The copy has every entry of the original, as it was: else it is no copy to keep.
fn check_copy(from: &Path, to: &Path) -> Result<()> {
    let (a, b) = (survey(from)?, survey(to)?);
    if a == b {
        return Ok(());
    }
    let first = a
        .iter()
        .find(|(p, s)| b.get(*p) != Some(*s))
        .map(|(p, _)| p.clone())
        .or_else(|| b.keys().find(|p| !a.contains_key(*p)).cloned())
        .unwrap_or_default();
    Err(invalid(format!(
        "the copy at {} differs from the store at {} ({}); the store stays where it was",
        to.display(),
        from.display(),
        first.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with all a store holds.
    fn tree(dir: &Path) -> PathBuf {
        let t = dir.join("tree");
        fs::create_dir_all(t.join("sub")).unwrap();
        fs::write(t.join("a"), "12345").unwrap();
        fs::write(t.join("sub/b"), "123").unwrap();
        fs::hard_link(t.join("a"), t.join("sub/linked")).unwrap();
        fs_err::os::unix::fs::symlink("../a", t.join("sub/link")).unwrap();
        fs::write(t.join(GC_LOCK), "ours").unwrap();
        fs::write(t.join("sub").join(GC_LOCK), "a file like others").unwrap();
        t
    }

    #[test]
    fn a_copy_is_counted_and_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tree(tmp.path());
        let to = tmp.path().join("copy");
        assert_eq!(copy_store(&from, &to, &|| false).unwrap(), (3, 5 + 3 + 18));
        check_copy(&from, &to).unwrap();
        assert!(!to.join(GC_LOCK).exists() && to.join("sub").join(GC_LOCK).exists());

        let differs = |at: &str| {
            let e = check_copy(&from, &to).unwrap_err().to_string();
            assert!(e.contains(&format!("({at})")), "{at}: {e}");
        };
        let mode = |mode| {
            fs::set_permissions(to.join("sub/b"), Permissions::from_mode(mode)).unwrap();
        };
        let before = fs::metadata(to.join("sub/b")).unwrap().mode() & 0o7777;
        mode(before ^ 0o100);
        differs("sub/b");
        mode(before);
        check_copy(&from, &to).unwrap();
        fs::write(to.join("more"), "").unwrap();
        differs("more");
        fs::remove_file(to.join("more")).unwrap();
        // The same bytes, no longer the same file.
        fs::remove_file(to.join("sub/linked")).unwrap();
        fs::copy(to.join("a"), to.join("sub/linked")).unwrap();
        differs("sub/linked");
        fs::remove_file(to.join("sub/b")).unwrap();
        differs("sub/b");
    }

    #[test]
    fn another_users_files_are_not_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tree(tmp.path());
        let to = tmp.path().join("copy");
        let somebody = unsafe { libc::getuid() } + 1;
        let (mut linked, mut n) = (HashMap::new(), (0, 0));
        let e = copy_dir(&from, &to, true, somebody, &mut linked, &mut n, &|| false).unwrap_err();
        assert!(e.to_string().contains("belongs to another user"), "{e}");
        assert!(!to.exists());
    }

    /// Only a move to another filesystem copies: any other error is one.
    #[test]
    fn a_failed_rename_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let to = tmp.path().join("x".repeat(300));
        let e = s.relocate(&to, &|| false).unwrap_err().to_string();
        assert!(e.contains("rename"), "{e}");
        assert!(Store::open(&tmp.path().join("s"), None).is_ok());
    }
}
