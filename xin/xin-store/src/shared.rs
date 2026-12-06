//! Shared stores (§6.2, D-42): a project's attached stores, the roots a project
//! registers in them, temp roots of running processes, and glueing objects of an
//! attached store into the project store.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;

use crate::canon::Value;
use crate::hash::{Digest, HashKind, Id};
use crate::nix::{ImportMode, NixPath};
use crate::store::{Result, Store, StoreError, hostname, random_hex, unix_now, write_file};

/// The attachments file, in `<project>/.xin/`.
pub const STORES_FILE: &str = "stores.json";
/// Temp roots, in a lease's directory `tmp/<lease>/`.
const TEMP_ROOTS: &str = "roots";

/// One attached store: name → (store id, path hint).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub store_id: String,
    pub path: PathBuf,
}

/// `<project>/.xin/stores.json`: the project's other stores, in lookup order (D-12, D-42).
#[derive(Debug)]
pub struct Attachments {
    file: PathBuf,
    pub stores: Vec<Attachment>,
}

fn corrupt(path: &Path, why: impl Into<String>) -> StoreError {
    StoreError::Corrupt {
        path: path.to_owned(),
        why: why.into(),
    }
}

fn read_object(path: &Path) -> Result<std::collections::BTreeMap<String, Value>> {
    match Value::decode_lenient(&fs::read(path)?)? {
        Value::Object(m) => Ok(m),
        _ => Err(corrupt(path, "not an object")),
    }
}

impl Attachments {
    /// Load the attachments file; a missing file means no attached stores.
    pub fn load(file: &Path) -> Result<Self> {
        let mut a = Attachments {
            file: file.to_owned(),
            stores: Vec::new(),
        };
        let m = match read_object(file) {
            Ok(m) => m,
            Err(StoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(a),
            Err(e) => return Err(e),
        };
        if m.get("v") != Some(&Value::Int(1)) {
            return Err(corrupt(file, "unsupported version"));
        }
        let Some(Value::Array(list)) = m.get("stores") else { return Err(corrupt(file, "no stores")) };
        for e in list {
            let Value::Object(e) = e else { return Err(corrupt(file, "entry is not an object")) };
            let s = |k: &str| match e.get(k) {
                Some(Value::Str(s)) => Ok(s.clone()),
                _ => Err(corrupt(file, format!("entry without {k}"))),
            };
            let path = e.get("path").ok_or_else(|| corrupt(file, "entry without path"))?.as_bytes()?;
            a.stores.push(Attachment {
                name: s("name")?,
                store_id: s("store_id")?,
                path: PathBuf::from(std::ffi::OsStr::from_bytes(&path)),
            });
        }
        Ok(a)
    }

    pub fn save(&self) -> Result<()> {
        let list = self
            .stores
            .iter()
            .map(|a| {
                Value::object([
                    ("name", Value::str(&a.name)),
                    ("store_id", Value::str(&a.store_id)),
                    ("path", Value::bytes(a.path.as_os_str().as_bytes())),
                ])
            })
            .collect();
        let doc = Value::object([("v", Value::Int(1)), ("stores", Value::Array(list))]);
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.file.with_file_name(format!(".{STORES_FILE}.tmp-{}", random_hex(4)));
        write_file(&tmp, &doc.pretty(), 0o644)?;
        fs::rename(&tmp, &self.file)?;
        Ok(())
    }

    /// Attach `store` as `name` (appended to the lookup order). Attaching the same store
    /// under its name again updates its path in place (it moved); another store under a
    /// name in use is an error.
    pub fn attach(&mut self, name: &str, store: &Store) -> Result<()> {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            return Err(StoreError::Invalid(format!("bad store name {name:?} (use [A-Za-z0-9._-])")));
        }
        let entry = Attachment {
            name: name.to_owned(),
            store_id: store.header().store_id.clone(),
            path: fs::canonicalize(store.root())?,
        };
        if let Some(other) = self.stores.iter().find(|a| a.store_id == entry.store_id && a.name != name) {
            return Err(StoreError::Invalid(format!("this store is already attached as {:?}", other.name)));
        }
        if let Some(old) = self.stores.iter().find(|a| a.name == name && a.store_id != entry.store_id) {
            return Err(StoreError::Invalid(format!(
                "{name:?} is another store ({}); detach it first",
                old.store_id
            )));
        }
        match self.stores.iter_mut().find(|a| a.name == name) {
            Some(a) => *a = entry,
            None => self.stores.push(entry),
        }
        Ok(())
    }

