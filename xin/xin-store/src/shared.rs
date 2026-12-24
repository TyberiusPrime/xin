//! Shared stores (§6.2, D-42): a project's attached stores, the roots a project
//! registers in them, temp roots of running processes, and glueing objects of an
//! attached store into the project store.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::canon::Value;
use crate::codec::{CanonBytes, from_slice, to_value};
use crate::hash::{Digest, Ih, Oh};
use crate::nix::{ImportMode, NixPath};
use crate::place::{Content, Opts, place_atomically_overwrite, sibling_tmp};
use crate::report::{Pass, Report, passed};
use crate::store::{Result, Store, StoreError, V1, hostname, unix_now};

/// Temp roots, in a lease's directory `tmp/<lease>/`.
const TEMP_ROOTS: &str = "roots";

/// A project's root in a shared store is `roots/<project>.json`, plus the objects glued since
/// it was last refreshed, `roots/<project>.add` (one per line), both under an `flock` on
/// `roots/<project>.lock`: exclusive to change them, shared to read them (D-152).
const ROOT_JOURNAL: &str = "add";
const ROOT_LOCK: &str = "lock";

/// A store a project uses besides its own, as the graph's `stores` declares it (D-42).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    /// If given, the store at `path` must have this `store_id`.
    pub store_id: Option<String>,
    pub path: PathBuf,
}

fn corrupt(path: &Path, why: impl Into<String>) -> StoreError {
    StoreError::Corrupt {
        path: path.to_owned(),
        why: why.into(),
    }
}

/// Open a project's other stores, in lookup order (D-12). A missing store or one with
/// another id is an error, never a silent search (D-27); so is declaring the project
/// store itself or one store twice.
pub fn open_attached(project: &Store, list: &[Attachment]) -> Result<Vec<(String, Store)>> {
    open_attached_as(project, list, false)
}

/// [`open_attached`] without leases ([`Store::open_unleased`]): to read only, leaving no
/// trace in them (a dry run, D-147).
pub fn open_attached_unleased(
    project: &Store,
    list: &[Attachment],
) -> Result<Vec<(String, Store)>> {
    open_attached_as(project, list, true)
}

fn open_attached_as(
    project: &Store,
    list: &[Attachment],
    unleased: bool,
) -> Result<Vec<(String, Store)>> {
    let open = |a: &Attachment| {
        let id = a.store_id.as_deref();
        if unleased {
            Store::open_unleased(&a.path, id)
        } else {
            Store::open(&a.path, id)
        }
    };
    let mut out: Vec<(String, Store)> = Vec::new();
    for a in list {
        let s = open(a).map_err(|e| match e.current_context() {
            StoreError::NotAStore(p) => {
                let at = crate::lexical(p);
                let what = if fs::symlink_metadata(p).is_err() {
                    "nothing is there"
                } else {
                    "what is there is not a xin store"
                };
                let why = format!(
                    "store {name:?} is not at {at}: {what} (moved, or its disk not mounted?). \
                     If it moved, change its path in xin.project.store({name:?}, …) in the program, \
                     then run `xin store attach`",
                    name = a.name,
                    at = at.display(),
                );
                e.change_context(StoreError::Invalid(why))
            }
            _ => e,
        })?;
        let id = &s.header().store_id;
        if *id == project.header().store_id {
            return Err(Report::new(StoreError::Invalid(format!(
                "store {:?} is the project store itself",
                a.name
            ))));
        }
        if let Some((other, _)) = out.iter().find(|(_, o)| o.header().store_id == *id) {
            return Err(Report::new(StoreError::Invalid(format!(
                "stores {other:?} and {:?} are the same store ({id}) at different paths; \
                 declare both with the same path to use the two names for it",
                a.name
            ))));
        }
        out.push((a.name.clone(), s));
    }
    Ok(out)
}

