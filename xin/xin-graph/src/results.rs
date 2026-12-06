//! The result view (§3.7): `<root>/xin-results/<job id>/<output>` → the output object
//! of a build node, or the object of an ingest or fetch node (`out`),
//! as a relative symlink where possible, so a moved project keeps working.
//!
//! A job's links are updated as soon as it settles ([`job_settled`]); when a version is done,
//! [`update`] sets them all and removes what is stale.
//!
//! Only symlinks are ever created or removed here. Links of nodes that failed, were
//! skipped or are no longer in the graph are removed: a stale result next to a failed
//! rebuild is worse than none.

use std::collections::{BTreeMap, BTreeSet};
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
    /// Those outputs, as `<job id>/<output>`.
    pub missing: Vec<String>,
}

/// Views of other snapshots (D-55) are `<root>/xin-results@<name>/`.
pub const VIEW_PREFIX: &str = "xin-results@";

/// The outputs a status links (`None`: it links nothing, e.g. a Nix node or a superseded one).
fn linked_outputs(status: &Status) -> Option<BTreeMap<String, Id>> {
    match status {
        Status::Built { outputs, .. } | Status::Cached { outputs, .. } | Status::Placed { outputs, .. } => Some(outputs.clone()),
        Status::Ingested { oh, .. } | Status::Fetched { oh, .. } => Some([("out".to_owned(), *oh)].into_iter().collect()),
        _ => None,
    }
}

/// Link `outputs` of job `id` (those in the store), adding the links to `keep`.
fn link_outputs(dir: &Path, store: &Store, id: &str, outputs: &BTreeMap<String, Id>, upd: &mut ResultsUpdate, keep: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    for (name, oh) in outputs {
        if !store.available(oh) {
            upd.absent += 1;
            upd.missing.push(format!("{id}/{name}"));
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
    Ok(())
}

/// One job just settled: update its links at once, so its outputs can be looked at while
/// the rest of the graph is still running. Success links its outputs; failure (or a skip)
/// removes its links, so no earlier result stands next to a failed rebuild. What else is
/// stale (nodes no longer in the graph, outputs no longer declared) waits for [`update`].
pub fn job_settled(root: &Path, store: &Store, id: &str, status: &Status) -> io::Result<ResultsUpdate> {
    let dir = root.join(RESULTS_DIR);
    let mut upd = ResultsUpdate::default();
    match status {
        Status::Failed { .. } | Status::Skipped { .. } | Status::Blocked { .. } => {
            let job_dir = dir.join(id);
            let it = match fs::read_dir(&job_dir) {
                Ok(it) => it,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(upd),
                Err(e) => return Err(e),
            };
            for e in it {
                let e = e?;
                if e.file_type()?.is_symlink() {
                    fs::remove_file(e.path())?;
                    upd.removed += 1;
                }
            }
            // The job's directory, and its parents up to the view, if now empty (a job
            // `a/b` lives below `a`, which may still hold `a`'s links).
            let mut d = job_dir.as_path();
            while d.starts_with(&dir) {
                match fs::remove_dir(d) {
                    Ok(()) => {}
                    Err(e) if matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => break,
                    Err(e) => return Err(e),
                }
                d = d.parent().expect("below the view");
            }
        }
        _ => {
            if let Some(outputs) = linked_outputs(status) {
                link_outputs(&dir, store, id, &outputs, &mut upd, &mut BTreeSet::new())?;
            }
        }
    }
    Ok(upd)
}

/// A version is done: link every evaluated job's outputs and remove what is stale.
pub fn update(root: &Path, store: &Store, graph: &Graph, eval: &Evaluation) -> io::Result<ResultsUpdate> {
    let dir = root.join(RESULTS_DIR);
    let mut upd = ResultsUpdate::default();
    let mut keep = BTreeSet::new();
    for (id, status) in &eval.nodes {
        if let Some(outputs) = linked_outputs(status) {
            link_outputs(&dir, store, id, &outputs, &mut upd, &mut keep)?;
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

/// Make `dir` a view of these jobs' outputs (D-55): link what is in the store, remove every
/// other link below `dir`. Only symlinks and empty directories are touched.
pub fn view(dir: &Path, store: &Store, jobs: &BTreeMap<String, BTreeMap<String, Id>>) -> io::Result<ResultsUpdate> {
    let mut upd = ResultsUpdate::default();
    let mut keep = BTreeSet::new();
    fs::create_dir_all(dir)?;
    for (id, outputs) in jobs {
        link_outputs(dir, store, id, outputs, &mut upd, &mut keep)?;
    }
    let mut links = Vec::new();
    collect_links(dir, &mut links)?;
    for l in links.into_iter().filter(|l| !keep.contains(l)) {
        remove_link(&l)?;
        upd.removed += 1;
    }
    remove_empty_dirs(dir)?;
    Ok(upd)
}

/// Remove a view: its links and the directories they leave empty. Other files stay (and keep
/// their directories). Returns how many links were removed.
pub fn remove_view(dir: &Path) -> io::Result<usize> {
    let mut links = Vec::new();
    collect_links(dir, &mut links)?;
    for l in &links {
        remove_link(l)?;
    }
    remove_empty_dirs(dir)?;
    Ok(links.len())
}

/// The project's views: `xin-results/` and every `xin-results@<name>/` in `root`.
pub fn view_dirs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![root.join(RESULTS_DIR)];
    let it = match fs::read_dir(root) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dirs),
        Err(e) => return Err(e),
    };
    for e in it {
        let e = e?;
        if e.file_name().to_str().is_some_and(|n| n.starts_with(VIEW_PREFIX)) && e.file_type()?.is_dir() {
            dirs.push(e.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The objects the project's views link to (GC roots, D-41, D-55).
pub fn linked_objects(root: &Path) -> io::Result<Vec<Id>> {
    let mut links = Vec::new();
    for d in view_dirs(root)? {
        collect_links(&d, &mut links)?;
    }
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