    pub fn detach(&mut self, name: &str) -> Option<Attachment> {
        let i = self.stores.iter().position(|a| a.name == name)?;
        Some(self.stores.remove(i))
    }

    /// Open every attached store (checking its id). Missing or replaced stores are errors:
    /// we never search for them (D-27).
    pub fn open_all(&self) -> Result<Vec<(String, Store)>> {
        self.stores
            .iter()
            .map(|a| {
                let s = Store::open(&a.path, Some(&a.store_id)).map_err(|e| match e {
                    StoreError::NotAStore(p) => StoreError::Invalid(format!(
                        "attached store {:?}: {} is not a xin store (moved or not mounted?); \
                         `xin store attach {} <new path>` after a move, `xin store detach {}` forgets it",
                        a.name,
                        p.display(),
                        a.name,
                        a.name
                    )),
                    e => e,
                })?;
                Ok((a.name.clone(), s))
            })
            .collect()
    }
}

/// What [`Store::lookup_attached`] found.
#[derive(Debug)]
pub enum AttachedHit {
    /// Glued in from the attached store `from`.
    Glued { from: String, outputs: BTreeMap<String, Id> },
    /// The first store with a realisation has conflicting claims for it.
    Blocked,
    Miss,
}

/// A project's root in a shared store: `roots/<project id>.json` (D-42).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRoot {
    /// The `store_id` of the project store.
    pub project: String,
    /// The project root, a hint for humans.
    pub path: Vec<u8>,
    pub host: String,
    pub uid: i64,
    /// Unix seconds of the last refresh.
    pub updated: i64,
    pub objects: BTreeSet<Id>,
}

impl ProjectRoot {
    fn to_value(&self) -> Value {
        Value::object([
            ("v", Value::Int(1)),
            ("project", Value::str(&self.project)),
            ("path", Value::bytes(&self.path)),
            ("host", Value::str(&self.host)),
            ("uid", Value::Int(self.uid)),
            ("updated", Value::Int(self.updated)),
            ("objects", Value::Array(self.objects.iter().map(|o| Value::id(*o)).collect())),
        ])
    }

    fn read(path: &Path) -> Result<Self> {
        let m = read_object(path)?;
        if m.get("v") != Some(&Value::Int(1)) {
            return Err(corrupt(path, "unsupported version"));
        }
        let s = |k: &str| match m.get(k) {
            Some(Value::Str(s)) => Ok(s.clone()),
            _ => Err(corrupt(path, format!("missing {k}"))),
        };
        let i = |k: &str| match m.get(k) {
            Some(Value::Int(i)) => Ok(*i),
            _ => Err(corrupt(path, format!("missing {k}"))),
        };
        let Some(Value::Array(objs)) = m.get("objects") else { return Err(corrupt(path, "missing objects")) };
        let objects = objs
            .iter()
            .map(|o| match o {
                Value::Str(s) => Ok(Id::parse_as(HashKind::Oh, s)?),
                _ => Err(corrupt(path, "object is not a string")),
            })
            .collect::<Result<_>>()?;
        Ok(ProjectRoot {
            project: s("project")?,
            path: m.get("path").ok_or_else(|| corrupt(path, "missing path"))?.as_bytes()?,
            host: s("host")?,
            uid: i("uid")?,
            updated: i("updated")?,
            objects,
        })
    }
}

/// Project ids are store ids (UUIDs); refuse anything that could leave `roots/`.
fn check_project_id(id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(StoreError::Invalid(format!("bad project id {id:?}")));
    }
    Ok(())
}

impl Store {
    fn project_root_path(&self, project: &str) -> PathBuf {
        self.root().join("roots").join(format!("{project}.json"))
    }

