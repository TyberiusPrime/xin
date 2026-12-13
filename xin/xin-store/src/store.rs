//! A materialized on-disk store: creation, opening (D-27), the object commit
//! protocol (D-28), realisation claims (D-4, §4.5) and logical deletion (§6.2).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Permissions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::canon::{CanonError, Value};
use crate::hash::{Digest, HashKind, Id, IdError, SHARD_CHARS};
use crate::nix::{ImportMode, NixArchive, NixImport, NixPath};
use crate::seal::{self, Capture, ReadPolicy, ScanResult, ScanSpec, SealError};
use crate::tree::Node;

/// 2: a manifest's tree is a file of its own, `m/<sh>/<hex>.tree` (D-94). Format 1 stores
/// are converted by [`upgrade`].
pub const STORE_FORMAT: i64 = 2;
pub const HEADER: &str = "xin-store.json";

/// Directories created by `init`. Shard directories below them are created lazily.
const DIRS: &[&str] = &[
    "o", "m", "d", "r", "p", "x", "l", "s", "n", "ext", "b", "acks", "refs", "refs/history",
    "refs/bookmarks", "roots", "roots/tmp", "glue", "tmp", "cache", "failed",
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}: not a xin store (no {HEADER})")]
    NotAStore(PathBuf),
    #[error("{0}: refusing to init, directory is not empty")]
    NotEmpty(PathBuf),
    #[error("{path}: unsupported store header: {why}")]
    BadHeader { path: PathBuf, why: String },
    #[error("{path}: expected store {expected}, found {found}: store moved? run `xin store attach`")]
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
    #[error("{0}: the store has an older format (its manifests hold their file tree); convert it with `xin store upgrade`")]
    OldFormat(PathBuf),
    #[error("store is in use by {0} other process(es); upgrade it when nothing else uses it")]
    UpgradeInUse(usize),
    #[error(transparent)]
    Seal(#[from] SealError),
    #[error(
        "absolute path captured: {total} occurrence(s), first in {} at byte {} ({})",
        captures[0].path.display(), captures[0].offset, captures[0].pattern
    )]
    Capture { captures: Vec<Capture>, total: u64 },
    #[error("object references {0}, which is not committed in this store (a store must hold everything its objects reference)")]
    MissingRef(Id),
    #[error("object references Nix path {0}, which is not imported into this store")]
    NixNotImported(NixPath),
    #[error("{path}: the copy's NAR hash is {got}, but Nix reports {expected}; not imported")]
    NixCopyMismatch { path: NixPath, expected: String, got: String },
    #[error("realisation output {0} is not committed in this store")]
    OutputNotCommitted(Id),
    #[error("{path}: corrupt record: {why}")]
    Corrupt { path: PathBuf, why: String },
    #[error(transparent)]
    Canon(#[from] CanonError),
    #[error(transparent)]
    Id(#[from] IdError),
}

pub(crate) type Result<T, E = StoreError> = std::result::Result<T, E>;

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

impl Header {
    fn to_value(&self) -> Value {
        Value::object([
            ("xin_store", Value::Int(STORE_FORMAT)),
            ("store_id", Value::str(&self.store_id)),
            ("kind", Value::str("materialized")),
            ("hash", Value::str("blake3-256")),
            ("encoding", Value::str("hex")),
            ("shard_chars", Value::Int(SHARD_CHARS as i64)),
            ("read", Value::str(self.read.as_str())),
            ("shared", Value::Bool(self.shared)),
            ("created", Value::Int(self.created)),
        ])
    }

    fn from_bytes(path: &Path, data: &[u8]) -> Result<Self> {
        match Self::from_bytes_any(path, data)? {
            (STORE_FORMAT, h) => Ok(h),
            _ => Err(StoreError::OldFormat(path.parent().unwrap_or(path).to_owned())),
        }
    }

    /// The header of a store of this format or of format 1 (for [`upgrade`]), and its format.
    fn from_bytes_any(path: &Path, data: &[u8]) -> Result<(i64, Self)> {
        let bad = |why: &str| StoreError::BadHeader {
            path: path.to_owned(),
            why: why.to_owned(),
        };
        let v = Value::decode_lenient(data).map_err(|e| bad(&e.to_string()))?;
        let Value::Object(m) = v else {
            return Err(bad("not an object"));
        };
        let get_str = |k: &str| match m.get(k) {
            Some(Value::Str(s)) => Ok(s.as_str()),
            _ => Err(bad(&format!("missing or invalid {k:?}"))),
        };
        let format = match m.get("xin_store") {
            Some(Value::Int(v @ (1 | STORE_FORMAT))) => *v,
            other => return Err(bad(&format!("unknown format version {other:?}"))),
        };
        for (k, want) in [("kind", "materialized"), ("hash", "blake3-256"), ("encoding", "hex")] {
            if get_str(k)? != want {
                return Err(bad(&format!("{k} must be {want:?}")));
            }
        }
        if m.get("shard_chars") != Some(&Value::Int(SHARD_CHARS as i64)) {
            return Err(bad("unsupported shard_chars"));
        }
        let read = ReadPolicy::parse(get_str("read")?).ok_or_else(|| bad("bad read policy"))?;
        let shared = match m.get("shared") {
            Some(Value::Bool(b)) => *b,
            _ => return Err(bad("missing shared")),
        };
        let created = match m.get("created") {
            Some(Value::Int(i)) => *i,
            _ => return Err(bad("missing created")),
        };
        Ok((
            format,
            Header {
                store_id: get_str("store_id")?.to_owned(),
                read,
                shared,
                created,
            },
        ))
    }
}

/// What happened when an object was committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub oh: Id,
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
    /// alternate and the conflict marker is set.
    Conflict { canonical: BTreeMap<String, Id> },
}

/// Where an object came from (D-37).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Producer {
    /// A job whose (canonical or alternate) claim names the object.
    Job(Id),
    /// Ingested from this path.
    Ingest { path: Vec<u8>, first_seen: i64 },
}

/// A realisation as seen by readers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Realisation {
    pub outputs: BTreeMap<String, Id>,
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
/// `cache/partial/<oh>.lock`, which the kernel releases if the process dies.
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

fn flock(f: &fs::File, path: &Path, op: libc::c_int) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    if unsafe { libc::flock(f.as_raw_fd(), op) } == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock {
        return Ok(false);
    }
    Err(io::Error::new(e.kind(), format!("flock {}: {e}", path.display())))
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    header: Header,
    lease: Option<Lease>,
    /// The working directory we were opened from, if it's a clone (D-68): its id.
    pub(crate) worktree: Option<String>,
    /// Temp roots already written to our lease (shared stores, D-42).
    pub(crate) protected: std::sync::Mutex<BTreeSet<String>>,
}

/// The file in a `failed/` directory that holds its full IH (D-79).
const FAILED_IH: &str = "ih";

#[derive(Debug)]
struct Lease {
    file: PathBuf,
    tmp: PathBuf,
}

