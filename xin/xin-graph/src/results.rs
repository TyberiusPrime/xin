//! Result views (D-60): the jobs a build exports (D-61), assembled live in `<view>-live/` as
//! jobs settle ([`Live`]), then moved to `<view>/` if complete, else to `<view>-partial/`. Links
//! into the store are relative, so a moved project keeps working; Nix paths are absolute.
//! Snapshot views (D-55) are made the same way ([`assemble`]), or per job ([`view`]).
//!
//! Only symlinks and empty directories are ever created or removed here. An entry whose
//! job didn't succeed is left out: a stale result next to a failed rebuild is worse than none.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use fs_err as fs;
use xin_store::{Digest, NixPath, Oh, Store};

use crate::eval::{Evaluation, Status};
pub use crate::format::{ADHOC_VIEW, RESULTS_DIR};
use crate::format::{Leaf, Target};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ResultsUpdate {
    pub linked: usize,
    pub removed: usize,
    /// Outputs that are only on a remote (D-50): not linked.
    pub absent: usize,
    /// Those outputs, as `<job id>/<output>`.
    pub missing: Vec<String>,
}

/// Views of other snapshots (D-55) are `<root>/results@<name>/`.
pub const VIEW_PREFIX: &str = "results@";

/// What a job produced, as far as views are concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobValue {
    Outputs(BTreeMap<String, Oh>),
    Nix(NixPath),
}

/// A successful status's value (`None`: it didn't succeed).
pub fn job_value(status: &Status) -> Option<JobValue> {
    match status {
        Status::Built { outputs, .. }
        | Status::Cached { outputs, .. }
        | Status::Placed { outputs, .. } => Some(JobValue::Outputs(outputs.clone())),
        Status::Ingested { oh, .. }
        | Status::Written { oh, .. }
        | Status::Referenced { oh, .. }
        | Status::Fetched { oh, .. } => Some(JobValue::Outputs(
            [("out".to_owned(), *oh)].into_iter().collect(),
        )),
        Status::Resolved { path, .. } => Some(JobValue::Nix(path.clone())),
        _ => None,
    }
}

impl JobValue {
    /// What a job that needs it gets, by output.
    pub fn refs(self) -> BTreeMap<String, xin_sandbox::Ref> {
        match self {
            JobValue::Outputs(o) => o.into_iter().map(|(k, oh)| (k, oh.into())).collect(),
            JobValue::Nix(p) => [("out".to_owned(), xin_sandbox::Ref::Nix(p))].into(),
        }
    }
}

/// Where each output of a job that settled with `status` is, for the program's reads (D-139):
/// a store object (canonical) or a Nix path; an output that can't be read, why not. `None`: it
/// didn't succeed.
pub fn output_paths(
    store: &Store,
    job: &str,
    status: &Status,
) -> Option<BTreeMap<String, Result<PathBuf, String>>> {
    let value = job_value(status)?;
    let names: Vec<String> = match &value {
        JobValue::Outputs(o) => o.keys().cloned().collect(),
        JobValue::Nix(_) => vec!["out".to_owned()],
    };
    Some(
        names
            .into_iter()
            .map(|output| {
                let leaf = Leaf {
                    at: String::new(),
                    job: job.to_owned(),
                    output: output.clone(),
                };
                let p = resolve(store, &leaf, |_| Ok(value.clone())).map(|(p, _)| p);
                (output, p)
            })
            .collect(),
    )
}

/// Where a leaf's link points: an absolute path (in the store, canonical, or in `/nix/store`),
/// or why it can't be linked.
fn resolve(
    store: &Store,
    leaf: &Leaf,
    value: impl Fn(&str) -> Result<JobValue, String>,
) -> Result<(PathBuf, bool), String> {
    let object = |oh: &Oh, what: &str| -> Result<(PathBuf, bool), String> {
        if !store.available(oh) {
            return Err(format!("{what} is not in the store (only on a remote?)"));
        }
        let p = store.link_target(oh).map_err(|e| e.to_string())?;
        Ok((p, true))
    };
    let (id, output) = (&leaf.job, &leaf.output);
    match value(id)? {
        JobValue::Outputs(o) => match o.get(output) {
            Some(oh) => object(oh, &format!("{id}:{output}")),
            None => Err(format!("{id} has no output {output:?}")),
        },
        JobValue::Nix(p) => Ok((p.as_path().to_owned(), false)),
    }
}