/// What [`Store::lookup_attached`] found.
#[derive(Debug)]
pub enum AttachedHit {
    /// Glued in from the attached store `from`.
    Glued {
        from: String,
        outputs: BTreeMap<String, Oh>,
    },
    /// The first store with a realisation has conflicting claims for it.
    Blocked,
    /// A realisation that fits, in `from`, but no attached store has all its outputs (with
    /// their closure): its outputs are known, their bytes are not here (D-146). Nothing is
    /// glued.
    Known {
        from: String,
        outputs: BTreeMap<String, Oh>,
    },
    Miss,
}

/// A project's root in a shared store: `roots/<project id>.json` (D-42).
#[serde_as]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRoot {
    /// The `store_id` of the project store.
    pub project: String,
    /// The project root, a hint for humans.
    #[serde_as(as = "CanonBytes")]
    pub path: Vec<u8>,
    pub host: String,
    pub uid: i64,
    /// Unix seconds of the last refresh.
    pub updated: i64,
    pub objects: BTreeSet<Oh>,
}

impl ProjectRoot {
    fn read(path: &Path) -> Result<Self> {
        let rec: V1<ProjectRoot> =
            from_slice(&fs::read(path).pass()?).map_err(|e| corrupt(path, e.to_string()))?;
        if rec.v != 1 {
            return Err(Report::new(corrupt(path, "unsupported version")));
        }
        Ok(rec.rec)
    }
}

/// Project ids are store ids (UUIDs); refuse anything that could leave `roots/`.
fn check_project_id(id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(Report::new(StoreError::Invalid(format!(
            "bad project id {id:?}"
        ))));
    }
    Ok(())
}

impl Store {
    fn project_root_path(&self, project: &str) -> PathBuf {
        self.root().join("roots").join(format!("{project}.json"))
    }

    fn project_root_file(&self, project: &str, ext: &str) -> PathBuf {
        self.root().join("roots").join(format!("{project}.{ext}"))
    }