impl Store {
    /// Create a new store at `root`. The directory must not exist or be empty.
    pub fn init(root: &Path, opts: InitOptions) -> Result<Store> {
        match fs::read_dir(root) {
            Ok(mut it) => {
                if it.next().is_some() {
                    return Err(StoreError::NotEmpty(root.to_owned()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(root)?
            }
            Err(e) => return Err(e.into()),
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
            fs::create_dir(&p)?;
            set_mode(&p, dmode)?;
        }
        // The header is written last: a directory without one is not a store.
        let tmp = root.join("tmp").join(format!(".header-{}", random_hex(8)));
        write_file(&tmp, &header.to_value().pretty(), header.read.file_mode())?;
        let dst = root.join(HEADER);
        fs::rename(&tmp, &dst)?;
        fsync_dir(root)?;
        Self::open(root, Some(&header.store_id))
    }

    /// Open an existing store (D-27). If `expected_id` is given, it must match.
    pub fn open(root: &Path, expected_id: Option<&str>) -> Result<Store> {
        let hpath = root.join(HEADER);
        let data = match fs::read(&hpath) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::NotAStore(root.to_owned()));
            }
            Err(e) => return Err(e.into()),
        };
        let header = Header::from_bytes(&hpath, &data)?;
        if let Some(exp) = expected_id
            && exp != header.store_id
        {
            return Err(StoreError::WrongStore {
                path: root.to_owned(),
                expected: exp.to_owned(),
                found: header.store_id,
            });
        }
        let mut store = Store {
            root: root.to_owned(),
            header,
            lease: None,
            worktree: crate::history::worktree_of(root)?,
            protected: Default::default(),
        };
        // Best-effort recovery before taking our own lease, so we never see ourselves.
        store.recover();
        store.lease = store.take_lease().ok();
        // A running GC (D-41) needs a project store to itself. Lease first, then check
        // the lock (GC does the reverse), so one of us always sees the other. In a shared
        // store, the use of objects waits instead (temp roots, D-42).
        while !store.header.shared
            && store.lease.is_some()
            && crate::gc::gc_lock_held(&root.join(crate::gc::GC_LOCK)).is_some() {
            store.drop_lease();
            crate::gc::wait_for_gc(root);
            store.lease = store.take_lease().ok();
        }
        Ok(store)
    }