/// Make the link of `leaf` in `dir` point at `to` (a relative link if it is in the store).
fn link_leaf(dir: &Path, leaf: &Leaf, to: &Path, in_store: bool) -> io::Result<()> {
    let link = dir.join(&leaf.at);
    let parent = &parent_of(dir, &link)?;
    let target = if in_store {
        relative_to(to, &fs::canonicalize(parent)?)
    } else {
        to.to_owned()
    };
    if fs::read_link(&link).ok().as_deref() != Some(&target) {
        remove_link(&link)?;
        fs_err::os::unix::fs::symlink(&target, &link)?;
    }
    Ok(())
}

/// Make the directory `link` (below `dir`) goes in, and return it. Below `dir`, no symlink is
/// followed: it leads into an object, or to the user's referenced data.
fn parent_of(dir: &Path, link: &Path) -> io::Result<PathBuf> {
    let parent = link.parent().expect("below dir");
    for p in parent.ancestors().take_while(|p| *p != dir) {
        if fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{}: a link; it can't also be the directory of {}",
                    p.display(),
                    link.display()
                ),
            ));
        }
    }
    fs::create_dir_all(parent)?;
    Ok(parent.to_owned())
}

/// Remove the links below `dir` that aren't in `keep`, and the directories without files:
/// before new links are made, as a new one may need a directory where a link was, or the other
/// way round. Returns how many links were removed.
fn clear(dir: &Path, keep: &BTreeSet<PathBuf>) -> io::Result<usize> {
    let mut links = Vec::new();
    collect_links(dir, &mut links)?;
    links.retain(|l| !keep.contains(l));
    for l in &links {
        remove_link(l)?;
    }
    remove_empty_below(dir)?;
    Ok(links.len())
}

/// The outcome of assembling a view.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ViewOutcome {
    /// Where the view is now.
    pub dir: PathBuf,
    pub linked: usize,
    /// Entries left out: their path in the view, and why.
    pub missing: Vec<(String, String)>,
}

impl ViewOutcome {
    pub fn complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// Make `dir` hold exactly these leaves (those that can be linked), with the jobs' values
/// from `values`; remove every other link below it. Only symlinks and empty directories are
/// touched. `dir` itself stays, also when empty.
pub fn assemble(
    dir: &Path,
    store: &Store,
    leaves: &[Leaf],
    values: &BTreeMap<String, Result<JobValue, String>>,
) -> io::Result<ViewOutcome> {
    fs::create_dir_all(dir)?;
    let mut out = ViewOutcome {
        dir: dir.to_owned(),
        ..Default::default()
    };
    let mut links = Vec::new();
    for leaf in leaves {
        let value = |id: &str| {
            values
                .get(id)
                .cloned()
                .unwrap_or_else(|| Err("not evaluated".into()))
        };
        match resolve(store, leaf, value) {
            Ok((to, in_store)) => links.push((leaf, to, in_store)),
            Err(why) => out.missing.push((leaf.at.clone(), why)),
        }
    }
    clear(dir, &links.iter().map(|(l, ..)| dir.join(&l.at)).collect())?;
    for (leaf, to, in_store) in links {
        link_leaf(dir, leaf, &to, in_store)?;
        out.linked += 1;
    }
    Ok(out)
}

/// A view being assembled while its build runs (D-60).
pub struct Live {
    dir: PathBuf,
    view: PathBuf,
    leaves: Vec<Leaf>,
    by_job: BTreeMap<String, Vec<usize>>,
}

impl Live {
    /// Start `<view>-live/` empty, and link the jobs in `carried` (statuses a new version took
    /// over, D-53).
    pub fn start(
        root: &Path,
        store: &Store,
        target: &Target,
        carried: &[(String, Status)],
    ) -> io::Result<Live> {
        let view = root.join(&target.view);
        let dir = root.join(format!("{}-live", target.view));
        remove_view(&dir)?;
        fs::create_dir_all(&dir)?;
        let mut by_job: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, l) in target.leaves.iter().enumerate() {
            by_job.entry(l.job.clone()).or_default().push(i);
        }
        let live = Live {
            dir,
            view,
            leaves: target.leaves.clone(),
            by_job,
        };
        for (id, st) in carried {
            live.settled(store, id, st)?;
        }
        Ok(live)
    }

