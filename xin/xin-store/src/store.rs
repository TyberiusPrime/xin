//! A materialized on-disk store: creation, opening (D-27), the object commit
//! protocol (D-28), realisation claims (D-4, §4.5) and logical deletion (§6.2).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::archive::TreeRec;
use crate::canon::{CanonError, Value};
use crate::codec::{CanonBytes, from_slice, to_value};
use crate::hash::{Digest, IdError, Ih, Log, Oh, SHARD_CHARS};
use crate::nix::NixPath;
use crate::place::{
    Content, Opts, place_atomically_first_wins, place_atomically_overwrite, write_new,
};
use crate::report::{Pass, Passed, Report, passed};
use crate::seal::{self, Capture, ReadPolicy, ScanResult, ScanSpec, SealError};
use crate::tree::Node;

/// 2: a manifest's tree is a file of its own, `m/<sh>/<hex>.tree` (D-94). Format 1 stores
/// are converted by [`upgrade`].
pub const STORE_FORMAT: i64 = 2;
pub const HEADER: &str = "xin-store.json";
/// Keeps a store out of git and jj when it sits in a repository (D-160).
pub const GITIGNORE: &str = ".gitignore";

/// Directories created by `init`. Shard directories below them are created lazily.
const DIRS: &[&str] = &[
    "o",
    "m",
    "d",
    "r",
    "p",
    "x",
    "l",
    "s",
    "n",
    "ext",
    "b",
    "acks",
    "refs",
    "refs/history",
    "refs/bookmarks",
    "roots",
    "roots/tmp",
    "glue",
    "tmp",
    "cache",
    "failed",
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("{0}: not a xin store (no {HEADER})")]
    NotAStore(PathBuf),
    #[error("{0}: refusing to init, directory is not empty")]
    NotEmpty(PathBuf),
    #[error("{path}: unsupported store header: {why}")]
    BadHeader { path: PathBuf, why: String },
    #[error(
        "{path}: expected store {expected}, found {found}: store moved? run `xin store attach`"
    )]
    WrongStore {
        path: PathBuf,
        expected: String,
        found: String,
    },
    #[error("{0}")]
    Invalid(String),
    #[error("store is not writable")]
    ReadOnly,
    #[error("store is in use by {0} other process(es); refusing to remove it")]
    InUse(usize),
    #[error(
        "{0}: the store has an older format (its manifests hold their file tree); convert it with `xin store upgrade`"
    )]
    OldFormat(PathBuf),
    #[error("store is in use by {0} other process(es); upgrade it when nothing else uses it")]
    UpgradeInUse(usize),
    #[error(transparent)]
    Seal(#[from] Passed<SealError>),
    #[error(
        "absolute path captured: {total} occurrence(s), first in {} at byte {} ({})",
        captures[0].path.display(), captures[0].offset, captures[0].pattern
    )]
    Capture { captures: Vec<Capture>, total: u64 },
    #[error(
        "object references {0}, which is not committed in this store (a store must hold everything its objects reference)"
    )]
    MissingRef(Oh),
    #[error("object references Nix path {0}, which is not imported into this store")]
    NixNotImported(NixPath),
    #[error("{path}: the copy's NAR hash is {got}, but Nix reports {expected}; not imported")]
    NixCopyMismatch {
        path: NixPath,
        expected: String,
        got: String,
    },
    #[error("realisation output {0} is not committed in this store")]
    OutputNotCommitted(Oh),
    #[error("{path}: corrupt record: {why}")]
    Corrupt { path: PathBuf, why: String },
    #[error(transparent)]
    Canon(#[from] Passed<CanonError>),
    #[error(transparent)]
    Id(#[from] Passed<IdError>),
}

pub(crate) type Result<T, E = Report<StoreError>> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitOptions {
    pub read: ReadPolicy,
    /// A shared store: directories outside objects are group-writable and setgid.
    pub shared: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        InitOptions {
            read: ReadPolicy::Group,
            shared: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub store_id: String,
    pub read: ReadPolicy,
    pub shared: bool,
    pub created: i64,
}

/// `xin-store.json` as written.
#[derive(Serialize, Deserialize)]
struct HeaderRec {
    xin_store: i64,
    store_id: String,
    kind: String,
    hash: String,
    encoding: String,
    shard_chars: i64,
    read: String,
    shared: bool,
    created: i64,
}

impl Header {
    fn to_value(&self) -> Value {
        to_value(&HeaderRec {
            xin_store: STORE_FORMAT,
            store_id: self.store_id.clone(),
            kind: "materialized".into(),
            hash: "blake3-256".into(),
            encoding: "hex".into(),
            shard_chars: SHARD_CHARS as i64,
            read: self.read.as_str().into(),
            shared: self.shared,
            created: self.created,
        })
        .expect("header record")
    }

    fn from_bytes(path: &Path, data: &[u8]) -> Result<Self> {
        match Self::from_bytes_any(path, data)? {
            (STORE_FORMAT, h) => Ok(h),
            _ => Err(Report::new(StoreError::OldFormat(
                path.parent().unwrap_or(path).to_owned(),
            ))),
        }
    }

    /// The header of a store of this format or of format 1 (for [`upgrade`]), and its format.
    fn from_bytes_any(path: &Path, data: &[u8]) -> Result<(i64, Self)> {
        let bad = |why: &str| StoreError::BadHeader {
            path: path.to_owned(),
            why: why.to_owned(),
        };
        let h: HeaderRec = from_slice(data).map_err(|e| bad(&e.to_string()))?;
        if !matches!(h.xin_store, 1 | STORE_FORMAT) {
            return Err(Report::new(bad(&format!(
                "unknown format version {}",
                h.xin_store
            ))));
        }
        for (k, got, want) in [
            ("kind", &h.kind, "materialized"),
            ("hash", &h.hash, "blake3-256"),
            ("encoding", &h.encoding, "hex"),
        ] {
            if got != want {
                return Err(Report::new(bad(&format!("{k} must be {want:?}"))));
            }
        }
        if h.shard_chars != SHARD_CHARS as i64 {
            return Err(Report::new(bad("unsupported shard_chars")));
        }
        let read = ReadPolicy::parse(&h.read).ok_or_else(|| bad("bad read policy"))?;
        Ok((
            h.xin_store,
            Header {
                store_id: h.store_id,
                read,
                shared: h.shared,
                created: h.created,
            },
        ))
    }
}

/// What happened when an object was committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub oh: Oh,
    pub node: Node,
    pub refs: BTreeSet<Digest>,
    pub nix_refs: BTreeSet<NixPath>,
    /// The object was already in the store; our staged copy was discarded.
    pub already_present: bool,
}

/// Result of claiming a realisation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// Ours is the canonical claim.
    New,
    /// A canonical claim with the same outputs existed.
    Same,
    /// A canonical claim with different outputs exists. Ours was stored as an
    /// alternate and the conflict marker is set. (A job made again for outputs that only
    /// another store or a remote claims: `canonical` is that claim, stored as the alternate,
    /// see [`Store::claimed_elsewhere`].)
    Conflict { canonical: BTreeMap<String, Oh> },
}

/// Where an object came from (D-37).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Producer {
    /// A job whose (canonical or alternate) claim names the object.
    Job(Ih),
    /// Ingested from this path.
    Ingest { path: Vec<u8>, first_seen: i64 },
}

/// A realisation as seen by readers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Realisation {
    pub outputs: BTreeMap<String, Oh>,
    pub conflicted: bool,
}

/// A staging area for one object, inside this store's `tmp/` (D-27).
#[derive(Debug)]
pub struct Stage {
    dir: PathBuf,
}

impl Stage {
    /// Where the payload goes: write a file or create a directory at this path.
    pub fn payload(&self) -> PathBuf {
        self.dir.join("obj")
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = force_remove(&self.dir);
    }
}

/// A partly downloaded object (D-51): `cache/partial/<oh>`, kept across processes so a
/// download resumes where the last one stopped. Held under an exclusive `flock` on
/// `cache/partial/<oh>.lock`, which the kernel releases if the process dies. In a shared store
/// each user has their own, `<oh>.<uid>`: nobody else could go on with it, or remove it.
#[derive(Debug)]
pub struct Partial {
    path: PathBuf,
    lock_path: PathBuf,
    _lock: fs::File,
}

impl Partial {
    /// Where the payload is being unpacked (it may not exist yet).
    pub fn payload(&self) -> &Path {
        &self.path
    }

    /// Throw away what was received (it was bad).
    pub fn discard(&self) -> io::Result<()> {
        force_remove(&self.path)
    }

    /// Done with it (committed, or found in the store): remove what's left, and the lock file.
    pub fn finish(self) {
        let _ = force_remove(&self.path);
        let _ = fs::remove_file(&self.lock_path);
    }
}

pub(crate) fn flock(f: &fs::File, path: &Path, op: libc::c_int) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    if unsafe { libc::flock(f.as_raw_fd(), op) } == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock {
        return Ok(false);
    }
    Err(io::Error::new(
        e.kind(),
        format!("flock {}: {e}", path.display()),
    ))
}