    /// Lock a project's root here (D-152): exclusive to change it, shared to read it. The
    /// kernel releases the lock if the process dies. Read-only is enough to lock, so a lock
    /// file another user made serves too.
    fn lock_project_root(&self, project: &str, exclusive: bool) -> Result<fs::File> {
        check_project_id(project)?;
        let path = self.project_root_file(project, ROOT_LOCK);
        let f = match fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.ensure_dirs(&self.root().join("roots"))?;
                // Made read-only: whoever loses the race to make it (another thread of
                // ours too) opens the winner's file, which it couldn't open for writing.
                let made = fs::OpenOptions::new()
                    .append(true)
                    .create_new(true)
                    .mode(self.header().read.file_mode())
                    .open(&path);
                match made {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        fs::File::open(&path).pass()?
                    }
                    Err(e) => return Err(passed(e)),
                }
            }
            Err(e) => return Err(passed(e)),
        };
        let op = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        crate::store::flock(&f, &path, op).pass()?;
        Ok(f)
    }

    /// The objects glued since the project's root was last refreshed (its journal).
    fn root_journal(&self, project: &str) -> Result<BTreeSet<Oh>> {
        let data = match fs::read(self.project_root_file(project, ROOT_JOURNAL)) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            Err(e) => return Err(passed(e)),
        };
        Ok(data
            .split(|b| *b == b'\n')
            .filter_map(|l| Oh::parse(&String::from_utf8_lossy(l)).ok())
            .collect())
    }

    /// The project roots registered in this store, by project id: each one's file and the
    /// objects glued since (D-152).
    pub fn project_roots(&self) -> Result<Vec<ProjectRoot>> {
        let mut out = Vec::new();
        let it = match fs::read_dir(self.root().join("roots")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        let mut ids = BTreeSet::new();
        for e in it {
            let e = e.pass()?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !e.file_type().pass()?.is_file() {
                continue;
            }
            let id = name
                .strip_suffix(".json")
                .or_else(|| name.strip_suffix(&format!(".{ROOT_JOURNAL}")));
            if let Some(id) = id.filter(|id| check_project_id(id).is_ok()) {
                ids.insert(id.to_owned());
            }
        }
        for id in ids {
            // Read under the lock; a reader who can't make the lock file reads without it
            // (no process of that project has glued anything since it was made).
            let _lock = match self.lock_project_root(&id, false) {
                Ok(l) => Some(l),
                Err(e)
                    if crate::report::io_kind(&e) == Some(io::ErrorKind::PermissionDenied)
                        || matches!(e.current_context(), StoreError::ReadOnly) =>
                {
                    None
                }
                Err(e) => return Err(e),
            };
            let journal = self.root_journal(&id)?;
            let mut root = match ProjectRoot::read(&self.project_root_path(&id)) {
                Ok(r) => r,
                Err(e) if crate::report::io_kind(&e) == Some(io::ErrorKind::NotFound) => {
                    if journal.is_empty() {
                        continue;
                    }
                    // Glued before the root file was written (it is written first): honoured.
                    ProjectRoot {
                        project: id.clone(),
                        path: Vec::new(),
                        host: String::new(),
                        uid: -1,
                        updated: 0,
                        objects: BTreeSet::new(),
                    }
                }
                Err(e) => return Err(e),
            };
            root.objects.extend(journal);
            out.push(root);
        }
        Ok(out)
    }

    /// Write (replace) a project's root, and drop its journal: the root says it all now.
    /// Needs a lease.
    pub fn set_project_root(&self, root: &ProjectRoot) -> Result<()> {
        let _lock = self.lock_project_root(&root.project, true)?;
        self.write_project_root(root)
    }

    /// [`Store::set_project_root`], the root's lock held.
    fn write_project_root(&self, root: &ProjectRoot) -> Result<()> {
        let bytes = to_value(&V1 { v: 1, rec: root }).pass()?.pretty();
        self.put_replace(
            &self.project_root_path(&root.project),
            &bytes,
            self.file_opts(),
        )?;
        remove_if_there(&self.project_root_file(&root.project, ROOT_JOURNAL))
    }

    /// Remove a project's root (`xin store unroot`, `xin store detach`). Its objects
    /// become collectable. Returns whether there was one.
    pub fn remove_project_root(&self, project: &str) -> Result<bool> {
        let _lock = self.lock_project_root(project, true)?;
        self.drop_project_root(project)
    }

    /// [`Store::remove_project_root`], the root's lock held.
    fn drop_project_root(&self, project: &str) -> Result<bool> {
        let had_journal = self.project_root_file(project, ROOT_JOURNAL).exists();
        remove_if_there(&self.project_root_file(project, ROOT_JOURNAL))?;
        match fs::remove_file(self.project_root_path(project)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(had_journal),
            Err(e) => Err(passed(e)),
        }
    }

    /// Add `objects` to the root of the project store `project` here, before stubs to them
    /// are made (D-152): whatever happens to that process, its stubs are rooted. The caller
    /// holds the root's lock. Appended to the root's journal; the next refresh folds it in.
    fn add_to_project_root(&self, project: &Store, objects: &[Oh]) -> Result<()> {
        let id = project.root_id();
        let file = self.project_root_path(&id);
        if !file.exists() {
            // A root file first: GC reports a project's roots by it (path, host, user).
            let hint = project.root().parent().and_then(Path::parent);
            self.write_project_root(&ProjectRoot {
                project: id.clone(),
                path: hint
                    .unwrap_or(project.root())
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
                host: hostname(),
                uid: i64::from(unsafe { libc::getuid() }),
                updated: unix_now(),
                objects: BTreeSet::new(),
            })?;
        }
        // On a line of its own, also if the one before was cut short (a full disk, a crash).
        let mut lines = vec![b'\n'];
        for oh in objects {
            lines.extend_from_slice(oh.to_string().as_bytes());
            lines.push(b'\n');
        }
        let journal = self.project_root_file(&id, ROOT_JOURNAL);
        let opened = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(self.header().read.file_mode() | 0o200)
            .open(&journal);
        match opened {
            Ok(mut f) => {
                f.write_all(&lines).pass()?;
                f.sync_data().pass()
            }
            // Another user of the project made it: replace it with a copy of ours.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                let mut all = fs::read(&journal).pass()?;
                all.extend_from_slice(&lines);
                let opts = Opts::mode(self.header().read.file_mode() | 0o200);
                self.put_replace(&journal, &all, opts)
            }
            Err(e) => Err(passed(e)),
        }
    }

    /// Record temp roots before using these objects, then wait for a running GC
    /// (D-42). Afterwards, an object that is still committed stays until our lease ends.
    /// Only shared stores need this (a project store's GC is exclusive); without a lease
    /// we can't protect anything.
    pub fn protect(&self, ohs: impl IntoIterator<Item = Oh>) -> Result<()> {
        self.protect_strings(ohs.into_iter().map(|o| o.to_string()))
    }

    /// [`Store::protect`] for Nix paths: their import records and roots stay.
    pub fn protect_nix<'a>(&self, paths: impl IntoIterator<Item = &'a NixPath>) -> Result<()> {
        self.protect_strings(paths.into_iter().map(|p| p.as_str().to_owned()))
    }

    fn protect_strings(&self, roots: impl Iterator<Item = String>) -> Result<()> {
        if !self.header().shared {
            return Ok(());
        }
        let Some(dir) = self.lease().map(|x| x.tmp()).ok() else {
            return Ok(());
        };
        let roots: BTreeSet<String> = roots.collect();
        let mut done = self.protected.lock().expect("not poisoned");
        let mut lines = Vec::new();
        for r in roots.iter().filter(|r| !done.contains_key(*r)) {
            lines.extend_from_slice(r.as_bytes());
            lines.push(b'\n');
        }
        if !lines.is_empty() {
            // Only we write this file.
            let mut f = fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o640)
                .open(dir.join(TEMP_ROOTS))
                .pass()?;
            let before = f.metadata().pass()?.len();
            if let Err(e) = f.write_all(&lines).and_then(|()| f.sync_data()) {
                // No torn line for the next attempt to append to.
                let _ = f.set_len(before);
                return Err(passed(e));
            }
            for r in &roots {
                done.entry(r.clone()).or_insert(false);
            }
        }
        // Written, but perhaps after a running GC read it: safe once no GC runs. Another
        // thread may have written it and still wait, so we wait for its roots too.
        if roots.iter().all(|r| done[r]) {
            return Ok(());
        }
        drop(done);
        crate::gc::wait_for_gc(self.root());
        let mut done = self.protected.lock().expect("not poisoned");
        for r in roots {
            done.insert(r, true);
        }
        Ok(())
    }

    /// The temp roots of every other lease: objects and Nix paths. (Our own are what
    /// we committed; a GC uses nothing.)
    pub(crate) fn temp_roots(&self) -> Result<(BTreeSet<Oh>, BTreeSet<NixPath>)> {
        let (mut objects, mut nix) = (BTreeSet::new(), BTreeSet::new());
        let it = match fs::read_dir(self.root().join("roots/tmp")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((objects, nix)),
            Err(e) => return Err(passed(e)),
        };
        for e in it {
            let dir = self.root().join("tmp").join(e.pass()?.file_name());
            if Some(dir.as_path()) == self.lease().map(|x| x.tmp()).ok() {
                continue;
            }
            let file = dir.join(TEMP_ROOTS);
            let data = match fs::read(&file) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(passed(e)),
            };
            for line in data.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                let line = String::from_utf8_lossy(line);
                if let Ok(id) = Oh::parse(&line) {
                    objects.insert(id);
                } else if let Ok(p) = NixPath::new(&line) {
                    nix.insert(p);
                }
                // A torn last line (the writer is mid-append) is skipped: that writer
                // checks for our lock after its write completes, and waits for us.
            }
        }
        Ok((objects, nix))
    }

    /// Glue `outputs` of `shared` into this (project) store (D-10, D-42): protect them in
    /// `shared`, then add a stub for every object of their runtime closure and copy the
    /// import records of its Nix closure. Returns false (and glues nothing) if an output
    /// is no longer in `shared`.
    pub fn glue_closure(&self, shared: &Store, outputs: &[Oh]) -> Result<bool> {
        shared.protect(outputs.iter().copied())?;
        if !outputs.iter().all(|o| shared.has_object(o)) {
            return Ok(false);
        }
        // GC closes temp roots over `refs`, so the closure is protected too.
        let mut todo: Vec<Oh> = outputs.to_vec();
        let mut seen = BTreeSet::new();
        while !todo.is_empty() {
            let closure = shared.closure(std::mem::take(&mut todo))?;
            let mut nix = BTreeSet::new();
            for oh in &closure {
                nix.extend(shared.nix_refs(oh)?);
            }
            let stubs: Vec<Oh> = closure
                .iter()
                .filter(|oh| seen.insert(**oh) && !self.has_object(oh))
                .copied()
                .collect();
            self.glue_rooted(shared, &stubs)?;
            for p in shared.nix_closure(nix)? {
                let Some(rec) = shared.nix_import(&p)? else {
                    continue;
                };
                if let ImportMode::Copied(oh) = &rec.mode
                    && !seen.contains(oh)
                {
                    shared.protect([*oh])?;
                    todo.push(*oh);
                }
                if self.nix_import(&p)?.is_none() {
                    self.put_nix_import(&rec)?;
                }
            }
        }
        Ok(true)
    }

    /// This project store's id as a root in a shared store. A clone registers on its own
    /// (D-68), so it doesn't replace the project's root.
    /// The id this project store (or clone of it, D-68) has in shared stores' project roots.
    pub fn root_id(&self) -> String {
        match self.worktree() {
            Some(wt) => format!("{}-{wt}", self.header().store_id),
            None => self.header().store_id.clone(),
        }
    }

    /// Stubs into `shared` for `ohs` (committed there, and protected), each rooted there
    /// before it is made, under the root's lock (D-152). An existing stub is rooted again: it
    /// may be one a process left without refreshing the root. A shared store we can't write
    /// to gets no root, as [`Store::refresh_root_in`] skips it.
    fn glue_rooted(&self, shared: &Store, ohs: &[Oh]) -> Result<()> {
        if ohs.is_empty() {
            return Ok(());
        }
        let _lock = if shared.writable() {
            let lock = shared.lock_project_root(&self.root_id(), true)?;
            shared.add_to_project_root(self, ohs)?;
            Some(lock)
        } else {
            None
        };
        for oh in ohs {
            if !self.is_glue(oh) {
                self.add_glue(oh, shared)?;
            } else if self.glue_store_root(oh).is_none() {
                // A stub into a store that moved: point it at `shared`, which has the object,
                // as `xin store attach` would (D-42).
                self.repoint_stub(oh, shared)?;
            }
        }
        Ok(())
    }

    /// Replace the stub of `oh` (atomically) by one into `other`, which has the object.
    fn repoint_stub(&self, oh: &Oh, other: &Store) -> Result<()> {
        let link = self.object_path(oh);
        let target = fs::canonicalize(other.object_path(oh)).pass()?;
        place_atomically_overwrite(
            &sibling_tmp(&link),
            &link,
            Content::Symlink(&target),
            Opts::default(),
        )
        .pass()
    }

    /// Look `ih` up in the attached stores, in order (D-12, D-42), after a miss in this
    /// one. The first realisation there decides: a conflicted claim blocks (D-22); one whose
    /// outputs `fit` and are all present is glued in (its runtime closure, [`Self::glue_closure`]).
    /// If no store has the outputs of a fitting realisation, the first such is
    /// [`AttachedHit::Known`]: an attached store after its own GC (D-146).
    /// The caller copies the recipe. The realisation itself is not copied: the project asks again
    /// next time, which costs one lookup.
    pub fn lookup_attached(
        &self,
        attached: &[(String, Store)],
        ih: &Ih,
        fit: impl Fn(&BTreeMap<String, Oh>) -> bool,
    ) -> Result<AttachedHit> {
        let mut known = None;
        for (name, other) in attached {
            let Some(r) = other.lookup(ih)? else { continue };
            if r.conflicted {
                return Ok(known.unwrap_or(AttachedHit::Blocked));
            }
            if !fit(&r.outputs) {
                continue;
            }
            let outs: Vec<Oh> = r.outputs.values().copied().collect();
            if self.glue_closure(other, &outs)? {
                return Ok(AttachedHit::Glued {
                    from: name.clone(),
                    outputs: r.outputs,
                });
            }
            known.get_or_insert(AttachedHit::Known {
                from: name.clone(),
                outputs: r.outputs,
            });
        }
        Ok(known.unwrap_or(AttachedHit::Miss))
    }

    /// Glue `oh` in from the first attached store that has it (D-42). Returns that store's name.
    pub fn glue_from_attached(
        &self,
        attached: &[(String, Store)],
        oh: &Oh,
    ) -> Result<Option<String>> {
        for (name, other) in attached {
            if other.has_object(oh) && self.glue_closure(other, &[*oh])? {
                return Ok(Some(name.clone()));
            }
        }
        Ok(None)
    }

    /// Copy `ohs` and their runtime closure from `from` into this store, references first
    /// (D-10, D-43): what a placed build's outputs reference must be here before they can be
    /// committed. Each copy is sealed here again and must hash the same. The Nix paths they
    /// reference must already be imported here. Returns how many objects were copied.
    pub fn copy_closure_from(
        &self,
        from: &Store,
        ohs: impl IntoIterator<Item = Oh>,
    ) -> Result<usize> {
        fn copy(to: &Store, from: &Store, oh: Oh, done: &mut BTreeSet<Oh>) -> Result<usize> {
            if !done.insert(oh) {
                return Ok(0);
            }
            to.protect([oh])?;
            if to.has_object(&oh) {
                return Ok(0);
            }
            let refs = from.refs(&oh)?;
            let mut n = 0;
            for r in &refs {
                n += copy(to, from, *r, done)?;
            }
            let st = to.stage()?;
            from.copy_content(&oh, &st.payload())?;
            let scan = crate::seal::ScanSpec {
                candidates: refs.iter().map(|r| r.digest).collect(),
                nix: from
                    .nix_refs(&oh)?
                    .into_iter()
                    .map(|p| (p.hash_part(), p))
                    .collect(),
                forbidden: Vec::new(),
            };
            let got = to.commit(&st, &scan)?.oh;
            if got != oh {
                return Err(Report::new(StoreError::Invalid(format!(
                    "{oh} copied into {} hashes as {got}",
                    to.root().display()
                ))));
            }
            Ok(n + 1)
        }
        let mut done = BTreeSet::new();
        let mut n = 0;
        for oh in ohs {
            n += copy(self, from, oh, &mut done)?;
        }
        Ok(n)
    }

    /// Replace this store's copy of `oh` (a real object, or a stub into another store) with
    /// a glue stub into `other`, which has it (D-43). The caller must have this store to
    /// itself ([`Store::lock_exclusive`]): for a moment the object is missing. Returns
    /// whether anything changed.
    pub fn replace_with_glue(&self, oh: &Oh, other: &Store) -> Result<bool> {
        other.protect([*oh])?;
        if !other.has_object(oh) {
            return Err(Report::new(StoreError::MissingRef(*oh)));
        }
        let target = fs::canonicalize(other.object_path(oh)).pass()?;
        if self.is_glue(oh) && fs::canonicalize(self.object_path(oh)).ok() == Some(target.clone()) {
            return Ok(false);
        }
        let link = self.object_path(oh);
        // Rooted there first (D-152).
        let _lock = if other.writable() {
            let lock = other.lock_project_root(&self.root_id(), true)?;
            other.add_to_project_root(self, &[*oh])?;
            Some(lock)
        } else {
            None
        };
        // A real object: manifest first, then the object to the trash (§6.2), then the stub
        // in its place.
        let replaces_object = !self.is_glue(oh);
        if replaces_object {
            self.trash_with_manifest(oh)?;
        }
        let content = Content::Symlink(&target);
        place_atomically_overwrite(&sibling_tmp(&link), &link, content, Opts::default()).pass()?;
        if replaces_object {
            self.sweep_trash();
        }
        Ok(true)
    }

    /// Where the recipe of `ih` is (`d/`).
    pub fn recipe_path(&self, ih: &Ih) -> std::path::PathBuf {
        self.root()
            .join("d")
            .join(format!("{}.json", ih.digest.sharded_path()))
    }

    /// The recipe of `ih` (`d/`), if this store has it.
    pub fn recipe(&self, ih: &Ih) -> Result<Option<Value>> {
        let path = self.recipe_path(ih);
        match fs::read(&path) {
            Ok(data) => match Value::decode_lenient(&data) {
                Ok(v) => Ok(Some(v)),
                Err(e) => Err(Report::new(StoreError::Corrupt {
                    path,
                    why: e.to_string(),
                })),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(passed(e)),
        }
    }

    /// Every glue stub in this store (symlinks in `o/`, but not references, D-62), whether
    /// its target exists or not.
    fn glue_stubs(&self) -> Result<Vec<Oh>> {
        let mut out = Vec::new();
        let shards = match fs::read_dir(self.root().join("o")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for sh in shards {
            for e in fs::read_dir(sh.pass()?.path()).pass()? {
                let e = e.pass()?;
                if !e.file_type().pass()?.is_symlink() {
                    continue;
                }
                let Ok(d) = Digest::from_hex(&e.file_name().to_string_lossy()) else {
                    continue;
                };
                let oh = Oh::new(d);
                if !self.is_reference(&oh) {
                    out.push(oh);
                }
            }
        }
        Ok(out)
    }

    /// The glue stubs in this store that point into `other`.
    pub fn stubs_into(&self, other: &Store) -> Result<BTreeSet<Oh>> {
        let target = fs::canonicalize(other.root()).pass()?;
        Ok(self
            .glue_stubs()?
            .into_iter()
            .filter(|oh| self.glue_store_root(oh).is_some_and(|r| r == target))
            .collect())
    }

    /// Point the broken glue stubs of this store at `other`, where it has their object:
    /// after `other` moved (`xin store attach`, D-42). Objects are content-addressed, so any
    /// store that has the object is a correct target. Each stub is replaced atomically.
    /// Returns how many stubs were repointed.
    pub fn repoint_glue(&self, other: &Store) -> Result<usize> {
        let mut n = 0;
        for oh in self.glue_stubs()? {
            if self.glue_store_root(&oh).is_some() || !other.has_object(&oh) {
                continue;
            }
            // Protect it first: a GC of `other` must not take it between check and use.
            other.protect([oh])?;
            if !other.has_object(&oh) {
                continue;
            }
            // Rooted there first (D-152).
            let _lock = if other.writable() {
                let lock = other.lock_project_root(&self.root_id(), true)?;
                other.add_to_project_root(self, &[oh])?;
                Some(lock)
            } else {
                None
            };
            self.repoint_stub(&oh, other)?;
            n += 1;
        }
        Ok(n)
    }

    /// Rewrite this project store's root in `shared`: the stubs that point into it, plus
    /// `wanted`, what the project wants kept there although it has its own copy (outputs
    /// of jobs placed there, D-43), as far as `shared` has them (D-42). With nothing to
    /// root, the root is removed. Returns the number of objects rooted.
    ///
    /// The stubs are read under the root's lock, which glueing takes too (D-152): a refresh
    /// that read them earlier can't replace a root another process has added to since.
    pub fn refresh_root_in(
        &self,
        shared: &Store,
        project_root: &Path,
        wanted: &BTreeSet<Oh>,
    ) -> Result<usize> {
        let project = self.root_id();
        let _lock = shared.lock_project_root(&project, true)?;
        let mut objects = self.stubs_into(shared)?;
        objects.extend(wanted.iter().filter(|oh| shared.has_object(oh)));
        if objects.is_empty() {
            shared.drop_project_root(&project)?;
            return Ok(0);
        }
        let n = objects.len();
        shared.write_project_root(&ProjectRoot {
            project,
            path: project_root.as_os_str().as_bytes().to_vec(),
            host: hostname(),
            uid: i64::from(unsafe { libc::getuid() }),
            updated: unix_now(),
            objects,
        })?;
        Ok(n)
    }
}

/// Remove a file that may not be there.
fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(passed(e)),
    }
}