    /// The live directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A job settled: link its entries if it succeeded, else remove them.
    pub fn settled(&self, store: &Store, id: &str, status: &Status) -> io::Result<()> {
        let Some(ix) = self.by_job.get(id) else {
            return Ok(());
        };
        let value = job_value(status);
        for &i in ix {
            let leaf = &self.leaves[i];
            let v = |_: &str| value.clone().ok_or_else(|| status.state().to_owned());
            match resolve(store, leaf, v) {
                Ok((to, in_store)) => link_leaf(&self.dir, leaf, &to, in_store)?,
                Err(_) => remove_link(&self.dir.join(&leaf.at))?,
            }
        }
        Ok(())
    }

    /// The build is done: make the view exact for `eval`, then move it to `<view>/` if every
    /// entry is there (and remove `<view>-partial/`), else to `<view>-partial/`.
    pub fn finish(self, store: &Store, eval: &Evaluation) -> io::Result<ViewOutcome> {
        let values: BTreeMap<String, Result<JobValue, String>> = eval
            .nodes
            .iter()
            .map(|(id, st)| {
                (
                    id.clone(),
                    job_value(st).ok_or_else(|| st.state().to_owned()),
                )
            })
            .collect();
        let mut out = assemble(&self.dir, store, &self.leaves, &values)?;
        let partial = PathBuf::from(format!("{}-partial", self.view.display()));
        if out.complete() {
            install(&self.dir, &self.view)?;
            remove_view(&partial)?;
            out.dir = self.view;
        } else {
            install(&self.dir, &partial)?;
            out.dir = partial;
        }
        Ok(out)
    }
}

/// Move directory `from` to `to`, replacing what is there atomically (`RENAME_EXCHANGE`);
/// the old view's links are then removed.
fn install(from: &Path, to: &Path) -> io::Result<()> {
    match fs::symlink_metadata(to) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(e) => Err(e),
        Ok(_) => {
            exchange(from, to)?;
            remove_view(from)?;
            Ok(())
        }
    }
}

fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
    };
    let (ca, cb) = (c(a)?, c(b)?);
    // SAFETY: both are valid NUL-terminated paths; AT_FDCWD resolves them like rename(2).
    let r = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            ca.as_ptr(),
            libc::AT_FDCWD,
            cb.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if r != 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(
            e.kind(),
            format!("exchanging {} and {}: {e}", a.display(), b.display()),
        ));
    }
    Ok(())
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
pub fn view(
    dir: &Path,
    store: &Store,
    jobs: &BTreeMap<String, BTreeMap<String, Oh>>,
) -> io::Result<ResultsUpdate> {
    let mut upd = ResultsUpdate::default();
    let mut leaves = Vec::new();
    for (id, outputs) in jobs {
        for (name, oh) in outputs {
            let at = format!("{id}/{name}");
            if !store.available(oh) {
                upd.absent += 1;
                upd.missing.push(at);
                continue;
            }
            let leaf = Leaf {
                at,
                job: id.clone(),
                output: name.clone(),
            };
            leaves.push((leaf, store.link_target(oh)?));
        }
    }
    fs::create_dir_all(dir)?;
    upd.removed = clear(dir, &leaves.iter().map(|(l, _)| dir.join(&l.at)).collect())?;
    for (leaf, to) in &leaves {
        link_leaf(dir, leaf, to, true)?;
        upd.linked += 1;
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

/// Whether `name`, a directory in the project root, is a view's: `results`, `results-<…>` or
/// `results@<…>` (D-142). Not every `results*`: a user's own `results_old/` is no view.
pub fn is_view_name(name: &str) -> bool {
    name.strip_prefix(RESULTS_DIR)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '@']))
}