/// Whether the open file `f` is the one at `path` now: a lock on one that was removed, or
/// replaced, meanwhile keeps nobody out.
pub(crate) fn is_at(f: &fs::File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let ours = f.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(m) => Ok((m.dev(), m.ino()) == (ours.dev(), ours.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    header: Header,
    lease: Option<Lease>,
    /// The working directory we were opened from, if it's a clone (D-68): its id.
    pub(crate) worktree: Option<String>,
    /// Temp roots written to our lease (shared stores, D-42), and whether they are sure to
    /// hold: no GC that may have missed them runs any more.
    pub(crate) protected: std::sync::Mutex<BTreeMap<String, bool>>,
}

/// The file in a `failed/` directory that holds its full IH (D-79).
const FAILED_IH: &str = "ih";

#[derive(Debug)]
pub(crate) struct Lease {
    file: PathBuf,
    tmp: PathBuf,
    next: std::sync::atomic::AtomicU64,
}

impl Lease {
    pub(crate) fn tmp_path(&self, prefix: &str) -> PathBuf {
        let n = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.tmp.join(format!("{prefix}-{n}"))
    }

    pub(crate) fn tmp(&self) -> &Path {
        &self.tmp
    }
}

/// Whether an execution record is of a copy of the result to another store or a remote (D-45):
/// listed with the job's runs, but nothing ran, so it says nothing about what the job does.
pub fn is_copy(record: &BTreeMap<String, Value>) -> bool {
    matches!(record.get("kind"), Some(Value::Str(k)) if k == "copy")
}

impl Store {
    /// Create a new store at `root`. The directory must not exist or be empty.
    pub fn init(root: &Path, opts: InitOptions) -> Result<Store> {
        match fs::read_dir(root) {
            Ok(mut it) => {
                if it.next().is_some() {
                    return Err(Report::new(StoreError::NotEmpty(root.to_owned())));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir_all(root).pass()?,
            Err(e) => return Err(passed(e)),
        }
        let header = Header {
            store_id: new_uuid(),
            read: opts.read,
            shared: opts.shared,
            created: unix_now(),
        };
        let dmode = meta_dir_mode(&header);
        set_mode(root, dmode)?;
        for d in DIRS {
            let p = root.join(d);
            fs::create_dir(&p).pass()?;
            set_mode(&p, dmode)?;
        }
        // A store in a repository (`xin store init ./store` next to the project) stays out of
        // git and jj, whose working-copy snapshots would take its objects in (D-160).
        let ignore = root.join(GITIGNORE);
        fs::write(
            &ignore,
            "# Written by xin: a store is never committed.\n*\n",
        )
        .pass()?;
        set_mode(&ignore, header.read.file_mode())?;
        // The header is written last: a directory without one is not a store.
        let tmp = root.join("tmp").join(format!(".header-{}", random_hex(8)));
        let opts = Opts::mode(header.read.file_mode());
        place_atomically_overwrite(&tmp, &root.join(HEADER), &header.to_value().pretty(), opts)
            .pass()?;
        fsync_dir(root)?;
        Self::open(root, Some(&header.store_id))
    }

    /// Open an existing store (D-27). If `expected_id` is given, it must match.
    pub fn open(root: &Path, expected_id: Option<&str>) -> Result<Store> {
        let mut store = Store::open_unleased(root, expected_id)?;
        // Best-effort recovery before taking our own lease, so we never see ourselves.
        store.recover();
        store.lease = store.take_lease().ok();
        // A running GC (D-41) needs a project store to itself. Lease first, then check
        // the lock (GC does the reverse), so one of us always sees the other. In a shared
        // store, the use of objects waits instead (temp roots, D-42).
        while !store.header.shared
            && store.lease.is_some()
            && crate::gc::gc_lock_held(&root.join(crate::gc::GC_LOCK)).is_some()
        {
            store.drop_lease();
            crate::gc::wait_for_gc(root);
            store.lease = store.take_lease().ok();
        }
        Ok(store)
    }

    /// Open a store only to read it, leaving no trace: no lease, no recovery (so no listing of
    /// all of `o/` for trash), no wait for a running GC. For commands that only show something
    /// (D-189) and shell completion, which reads the history on every Tab. Nothing keeps a GC
    /// from deleting what is being read. Writing through it fails as for a read-only store.
    pub fn open_unleased(root: &Path, expected_id: Option<&str>) -> Result<Store> {
        let hpath = root.join(HEADER);
        let data = match fs::read(&hpath) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Report::new(StoreError::NotAStore(root.to_owned())));
            }
            Err(e) => return Err(passed(e)),
        };
        let header = Header::from_bytes(&hpath, &data)?;
        if let Some(exp) = expected_id
            && exp != header.store_id
        {
            return Err(Report::new(StoreError::WrongStore {
                path: root.to_owned(),
                expected: exp.to_owned(),
                found: header.store_id,
            }));
        }
        Ok(Store {
            root: root.to_owned(),
            header,
            lease: None,
            worktree: crate::history::worktree_of(root)?,
            protected: Default::default(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn writable(&self) -> bool {
        self.lease.is_some()
    }

    // /// Our lease's directory in `tmp/` (it also holds our temp roots, D-42).
    // pub(crate) fn lease_dir(&self) -> Option<&Path> {
    //     self.lease.as_ref().map(|l| l.tmp.as_path())
    // }
    pub(crate) fn lease(&self) -> Result<&Lease> {
        Ok(self.lease.as_ref().ok_or(StoreError::ReadOnly)?)
    }

    pub fn object_path(&self, oh: &Oh) -> PathBuf {
        self.root.join("o").join(oh.digest.sharded_path())
    }

    pub fn manifest_path(&self, oh: &Oh) -> PathBuf {
        self.root
            .join("m")
            .join(format!("{}.json", oh.digest.sharded_path()))
    }

    /// The file holding the tree of `oh`'s manifest (D-94).
    pub fn tree_path(&self, oh: &Oh) -> PathBuf {
        self.root
            .join("m")
            .join(format!("{}.tree", oh.digest.sharded_path()))
    }

    pub(crate) fn claim_path(&self, ih: &Ih) -> PathBuf {
        self.root
            .join("r")
            .join(format!("{}.json", ih.digest.sharded_path()))
    }

    /// An object exists iff its manifest exists (§4.4).
    pub fn has_object(&self, oh: &Oh) -> bool {
        // The manifest commits it; the object must still be there too (someone may have
        // deleted it by hand: then it is absent, and committing it again puts it back).
        self.manifest_path(oh).exists() && fs::symlink_metadata(self.object_path(oh)).is_ok()
    }

    /// The partial download of `oh` (D-51), locked for us: waits while another process
    /// downloads it (check [`Store::has_object`] afterwards).
    pub fn partial(&self, oh: &Oh) -> Result<Partial> {
        let dir = self.partials_dir()?;
        let mut name = oh.digest.to_hex();
        if self.header.shared {
            name = format!("{name}.{}", unsafe { libc::getuid() });
        }
        let lock_path = dir.join(format!("{name}.lock"));
        let lock = loop {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&lock_path)
                .pass()?;
            flock(&lock, &lock_path, libc::LOCK_EX).pass()?;
            // Whoever we waited for removed the file ([`Partial::finish`]): others lock a new one.
            if is_at(&lock, &lock_path).pass()? {
                break lock;
            }
        };
        Ok(Partial {
            path: dir.join(name),
            lock_path,
            _lock: lock,
        })
    }

    fn partials_dir(&self) -> Result<PathBuf> {
        if self.lease.is_none() {
            return Err(Report::new(StoreError::ReadOnly));
        }
        let dir = self.root.join("cache/partial");
        self.ensure_dir(&self.root.join("cache"))?;
        self.ensure_dir(&dir)?;
        Ok(dir)
    }

    /// Remove partial downloads no process is working on (`xin store gc`): their bytes, if
    /// the download is ever needed again, come again. In a shared store only our own (as for failed
    /// attempts, D-148). Returns what was removed.
    pub fn clear_partials(&self) -> Result<usize> {
        let dir = self.root.join("cache/partial");
        let Ok(it) = fs::read_dir(&dir) else {
            return Ok(0);
        };
        let uid = unsafe { libc::getuid() };
        let mut n = 0;
        for e in it.flatten() {
            let name = e.file_name();
            let Some(payload) = name.to_str().and_then(|n| n.strip_suffix(".lock")) else {
                continue;
            };
            let lock_path = e.path();
            if self.header.shared {
                match fs::metadata(&lock_path) {
                    Ok(m) if std::os::unix::fs::MetadataExt::uid(&m) != uid => continue,
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(passed(e)),
                }
            }
            let lock = match fs::OpenOptions::new().write(true).open(&lock_path) {
                Ok(f) => f,
                // Finished since we listed it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(passed(e)),
            };
            if flock(&lock, &lock_path, libc::LOCK_EX | libc::LOCK_NB).pass()?
                && is_at(&lock, &lock_path).pass()?
            {
                force_remove(&dir.join(payload)).pass()?;
                fs::remove_file(&lock_path).pass()?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// A fresh staging area inside this store's `tmp/`.
    pub fn stage(&self) -> Result<Stage> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let dir = lease.tmp_path("stage");
        fs::create_dir(&dir).pass()?;
        Ok(Stage { dir })
    }

    /// Seal and commit a staged object (D-28 steps 2–6). On success the payload has
    /// moved into the store; on failure it is still in the stage (sealed, read-only),
    /// so the caller can keep it with [`Store::keep_failed`].
    pub fn commit(&self, stage: &Stage, scan: &ScanSpec) -> Result<Committed> {
        self.commit_inner(stage, scan, None, &HashMap::new(), &[])
    }

    /// [`Store::commit`] an unscanned stage some of whose files are hard links of files of
    /// committed objects, with known content (`known`: path in the stage → `blob_` hash,
    /// D-62): those are not read again.
    pub fn commit_reusing(
        &self,
        stage: &Stage,
        known: &HashMap<PathBuf, Digest>,
    ) -> Result<Committed> {
        self.commit_inner(stage, &ScanSpec::default(), None, known, &[])
    }

    /// [`Store::commit`] a job's output: a stage of this store whose references may live in
    /// `from` (the project store of a build placed here, D-43): missing ones are copied in
    /// with their closure ([`Store::copy_closure_from`]) before the closure check. A big file
    /// that is a file of one of `inputs` (the job's direct input objects) becomes a hard link
    /// of it (D-164).
    pub fn commit_from(
        &self,
        stage: &Stage,
        scan: &ScanSpec,
        from: &Store,
        inputs: &[Oh],
    ) -> Result<Committed> {
        self.commit_inner(stage, scan, Some(from), &HashMap::new(), inputs)
    }

    /// The files of at least [`seal::SHARE_MIN`] bytes of `objects` that a new object of
    /// this store may share (D-164): only real objects here, not glue stubs (another store)
    /// nor references (the user's data, D-18). An object whose tree can't be read is left out.
    fn shareable(&self, objects: &[Oh]) -> seal::Shared {
        fn add(node: &Node, path: PathBuf, out: &mut seal::Shared) {
            match node {
                Node::File {
                    exec, size, blob, ..
                } if *size >= seal::SHARE_MIN => {
                    out.entry((*blob, *exec)).or_insert(path);
                }
                Node::Dir { entries, .. } => {
                    for (name, child) in entries {
                        add(child, path.join(std::ffi::OsStr::from_bytes(name)), out);
                    }
                }
                _ => {}
            }
        }
        let mut out = seal::Shared::new();
        for oh in objects {
            let path = self.object_path(oh);
            let real = fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink());
            if !real || !self.manifest_path(oh).exists() {
                continue;
            }
            if let Ok(tree) = self.tree(oh) {
                add(&tree, path, &mut out);
            }
        }
        out
    }

    fn commit_inner(
        &self,
        stage: &Stage,
        scan: &ScanSpec,
        from: Option<&Store>,
        known: &HashMap<PathBuf, Digest>,
        inputs: &[Oh],
    ) -> Result<Committed> {
        let payload = stage.payload();
        let policy = self.header.read;
        // D-164: read the inputs' trees only if there is something to share.
        let share = if inputs.is_empty() || !seal::has_shareable(&payload) {
            seal::Shared::new()
        } else {
            self.shareable(inputs)
        };

        // 2. Seal.
        let (
            node,
            ScanResult {
                refs,
                nix_refs,
                captures,
                captures_total,
            },
        ) = seal::seal_sharing(&payload, policy, scan, known, &share).pass()?;
        if !captures.is_empty() {
            return Err(Report::new(StoreError::Capture {
                captures,
                total: captures_total,
            }));
        }
        let oh = node.oh();

        // 3. Closure check.
        for r in &refs {
            let rid = Oh::new(*r);
            if !self.available(&rid)
                && let Some(from) = from
                && from.available(&rid)
            {
                self.copy_closure_from(from, [rid])?;
            }
            if !self.available(&rid) {
                return Err(Report::new(StoreError::MissingRef(rid)));
            }
        }
        for p in &nix_refs {
            if !self.nix_available(p) {
                return Err(Report::new(StoreError::NixNotImported(p.clone())));
            }
        }

        // 4. Durability: the data is on disk before anything points at it.
        syncfs(&self.root)?;
        // In a shared store, a concurrent GC must not take the object away between
        // "already present" and our use of it (D-42).
        self.protect([oh])?;

        // 5. Place.
        let dst = self.object_path(&oh);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        // A real object replaces a glue stub (whose target may be gone, D-42).
        if self.is_glue(&oh) {
            match fs::remove_file(&dst) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(passed(e)),
            }
        }
        let is_dir = matches!(node, Node::Dir { .. });
        let already_present = if is_dir {
            match fs::rename(&payload, &dst) {
                Ok(()) => {
                    seal::finish_root(&dst, policy).pass()?;
                    false
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    true
                }
                Err(e) => return Err(passed(e)),
            }
        } else {
            // rename() would silently replace an existing file; link() refuses.
            match fs::hard_link(&payload, &dst) {
                Ok(()) => false,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
                Err(e) => return Err(passed(e)),
            }
        };

        // 6. Commit: the manifest is deterministic, so writing it again is harmless
        // (it repairs a crash between steps 5 and 6).
        if !self.manifest_path(&oh).exists() {
            self.write_manifest(&oh, &manifest_value(&node, &refs, &nix_refs))?;
        }
        Ok(Committed {
            oh,
            node,
            refs,
            nix_refs,
            already_present,
        })
    }

    /// Is `o/<sh>/<hex>` a glue stub: a symlink to the object in another store (D-10)?
    pub fn is_glue(&self, oh: &Oh) -> bool {
        fs::symlink_metadata(self.object_path(oh)).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// Committed here, or reachable through a glue stub.
    pub fn available(&self, oh: &Oh) -> bool {
        self.has_object(oh) || (self.is_glue(oh) && self.glue_store_root(oh).is_some())
    }

    /// The physical directory to bind-mount for `oh`: glue stubs are resolved, because
    /// their absolute targets do not exist inside the sandbox.
    pub fn mount_source(&self, oh: &Oh) -> Result<PathBuf> {
        let p = self.object_path(oh);
        if self.is_glue(oh) {
            Ok(fs::canonicalize(&p).pass()?)
        } else {
            Ok(p)
        }
    }

    /// The name and the tree of the file in `oh`, if it is a directory with just one file in it
    /// (as an ingested or referenced file is, D-181).
    pub fn only_file(&self, oh: &Oh) -> Option<(String, Node)> {
        let Ok(Node::Dir { entries, .. }) = self.tree(oh) else {
            return None;
        };
        let mut it = entries.into_iter();
        match (it.next(), it.next()) {
            (Some((name, file @ Node::File { .. })), None) => {
                Some((String::from_utf8(name).ok()?, file))
            }
            _ => None,
        }
    }

    /// What to bind-mount for `oh`, and where below `o/`: the object at `<sh>/<hex>`, or, for a
    /// referenced file (D-181), the data itself at `<sh>/<hex>/<name>` (the link to it in the
    /// store means nothing in a sandbox).
    pub fn mount(&self, oh: &Oh) -> Result<(PathBuf, String)> {
        let at = oh.digest.sharded_path();
        Ok(match self.named_reference(oh) {
            Some((data, name)) => (fs::canonicalize(&data).pass()?, format!("{at}/{name}")),
            None => (self.mount_source(oh)?, at),
        })
    }

    /// Copy the content of `oh` to `dst` (a stage): a referenced file is copied, not the link to
    /// it (D-181).
    pub(crate) fn copy_content(&self, oh: &Oh, dst: &Path) -> Result<()> {
        match self.named_reference(oh) {
            Some((data, name)) => {
                fs::create_dir(dst).pass()?;
                crate::ingest::copy_tree(&fs::canonicalize(&data).pass()?, &dst.join(name))
            }
            None => crate::ingest::copy_tree(&self.mount_source(oh)?, dst),
        }
    }

    /// The path a link from outside the store to `oh` leads to: the object, glue stubs and
    /// references resolved; a referenced file's directory (D-181) as `o/<sh>/<hex>`, so that the
    /// link still names its object.
    pub fn link_target(&self, oh: &Oh) -> io::Result<PathBuf> {
        match self.named_reference(oh) {
            Some(_) => Ok(fs::canonicalize(&self.root)?
                .join("o")
                .join(oh.digest.sharded_path())),
            None => fs::canonicalize(self.object_path(oh)),
        }
    }

    /// Nix's NAR hash of an object (SRI, `sha256-…`), for passing it to a Nix evaluation as a
    /// locked tree (D-84). Cached in `cache/nar/` per OH: an object never changes.
    pub fn object_nar_hash(&self, oh: &Oh) -> Result<String> {
        self.nar_hash_at(oh, &self.mount_source(oh)?)
    }

    /// The file in `oh` as Nix gets it (D-181), if `name` is all there is in `oh`: its path and
    /// its NAR hash (cached under the file's own hash).
    pub fn nix_file(&self, oh: &Oh, name: &str) -> Result<Option<(PathBuf, String)>> {
        let Some((_, file)) = self.only_file(oh).filter(|(n, _)| n == name) else {
            return Ok(None);
        };
        let path = fs::canonicalize(self.object_path(oh).join(name)).pass()?;
        let hash = self.nar_hash_at(&file.oh(), &path)?;
        Ok(Some((path, hash)))
    }

    /// The NAR hash of `path`, whose content is `oh`.
    fn nar_hash_at(&self, oh: &Oh, path: &Path) -> Result<String> {
        let cached = self.root.join("cache/nar").join(oh.digest.sharded_path());
        if let Ok(h) = fs::read_to_string(&cached)
            && h.starts_with("sha256-")
        {
            return Ok(h);
        }
        let h = crate::nar::nar_hash(path).pass()?;
        if self.writable() {
            self.write_cache_entry(&cached, h.as_bytes())?;
        }
        Ok(h)
    }

    /// Root of the store a glue stub points into (`<root>/o/<sh>/<hex>`), if it is one
    /// and the target object is committed there.
    pub(crate) fn glue_store_root(&self, oh: &Oh) -> Option<PathBuf> {
        let target = fs::canonicalize(self.object_path(oh)).ok()?;
        let root = target.parent()?.parent()?.parent()?.to_owned();
        root.join("m")
            .join(format!("{}.json", oh.digest.sharded_path()))
            .exists()
            .then_some(root)
    }

    /// Create a glue stub for an object committed in `other` (D-10). Stubs are
    /// machine-local; `xin store attach` rewrites them when a store moves.
    pub fn add_glue(&self, oh: &Oh, other: &Store) -> Result<()> {
        if self.header.shared {
            return Err(Report::new(StoreError::Invalid(format!(
                "{}: a shared store must be closure-complete; it can't hold glue stubs",
                self.root.display()
            ))));
        }
        if !other.has_object(oh) {
            return Err(Report::new(StoreError::MissingRef(*oh)));
        }
        let target = fs::canonicalize(other.object_path(oh)).pass()?;
        let link = self.object_path(oh);
        self.ensure_dir(link.parent().expect("sharded path"))?;
        // A stub reads its manifest from the other store: one GC kept here goes (D-146).
        if !self.has_object(oh) {
            self.remove_manifest(oh)?;
        }
        match fs_err::os::unix::fs::symlink(&target, &link) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(passed(e)),
        }
    }

    /// Keep a failed output for inspection: `failed/<ih-prefix>/<attempt>/<name>` (D-34, D-79).
    /// It is made owner-writable again, so it can be entered and modified (`xin job enter`).
    /// Returns the store-relative path of the attempt directory.
    pub fn keep_failed(&self, stage: Stage, ih: &Ih, attempt: &str, name: &str) -> Result<String> {
        let rel = format!("failed/{}/{attempt}", self.failed_name(ih)?);
        let dir = self.root.join(&rel);
        self.ensure_dir(&dir)?;
        let payload = stage.payload();
        if fs::symlink_metadata(&payload).is_ok() {
            make_writable(&payload).pass()?;
            let dst = dir.join(name);
            match fs::rename(&payload, &dst) {
                Ok(()) => {}
                // A stage of another store on another filesystem (a placed build, D-43).
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                    crate::ingest::copy_tree(&payload, &dst)?;
                    force_remove(&payload).pass()?;
                }
                Err(e) => return Err(passed(e)),
            }
        }
        Ok(rel)
    }

    /// Put an attempt's logs into its directory (`rel`, from [`Store::keep_failed`]):
    /// `stdout.log` and `stderr.log`, relative symlinks to the logs in `l/` (D-79). Output names
    /// are `[A-Za-z0-9_]+`, so these never clash with one.
    pub fn link_failed_logs(&self, rel: &str, stdout: &Log, stderr: &Log) -> Result<()> {
        let up = "../".repeat(Path::new(rel).components().count());
        for (name, log) in [("stdout.log.zst", stdout), ("stderr.log.zst", stderr)] {
            let target = format!("{up}l/{}.zst", log.digest.sharded_path());
            fs_err::os::unix::fs::symlink(&target, self.root.join(rel).join(name)).pass()?;
        }
        Ok(())
    }

    /// The directory of `ih` in `failed/` (D-79): the one whose `ih` file names it, else a new
    /// one, named by the shortest prefix of the IH, at least 8 hex digits, that no other recipe
    /// in `d/` and no other directory in `failed/` shares. Created complete (its `ih` file in a
    /// stage, then renamed), so concurrent failures of one IH agree on it.
    fn failed_name(&self, ih: &Ih) -> Result<String> {
        let base = self.root.join("failed");
        self.ensure_dir(&base)?;
        let hex = ih.digest.to_hex();
        loop {
            // Also those that don't say whose they are: a name must be free to be taken. Listed
            // before looking for our own: one that another process makes in between is then
            // found, or in the way of the rename, but never taken for another recipe's.
            let mut others: BTreeSet<String> = fs::read_dir(&base)
                .pass()?
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<_>>()
                .pass()?;
            let existing = self.failed_dirs()?;
            if let Some((name, _)) = existing.iter().find(|(_, i)| i == ih) {
                return Ok(name.clone());
            }
            if let Ok(shard) = fs::read_dir(self.root.join("d").join(&hex[..2])) {
                for e in shard.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    let n = n.strip_suffix(".json").unwrap_or(&n);
                    if n != hex {
                        others.insert(n.to_owned());
                    }
                }
            }
            let len = (8..hex.len())
                .find(|&n| !others.iter().any(|o| o.starts_with(&hex[..n])))
                .unwrap_or(hex.len());
            let name = &hex[..len];
            let stage = self.stage()?;
            let tmp = stage.dir.join("failed");
            fs::create_dir(&tmp).pass()?;
            set_mode(&tmp, meta_dir_mode(&self.header))?;
            write_new(&tmp.join(FAILED_IH), &format!("{ih}\n"), self.file_opts()).pass()?;
            match fs::rename(&tmp, base.join(name)) {
                Ok(()) => return Ok(name.to_owned()),
                // Another process was first: look again.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
                    ) && len < hex.len() =>
                {
                    continue;
                }
                Err(e) => return Err(passed(e)),
            }
        }
    }

    /// The directories in `failed/` and the IHs they hold (D-79); without an `ih` file, none.
    fn failed_dirs(&self) -> Result<Vec<(String, Ih)>> {
        let mut out = Vec::new();
        let Ok(dirs) = fs::read_dir(self.root.join("failed")) else {
            return Ok(out);
        };
        for d in dirs {
            let d = d.pass()?;
            let Ok(text) = fs::read_to_string(d.path().join(FAILED_IH)) else {
                continue;
            };
            let Ok(ih) = Ih::parse(text.trim()) else {
                continue;
            };
            out.push((d.file_name().to_string_lossy().into_owned(), ih));
        }
        Ok(out)
    }

    /// The IH of a directory in `failed/` (`<name>`, D-79).
    pub fn failed_ih(&self, name: &str) -> Result<Option<Ih>> {
        Ok(self
            .failed_dirs()?
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, ih)| ih))
    }

    /// Kept failures: (ih, attempt, store-relative path), oldest attempt first per ih.
    pub fn list_failed(&self) -> Result<Vec<(Ih, String, String)>> {
        let mut out = Vec::new();
        for (name, ih) in self.failed_dirs()? {
            let mut attempts: Vec<String> = fs::read_dir(self.root.join("failed").join(&name))
                .pass()?
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .filter(|a| a != FAILED_IH)
                .collect();
            attempts.sort(); // "<unix-ts>-<rand>": chronological
            for a in attempts {
                out.push((ih, a.clone(), format!("failed/{name}/{a}")));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Remove a directory of `failed/` (its store-relative path) once it holds no attempt.
    pub(crate) fn remove_failed_dir_if_empty(&self, rel: &Path) {
        let dir = self.root.join(rel);
        let empty = fs::read_dir(&dir)
            .is_ok_and(|mut it| it.all(|e| e.is_ok_and(|e| e.file_name() == FAILED_IH)));
        if empty {
            let _ = fs::remove_file(dir.join(FAILED_IH));
            let _ = fs::remove_dir(&dir);
        }
    }

    /// `xin failed gc`, `xin store gc --failed` (D-148): delete the kept failed attempts; in a
    /// shared store only our own. Returns the number of attempts removed (dry run: there).
    pub fn gc_failed(&self, dry_run: bool) -> Result<usize> {
        let shared = self.header().shared;
        let uid = unsafe { libc::getuid() };
        let mine: Vec<String> = self
            .list_failed()?
            .into_iter()
            .map(|(_, _, rel)| rel)
            .filter(|rel| {
                !shared
                    || fs::symlink_metadata(self.root.join(rel))
                        .is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == uid)
            })
            .collect();
        if dry_run {
            return Ok(mine.len());
        }
        for rel in &mine {
            force_remove(&self.root.join(rel)).pass()?;
            // The IH's directory, once it is empty.
            if let Some(dir) = Path::new(rel).parent() {
                self.remove_failed_dir_if_empty(dir);
            }
        }
        Ok(mine.len())
    }

    /// Record "`ih` produced `outputs`" (§4.5, D-4). All outputs must be committed.
    pub fn claim(
        &self,
        ih: &Ih,
        outputs: &BTreeMap<String, Oh>,
        exec: Option<&str>,
    ) -> Result<ClaimOutcome> {
        self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        for oh in outputs.values() {
            if !self.has_object(oh) {
                return Err(Report::new(StoreError::OutputNotCommitted(*oh)));
            }
        }
        self.claim_known(ih, outputs, exec)
    }

    /// [`Store::claim`], of outputs that needn't be here: a worker made them (D-211), and a result
    /// is known without its bytes (D-146).
    pub fn claim_known(
        &self,
        ih: &Ih,
        outputs: &BTreeMap<String, Oh>,
        exec: Option<&str>,
    ) -> Result<ClaimOutcome> {
        self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let record = self.claim_record(ih, outputs, exec)?;
        let dst = self.claim_path(ih);
        let outcome = if self.put_immutable(&dst, &record)? {
            ClaimOutcome::New
        } else {
            let canonical = parse_claim_outputs(&dst, &fs::read(&dst).pass()?)?;
            if &canonical == outputs {
                ClaimOutcome::Same
            } else {
                self.record_conflict(ih, &record, outputs)?;
                ClaimOutcome::Conflict { canonical }
            }
        };
        // After the claim (alternate claims included): the index only points at claims.
        for oh in outputs.values() {
            self.index_producer(oh, &ih.digest.to_hex(), b"")?;
        }
        Ok(outcome)
    }

    /// Record that another store or a remote says `ih` gave `outputs`, where our claim says
    /// otherwise: a conflict (D-4). Those outputs needn't be here, nor ever have been.
    pub fn claimed_elsewhere(&self, ih: &Ih, outputs: &BTreeMap<String, Oh>) -> Result<()> {
        self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let ours = self.claim_path(ih);
        if parse_claim_outputs(&ours, &fs::read(&ours).pass()?)? == *outputs {
            return Ok(());
        }
        self.record_conflict(ih, &self.claim_record(ih, outputs, None)?, outputs)
    }

    fn claim_record(
        &self,
        ih: &Ih,
        outputs: &BTreeMap<String, Oh>,
        exec: Option<&str>,
    ) -> Result<Vec<u8>> {
        Ok(to_value(&ClaimRec {
            v: 1,
            ih: *ih,
            outputs: outputs.clone(),
            by: ClaimBy {
                store_id: self.header.store_id.clone(),
                host: hostname(),
                uid: i64::from(unsafe { libc::getuid() }),
            },
            first_seen: unix_now(),
            exec: exec.map(str::to_owned),
            sig: None,
        })
        .pass()?
        .pretty())
    }

    /// `p/<sh>/<oh>/<name>`: "this object was produced by …" (D-37). Write-once.
    fn index_producer(&self, oh: &Oh, name: &str, content: &[u8]) -> Result<()> {
        let dst = self
            .root
            .join("p")
            .join(oh.digest.sharded_path())
            .join(name);
        self.put_immutable(&dst, content).map(drop)
    }

    /// Record that `oh` was ingested from `src` (D-37).
    pub(crate) fn index_ingest(&self, oh: &Oh, src: &Path) -> Result<()> {
        let name = format!(
            "ingest-{}.json",
            &Digest::of(src.as_os_str().as_bytes()).to_hex()[..32]
        );
        let rec = IngestRec {
            v: 1,
            path: src.as_os_str().as_bytes().to_vec(),
            first_seen: unix_now(),
        };
        self.index_producer(oh, &name, &to_value(&rec).pass()?.pretty())
    }

    /// What produced `oh` (D-37): the jobs (by IH) whose claims name it, and the paths
    /// it was ingested from. Follows a glue stub into the other store.
    pub fn producers(&self, oh: &Oh) -> Result<Vec<Producer>> {
        let mut roots = vec![self.root.clone()];
        if self.is_glue(oh)
            && let Some(other) = self.glue_store_root(oh)
        {
            roots.push(other);
        }
        let mut out = Vec::new();
        for root in roots {
            let dir = root.join("p").join(oh.digest.sharded_path());
            let it = match fs::read_dir(&dir) {
                Ok(it) => it,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(passed(e)),
            };
            for e in it {
                let e = e.pass()?;
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("ingest-") {
                    let rec: IngestRec = from_slice(&fs::read(e.path()).pass()?).map_err(|e2| {
                        StoreError::Corrupt {
                            path: e.path(),
                            why: e2.to_string(),
                        }
                    })?;
                    out.push(Producer::Ingest {
                        path: rec.path,
                        first_seen: rec.first_seen,
                    });
                } else if let Ok(d) = Digest::from_hex(&name) {
                    let p = Producer::Job(Ih::new(d));
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Execution records of `ih`, oldest first: (store-relative path, record). Copies of its
    /// result are among them ([`is_copy`]).
    pub fn exec_records(&self, ih: &Ih) -> Result<Vec<(String, Value)>> {
        let rel_dir = format!("x/{}", ih.digest.sharded_path());
        let mut names: Vec<String> = match fs::read_dir(self.root.join(&rel_dir)) {
            Ok(it) => it
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<_>>()
                .pass()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(passed(e)),
        };
        names.sort();
        let mut records = names
            .into_iter()
            .map(|n| {
                let rel = format!("{rel_dir}/{n}");
                let v = Value::decode_lenient(&fs::read(self.root.join(&rel)).pass()?).pass()?;
                // `<unix-ts>-<rand>.json`: the second it was recorded in; within one, the
                // runs go by when they started.
                let second = n.split('-').next().and_then(|t| t.parse::<u64>().ok());
                let start_ms = match &v {
                    Value::Object(m) => match m.get("start_ms") {
                        Some(Value::Int(ms)) => *ms,
                        _ => 0,
                    },
                    _ => 0,
                };
                Ok(((second, start_ms), (rel, v)))
            })
            .collect::<Result<Vec<_>>>()?;
        records.sort_by_key(|(at, _)| *at);
        Ok(records.into_iter().map(|(_, r)| r).collect())
    }

    /// Where a log (`log_…`) is stored.
    pub fn log_path(&self, log: &Log) -> PathBuf {
        self.root
            .join("l")
            .join(format!("{}.zst", log.digest.sharded_path()))
    }

    fn record_conflict(
        &self,
        ih: &Ih,
        record: &[u8],
        outputs: &BTreeMap<String, Oh>,
    ) -> Result<()> {
        let outputs_v = to_value(outputs).pass()?;
        let base = self.claim_path(ih);
        let alt = base
            .with_extension("alt")
            .join(format!("{}.json", Digest::of(&outputs_v.encode()).to_hex()));
        self.put_immutable(&alt, record)?;
        let marker = base.with_extension("conflict");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(self.header.read.file_mode())
            .open(&marker)
        {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(passed(e)),
        }
        Ok(())
    }

    /// Look up many IHs at once (D-47): the shape every store tier answers, so that an
    /// evaluation asks each tier once per wave, not once per job. Locally, a `stat` each.
    pub fn lookup_many(&self, ihs: &[Ih]) -> Result<BTreeMap<Ih, Realisation>> {
        let mut out = BTreeMap::new();
        for ih in ihs {
            if let Some(r) = self.lookup(ih)? {
                out.insert(*ih, r);
            }
        }
        Ok(out)
    }

    /// The alternate claims of `ih` (§4.5, D-4): the different outputs later builds gave,
    /// in no particular order.
    pub fn alternates(&self, ih: &Ih) -> Result<Vec<BTreeMap<String, Oh>>> {
        let dir = self.claim_path(ih).with_extension("alt");
        let it = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(passed(e)),
        };
        let mut out = vec![];
        for e in it {
            let path = e.pass()?.path();
            if path.extension().is_some_and(|x| x == "json") {
                out.push(parse_claim_outputs(&path, &fs::read(&path).pass()?)?);
            }
        }
        Ok(out)
    }

    /// Look up the canonical realisation of `ih`.
    pub fn lookup(&self, ih: &Ih) -> Result<Option<Realisation>> {
        let path = self.claim_path(ih);
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(passed(e)),
        };
        Ok(Some(Realisation {
            outputs: parse_claim_outputs(&path, &data)?,
            conflicted: path.with_extension("conflict").exists(),
        }))
    }

    /// Logical deletion (§6.2 phase 1): move the object aside within its shard directory.
    /// Its manifest stays (D-146): the object's `refs` and size stay known, so the evaluator
    /// can plan its closure before the bytes come again; [`Store::has_object`] needs both.
    /// Works for any user with write access. Returns whether there was an object.
    pub fn trash(&self, oh: &Oh) -> Result<bool> {
        self.drop_reference_record(oh)?;
        // A glue stub's manifest is in the store it points into: keep a copy here, as for an
        // object of our own.
        if !self.manifest_path(oh).exists()
            && let Some(other) = self.glue_store_root(oh)
        {
            for (ext, here) in [
                ("json", self.manifest_path(oh)),
                ("tree", self.tree_path(oh)),
            ] {
                let from = other
                    .join("m")
                    .join(format!("{}.{ext}", oh.digest.sharded_path()));
                match fs::read(&from) {
                    Ok(b) => {
                        self.put_immutable(&here, &b)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(passed(e)),
                }
            }
        }
        self.trash_object(oh)
    }

    /// [`Store::trash`], and the manifest too (`xin store forget --include-manifests`, an
    /// object replaced: D-146): first the manifest, then the object.
    pub fn trash_with_manifest(&self, oh: &Oh) -> Result<bool> {
        self.drop_reference_record(oh)?;
        self.remove_manifest(oh)?;
        self.trash_object(oh)
    }

    /// Remove `oh`'s manifest and its tree file, if there are any.
    pub(crate) fn remove_manifest(&self, oh: &Oh) -> Result<()> {
        for m in [self.manifest_path(oh), self.tree_path(oh)] {
            match fs::remove_file(&m) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(passed(e)),
            }
        }
        Ok(())
    }

    /// Move the object (or glue stub) aside: the sweep removes it.
    fn trash_object(&self, oh: &Oh) -> Result<bool> {
        let o = self.object_path(oh);
        let t = o.with_file_name(format!(".trash-{}-{}", oh.digest.to_hex(), random_hex(4)));
        match fs::rename(&o, &t) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(passed(e)),
        }
    }

    /// Remove committed objects (`xin store forget`, D-92), as GC's first phase does
    /// ([`Store::trash`]): their manifests stay unless `include_manifests` (D-146); then also
    /// the manifests of those among `ohs` that are absent already go. An object another committed object
    /// still references is kept (that closure would break): one outside `ohs`, or one of `ohs`
    /// that is kept itself; so within `ohs`, dependents may go with what they reference.
    /// Returned: for each of `ohs`, what keeps it (empty: removed, or with `dry_run` it would
    /// be). Claims that name them stay: a job whose output is gone runs again.
    pub fn forget(
        &self,
        ohs: &BTreeSet<Oh>,
        dry_run: bool,
        include_manifests: bool,
    ) -> Result<BTreeMap<Oh, Vec<Oh>>> {
        // Who refers to each of them, and what each of them refers to among them: one pass
        // over the manifests.
        let mut referrers: BTreeMap<Oh, Vec<Oh>> = ohs.iter().map(|oh| (*oh, vec![])).collect();
        let mut within: BTreeMap<Oh, Vec<Oh>> = BTreeMap::new();
        // The objects here: those with a manifest here, and glue stubs, whose manifest is in
        // the store they point into (their references count as much).
        let mut here = BTreeSet::new();
        for (dir, ext) in [("m", ".json"), ("o", "")] {
            for e in crate::keep::sharded_entries(self, dir)? {
                let name = e.file_name();
                if let Some(d) = name
                    .to_str()
                    .and_then(|n| n.strip_suffix(ext))
                    .and_then(|hex| Digest::from_hex(hex).ok())
                {
                    here.insert(Oh::new(d));
                }
            }
        }
        for other in here {
            if !self.available(&other) {
                continue;
            }
            for r in self.refs(&other)? {
                if r != other
                    && let Some(v) = referrers.get_mut(&r)
                {
                    v.push(other);
                    if ohs.contains(&other) {
                        within.entry(other).or_default().push(r);
                    }
                }
            }
        }
        // Kept: what an object outside the set refers to, and what that refers to in turn.
        let outside = referrers
            .iter()
            .filter(|(_, by)| by.iter().any(|o| !ohs.contains(o)))
            .map(|(oh, _)| *oh);
        let kept = crate::walk::reach(outside, |oh| {
            Ok::<_, std::convert::Infallible>(within.get(oh).cloned().unwrap_or_default())
        })
        .unwrap_or_else(|e| match e {});
        let mut out = BTreeMap::new();
        for (oh, by) in referrers {
            let keeping: Vec<Oh> = by
                .into_iter()
                .filter(|o| !ohs.contains(o) || kept.contains(o))
                .collect();
            if keeping.is_empty() && !dry_run {
                if include_manifests {
                    self.trash_with_manifest(&oh)?;
                } else {
                    self.trash(&oh)?;
                }
            }
            out.insert(oh, keeping);
        }
        if !dry_run {
            self.sweep_trash();
        }
        Ok(out)
    }

    /// A committed object's manifest. For a glue stub, it is read from the store the
    /// stub points into.
    fn read_manifest(&self, oh: &Oh) -> Result<(PathBuf, BTreeMap<String, Value>)> {
        let path = self.meta_path(oh, "json");
        let data = fs::read(&path).pass()?;
        let Value::Object(m) = Value::decode_lenient(&data).pass()? else {
            return Err(Report::new(StoreError::Corrupt {
                path,
                why: "not an object".into(),
            }));
        };
        Ok((path, m))
    }

    /// `m/<sh>/<hex>.<ext>` of `oh`: here, or in the store a glue stub points into.
    fn meta_path(&self, oh: &Oh, ext: &str) -> PathBuf {
        let path = self
            .root
            .join("m")
            .join(format!("{}.{ext}", oh.digest.sharded_path()));
        if !self.manifest_path(oh).exists()
            && let Some(other) = self.glue_store_root(oh)
        {
            return other
                .join("m")
                .join(format!("{}.{ext}", oh.digest.sharded_path()));
        }
        path
    }

    /// A committed object's manifest (§4.4) without its tree: size, file count, references.
    /// Also through a glue stub. The tree: [`Store::tree`].
    pub fn manifest(&self, oh: &Oh) -> Result<BTreeMap<String, Value>> {
        Ok(self.read_manifest(oh)?.1)
    }

    /// A committed object's tree as its manifest describes it (`t`/`e`/`h` nodes, §4.4), read
    /// from its own file (D-94). Also through a glue stub.
    pub fn tree_value(&self, oh: &Oh) -> Result<Value> {
        let path = self.meta_path(oh, "tree");
        let corrupt = |why: &str| StoreError::Corrupt {
            path: path.clone(),
            why: why.into(),
        };
        let Value::Object(mut m) = Value::decode_lenient(&fs::read(&path).pass()?).pass()? else {
            return Err(Report::new(corrupt("not an object")));
        };
        if m.get("v") != Some(&Value::Int(1)) {
            return Err(Report::new(corrupt("unknown version")));
        }
        if m.get("oh") != Some(&Value::id(*oh)) {
            return Err(Report::new(corrupt("the tree of another object")));
        }
        Ok(m.remove("tree").ok_or_else(|| corrupt("no tree"))?)
    }

    /// A committed object's tree (D-94). Its OH is not checked here: the file names it.
    pub fn tree(&self, oh: &Oh) -> Result<Node> {
        crate::archive::tree_from_value(&self.tree_value(oh)?).map_err(|e| {
            let why = e.to_string();
            e.change_context(StoreError::Corrupt {
                path: self.meta_path(oh, "tree"),
                why,
            })
        })
    }

    /// The whole manifest, tree included, as remotes send it (D-49).
    pub fn wire_manifest(&self, oh: &Oh) -> Result<BTreeMap<String, Value>> {
        let mut m = self.manifest(oh)?;
        m.insert("tree".into(), self.tree_value(oh)?);
        Ok(m)
    }

    /// Commit `full` (a [`manifest_value`]) as `oh`'s manifest: the tree's file first, then
    /// the manifest, the commit marker (D-28, D-94). Both are deterministic, so a writer that
    /// finds either already there writes the same bytes. `tmp`: a directory of ours on the
    /// store's filesystem.
    pub(crate) fn write_manifest(&self, oh: &Oh, full: &Value) -> Result<()> {
        let (manifest, tree) = split_manifest(full)?;
        let mpath = self.manifest_path(oh);
        let mdir = mpath.parent().expect("sharded path");
        self.ensure_dirs(mdir)?;
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        for (dst, bytes) in [
            (self.tree_path(oh), tree.encode()),
            (mpath.clone(), manifest.pretty()),
        ] {
            place_atomically_overwrite(&lease.tmp_path("manifest"), &dst, &bytes, self.file_opts())
                .pass()?;
            fsync_dir(mdir)?;
        }
        Ok(())
    }

    /// A committed object's manifest, read as a `T` (the fields it needs).
    fn read_manifest_as<T: serde::de::DeserializeOwned>(&self, oh: &Oh) -> Result<T> {
        let path = self.meta_path(oh, "json");
        Ok(
            from_slice(&fs::read(&path).pass()?).map_err(|e| StoreError::Corrupt {
                path,
                why: e.to_string(),
            })?,
        )
    }

    /// The direct xin references of a committed object (its manifest's `refs`).
    pub fn refs(&self, oh: &Oh) -> Result<Vec<Oh>> {
        #[derive(Deserialize)]
        struct R {
            refs: Vec<Oh>,
        }
        Ok(self.read_manifest_as::<R>(oh)?.refs)
    }

    /// The Nix paths a committed object references (its manifest's `nix_refs`).
    pub fn nix_refs(&self, oh: &Oh) -> Result<Vec<NixPath>> {
        #[derive(Deserialize)]
        struct R {
            nix_refs: Vec<NixPath>,
        }
        Ok(self.read_manifest_as::<R>(oh)?.nix_refs)
    }

    /// The runtime closure of `roots`: the roots plus everything reachable via `refs`.
    pub fn closure(&self, roots: impl IntoIterator<Item = Oh>) -> Result<BTreeSet<Oh>> {
        crate::walk::reach(roots, |oh| self.refs(oh))
    }

    /// Store a resolved recipe (hashed part) in `d/`; returns its IH (D-24).
    pub fn put_recipe(&self, recipe: &Value) -> Result<Ih> {
        let (bytes, ih) = recipe.encode_with_id::<Ih>();
        let dst = self
            .root
            .join("d")
            .join(format!("{}.json", ih.digest.sharded_path()));
        self.put_immutable(&dst, &bytes)?;
        Ok(ih)
    }

    /// Store an execution record (§4.6). Returns its path relative to the store root.
    pub fn put_exec_record(&self, ih: &Ih, record: &Value) -> Result<String> {
        let rel = format!(
            "x/{}/{}-{}.json",
            ih.digest.sharded_path(),
            unix_now(),
            random_hex(8)
        );
        self.put_immutable(&self.root.join(&rel), &record.pretty())?;
        Ok(rel)
    }

    /// The bytes of a log in `l/`, if it is there.
    pub fn read_log_bytes(&self, id: &Log) -> Option<Vec<u8>> {
        let mut dec = zstd::Decoder::new(std::fs::File::open(self.log_path(id)).ok()?).ok()?;
        let mut buf = Vec::new();
        dec.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    ///read the log by it's l/ hash.
    pub fn read_log(&self, id: &Log) -> Option<String> {
        let dec = &mut zstd::Decoder::new(std::fs::File::open(self.log_path(id)).ok()?).ok()?;
        let mut buf = Vec::new();
        dec.read_to_end(&mut buf).ok()?;
        Some(std::string::String::from_utf8_lossy(&buf).to_string())
    }

    /// Move a log file (written inside one of our stages) into `l/` (content-addressed).
    /// Logs are stored zstd compressed; the `log_` id is the hash of the uncompressed bytes.
    /// Placement is atomic (D-119).
    pub fn put_log_file(&self, path: &Path) -> Result<Log> {
        let mut h = blake3::Hasher::new();
        io::copy(&mut fs::File::open(path).pass()?, &mut h).pass()?;
        let id = Log::new(Digest(*h.finalize().as_bytes()));
        // Content-addressed: a log that is there already is the same log.
        let placed = self.place(&self.log_path(&id), Content::File(path), true);
        let _ = fs::remove_file(path);
        placed.map(|_| id)
    }

    /// Store `data` as a log in `l/` (zstd compressed; the id hashes the uncompressed bytes).
    pub fn put_log(&self, data: &[u8]) -> Result<Log> {
        let id = Log::new(Digest(*blake3::hash(data).as_bytes()));
        self.place(&self.log_path(&id), Content::Bytes(data), true)
            .map(|_| id)
    }

    /// Write-once file (records, recipes, claims): staged in our lease, then linked into
    /// place; one that is there already is kept (D-119). True if it was placed by us.
    pub(crate) fn put_immutable<'a>(
        &self,
        dst: &Path,
        content: impl Into<Content<'a>>,
    ) -> Result<bool> {
        self.place(dst, content.into(), false)
    }

    fn place(&self, dst: &Path, content: Content, zstd: bool) -> Result<bool> {
        if dst.exists() {
            return Ok(false);
        }
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        self.ensure_dirs(dst.parent().expect("record path"))?;
        let opts = match zstd {
            true => self.file_opts().zstd(3),
            false => self.file_opts(),
        };
        place_atomically_first_wins(&lease.tmp_path("rec"), dst, content, opts).pass()
    }

    /// Replace a file outside `o/` (Nix records, project roots, `cache/`): staged in our
    /// lease, then renamed into place (D-119).
    pub(crate) fn put_replace(&self, dst: &Path, bytes: &[u8], opts: Opts) -> Result<()> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        self.ensure_dirs(dst.parent().expect("record path"))?;
        place_atomically_overwrite(&lease.tmp_path("rec"), dst, bytes, opts).pass()
    }

    /// The mode of the store's files (its read setting, D-27), exactly.
    pub(crate) fn file_opts(&self) -> Opts {
        Opts::mode(self.header.read.file_mode())
    }

    /// Directories outside objects: created with the store's meta-directory mode.
    /// [`Store::ensure_dir`] for `dir` and its parents inside the store.
    pub(crate) fn ensure_dirs(&self, dir: &Path) -> Result<()> {
        let mut d = self.root.clone();
        for c in dir.strip_prefix(&self.root).expect("in store").components() {
            d.push(c);
            self.ensure_dir(&d)?;
        }
        Ok(())
    }

    pub(crate) fn ensure_dir(&self, dir: &Path) -> Result<()> {
        match fs::create_dir(dir) {
            Ok(()) => set_mode(dir, meta_dir_mode(&self.header)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(passed(e)),
        }
    }

    fn take_lease(&self) -> Result<Lease> {
        let name = random_hex(16);
        let file = self.root.join("roots/tmp").join(&name);
        let info = lease_info().pretty();
        write_new(&file, &info, Opts::mode(0o640)).pass()?;
        let tmp = self.root.join("tmp").join(&name);
        if let Err(e) = fs::create_dir(&tmp) {
            let _ = fs::remove_file(&file);
            return Err(passed(e));
        }
        Ok(Lease {
            file,
            tmp,
            next: 0.into(),
        })
    }

    /// Replace a file below `cache/` (rebuildable data, never authoritative).
    /// Write a file under `cache/` (derived data: ingest stat cache, estimates), atomically.
    pub fn write_cache_entry(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.put_replace(path, bytes, Opts::mode(0o640))
    }

    /// The objects (including glue stubs) in `o/`, as their names have it.
    pub fn objects(&self) -> Vec<Oh> {
        let Ok(shards) = fs::read_dir(self.root.join("o")) else {
            return vec![];
        };
        shards
            .flatten()
            .filter_map(|sh| fs::read_dir(sh.path()).ok())
            .flat_map(|it| it.flatten())
            .filter_map(|e| Digest::from_hex(e.file_name().to_str()?).ok())
            .map(Oh::new)
            .collect()
    }

    /// Number of objects (including glue stubs) in `o/`.
    pub fn object_count(&self) -> usize {
        self.objects().len()
    }

    /// Leases of other processes that may still be alive: all leases of other hosts
    /// (we can't check them) and live ones of this host.
    pub fn other_leases(&self) -> usize {
        live_leases(&self.root, self.lease.as_ref().map(|l| l.file.as_path()))
    }

    pub(crate) fn drop_lease(&mut self) {
        if let Some(l) = self.lease.take() {
            let _ = force_remove(&l.tmp);
            let _ = fs::remove_file(&l.file);
        }
    }

    /// Delete the whole store (`xin store rm`). Refuses while other processes hold a
    /// lease, unless `force`. Objects owned by other users (shared stores) can't be
    /// removed and make this fail.
    pub fn destroy(mut self, force: bool) -> Result<()> {
        let others = self.other_leases();
        if others > 0 && !force {
            return Err(Report::new(StoreError::InUse(others)));
        }
        self.lease = None; // everything goes, including our lease
        force_remove(&self.root).pass()
    }

    /// Recovery on open (D-27 step 5): dead leases of this host, our own trash.
    fn recover(&self) {
        if let Ok(it) = fs::read_dir(self.root.join("roots/tmp")) {
            for e in it.flatten() {
                let Ok(data) = fs::read(e.path()) else {
                    continue;
                };
                let Ok(lease) = from_slice::<LeaseInfo>(&data) else {
                    continue;
                };
                if lease_is_dead(&lease) {
                    let _ = force_remove(&self.root.join("tmp").join(e.file_name()));
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        self.sweep_trash();
    }

    /// Physical reclaim (§6.2 phase 2): delete the `.trash-*` entries we own.
    pub(crate) fn sweep_trash(&self) {
        let uid = unsafe { libc::getuid() };
        for (path, m) in self.trash_entries() {
            if m.uid() == uid {
                let _ = force_remove(&path);
            }
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.drop_lease();
    }
}

/// A record with its version `v` (D-118): the fields of `rec` beside it.
#[derive(Serialize, Deserialize)]
pub(crate) struct V1<T> {
    #[serde(default)]
    pub v: i64,
    #[serde(flatten)]
    pub rec: T,
}

/// A claim as written (`exec` and `sig` are `null` when absent).
#[derive(Serialize, Deserialize)]
struct ClaimRec {
    v: i64,
    ih: Ih,
    outputs: BTreeMap<String, Oh>,
    by: ClaimBy,
    first_seen: i64,
    exec: Option<String>,
    sig: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ClaimBy {
    store_id: String,
    host: String,
    uid: i64,
}

/// What readers of a claim need of it.
#[derive(Deserialize)]
struct ClaimOutputs {
    outputs: BTreeMap<String, Oh>,
}

/// The record `p/<sh>/<oh>/ingest-*.json`: where an object was ingested from (D-37).
#[serde_as]
#[derive(Serialize, Deserialize)]
struct IngestRec {
    #[serde(default)]
    v: i64,
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
    #[serde(default)]
    first_seen: i64,
}

fn parse_claim_outputs(path: &Path, data: &[u8]) -> Result<BTreeMap<String, Oh>> {
    let c: ClaimOutputs = from_slice(data).map_err(|e| StoreError::Corrupt {
        path: path.to_owned(),
        why: e.to_string(),
    })?;
    Ok(c.outputs)
}

/// The manifest (§4.4): a pure function of the object and its references. This is the
/// whole of it, as remotes send it; the store keeps the tree in a file of its own
/// ([`split_manifest`], D-94).
pub fn manifest_value(node: &Node, refs: &BTreeSet<Digest>, nix_refs: &BTreeSet<NixPath>) -> Value {
    #[derive(Serialize)]
    struct Manifest<'a> {
        v: i64,
        oh: Oh,
        size: u64,
        files: u64,
        tree: TreeRec,
        refs: Vec<Oh>,
        nix_refs: &'a BTreeSet<NixPath>,
        abs_refs: [(); 0],
    }
    to_value(&Manifest {
        v: 1,
        oh: node.oh(),
        size: node.total_size(),
        files: node.file_count(),
        tree: TreeRec::of_node(node),
        refs: refs.iter().map(|d| Oh::new(*d)).collect(),
        nix_refs,
        abs_refs: [],
    })
    .expect("manifest within 2^53")
}

/// A whole manifest as the store keeps it (D-94): the manifest without `tree`, and the tree's
/// file, `{"v": 1, "oh", "tree"}`.
pub fn split_manifest(full: &Value) -> Result<(Value, Value)> {
    let bad = |why: &str| StoreError::Invalid(format!("manifest: {why}"));
    let Value::Object(m) = full else {
        return Err(Report::new(bad("not an object")));
    };
    let mut m = m.clone();
    let tree = m.remove("tree").ok_or_else(|| bad("no tree"))?;
    let oh = m.get("oh").cloned().ok_or_else(|| bad("no oh"))?;
    Ok((
        Value::Object(m),
        Value::object([("v", Value::Int(1)), ("oh", oh), ("tree", tree)]),
    ))
}

/// What [`upgrade`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upgraded {
    /// The format the store had.
    pub from: i64,
    /// Manifests whose tree moved to a file of its own.
    pub manifests: usize,
}

/// Convert a store of format 1 to this one (`xin store upgrade`): each manifest's tree moves
/// to its own file (D-94), then the header says so. Safe to run again after an interruption;
/// a store of this format is left as it is. Refused while other processes use the store.
pub fn upgrade(root: &Path) -> Result<Upgraded> {
    let hpath = root.join(HEADER);
    let data = match fs::read(&hpath) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(Report::new(StoreError::NotAStore(root.to_owned())));
        }
        Err(e) => return Err(passed(e)),
    };
    let (from, header) = Header::from_bytes_any(&hpath, &data)?;
    if from == STORE_FORMAT {
        return Ok(Upgraded { from, manifests: 0 });
    }
    let others = live_leases(root, None);
    if others > 0 {
        return Err(Report::new(StoreError::UpgradeInUse(others)));
    }
    let tmp = root.join("tmp");
    let mut manifests = 0;
    let shards = match fs::read_dir(root.join("m")) {
        Ok(it) => it.collect::<io::Result<Vec<_>>>().pass()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(passed(e)),
    };
    let mut tmp_count = 0;
    for shard in shards {
        let mut changed = false;
        for e in fs::read_dir(shard.path()).pass()? {
            let path = e.pass()?.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let full = Value::decode_lenient(&fs::read(&path).pass()?).pass()?;
            let Value::Object(m) = &full else {
                return Err(Report::new(StoreError::Corrupt {
                    path,
                    why: "not an object".into(),
                }));
            };
            if !m.contains_key("tree") {
                continue; // done before an interruption
            }
            let (manifest, tree) = split_manifest(&full)?;
            for (dst, bytes) in [
                (path.with_extension("tree"), tree.encode()),
                (path.clone(), manifest.pretty()),
            ] {
                let t = tmp.join(format!(".upgrade-{}", tmp_count));
                tmp_count += 1;
                place_atomically_overwrite(&t, &dst, &bytes, Opts::mode(header.read.file_mode()))
                    .pass()?;
            }
            manifests += 1;
            changed = true;
        }
        if changed {
            fsync_dir(&shard.path())?;
        }
    }
    let t = tmp.join(format!(".header-{}", random_hex(8)));
    let opts = Opts::mode(header.read.file_mode());
    place_atomically_overwrite(&t, &hpath, &header.to_value().pretty(), opts).pass()?;
    fsync_dir(root)?;
    Ok(Upgraded { from, manifests })
}

/// Leases in `root` other than `ours` that may still be alive: all of other hosts (we can't
/// check them) and live ones of this host.
fn live_leases(root: &Path, ours: Option<&Path>) -> usize {
    let Ok(it) = fs::read_dir(root.join("roots/tmp")) else {
        return 0;
    };
    it.flatten()
        .filter(|e| Some(e.path().as_path()) != ours)
        .filter(|e| {
            let Ok(lease) = fs::read(e.path())
                .map_err(drop)
                .and_then(|d| from_slice::<LeaseInfo>(&d).map_err(drop))
            else {
                return true;
            };
            !lease_is_dead(&lease)
        })
        .count()
}

fn meta_dir_mode(h: &Header) -> u32 {
    let base = match h.read {
        ReadPolicy::Group => 0o750,
        ReadPolicy::World => 0o755,
    };
    if h.shared {
        base | 0o020 | 0o2000
    } else {
        base
    }
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(p, Permissions::from_mode(mode)).pass()
}

fn fsync_dir(dir: &Path) -> Result<()> {
    fs::File::open(dir).pass()?.sync_all().pass()
}

fn syncfs(path: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(path).pass()?;
    // SAFETY: f is an open file descriptor.
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        let e = io::Error::last_os_error();
        return Err(passed(io::Error::new(
            e.kind(),
            format!("syncfs {}: {e}", path.display()),
        )));
    }
    Ok(())
}

/// Make a sealed tree owner-writable again (files and directories).
fn make_writable(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let mode = meta.permissions().mode();
    fs::set_permissions(path, Permissions::from_mode(mode | 0o200))?;
    if meta.is_dir() {
        for e in fs::read_dir(path)? {
            make_writable(&e?.path())?;
        }
    }
    Ok(())
}

/// Remove a tree that may be read-only (sealed objects): make directories
/// owner-writable on the way down. Only works for trees we own.
pub fn force_remove(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
        for e in fs::read_dir(path)? {
            force_remove(&e?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn read_trimmed(path: &str) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub(crate) fn hostname() -> String {
    read_trimmed("/proc/sys/kernel/hostname")
}

fn boot_id() -> String {
    read_trimmed("/proc/sys/kernel/random/boot_id")
}

/// A lease (or `gc.lock`) of this host whose process is gone. Other hosts' leases
/// can't be checked and never count as dead.
pub(crate) fn lease_is_dead(l: &LeaseInfo) -> bool {
    let same_host = l.host.as_deref() == Some(hostname().as_str());
    let alive = l.boot_id.as_deref() == Some(boot_id().as_str())
        && l.pid
            .is_some_and(|p| Path::new(&format!("/proc/{p}")).exists());
    same_host && !alive
}

/// What a lease file (`roots/tmp/<name>`) or `gc.lock` says of its owner. A reader accepts
/// whatever is missing: that lease is never dead.
#[derive(Serialize, Deserialize)]
pub(crate) struct LeaseInfo {
    host: Option<String>,
    boot_id: Option<String>,
    pid: Option<i64>,
    since: Option<i64>,
}

pub(crate) fn lease_info() -> Value {
    let me = LeaseInfo {
        host: Some(hostname()),
        boot_id: Some(boot_id()),
        pid: Some(i64::from(std::process::id())),
        since: Some(unix_now()),
    };
    to_value(&me).expect("lease info")
}

pub(crate) fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("/dev/urandom");
    b
}

pub(crate) fn random_hex(n: usize) -> String {
    let b = random_bytes::<32>();
    Digest(b).to_hex()[..2 * n.min(32)].to_owned()
}

/// A random UUID (version 4).
pub fn new_uuid() -> String {
    let mut b = random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