    /// Open a store to read a few records, leaving no trace: no lease, no recovery, no wait
    /// for a running GC (shell completion reads the history this way on every Tab). Writing
    /// through it fails as for a read-only store.
    pub fn open_unleased(root: &Path) -> Result<Store> {
        let hpath = root.join(HEADER);
        let data = match fs::read(&hpath) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StoreError::NotAStore(root.to_owned())),
            Err(e) => return Err(e.into()),
        };
        Ok(Store {
            root: root.to_owned(),
            header: Header::from_bytes(&hpath, &data)?,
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

    /// Our lease's directory in `tmp/` (it also holds our temp roots, D-42).
    pub(crate) fn lease_dir(&self) -> Option<&Path> {
        self.lease.as_ref().map(|l| l.tmp.as_path())
    }

    pub fn object_path(&self, oh: &Id) -> PathBuf {
        self.root.join("o").join(oh.digest.sharded_path())
    }

    pub fn manifest_path(&self, oh: &Id) -> PathBuf {
        self.root.join("m").join(format!("{}.json", oh.digest.sharded_path()))
    }

    /// The file holding the tree of `oh`'s manifest (D-94).
    pub fn tree_path(&self, oh: &Id) -> PathBuf {
        self.root.join("m").join(format!("{}.tree", oh.digest.sharded_path()))
    }

    pub(crate) fn claim_path(&self, ih: &Id) -> PathBuf {
        self.root.join("r").join(format!("{}.json", ih.digest.sharded_path()))
    }

    /// An object exists iff its manifest exists (§4.4).
    pub fn has_object(&self, oh: &Id) -> bool {
        // The manifest commits it; the object must still be there too (someone may have
        // deleted it by hand: then it is absent, and committing it again puts it back).
        self.manifest_path(oh).exists() && fs::symlink_metadata(self.object_path(oh)).is_ok()
    }

    /// The partial download of `oh` (D-51), locked for us: waits while another process
    /// downloads it (check [`Store::has_object`] afterwards).
    pub fn partial(&self, oh: &Id) -> Result<Partial> {
        let dir = self.partials_dir()?;
        let lock_path = dir.join(format!("{}.lock", oh.digest.to_hex()));
        let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path)?;
        flock(&lock, &lock_path, libc::LOCK_EX)?;
        Ok(Partial {
            path: dir.join(oh.digest.to_hex()),
            lock_path,
            _lock: lock,
        })
    }

    fn partials_dir(&self) -> Result<PathBuf> {
        if self.lease.is_none() {
            return Err(StoreError::ReadOnly);
        }
        let dir = self.root.join("cache/partial");
        self.ensure_dir(&self.root.join("cache"))?;
        self.ensure_dir(&dir)?;
        Ok(dir)
    }

    /// Remove partial downloads no process is working on (`xin store gc`): their bytes, if
    /// the download is ever needed again, come again. Returns what was removed.
    pub fn clear_partials(&self) -> Result<usize> {
        let dir = self.root.join("cache/partial");
        let Ok(it) = fs::read_dir(&dir) else { return Ok(0) };
        let mut n = 0;
        for e in it.flatten() {
            let name = e.file_name();
            let Some(hex) = name.to_str().and_then(|n| n.strip_suffix(".lock")) else { continue };
            let lock_path = e.path();
            let lock = fs::OpenOptions::new().write(true).open(&lock_path)?;
            if flock(&lock, &lock_path, libc::LOCK_EX | libc::LOCK_NB)? {
                force_remove(&dir.join(hex))?;
                fs::remove_file(&lock_path)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// A fresh staging area inside this store's `tmp/`.
    pub fn stage(&self) -> Result<Stage> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let dir = lease.tmp.join(random_hex(8));
        fs::create_dir(&dir)?;
        Ok(Stage { dir })
    }

    /// Seal and commit a staged object (D-28 steps 2–6). On success the payload has
    /// moved into the store; on failure it is still in the stage (sealed, read-only),
    /// so the caller can keep it with [`Store::keep_failed`].
    pub fn commit(&self, stage: &Stage, scan: &ScanSpec) -> Result<Committed> {
        self.commit_inner(stage, scan, None, &HashMap::new())
    }

    /// [`Store::commit`] an unscanned stage some of whose files are hard links of files of
    /// committed objects, with known content (`known`: path in the stage → `blob_` hash,
    /// D-62): those are not read again.
    pub fn commit_reusing(&self, stage: &Stage, known: &HashMap<PathBuf, Digest>) -> Result<Committed> {
        self.commit_inner(stage, &ScanSpec::default(), None, known)
    }

    /// [`Store::commit`] a stage of this store whose references may live in `from` (the
    /// project store of a build placed here, D-43): missing ones are copied in with their
    /// closure ([`Store::copy_closure_from`]) before the closure check.
    pub fn commit_from(&self, stage: &Stage, scan: &ScanSpec, from: &Store) -> Result<Committed> {
        self.commit_inner(stage, scan, Some(from), &HashMap::new())
    }

    fn commit_inner(&self, stage: &Stage, scan: &ScanSpec, from: Option<&Store>, known: &HashMap<PathBuf, Digest>) -> Result<Committed> {
        let payload = stage.payload();
        let policy = self.header.read;

        // 2. Seal.
        let (node, ScanResult { refs, nix_refs, captures, captures_total }) = seal::seal_reusing(&payload, policy, scan, known)?;
        if !captures.is_empty() {
            return Err(StoreError::Capture {
                captures,
                total: captures_total,
            });
        }
        let oh = node.oh();

        // 3. Closure check.
        for r in &refs {
            let rid = Id::new(HashKind::Oh, *r);
            if !self.available(&rid)
                && let Some(from) = from
                && from.available(&rid)
            {
                self.copy_closure_from(from, [rid])?;
            }
            if !self.available(&rid) {
                return Err(StoreError::MissingRef(rid));
            }
        }
        for p in &nix_refs {
            if !self.nix_available(p) {
                return Err(StoreError::NixNotImported(p.clone()));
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
                Err(e) => return Err(e.into()),
            }
        }
        let is_dir = matches!(node, Node::Dir { .. });
        let already_present = if is_dir {
            match fs::rename(&payload, &dst) {
                Ok(()) => {
                    seal::finish_root(&dst, policy)?;
                    false
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty) => true,
                Err(e) => return Err(e.into()),
            }
        } else {
            // rename() would silently replace an existing file; link() refuses.
            match fs::hard_link(&payload, &dst) {
                Ok(()) => false,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
                Err(e) => return Err(e.into()),
            }
        };

        // 6. Commit: the manifest is deterministic, so writing it again is harmless
        // (it repairs a crash between steps 5 and 6).
        if !self.manifest_path(&oh).exists() {
            self.write_manifest(&oh, &manifest_value(&node, &refs, &nix_refs), &stage.dir)?;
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
    pub fn is_glue(&self, oh: &Id) -> bool {
        fs::symlink_metadata(self.object_path(oh)).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// Committed here, or reachable through a glue stub.
    pub fn available(&self, oh: &Id) -> bool {
        self.has_object(oh) || (self.is_glue(oh) && self.glue_store_root(oh).is_some())
    }

    /// The physical directory to bind-mount for `oh`: glue stubs are resolved, because
    /// their absolute targets do not exist inside the sandbox.
    pub fn mount_source(&self, oh: &Id) -> Result<PathBuf> {
        let p = self.object_path(oh);
        if self.is_glue(oh) {
            Ok(fs::canonicalize(&p)?)
        } else {
            Ok(p)
        }
    }

    /// Nix's NAR hash of an object (SRI, `sha256-…`), for passing it to a Nix evaluation as a
    /// locked tree (D-84). Cached in `cache/nar/` per OH: an object never changes.
    pub fn object_nar_hash(&self, oh: &Id) -> Result<String> {
        let cached = self.root.join("cache/nar").join(oh.digest.sharded_path());
        if let Ok(h) = fs::read_to_string(&cached)
            && h.starts_with("sha256-")
        {
            return Ok(h);
        }
        let h = crate::nar::nar_hash(&self.mount_source(oh)?)?;
        if self.writable() {
            self.write_cache_entry(&cached, h.as_bytes())?;
        }
        Ok(h)
    }

    /// Root of the store a glue stub points into (`<root>/o/<sh>/<hex>`), if it is one
    /// and the target object is committed there.
    pub(crate) fn glue_store_root(&self, oh: &Id) -> Option<PathBuf> {
        let target = fs::canonicalize(self.object_path(oh)).ok()?;
        let root = target.parent()?.parent()?.parent()?.to_owned();
        root.join("m").join(format!("{}.json", oh.digest.sharded_path())).exists().then_some(root)
    }

    /// Create a glue stub for an object committed in `other` (D-10). Stubs are
    /// machine-local; `xin store attach` rewrites them when a store moves.
    pub fn add_glue(&self, oh: &Id, other: &Store) -> Result<()> {
        if self.header.shared {
            return Err(StoreError::Invalid(format!(
                "{}: a shared store must be closure-complete; it can't hold glue stubs",
                self.root.display()
            )));
        }
        if !other.has_object(oh) {
            return Err(StoreError::MissingRef(*oh));
        }
        let target = fs::canonicalize(other.object_path(oh))?;
        let link = self.object_path(oh);
        self.ensure_dir(link.parent().expect("sharded path"))?;
        match fs_err::os::unix::fs::symlink(&target, &link) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Keep a failed output for inspection: `failed/<ih-prefix>/<attempt>/<name>` (D-34, D-79).
    /// It is made owner-writable again, so it can be entered and modified (`xin job enter`).
    /// Returns the store-relative path of the attempt directory.
    pub fn keep_failed(&self, stage: Stage, ih: &Id, attempt: &str, name: &str) -> Result<String> {
        let rel = format!("failed/{}/{attempt}", self.failed_name(ih)?);
        let dir = self.root.join(&rel);
        self.ensure_dir(&dir)?;
        let payload = stage.payload();
        if fs::symlink_metadata(&payload).is_ok() {
            make_writable(&payload)?;
            let dst = dir.join(name);
            match fs::rename(&payload, &dst) {
                Ok(()) => {}
                // A stage of another store on another filesystem (a placed build, D-43).
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                    crate::ingest::copy_tree(&payload, &dst)?;
                    force_remove(&payload)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(rel)
    }

    /// Put an attempt's logs into its directory (`rel`, from [`Store::keep_failed`]):
    /// `stdout.log` and `stderr.log`, relative symlinks to the logs in `l/` (D-79). Output names
    /// are `[A-Za-z0-9_]+`, so these never clash with one.
    pub fn link_failed_logs(&self, rel: &str, stdout: &Id, stderr: &Id) -> Result<()> {
        let up = "../".repeat(Path::new(rel).components().count());
        for (name, log) in [("stdout.log", stdout), ("stderr.log", stderr)] {
            let target = format!("{up}l/{}", log.digest.sharded_path());
            fs_err::os::unix::fs::symlink(&target, self.root.join(rel).join(name))?;
        }
        Ok(())
    }

    /// The directory of `ih` in `failed/` (D-79): the one whose `ih` file names it, else a new
    /// one, named by the shortest prefix of the IH, at least 8 hex digits, that no other recipe
    /// in `d/` and no other directory in `failed/` shares. Created complete (its `ih` file in a
    /// stage, then renamed), so concurrent failures of one IH agree on it.
    fn failed_name(&self, ih: &Id) -> Result<String> {
        let base = self.root.join("failed");
        self.ensure_dir(&base)?;
        let hex = ih.digest.to_hex();
        loop {
            let existing = self.failed_dirs()?;
            if let Some((name, _)) = existing.iter().find(|(_, i)| i == ih) {
                return Ok(name.clone());
            }
            let mut others: BTreeSet<String> = existing.into_iter().map(|(n, _)| n).collect();
            if let Ok(shard) = fs::read_dir(self.root.join("d").join(&hex[..2])) {
                for e in shard.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    let n = n.strip_suffix(".json").unwrap_or(&n);
                    if n != hex {
                        others.insert(n.to_owned());
                    }
                }
            }
            let len = (8..hex.len()).find(|&n| !others.iter().any(|o| o.starts_with(&hex[..n]))).unwrap_or(hex.len());
            let name = &hex[..len];
            let stage = self.stage()?;
            let tmp = stage.dir.join("failed");
            fs::create_dir(&tmp)?;
            set_mode(&tmp, meta_dir_mode(&self.header))?;
            write_file(&tmp.join(FAILED_IH), format!("{ih}\n").as_bytes(), self.header.read.file_mode())?;
            match fs::rename(&tmp, base.join(name)) {
                Ok(()) => return Ok(name.to_owned()),
                // Another process was first: look again.
                Err(e) if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// The directories in `failed/` and the IHs they hold (D-79); without an `ih` file, none.
    fn failed_dirs(&self) -> Result<Vec<(String, Id)>> {
        let mut out = Vec::new();
        let Ok(dirs) = fs::read_dir(self.root.join("failed")) else { return Ok(out) };
        for d in dirs {
            let d = d?;
            let Ok(text) = fs::read_to_string(d.path().join(FAILED_IH)) else { continue };
            let Ok(ih) = Id::parse_as(HashKind::Ih, text.trim()) else { continue };
            out.push((d.file_name().to_string_lossy().into_owned(), ih));
        }
        Ok(out)
    }

    /// The IH of a directory in `failed/` (`<name>`, D-79).
    pub fn failed_ih(&self, name: &str) -> Result<Option<Id>> {
        Ok(self.failed_dirs()?.into_iter().find(|(n, _)| n == name).map(|(_, ih)| ih))
    }

    /// Kept failures: (ih, attempt, store-relative path), oldest attempt first per ih.
    pub fn list_failed(&self) -> Result<Vec<(Id, String, String)>> {
        let mut out = Vec::new();
        for (name, ih) in self.failed_dirs()? {
            let mut attempts: Vec<String> = fs::read_dir(self.root.join("failed").join(&name))?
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
        let empty = fs::read_dir(&dir).is_ok_and(|mut it| it.all(|e| e.is_ok_and(|e| e.file_name() == FAILED_IH)));
        if empty {
            let _ = fs::remove_file(dir.join(FAILED_IH));
            let _ = fs::remove_dir(&dir);
        }
    }

    /// `xin failed gc`: delete all but the newest `keep` attempts per IH.
    /// Returns the number of attempts removed.
    pub fn gc_failed(&self, keep: usize) -> Result<usize> {
        let all = self.list_failed()?;
        let mut removed = 0;
        let mut i = 0;
        while i < all.len() {
            let ih = all[i].0;
            let group: Vec<_> = all[i..].iter().take_while(|(x, _, _)| *x == ih).collect();
            let n = group.len();
            for (_, _, rel) in group.iter().take(n.saturating_sub(keep)) {
                force_remove(&self.root.join(rel))?;
                removed += 1;
            }
            if let Some(dir) = Path::new(&group[0].2).parent() {
                self.remove_failed_dir_if_empty(dir);
            }
            i += n;
        }
        Ok(removed)
    }

    /// Record "`ih` produced `outputs`" (§4.5, D-4). All outputs must be committed.
    pub fn claim(&self, ih: &Id, outputs: &BTreeMap<String, Id>, exec: Option<&str>) -> Result<ClaimOutcome> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        for oh in outputs.values() {
            if oh.kind != HashKind::Oh || !self.has_object(oh) {
                return Err(StoreError::OutputNotCommitted(*oh));
            }
        }
        let outputs_v = outputs_value(outputs);
        let record = Value::object([
            ("v", Value::Int(1)),
            ("ih", Value::id(*ih)),
            ("outputs", outputs_v.clone()),
            (
                "by",
                Value::object([
                    ("store_id", Value::str(&self.header.store_id)),
                    ("host", Value::str(hostname())),
                    ("uid", Value::Int(i64::from(unsafe { libc::getuid() }))),
                ]),
            ),
            ("first_seen", Value::Int(unix_now())),
            ("exec", exec.map_or(Value::Null, Value::str)),
            ("sig", Value::Null),
        ])
        .pretty();

        let tmp = lease.tmp.join(format!("claim-{}", random_hex(8)));
        write_file(&tmp, &record, self.header.read.file_mode())?;
        let dst = self.claim_path(ih);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        let linked = fs::hard_link(&tmp, &dst);
        let outcome = match linked {
            Ok(()) => ClaimOutcome::New,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let existing = fs::read(&dst)?;
                if fs::metadata(&tmp)?.nlink() == 2 {
                    // NFS: link() reported failure after succeeding on a retransmit.
                    // Our staged file having a second link proves the claim is ours.
                    ClaimOutcome::New
                } else {
                    let canonical = parse_claim_outputs(&dst, &existing)?;
                    if outputs_value(&canonical) == outputs_v {
                        ClaimOutcome::Same
                    } else {
                        self.record_conflict(ih, &tmp, &outputs_v)?;
                        ClaimOutcome::Conflict { canonical }
                    }
                }
            }
            Err(e) => return Err(e.into()),
        };
        let _ = fs::remove_file(&tmp);
        // After the claim (alternate claims included): the index only points at claims.
        for oh in outputs.values() {
            self.index_producer(oh, &ih.digest.to_hex(), b"")?;
        }
        Ok(outcome)
    }

    /// `p/<sh>/<oh>/<name>`: "this object was produced by …" (D-37). Write-once.
    fn index_producer(&self, oh: &Id, name: &str, content: &[u8]) -> Result<()> {
        let dst = self.root.join("p").join(oh.digest.sharded_path()).join(name);
        self.put_immutable(&dst, content)
    }

    /// Record that `oh` was ingested from `src` (D-37).
    pub(crate) fn index_ingest(&self, oh: &Id, src: &Path) -> Result<()> {
        let name = format!("ingest-{}.json", &Digest::of(src.as_os_str().as_bytes()).to_hex()[..32]);
        let rec = Value::object([
            ("v", Value::Int(1)),
            ("path", Value::bytes(src.as_os_str().as_bytes())),
            ("first_seen", Value::Int(unix_now())),
        ]);
        self.index_producer(oh, &name, &rec.pretty())
    }

    /// What produced `oh` (D-37): the jobs (by IH) whose claims name it, and the paths
    /// it was ingested from. Follows a glue stub into the other store.
    pub fn producers(&self, oh: &Id) -> Result<Vec<Producer>> {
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
                Err(e) => return Err(e.into()),
            };
            for e in it {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("ingest-") {
                    let corrupt = |why: &str| StoreError::Corrupt {
                        path: e.path(),
                        why: why.to_owned(),
                    };
                    let Value::Object(m) = Value::decode_lenient(&fs::read(e.path())?)? else {
                        return Err(corrupt("not an object"));
                    };
                    let path = m.get("path").ok_or_else(|| corrupt("path"))?.as_bytes()?;
                    let first_seen = match m.get("first_seen") {
                        Some(Value::Int(t)) => *t,
                        _ => 0,
                    };
                    out.push(Producer::Ingest { path, first_seen });
                } else if let Ok(d) = Digest::from_hex(&name) {
                    let p = Producer::Job(Id::new(HashKind::Ih, d));
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Execution records of `ih`, oldest first: (store-relative path, record).
    pub fn exec_records(&self, ih: &Id) -> Result<Vec<(String, Value)>> {
        let rel_dir = format!("x/{}", ih.digest.sharded_path());
        let mut names: Vec<String> = match fs::read_dir(self.root.join(&rel_dir)) {
            Ok(it) => it.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned())).collect::<io::Result<_>>()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        // `<unix-ts>-<rand>.json`: numeric order of the timestamp is chronological.
        names.sort_by_key(|n| (n.split('-').next().and_then(|t| t.parse::<u64>().ok()), n.clone()));
        names
            .into_iter()
            .map(|n| {
                let rel = format!("{rel_dir}/{n}");
                let v = Value::decode_lenient(&fs::read(self.root.join(&rel))?)?;
                Ok((rel, v))
            })
            .collect()
    }

    /// Where a log (`log_…`) is stored.
    pub fn log_path(&self, log: &Id) -> PathBuf {
        self.root.join("l").join(log.digest.sharded_path())
    }

    fn record_conflict(&self, ih: &Id, tmp: &Path, outputs_v: &Value) -> Result<()> {
        let base = self.claim_path(ih);
        let alt_dir = base.with_extension("alt");
        self.ensure_dir(&alt_dir)?;
        let alt = alt_dir.join(format!("{}.json", Digest::of(&outputs_v.encode()).to_hex()));
        match fs::hard_link(tmp, &alt) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let marker = base.with_extension("conflict");
        match fs::OpenOptions::new().write(true).create_new(true).mode(self.header.read.file_mode()).open(&marker) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    /// Look up many IHs at once (D-47): the shape every store tier answers, so that an
    /// evaluation asks each tier once per wave, not once per job. Locally, a `stat` each.
    pub fn lookup_many(&self, ihs: &[Id]) -> Result<BTreeMap<Id, Realisation>> {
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
    pub fn alternates(&self, ih: &Id) -> Result<Vec<BTreeMap<String, Id>>> {
        let dir = self.claim_path(ih).with_extension("alt");
        let it = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut out = vec![];
        for e in it {
            let path = e?.path();
            if path.extension().is_some_and(|x| x == "json") {
                out.push(parse_claim_outputs(&path, &fs::read(&path)?)?);
            }
        }
        Ok(out)
    }

    /// Look up the canonical realisation of `ih`.
    pub fn lookup(&self, ih: &Id) -> Result<Option<Realisation>> {
        let path = self.claim_path(ih);
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Ok(Some(Realisation {
            outputs: parse_claim_outputs(&path, &data)?,
            conflicted: path.with_extension("conflict").exists(),
        }))
    }

    /// Logical deletion (§6.2 phase 1): remove the manifest, then move the object
    /// aside within its shard directory. Works for any user with write access.
    pub fn trash(&self, oh: &Id) -> Result<bool> {
        self.drop_reference_record(oh)?;
        for m in [self.manifest_path(oh), self.tree_path(oh)] {
            match fs::remove_file(&m) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let o = self.object_path(oh);
        let t = o.with_file_name(format!(".trash-{}-{}", oh.digest.to_hex(), random_hex(4)));
        match fs::rename(&o, &t) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Remove committed objects (`xin store forget`, D-92): each one's manifest, then the
    /// object, as GC's first phase does ([`Store::trash`]). An object another committed object
    /// still references is kept (that closure would break): one outside `ohs`, or one of `ohs`
    /// that is kept itself; so within `ohs`, dependents may go with what they reference.
    /// Returned: for each of `ohs`, what keeps it (empty: removed, or with `dry_run` it would
    /// be). Claims that name them stay: a job whose output is gone runs again.
    pub fn forget(&self, ohs: &BTreeSet<Id>, dry_run: bool) -> Result<BTreeMap<Id, Vec<Id>>> {
        // Who refers to each of them: one pass over the manifests.
        let mut referrers: BTreeMap<Id, Vec<Id>> = ohs.iter().map(|oh| (*oh, vec![])).collect();
        let m = self.root.join("m");
        let shards = match fs::read_dir(&m) {
            Ok(it) => it.collect::<io::Result<Vec<_>>>()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.into()),
        };
        for shard in shards {
            for e in fs::read_dir(shard.path())? {
                let name = e?.file_name();
                let Some(hex) = name.to_str().and_then(|n| n.strip_suffix(".json")) else { continue };
                let Ok(d) = Digest::from_hex(hex) else { continue };
                let other = Id::new(HashKind::Oh, d);
                if !self.has_object(&other) {
                    continue;
                }
                for r in self.refs(&other)? {
                    if r != other
                        && let Some(v) = referrers.get_mut(&r)
                    {
                        v.push(other);
                    }
                }
            }
        }
        // Kept: referred to by an object that stays (outside the set, or kept); to a fixed point.
        let mut kept: BTreeSet<Id> = BTreeSet::new();
        loop {
            let more: Vec<Id> = referrers
                .iter()
                .filter(|(oh, by)| !kept.contains(*oh) && by.iter().any(|o| !ohs.contains(o) || kept.contains(o)))
                .map(|(oh, _)| *oh)
                .collect();
            if more.is_empty() {
                break;
            }
            kept.extend(more);
        }
        let mut out = BTreeMap::new();
        for (oh, by) in referrers {
            let keeping: Vec<Id> = by.into_iter().filter(|o| !ohs.contains(o) || kept.contains(o)).collect();
            if keeping.is_empty() && !dry_run {
                self.trash(&oh)?;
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
    fn read_manifest(&self, oh: &Id) -> Result<(PathBuf, BTreeMap<String, Value>)> {
        let path = self.meta_path(oh, "json");
        let data = fs::read(&path)?;
        let Value::Object(m) = Value::decode_lenient(&data)? else {
            return Err(StoreError::Corrupt {
                path,
                why: "not an object".into(),
            });
        };
        Ok((path, m))
    }

    /// `m/<sh>/<hex>.<ext>` of `oh`: here, or in the store a glue stub points into.
    fn meta_path(&self, oh: &Id, ext: &str) -> PathBuf {
        let path = self.root.join("m").join(format!("{}.{ext}", oh.digest.sharded_path()));
        if !self.manifest_path(oh).exists()
            && let Some(other) = self.glue_store_root(oh)
        {
            return other.join("m").join(format!("{}.{ext}", oh.digest.sharded_path()));
        }
        path
    }

    /// A committed object's manifest (§4.4) without its tree: size, file count, references.
    /// Also through a glue stub. The tree: [`Store::tree`].
    pub fn manifest(&self, oh: &Id) -> Result<BTreeMap<String, Value>> {
        Ok(self.read_manifest(oh)?.1)
    }

    /// A committed object's tree as its manifest describes it (`t`/`e`/`h` nodes, §4.4), read
    /// from its own file (D-94). Also through a glue stub.
    pub fn tree_value(&self, oh: &Id) -> Result<Value> {
        let path = self.meta_path(oh, "tree");
        let corrupt = |why: &str| StoreError::Corrupt { path: path.clone(), why: why.into() };
        let Value::Object(mut m) = Value::decode_lenient(&fs::read(&path)?)? else { return Err(corrupt("not an object")) };
        if m.get("v") != Some(&Value::Int(1)) {
            return Err(corrupt("unknown version"));
        }
        if m.get("oh") != Some(&Value::id(*oh)) {
            return Err(corrupt("the tree of another object"));
        }
        m.remove("tree").ok_or_else(|| corrupt("no tree"))
    }

    /// A committed object's tree (D-94). Its OH is not checked here: the file names it.
    pub fn tree(&self, oh: &Id) -> Result<Node> {
        crate::archive::tree_from_value(&self.tree_value(oh)?).map_err(|e| StoreError::Corrupt {
            path: self.meta_path(oh, "tree"),
            why: e.to_string(),
        })
    }

    /// The whole manifest, tree included, as remotes send it (D-49).
    pub fn wire_manifest(&self, oh: &Id) -> Result<BTreeMap<String, Value>> {
        let mut m = self.manifest(oh)?;
        m.insert("tree".into(), self.tree_value(oh)?);
        Ok(m)
    }

    /// Commit `full` (a [`manifest_value`]) as `oh`'s manifest: the tree's file first, then
    /// the manifest, the commit marker (D-28, D-94). Both are deterministic, so a writer that
    /// finds either already there writes the same bytes. `tmp`: a directory of ours on the
    /// store's filesystem.
    pub(crate) fn write_manifest(&self, oh: &Id, full: &Value, tmp: &Path) -> Result<()> {
        let (manifest, tree) = split_manifest(full)?;
        let mpath = self.manifest_path(oh);
        let mdir = mpath.parent().expect("sharded path");
        self.ensure_dirs(mdir)?;
        for (dst, bytes) in [(self.tree_path(oh), tree.encode()), (mpath.clone(), manifest.pretty())] {
            let t = tmp.join(format!("manifest-{}", random_hex(8)));
            write_file(&t, &bytes, self.header.read.file_mode())?;
            fs::rename(&t, &dst)?;
            fsync_dir(mdir)?;
        }
        Ok(())
    }

    /// The direct xin references of a committed object (its manifest's `refs`).
    pub fn refs(&self, oh: &Id) -> Result<Vec<Id>> {
        let (path, m) = self.read_manifest(oh)?;
        manifest_strings(&path, &m, "refs")?
            .iter()
            .map(|s| Ok(Id::parse_as(HashKind::Oh, s)?))
            .collect()
    }

    /// The Nix paths a committed object references (its manifest's `nix_refs`).
    pub fn nix_refs(&self, oh: &Id) -> Result<Vec<NixPath>> {
        let (path, m) = self.read_manifest(oh)?;
        manifest_strings(&path, &m, "nix_refs")?
            .iter()
            .map(|s| {
                NixPath::new(s).map_err(|e| StoreError::Corrupt {
                    path: path.clone(),
                    why: e.to_string(),
                })
            })
            .collect()
    }

    /// `n/<sh>/<basename>.json`, sharded by the first characters of the Nix hash.
    pub fn nix_record_path(&self, p: &NixPath) -> PathBuf {
        let b = p.basename();
        self.root.join("n").join(&b[..SHARD_CHARS]).join(format!("{b}.json"))
    }

    /// Record an imported Nix path (D-14). Replaces an existing record, so a path can
    /// move from `rooted` to `copied`.
    pub fn put_nix_import(&self, rec: &NixImport) -> Result<()> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let dst = self.nix_record_path(&rec.path);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        let tmp = lease.tmp.join(format!("nix-{}", random_hex(8)));
        write_file(&tmp, &rec.to_value().pretty(), self.header.read.file_mode())?;
        fs::rename(&tmp, &dst)?;
        Ok(())
    }

    pub fn nix_import(&self, p: &NixPath) -> Result<Option<NixImport>> {
        let path = self.nix_record_path(p);
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let rec = NixImport::from_value(&Value::decode_lenient(&data)?)
            .map_err(|why| StoreError::Corrupt { path, why })?;
        Ok(Some(rec))
    }

    /// Copy the Nix path of `rec` into this store as an object and record it as `copied`
    /// (D-106). The copy's NAR hash must be the one Nix reported. Its references must be
    /// imported already (a copied path's closure is copied with it, references first).
    /// Returns the object; a path that is already copied is left as it is.
    pub fn copy_nix_import(&self, rec: &NixImport) -> Result<Id> {
        if let Some(NixImport { mode: ImportMode::Copied(oh), .. }) = self.nix_import(&rec.path)?
            && self.available(&oh)
        {
            return Ok(oh);
        }
        let st = self.stage()?;
        crate::ingest::copy_tree(rec.path.as_path(), &st.payload())?;
        let oh = self.commit(&st, &ScanSpec::default())?.oh;
        let got = self.object_nar_hash(&oh)?;
        if got != rec.nar_hash {
            return Err(StoreError::NixCopyMismatch {
                path: rec.path.clone(),
                expected: rec.nar_hash.clone(),
                got,
            });
        }
        self.put_nix_import(&NixImport {
            mode: ImportMode::Copied(oh),
            ..rec.clone()
        })?;
        Ok(oh)
    }

    /// `n/<sh>/<basename>.archive.json`: how an archived Nix path was made (D-106).
    pub fn nix_archive_path(&self, p: &NixPath) -> PathBuf {
        let b = p.basename();
        self.root.join("n").join(&b[..SHARD_CHARS]).join(format!("{b}.archive.json"))
    }

    pub fn put_nix_archive(&self, rec: &NixArchive) -> Result<()> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let dst = self.nix_archive_path(&rec.path);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        let tmp = lease.tmp.join(format!("nix-{}", random_hex(8)));
        write_file(&tmp, &rec.to_value().pretty(), self.header.read.file_mode())?;
        fs::rename(&tmp, &dst)?;
        Ok(())
    }

    pub fn nix_archive(&self, p: &NixPath) -> Result<Option<NixArchive>> {
        let path = self.nix_archive_path(p);
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let rec = NixArchive::from_value(&Value::decode_lenient(&data)?).map_err(|why| StoreError::Corrupt { path, why })?;
        Ok(Some(rec))
    }

    /// Imported, and its content is where the import mode says.
    pub fn nix_available(&self, p: &NixPath) -> bool {
        match self.nix_import(p) {
            Ok(Some(NixImport { mode: ImportMode::Rooted, .. })) => p.as_path().exists(),
            Ok(Some(NixImport { mode: ImportMode::Copied(oh), .. })) => self.available(&oh),
            _ => false,
        }
    }

    /// The host directory to bind-mount at `p` in the sandbox.
    pub fn nix_mount_source(&self, p: &NixPath) -> Result<PathBuf> {
        match self.nix_import(p)? {
            Some(NixImport { mode: ImportMode::Copied(oh), .. }) => self.mount_source(&oh),
            Some(_) => Ok(p.as_path().to_owned()),
            None => Err(StoreError::NixNotImported(p.clone())),
        }
    }

    /// The Nix closure of `roots`, from the import records.
    pub fn nix_closure(&self, roots: impl IntoIterator<Item = NixPath>) -> Result<BTreeSet<NixPath>> {
        let mut seen = BTreeSet::new();
        let mut todo: Vec<NixPath> = roots.into_iter().collect();
        while let Some(p) = todo.pop() {
            if seen.contains(&p) {
                continue;
            }
            let rec = self.nix_import(&p)?.ok_or_else(|| StoreError::NixNotImported(p.clone()))?;
            todo.extend(rec.refs);
            seen.insert(p);
        }
        Ok(seen)
    }

    /// Where the indirect Nix GC root for `p` lives: `roots/nix/<basename>` (D-14).
    /// Creates `roots/nix/` if needed.
    pub fn nix_root_link(&self, p: &NixPath) -> Result<PathBuf> {
        let dir = self.root.join("roots/nix");
        self.ensure_dir(&dir)?;
        Ok(dir.join(p.basename()))
    }

    /// The runtime closure of `roots`: the roots plus everything reachable via `refs`.
    pub fn closure(&self, roots: impl IntoIterator<Item = Id>) -> Result<BTreeSet<Id>> {
        let mut seen = BTreeSet::new();
        let mut todo: Vec<Id> = roots.into_iter().collect();
        while let Some(oh) = todo.pop() {
            if seen.insert(oh) {
                todo.extend(self.refs(&oh)?);
            }
        }
        Ok(seen)
    }

    /// Store a resolved recipe (hashed part) in `d/`; returns its IH (D-24).
    pub fn put_recipe(&self, recipe: &Value) -> Result<Id> {
        let (bytes, ih) = recipe.encode_with_id(HashKind::Ih);
        let dst = self.root.join("d").join(format!("{}.json", ih.digest.sharded_path()));
        self.put_immutable(&dst, &bytes)?;
        Ok(ih)
    }

    /// Store an execution record (§4.6). Returns its path relative to the store root.
    pub fn put_exec_record(&self, ih: &Id, record: &Value) -> Result<String> {
        let rel = format!("x/{}/{}-{}.json", ih.digest.sharded_path(), unix_now(), random_hex(4));
        self.put_immutable(&self.root.join(&rel), &record.pretty())?;
        Ok(rel)
    }

    /// Move a log file (written inside one of our stages) into `l/` (content-addressed).
    /// Logs are stored uncompressed for now; the `log_` id is the hash of the stored bytes.
    pub fn put_log_file(&self, path: &Path) -> Result<Id> {
        let mut h = blake3::Hasher::new();
        let mut f = fs::File::open(path)?;
        io::copy(&mut f, &mut h)?;
        let id = Id::new(HashKind::Log, Digest(*h.finalize().as_bytes()));
        let dst = self.root.join("l").join(id.digest.sharded_path());
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        set_mode(path, self.header.read.file_mode())?;
        match fs::hard_link(path, &dst) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let _ = fs::remove_file(path);
        Ok(id)
    }

    /// Write-once record: stage in our lease, then link into place (existing = fine).
    pub(crate) fn put_immutable(&self, dst: &Path, bytes: &[u8]) -> Result<()> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        if dst.exists() {
            return Ok(());
        }
        let mut dir = PathBuf::new();
        for c in dst.parent().expect("record path").strip_prefix(&self.root).expect("in store").components() {
            dir.push(c);
            self.ensure_dir(&self.root.join(&dir))?;
        }
        let tmp = lease.tmp.join(format!("rec-{}", random_hex(8)));
        write_file(&tmp, bytes, self.header.read.file_mode())?;
        let r = fs::hard_link(&tmp, dst);
        let _ = fs::remove_file(&tmp);
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.into()),
        }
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
            Err(e) => Err(e.into()),
        }
    }

    fn take_lease(&self) -> Result<Lease> {
        let name = random_hex(16);
        let file = self.root.join("roots/tmp").join(&name);
        let info = lease_info().pretty();
        write_file(&file, &info, 0o640)?;
        let tmp = self.root.join("tmp").join(&name);
        if let Err(e) = fs::create_dir(&tmp) {
            let _ = fs::remove_file(&file);
            return Err(e.into());
        }
        Ok(Lease { file, tmp })
    }

    /// Replace a file below `cache/` (rebuildable data, never authoritative).
    /// Write a file under `cache/` (derived data: ingest stat cache, estimates), atomically.
    pub fn write_cache_entry(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let mut dir = PathBuf::new();
        for c in path.parent().expect("cache path").strip_prefix(&self.root).expect("in store").components() {
            dir.push(c);
            self.ensure_dir(&self.root.join(&dir))?;
        }
        let tmp = lease.tmp.join(format!("cache-{}", random_hex(8)));
        write_file(&tmp, bytes, 0o640)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Number of objects (including glue stubs) in `o/`.
    pub fn object_count(&self) -> usize {
        let Ok(shards) = fs::read_dir(self.root.join("o")) else { return 0 };
        shards
            .flatten()
            .filter_map(|sh| fs::read_dir(sh.path()).ok())
            .map(|it| it.flatten().filter(|e| !e.file_name().as_encoded_bytes().starts_with(b".")).count())
            .sum()
    }

    /// Leases of other processes that may still be alive: all leases of other hosts
    /// (we can't check them) and live ones of this host.
    pub fn other_leases(&self) -> usize {
        live_leases(&self.root, self.lease.as_ref().map(|l| l.file.as_path()))
    }

    fn drop_lease(&mut self) {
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
            return Err(StoreError::InUse(others));
        }
        self.lease = None; // everything goes, including our lease
        Ok(force_remove(&self.root)?)
    }

    /// Recovery on open (D-27 step 5): dead leases of this host, our own trash.
    fn recover(&self) {
        if let Ok(it) = fs::read_dir(self.root.join("roots/tmp")) {
            for e in it.flatten() {
                let Ok(data) = fs::read(e.path()) else { continue };
                let Ok(Value::Object(m)) = Value::decode_lenient(&data) else { continue };
                if lease_is_dead(&m) {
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

fn outputs_value(outputs: &BTreeMap<String, Id>) -> Value {
    Value::object(outputs.iter().map(|(k, v)| (k.clone(), Value::id(*v))))
}

fn parse_claim_outputs(path: &Path, data: &[u8]) -> Result<BTreeMap<String, Id>> {
    let corrupt = |why: &str| StoreError::Corrupt {
        path: path.to_owned(),
        why: why.to_owned(),
    };
    let v = Value::decode_lenient(data)?;
    let Value::Object(m) = v else { return Err(corrupt("not an object")) };
    let Some(Value::Object(outs)) = m.get("outputs") else {
        return Err(corrupt("missing outputs"));
    };
    outs.iter()
        .map(|(k, v)| match v {
            Value::Str(s) => Ok((k.clone(), Id::parse_as(HashKind::Oh, s)?)),
            _ => Err(corrupt("output is not a string")),
        })
        .collect()
}

fn manifest_strings(path: &Path, m: &BTreeMap<String, Value>, key: &str) -> Result<Vec<String>> {
    let corrupt = |why: String| StoreError::Corrupt {
        path: path.to_owned(),
        why,
    };
    let Some(Value::Array(a)) = m.get(key) else {
        return Err(corrupt(format!("missing {key}")));
    };
    a.iter()
        .map(|x| match x {
            Value::Str(s) => Ok(s.clone()),
            _ => Err(corrupt(format!("{key}: not a string"))),
        })
        .collect()
}

/// The manifest (§4.4): a pure function of the object and its references. This is the
/// whole of it, as remotes send it; the store keeps the tree in a file of its own
/// ([`split_manifest`], D-94).
pub fn manifest_value(node: &Node, refs: &BTreeSet<Digest>, nix_refs: &BTreeSet<NixPath>) -> Value {
    fn tree(n: &Node) -> Value {
        match n {
            Node::File { exec, size, blob, .. } => Value::object([
                ("t", Value::str("f")),
                ("x", Value::Bool(*exec)),
                ("size", Value::Int(i64::try_from(*size).expect("file size within 2^53"))),
                ("h", Value::id(Id::new(HashKind::Blob, *blob))),
            ]),
            Node::Symlink { target, .. } => {
                Value::object([("t", Value::str("l")), ("to", Value::bytes(target))])
            }
            Node::Dir { entries, .. } => Value::object([
                ("t", Value::str("d")),
                (
                    "e",
                    Value::Array(
                        entries
                            .iter()
                            .map(|(name, child)| Value::Array(vec![Value::bytes(name), tree(child)]))
                            .collect(),
                    ),
                ),
            ]),
        }
    }
    Value::object([
        ("v", Value::Int(1)),
        ("oh", Value::id(node.oh())),
        ("size", Value::Int(i64::try_from(node.total_size()).expect("size within 2^53"))),
        ("files", Value::Int(node.file_count() as i64)),
        ("tree", tree(node)),
        (
            "refs",
            Value::Array(refs.iter().map(|d| Value::id(Id::new(HashKind::Oh, *d))).collect()),
        ),
        ("nix_refs", Value::Array(nix_refs.iter().map(|p| Value::str(p.as_str())).collect())),
        ("abs_refs", Value::Array(vec![])),
    ])
}

/// A whole manifest as the store keeps it (D-94): the manifest without `tree`, and the tree's
/// file, `{"v": 1, "oh", "tree"}`.
pub fn split_manifest(full: &Value) -> Result<(Value, Value)> {
    let bad = |why: &str| StoreError::Invalid(format!("manifest: {why}"));
    let Value::Object(m) = full else { return Err(bad("not an object")) };
    let mut m = m.clone();
    let tree = m.remove("tree").ok_or_else(|| bad("no tree"))?;
    let oh = m.get("oh").cloned().ok_or_else(|| bad("no oh"))?;
    Ok((Value::Object(m), Value::object([("v", Value::Int(1)), ("oh", oh), ("tree", tree)])))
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
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StoreError::NotAStore(root.to_owned())),
        Err(e) => return Err(e.into()),
    };
    let (from, header) = Header::from_bytes_any(&hpath, &data)?;
    if from == STORE_FORMAT {
        return Ok(Upgraded { from, manifests: 0 });
    }
    let others = live_leases(root, None);
    if others > 0 {
        return Err(StoreError::UpgradeInUse(others));
    }
    let tmp = root.join("tmp");
    let mut manifests = 0;
    let shards = match fs::read_dir(root.join("m")) {
        Ok(it) => it.collect::<io::Result<Vec<_>>>()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    for shard in shards {
        let mut changed = false;
        for e in fs::read_dir(shard.path())? {
            let path = e?.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let full = Value::decode_lenient(&fs::read(&path)?)?;
            let Value::Object(m) = &full else {
                return Err(StoreError::Corrupt { path, why: "not an object".into() });
            };
            if !m.contains_key("tree") {
                continue; // done before an interruption
            }
            let (manifest, tree) = split_manifest(&full)?;
            for (dst, bytes) in [(path.with_extension("tree"), tree.encode()), (path.clone(), manifest.pretty())] {
                let t = tmp.join(format!(".upgrade-{}", random_hex(8)));
                write_file(&t, &bytes, header.read.file_mode())?;
                fs::rename(&t, &dst)?;
            }
            manifests += 1;
            changed = true;
        }
        if changed {
            fsync_dir(&shard.path())?;
        }
    }
    let t = tmp.join(format!(".header-{}", random_hex(8)));
    write_file(&t, &header.to_value().pretty(), header.read.file_mode())?;
    fs::rename(&t, &hpath)?;
    fsync_dir(root)?;
    Ok(Upgraded { from, manifests })
}

/// Leases in `root` other than `ours` that may still be alive: all of other hosts (we can't
/// check them) and live ones of this host.
fn live_leases(root: &Path, ours: Option<&Path>) -> usize {
    let Ok(it) = fs::read_dir(root.join("roots/tmp")) else { return 0 };
    it.flatten()
        .filter(|e| Some(e.path().as_path()) != ours)
        .filter(|e| {
            let Ok(Value::Object(m)) = fs::read(e.path()).map_err(drop).and_then(|d| Value::decode_lenient(&d).map_err(drop))
            else {
                return true;
            };
            !lease_is_dead(&m)
        })
        .count()
}

fn meta_dir_mode(h: &Header) -> u32 {
    let base = match h.read {
        ReadPolicy::Group => 0o750,
        ReadPolicy::World => 0o755,
    };
    if h.shared { base | 0o020 | 0o2000 } else { base }
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    Ok(fs::set_permissions(p, Permissions::from_mode(mode))?)
}

pub(crate) fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        ?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    set_mode(path, mode)
}

fn fsync_dir(dir: &Path) -> Result<()> {
    Ok(fs::File::open(dir)?.sync_all()?)
}

fn syncfs(path: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(path)?;
    // SAFETY: f is an open file descriptor.
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(e.kind(), format!("syncfs {}: {e}", path.display())).into());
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
    fs::read_to_string(path).map(|s| s.trim().to_owned()).unwrap_or_default()
}

pub(crate) fn hostname() -> String {
    read_trimmed("/proc/sys/kernel/hostname")
}

fn boot_id() -> String {
    read_trimmed("/proc/sys/kernel/random/boot_id")
}

/// A lease (or `gc.lock`) of this host whose process is gone. Other hosts' leases
/// can't be checked and never count as dead.
pub(crate) fn lease_is_dead(m: &BTreeMap<String, Value>) -> bool {
    let same_host = m.get("host") == Some(&Value::str(hostname()));
    let alive = m.get("boot_id") == Some(&Value::str(boot_id()))
        && matches!(m.get("pid"), Some(Value::Int(p)) if Path::new(&format!("/proc/{p}")).exists());
    same_host && !alive
}

pub(crate) fn lease_info() -> Value {
    Value::object([
        ("host", Value::str(hostname())),
        ("boot_id", Value::str(boot_id())),
        ("pid", Value::Int(i64::from(std::process::id()))),
        ("since", Value::Int(unix_now())),
    ])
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

fn new_uuid() -> String {
    let mut b = random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}