/// The project's views: every view directory ([`is_view_name`]) in `root` (the default view, other
/// exports' views, their `-live` and `-partial` states, snapshot views `results@<name>/`),
/// and every directory in `.xin/views/` (xin's own, D-112).
pub fn view_dirs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![];
    for (dir, wanted) in [
        (root.to_owned(), true),
        (root.join(crate::format::OWN_VIEWS), false),
    ] {
        let it = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for e in it {
            let e = e?;
            let named = !wanted || e.file_name().to_str().is_some_and(is_view_name);
            if named && e.file_type()?.is_dir() {
                dirs.push(e.path());
            }
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The project root of a store opened at `<root>/.xin/store`: `<root>`, absolute. The store
/// itself is not resolved: in a clone it is a symlink to the project's store, and the root is
/// the clone (D-68).
pub fn project_root(store: &Path) -> Option<PathBuf> {
    let xin = store.parent()?;
    if store.file_name()? != "store" || xin.file_name().is_some_and(|n| n != ".xin") {
        return None;
    }
    let xin = fs::canonicalize(if xin.as_os_str().is_empty() {
        Path::new(".")
    } else {
        xin
    })
    .ok()?;
    (xin.file_name()? == ".xin")
        .then(|| xin.parent().map(PathBuf::from))
        .flatten()
}

/// What [`repair_views`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Repaired {
    /// Broken links pointed at their target again.
    pub fixed: usize,
    /// Broken links whose target wasn't found: the next build of their view rewrites them.
    pub left: Vec<PathBuf>,
}

/// After the project (or a store) moved, point the views' broken relative links at their
/// targets again (D-138). A link into a store names its object (`…/o/<sh>/<hex>`): it is
/// found in `stores`, in order. A link to referenced data names no object: it is the one of
/// `references` (absolute, as the project store records them) whose path ends as the link's
/// does, if exactly one that exists does. Links that resolve, and absolute ones, aren't touched.
pub fn repair_views(
    root: &Path,
    stores: &[&Store],
    references: &[PathBuf],
) -> io::Result<Repaired> {
    let mut out = Repaired::default();
    let mut links = Vec::new();
    for d in view_dirs(root)? {
        collect_links(&d, &mut links)?;
    }
    for link in links {
        let target = fs::read_link(&link)?;
        if target.is_absolute() || fs::metadata(&link).is_ok() {
            continue;
        }
        let to = match object_of(&target) {
            Some(oh) => stores
                .iter()
                .find(|s| s.available(&oh))
                .and_then(|s| s.link_target(&oh).ok()),
            None => {
                let tail: PathBuf = target
                    .components()
                    .skip_while(|c| matches!(c, Component::ParentDir | Component::CurDir))
                    .collect();
                let mut found = references
                    .iter()
                    .filter(|p| !tail.as_os_str().is_empty() && p.ends_with(&tail) && p.exists());
                match (found.next(), found.next()) {
                    (Some(p), None) => fs::canonicalize(p).ok(),
                    _ => None,
                }
            }
        };
        let Some(to) = to else {
            out.left.push(link);
            continue;
        };
        let parent = fs::canonicalize(link.parent().expect("below a view"))?;
        remove_link(&link)?;
        fs_err::os::unix::fs::symlink(relative_to(&to, &parent), &link)?;
        out.fixed += 1;
    }
    Ok(out)
}

/// The objects the project's views link to (GC roots, D-41, D-55).
pub fn linked_objects(root: &Path) -> io::Result<Vec<Oh>> {
    let mut links = Vec::new();
    for d in view_dirs(root)? {
        collect_links(&d, &mut links)?;
    }
    let mut out = Vec::new();
    for l in links {
        if let Some(oh) = object_of(&fs::read_link(&l)?) {
            out.push(oh);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The object a path into a store points into: `…/o/<sh>/<hex>[/…]`, the last `o` followed
/// by a shard and a hash.
pub fn object_of(path: &Path) -> Option<Oh> {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (0..parts.len().saturating_sub(2)).rev().find_map(|i| {
        (parts[i] == "o" && parts[i + 2].starts_with(&parts[i + 1]))
            .then(|| Digest::from_hex(&parts[i + 2]).ok().map(Oh::new))
            .flatten()
    })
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

/// Remove empty directories below `dir`, but not `dir` itself. Never files.
fn remove_empty_below(dir: &Path) -> io::Result<()> {
    let it = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in it {
        let e = e?;
        if e.file_type()?.is_dir() {
            remove_empty_dirs(&e.path())?;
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
    fn project_root_of_a_clone_is_the_clone() {
        // D-68: `.xin/store` is a symlink to the project's store; its root is not followed.
        let tmp = tempfile::tempdir().unwrap();
        let (p, c) = (tmp.path().join("p"), tmp.path().join("p/branch"));
        fs::create_dir_all(p.join(".xin/store")).unwrap();
        fs::create_dir_all(c.join(".xin")).unwrap();
        fs_err::os::unix::fs::symlink("../../.xin/store", c.join(".xin/store")).unwrap();
        let canon = |x: &Path| fs::canonicalize(x).unwrap();
        assert_eq!(project_root(&c.join(".xin/store")), Some(canon(&c)));
        assert_eq!(project_root(&p.join(".xin/store")), Some(canon(&p)));
        assert_eq!(project_root(&p.join(".xin")), None);
    }

    /// D-112: xin's own views are in `.xin/views/`, roots like the user's.
    #[test]
    fn views_are_the_users_and_xins_own() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in [
            "results",
            "results-qc",
            ".xin/views/xin-ifd",
            ".xin/views/xin-editor-partial",
            ".xin/store",
            "data",
            "results_old",
            "resultsets",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let got: Vec<String> = view_dirs(root)
            .unwrap()
            .iter()
            .map(|d| d.strip_prefix(root).unwrap().display().to_string())
            .collect();
        assert_eq!(
            got,
            [
                ".xin/views/xin-editor-partial",
                ".xin/views/xin-ifd",
                "results",
                "results-qc"
            ]
        );
        assert_eq!(crate::format::view_name("xin-ifd"), ".xin/views/xin-ifd");
        assert_eq!(
            crate::format::view_name("xin-editor"),
            ".xin/views/xin-editor"
        );
        assert_eq!(crate::format::view_name("qc"), "results-qc");
        assert_eq!(crate::format::view_name("default"), "results");
    }

    /// D-142: only `results`, `results-…` and `results@…` are views.
    #[test]
    fn view_names() {
        for n in ["results", "results-qc", "results-adhoc-live", "results@v1"] {
            assert!(is_view_name(n), "{n}");
        }
        for n in [
            "results_old",
            "resultsets",
            "results.bak",
            "my-results",
            "xin-results",
        ] {
            assert!(!is_view_name(n), "{n}");
        }
    }

    /// D-138: after a move, broken links into a store outside the project and to referenced
    /// data are pointed at their targets again; what resolves is left alone.
    #[test]
    fn repair_views_after_a_move() {
        let tmp = tempfile::tempdir().unwrap();
        let t = fs::canonicalize(tmp.path()).unwrap();
        let (old, new) = (t.join("a/proj"), t.join("b/deeper/proj"));
        let store = Store::init(&t.join("disk/store"), Default::default()).unwrap();
        fs::create_dir_all(t.join("raw/run7")).unwrap();
        fs::write(t.join("raw/run7/r.fq"), "reads").unwrap();
        fs::create_dir_all(old.join("data")).unwrap();
        fs::write(old.join("data/a.tsv"), "a").unwrap();
        let (oh, _) = store.ingest_from(&old.join("data/a.tsv"), &[]).unwrap();
        let obj = fs::canonicalize(store.object_path(&oh)).unwrap();

        // The views as a build at `old` made them: relative links from there.
        let view = old.join("results");
        fs::create_dir_all(view.join("data")).unwrap();
        let link = |at: &str, to: &Path| {
            let l = view.join(at);
            let rel = relative_to(to, &fs::canonicalize(l.parent().unwrap()).unwrap());
            fs_err::os::unix::fs::symlink(rel, l).unwrap();
        };
        link("data/a.tsv", &obj);
        link("run7", &t.join("raw/run7"));
        link("local", &old.join("data/a.tsv"));
        fs_err::os::unix::fs::symlink("../nowhere/o/ab/cd", view.join("lost")).unwrap();
        fs_err::os::unix::fs::symlink("/nix/store/x-gone", view.join("nix")).unwrap();

        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::rename(&old, &new).unwrap();
        let view = new.join("results");
        assert!(
            fs::metadata(view.join("data/a.tsv")).is_err(),
            "broken by the move"
        );

        let refs = [t.join("raw/run7"), t.join("raw/other")];
        let r = repair_views(&new, &[&store], &refs).unwrap();
        assert_eq!(r.fixed, 2);
        assert_eq!(r.left, [view.join("lost")]);
        assert_eq!(fs::read_to_string(view.join("data/a.tsv")).unwrap(), "a");
        assert_eq!(fs::read_to_string(view.join("run7/r.fq")).unwrap(), "reads");
        // Inside the project: it moved along, and stays as it was.
        assert_eq!(
            fs::read_link(view.join("local")).unwrap(),
            Path::new("../data/a.tsv")
        );
        assert_eq!(
            fs::read_link(view.join("nix")).unwrap(),
            Path::new("/nix/store/x-gone")
        );
        // Nothing more to do the second time.
        let again = repair_views(&new, &[&store], &refs).unwrap();
        assert_eq!(again.fixed, 0);
    }

    /// A view made in a directory that has another one: what was a link is now a directory, or
    /// the other way round. Nothing is made inside the object the old link led to.
    #[test]
    fn a_view_replaces_another_of_a_different_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let t = fs::canonicalize(tmp.path()).unwrap();
        let store = Store::init(&t.join(".xin/store"), Default::default()).unwrap();
        let object = |name: &str| {
            let p = t.join(name);
            fs::create_dir(&p).unwrap();
            fs::write(p.join("text"), name).unwrap();
            store.ingest_from(&p, &[]).unwrap().0
        };
        let (x, y) = (object("x"), object("y"));
        let job = |id: &str, output: &str, oh| {
            let outputs = BTreeMap::from([(output.to_owned(), oh)]);
            BTreeMap::from([(id.to_owned(), outputs)])
        };
        let read = |p: PathBuf| fs::read_to_string(p.join("text")).unwrap();
        let (flat, deep) = (job("a", "b", x), job("a/b", "out", y));

        let dir = t.join("by-job");
        view(&dir, &store, &flat).unwrap();
        assert_eq!(read(dir.join("a/b")), "x");
        let upd = view(&dir, &store, &deep).unwrap();
        assert_eq!((upd.linked, upd.removed), (1, 1));
        assert_eq!(read(dir.join("a/b/out")), "y");
        assert_eq!(view(&dir, &store, &flat).unwrap().linked, 1);
        assert_eq!(read(dir.join("a/b")), "x");

        let dir = t.join("by-leaf");
        let show = |jobs: &BTreeMap<String, BTreeMap<String, Oh>>, at: &str| {
            let (id, outputs) = jobs.first_key_value().unwrap();
            let leaf = Leaf {
                at: at.into(),
                job: id.clone(),
                output: outputs.keys().next().unwrap().clone(),
            };
            let values = BTreeMap::from([(id.clone(), Ok(JobValue::Outputs(outputs.clone())))]);
            assemble(&dir, &store, &[leaf], &values)
        };
        show(&flat, "qc").unwrap();
        show(&deep, "qc/plots").unwrap();
        assert_eq!(read(dir.join("qc/plots")), "y");
        show(&flat, "qc").unwrap();
        assert_eq!(read(dir.join("qc")), "x");

        // An old link to referenced data (the user's own directory): nothing is put in there.
        let data = t.join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("text"), "data").unwrap();
        let Ok((reference, _)) = store.reference(&data, None, None).unwrap() else {
            panic!()
        };
        show(&job("a", "b", reference), "qc").unwrap();
        assert_eq!(read(dir.join("qc")), "data");
        show(&deep, "qc/plots").unwrap();
        assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
        assert_eq!(read(dir.join("qc/plots")), "y");
        show(&flat, "qc").unwrap();

        // Both at once can't be: the second is refused.
        let both = flat.iter().chain(&deep);
        let both = both.map(|(k, v)| (k.clone(), v.clone())).collect();
        let e = view(&t.join("both"), &store, &both).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{e}");

        // Someone's file is never replaced, and what is around it stays.
        fs::remove_file(dir.join("qc")).unwrap();
        fs::create_dir(dir.join("qc")).unwrap();
        fs::write(dir.join("qc/notes"), "mine").unwrap();
        assert!(show(&flat, "qc").is_err());
        assert_eq!(fs::read_to_string(dir.join("qc/notes")).unwrap(), "mine");
    }

    /// An error other than "not there" is one; a view that isn't there is empty.
    #[test]
    fn a_view_that_cant_be_read_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        assert_eq!(remove_view(&t.join("none")).unwrap(), 0);
        fs::write(t.join("file"), "").unwrap();
        assert!(remove_view(&t.join("file")).is_err());
        assert!(remove_view(&t.join("file/below")).is_err());
        assert!(remove_link(&t.join("file/below")).is_err());
        assert!(remove_link(&t.join("file")).is_err());
        assert!(remove_link(&t.join("none")).is_ok());
        assert!(remove_empty_below(&t.join("file")).is_err());
        assert!(remove_empty_below(&t.join("none")).is_ok());
        assert!(remove_empty_dirs(&t.join("file")).is_err());
        assert!(view_dirs(&t.join("file")).is_err());
        assert!(view_dirs(&t.join("none")).unwrap().is_empty());
        fs::create_dir(t.join("from")).unwrap();
        assert!(install(&t.join("from"), &t.join("file/below")).is_err());
        // Empty directories go, files and what they are in stay, and so does the directory.
        fs::create_dir_all(t.join("view/a/b")).unwrap();
        fs::create_dir_all(t.join("view/c")).unwrap();
        fs::write(t.join("view/c/mine"), "").unwrap();
        remove_empty_below(&t.join("view")).unwrap();
        assert!(!t.join("view/a").exists() && t.join("view/c/mine").exists());
    }

    #[test]
    fn the_object_of_a_path() {
        let hex = "ab".repeat(32);
        let oh = Some(Oh::new(Digest::from_hex(&hex).unwrap()));
        let of = |p: String| object_of(Path::new(&p));
        assert_eq!(of(format!("../.xin/store/o/ab/{hex}")), oh);
        assert_eq!(of(format!("/o/x/o/ab/{hex}/sub/file")), oh);
        for no in [
            format!("/s/o/cd/{hex}"),
            format!("/s/m/ab/{hex}"),
            "/s/o/ab/abc".into(),
            "/s/o/ab".into(),
            String::new(),
        ] {
            assert_eq!(of(no.clone()), None, "{no}");
        }
    }

    #[test]
    fn relative_paths() {
        let r = relative_to(
            Path::new("/p/.xin/store/o/ab/abcd"),
            Path::new("/p/results/align/s1"),
        );
        assert_eq!(r, Path::new("../../../.xin/store/o/ab/abcd"));
        assert_eq!(
            relative_to(Path::new("/a/b"), Path::new("/a")),
            Path::new("b")
        );
    }
}