    /// The project roots registered in this store, by project id.
    pub fn project_roots(&self) -> Result<Vec<ProjectRoot>> {
        let mut out = Vec::new();
        let it = match fs::read_dir(self.root().join("roots")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for e in it {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !name.ends_with(".json") || !e.file_type()?.is_file() {
                continue;
            }
            out.push(ProjectRoot::read(&e.path())?);
        }
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }

    /// Write (replace) a project's root. Needs a lease.
    pub fn set_project_root(&self, root: &ProjectRoot) -> Result<()> {
        check_project_id(&root.project)?;
        let dir = self.lease_dir().ok_or(StoreError::ReadOnly)?;
        let tmp = dir.join(format!("root-{}", random_hex(8)));
        write_file(&tmp, &root.to_value().pretty(), self.header().read.file_mode())?;
        fs::rename(&tmp, self.project_root_path(&root.project))?;
        Ok(())
    }

    /// Remove a project's root (`xin store unroot`, `xin store detach`). Its objects
    /// become collectable. Returns whether there was one.
    pub fn remove_project_root(&self, project: &str) -> Result<bool> {
        check_project_id(project)?;
        match fs::remove_file(self.project_root_path(project)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Record temp roots before using these objects, then wait for a running GC
    /// (D-42). Afterwards, an object that is still committed stays until our lease ends.
    /// Only shared stores need this (a project store's GC is exclusive); without a lease
    /// we can't protect anything.
    pub fn protect(&self, ohs: impl IntoIterator<Item = Id>) -> Result<()> {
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
        let Some(dir) = self.lease_dir() else { return Ok(()) };
        let mut done = self.protected.lock().expect("not poisoned");
        let mut lines = Vec::new();
        for r in roots {
            if done.insert(r.clone()) {
                lines.extend_from_slice(r.as_bytes());
                lines.push(b'\n');
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        // Only we write this file, so appending is safe on NFS too.
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o640)
            .open(dir.join(TEMP_ROOTS))?;
        f.write_all(&lines)?;
        f.sync_data()?;
        drop(f);
        drop(done);
        crate::gc::wait_for_gc(self.root());
        Ok(())
    }

    /// The temp roots of every other lease: objects and Nix paths. (Our own are what
    /// we committed; a GC uses nothing.)
    pub(crate) fn temp_roots(&self) -> Result<(BTreeSet<Id>, BTreeSet<NixPath>)> {
        let (mut objects, mut nix) = (BTreeSet::new(), BTreeSet::new());
        let it = match fs::read_dir(self.root().join("roots/tmp")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((objects, nix)),
            Err(e) => return Err(e.into()),
        };
        for e in it {
            let dir = self.root().join("tmp").join(e?.file_name());
            if Some(dir.as_path()) == self.lease_dir() {
                continue;
            }
            let file = dir.join(TEMP_ROOTS);
            let data = match fs::read(&file) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for line in data.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                let line = String::from_utf8_lossy(line);
                if let Ok(id) = Id::parse_as(HashKind::Oh, &line) {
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
    pub fn glue_closure(&self, shared: &Store, outputs: &[Id]) -> Result<bool> {
        shared.protect(outputs.iter().copied())?;
        if !outputs.iter().all(|o| shared.has_object(o)) {
            return Ok(false);
        }
        // GC closes temp roots over `refs`, so the closure is protected too.
        let mut todo: Vec<Id> = outputs.to_vec();
        let mut seen = BTreeSet::new();
        while !todo.is_empty() {
            let closure = shared.closure(std::mem::take(&mut todo))?;
            let mut nix = BTreeSet::new();
            for oh in &closure {
                nix.extend(shared.nix_refs(oh)?);
            }
            for oh in &closure {
                if seen.insert(*oh) && !self.has_object(oh) && !self.is_glue(oh) {
                    self.add_glue(oh, shared)?;
                }
            }
            for p in shared.nix_closure(nix)? {
                let Some(rec) = shared.nix_import(&p)? else { continue };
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

    /// Look `ih` up in the attached stores, in order (D-12, D-42), after a miss in this
    /// one. The first realisation there decides: a conflicted claim blocks (D-22); one whose
    /// outputs `fit` and are all present is glued in (its runtime closure, [`Self::glue_closure`]).
    /// The caller copies the recipe. The realisation itself is not copied: the project asks again
    /// next time, which costs one lookup.
    pub fn lookup_attached(
        &self,
        attached: &[(String, Store)],
        ih: &Id,
        fit: impl Fn(&BTreeMap<String, Id>) -> bool,
    ) -> Result<AttachedHit> {
        for (name, other) in attached {
            let Some(r) = other.lookup(ih)? else { continue };
            if r.conflicted {
                return Ok(AttachedHit::Blocked);
            }
            let outs: Vec<Id> = r.outputs.values().copied().collect();
            if fit(&r.outputs) && self.glue_closure(other, &outs)? {
                return Ok(AttachedHit::Glued { from: name.clone(), outputs: r.outputs });
            }
        }
        Ok(AttachedHit::Miss)
    }

    /// Glue `oh` in from the first attached store that has it (D-42). Returns that store's name.
    pub fn glue_from_attached(&self, attached: &[(String, Store)], oh: &Id) -> Result<Option<String>> {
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
    pub fn copy_closure_from(&self, from: &Store, ohs: impl IntoIterator<Item = Id>) -> Result<usize> {
        fn copy(to: &Store, from: &Store, oh: Id, done: &mut BTreeSet<Id>) -> Result<usize> {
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
            crate::ingest::copy_tree(&from.mount_source(&oh)?, &st.payload())?;
            let scan = crate::seal::ScanSpec {
                candidates: refs.iter().map(|r| r.digest).collect(),
                nix: from.nix_refs(&oh)?.into_iter().map(|p| (p.hash_part(), p)).collect(),
                forbidden: Vec::new(),
            };
            let got = to.commit(&st, &scan)?.oh;
            if got != oh {
                return Err(StoreError::Invalid(format!("{oh} copied into {} hashes as {got}", to.root().display())));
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

    /// Every glue stub in this store (symlinks in `o/`), whether its target exists or not.
    fn glue_stubs(&self) -> Result<Vec<Id>> {
        let mut out = Vec::new();
        let shards = match fs::read_dir(self.root().join("o")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for sh in shards {
            for e in fs::read_dir(sh?.path())? {
                let e = e?;
                if !e.file_type()?.is_symlink() {
                    continue;
                }
                let Ok(d) = Digest::from_hex(&e.file_name().to_string_lossy()) else { continue };
                out.push(Id::new(HashKind::Oh, d));
            }
        }
        Ok(out)
    }

    /// The glue stubs in this store that point into `other`.
    pub fn stubs_into(&self, other: &Store) -> Result<BTreeSet<Id>> {
        let target = fs::canonicalize(other.root())?;
        Ok(self
            .glue_stubs()?
            .into_iter()
            .filter(|oh| self.glue_store_root(oh).is_some_and(|r| r == target))
            .collect())
    }

    /// Point the broken glue stubs of this store at `other`, where it has their object:
    /// after `other` moved (`xin attach`, D-42). Objects are content-addressed, so any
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
            let link = self.object_path(&oh);
            let tmp = link.with_file_name(format!(".glue-{}-{}", oh.digest.to_hex(), random_hex(4)));
            fs_err::os::unix::fs::symlink(fs::canonicalize(other.object_path(&oh))?, &tmp)?;
            fs::rename(&tmp, &link)?;
            n += 1;
        }
        Ok(n)
    }

    /// The indirect Nix GC roots of this store (`roots/nix/<basename>`, D-14): link and path.
    pub fn nix_root_links(&self) -> Result<Vec<(PathBuf, NixPath)>> {
        let mut out = Vec::new();
        let it = match fs::read_dir(self.root().join("roots/nix")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for e in it {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if let Ok(p) = NixPath::new(&format!("/nix/store/{name}")) {
                out.push((e.path(), p));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Rewrite this project store's root in `shared`: the stubs that point into it
    /// (D-42). With no stubs, the root is removed. Returns the number of objects rooted.
    pub fn refresh_root_in(&self, shared: &Store, project_root: &Path) -> Result<usize> {
        let objects = self.stubs_into(shared)?;
        let project = self.header().store_id.clone();
        if objects.is_empty() {
            shared.remove_project_root(&project)?;
            return Ok(0);
        }
        let n = objects.len();
        shared.set_project_root(&ProjectRoot {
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
