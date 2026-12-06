//! The result view (§3.7): `<root>/xin-results/<job id>/<output>` → the output object
//! of a build node, or the object of an ingest or fetch node (`out`),
//! as a relative symlink where possible, so a moved project keeps working.
//!
//! Only symlinks are ever created or removed here. Links of nodes that failed, were
//! skipped or are no longer in the graph are removed: a stale result next to a failed
//! rebuild is worse than none.

use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};

use fs_err as fs;
use xin_store::{Digest, HashKind, Id, Store};

use crate::eval::{Evaluation, Status};
use crate::format::{Graph, Node};

pub const RESULTS_DIR: &str = "xin-results";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ResultsUpdate {
    pub linked: usize,
    pub removed: usize,
    /// Outputs that are only on a remote (D-50): not linked.
    pub absent: usize,
}

pub fn update(root: &Path, store: &Store, graph: &Graph, eval: &Evaluation) -> io::Result<ResultsUpdate> {
    let dir = root.join(RESULTS_DIR);
    let mut upd = ResultsUpdate::default();
    let mut keep = BTreeSet::new();
    for (id, status) in &eval.nodes {
        let ingested;
        let outputs = match status {
            Status::Built { outputs, .. } | Status::Cached { outputs, .. } | Status::Placed { outputs, .. } => outputs,
            Status::Ingested { oh, .. } | Status::Fetched { oh, .. } => {
                ingested = [("out".to_owned(), *oh)].into_iter().collect();
                &ingested
            }
            _ => continue,
        };
        for (name, oh) in outputs {
            if !store.available(oh) {
                upd.absent += 1;
                continue;
            }
            let link = dir.join(id).join(name);
            fs::create_dir_all(link.parent().expect("has parent"))?;
            let target = relative_to(&fs::canonicalize(store.object_path(oh))?, &fs::canonicalize(link.parent().expect("parent"))?);
            if fs::read_link(&link).ok().as_deref() != Some(&target) {
                remove_link(&link)?;
                fs_err::os::unix::fs::symlink(&target, &link)?;
            }
            upd.linked += 1;
            keep.insert(link);
        }
    }
    // Links of build nodes that were evaluated but didn't succeed, and of nodes and
    // outputs that are no longer in the graph.
    let evaluated: BTreeSet<&str> = eval.nodes.iter().map(|(id, _)| id.as_str()).collect();
    let mut stale = Vec::new();
    collect_links(&dir, &mut stale)?;
    for link in stale {
        if keep.contains(&link) {
            continue;
        }
        let rel = link.strip_prefix(&dir).expect("below dir");
        let (Some(id), Some(name)) = (rel.parent().and_then(Path::to_str), rel.file_name().and_then(|n| n.to_str())) else {
            continue;
        };
        let current = match graph.nodes.get(id) {
            Some(n @ (Node::Build(_) | Node::Ingest { .. } | Node::Fetch(_))) => n.outputs().iter().any(|o| o == name),
            _ => false,
        };
        if !current || evaluated.contains(id) {
            remove_link(&link)?;
            upd.removed += 1;
        }
    }
    remove_empty_dirs(&dir)?;
    Ok(upd)
}

fn remove_link(link: &Path) -> io::Result<()> {
    match fs::symlink_metadata(link) {
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(link),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{}: not a symlink; refusing to replace it", link.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The objects the result view of the project at `root` links to (GC roots, D-41).
pub fn linked_objects(root: &Path) -> io::Result<Vec<Id>> {
    let mut links = Vec::new();
    collect_links(&root.join(RESULTS_DIR), &mut links)?;
    let mut out = Vec::new();
    for l in links {
        let target = fs::read_link(&l)?;
        let parts: Vec<String> = target.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        // …/o/<sh>/<hex>[/…]: the last `o` followed by a shard and a hash.
        let found = (0..parts.len().saturating_sub(2)).rev().find_map(|i| {
            (parts[i] == "o" && parts[i + 2].starts_with(&parts[i + 1]))
                .then(|| Digest::from_hex(&parts[i + 2]).ok())
                .flatten()
        });
        if let Some(d) = found {
            out.push(Id::new(HashKind::Oh, d));
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn collect_links(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let it = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in it {
        let e = e?;
        let ft = e.file_type()?;
        if ft.is_symlink() {
            out.push(e.path());
        } else if ft.is_dir() {
            collect_links(&e.path(), out)?;
        }
    }
    Ok(())
}

/// Remove empty directories below `dir` (and `dir` itself if empty). Never files.
fn remove_empty_dirs(dir: &Path) -> io::Result<bool> {
    let it = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    };
    let mut empty = true;
    for e in it {
        let e = e?;
        if e.file_type()?.is_dir() && !e.file_type()?.is_symlink() {
            empty &= remove_empty_dirs(&e.path())?;
        } else {
            empty = false;
        }
    }
    if empty {
        fs::remove_dir(dir)?;
    }
    Ok(empty)
}

/// `target` relative to directory `from` (both absolute and canonical).
pub fn relative_to(target: &Path, from: &Path) -> PathBuf {
    let t: Vec<Component> = target.components().collect();
    let f: Vec<Component> = from.components().collect();
    let common = t.iter().zip(&f).take_while(|(a, b)| a == b).count();
    let mut p = PathBuf::new();
    for _ in common..f.len() {
        p.push("..");
    }
    for c in &t[common..] {
        p.push(c);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        let r = relative_to(Path::new("/p/.xin/store/o/ab/abcd"), Path::new("/p/xin-results/align/s1"));
        assert_eq!(r, Path::new("../../../.xin/store/o/ab/abcd"));
        assert_eq!(relative_to(Path::new("/a/b"), Path::new("/a")), Path::new("b"));
    }
}
