//! A materialized on-disk store: creation, opening (D-27), the object commit
//! protocol (D-28), realisation claims (D-4, §4.5) and logical deletion (§6.2).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::canon::{CanonError, Value};
use crate::hash::{Digest, HashKind, Id, IdError};
use crate::seal::{self, ReadPolicy, ScanResult, ScanSpec, SealError};
use crate::tree::Node;

pub const STORE_FORMAT: i64 = 1;
pub const HEADER: &str = "xin-store.json";

/// Directories created by `init`. Shard directories below them are created lazily.
const DIRS: &[&str] = &[
    "o", "m", "d", "r", "x", "l", "s", "n", "ext", "b", "acks", "refs", "refs/history",
    "refs/bookmarks", "roots", "roots/tmp", "glue", "tmp", "cache",
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{0}: not a xin store (no {HEADER})")]
    NotAStore(PathBuf),
    #[error("{0}: refusing to init, directory is not empty")]
    NotEmpty(PathBuf),
    #[error("{path}: unsupported store header: {why}")]
    BadHeader { path: PathBuf, why: String },
    #[error("{path}: expected store {expected}, found {found}: store moved? run `xin attach`")]
    WrongStore {
        path: PathBuf,
        expected: String,
        found: String,
    },
    #[error("store is not writable")]
    ReadOnly,
    #[error(transparent)]
    Seal(#[from] SealError),
    #[error("absolute path captured in {path}: {pattern:?}")]
    Capture { path: PathBuf, pattern: String },
    #[error("object references {0}, which is not committed in this store (closure invariant, D-10)")]
    MissingRef(Id),
    #[error("realisation output {0} is not committed in this store")]
    OutputNotCommitted(Id),
    #[error("{path}: corrupt record: {why}")]
    Corrupt { path: PathBuf, why: String },
    #[error(transparent)]
    Canon(#[from] CanonError),
    #[error(transparent)]
    Id(#[from] IdError),
}

type Result<T, E = StoreError> = std::result::Result<T, E>;

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> StoreError + '_ {
    move |source| StoreError::Io {
        path: path.to_owned(),
        source,
    }
}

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
            ("shard_chars", Value::Int(crate::hash::SHARD_CHARS as i64)),
            ("read", Value::str(self.read.as_str())),
            ("shared", Value::Bool(self.shared)),
            ("created", Value::Int(self.created)),
        ])
    }

    fn from_bytes(path: &Path, data: &[u8]) -> Result<Self> {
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
        match m.get("xin_store") {
            Some(Value::Int(STORE_FORMAT)) => {}
            other => return Err(bad(&format!("unknown format version {other:?}"))),
        }
        for (k, want) in [("kind", "materialized"), ("hash", "blake3-256"), ("encoding", "hex")] {
            if get_str(k)? != want {
                return Err(bad(&format!("{k} must be {want:?}")));
            }
        }
        if m.get("shard_chars") != Some(&Value::Int(crate::hash::SHARD_CHARS as i64)) {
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
        Ok(Header {
            store_id: get_str("store_id")?.to_owned(),
            read,
            shared,
            created,
        })
    }
}

/// What happened when an object was committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub oh: Id,
    pub node: Node,
    pub refs: BTreeSet<Digest>,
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

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    header: Header,
    lease: Option<Lease>,
}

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
                fs::create_dir_all(root).map_err(io_at(root))?
            }
            Err(e) => return Err(io_at(root)(e)),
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
            fs::create_dir(&p).map_err(io_at(&p))?;
            set_mode(&p, dmode)?;
        }
        // The header is written last: a directory without one is not a store.
        let tmp = root.join("tmp").join(format!(".header-{}", random_hex(8)));
        write_file(&tmp, &header.to_value().encode(), header.read.file_mode())?;
        let dst = root.join(HEADER);
        fs::rename(&tmp, &dst).map_err(io_at(&dst))?;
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
            Err(e) => return Err(io_at(&hpath)(e)),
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
        };
        // Best-effort recovery before taking our own lease, so we never see ourselves.
        store.recover();
        store.lease = store.take_lease().ok();
        Ok(store)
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

    pub fn object_path(&self, oh: &Id) -> PathBuf {
        self.root.join("o").join(oh.digest.sharded_path())
    }

    pub fn manifest_path(&self, oh: &Id) -> PathBuf {
        self.root.join("m").join(format!("{}.json", oh.digest.sharded_path()))
    }

    fn claim_path(&self, ih: &Id) -> PathBuf {
        self.root.join("r").join(format!("{}.json", ih.digest.sharded_path()))
    }

    /// An object exists iff its manifest exists (§4.4).
    pub fn has_object(&self, oh: &Id) -> bool {
        self.manifest_path(oh).exists()
    }

    /// A fresh staging area inside this store's `tmp/`.
    pub fn stage(&self) -> Result<Stage> {
        let lease = self.lease.as_ref().ok_or(StoreError::ReadOnly)?;
        let dir = lease.tmp.join(random_hex(8));
        fs::create_dir(&dir).map_err(io_at(&dir))?;
        Ok(Stage { dir })
    }

    /// Seal and commit a staged object (D-28 steps 2–6).
    pub fn commit(&self, stage: Stage, scan: &ScanSpec) -> Result<Committed> {
        let payload = stage.payload();
        let policy = self.header.read;

        // 2. Seal.
        let (node, ScanResult { refs, captures }) = seal::seal(&payload, policy, scan)?;
        if let Some((path, i)) = captures.into_iter().next() {
            return Err(StoreError::Capture {
                path,
                pattern: String::from_utf8_lossy(&scan.forbidden[i]).into_owned(),
            });
        }
        let oh = node.oh();

        // 3. Closure check.
        for r in &refs {
            let rid = Id::new(HashKind::Oh, *r);
            if !self.has_object(&rid) && !self.is_glue(&rid) {
                return Err(StoreError::MissingRef(rid));
            }
        }

        // 4. Durability: the data is on disk before anything points at it.
        syncfs(&self.root)?;

        // 5. Place.
        let dst = self.object_path(&oh);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        let is_dir = matches!(node, Node::Dir { .. });
        let already_present = if is_dir {
            match fs::rename(&payload, &dst) {
                Ok(()) => {
                    seal::finish_root(&dst, policy)?;
                    false
                }
                Err(e) if matches!(e.raw_os_error(), Some(libc::EEXIST | libc::ENOTEMPTY)) => true,
                Err(e) => return Err(io_at(&dst)(e)),
            }
        } else {
            // rename() would silently replace an existing file; link() refuses.
            match fs::hard_link(&payload, &dst) {
                Ok(()) => false,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
                Err(e) => return Err(io_at(&dst)(e)),
            }
        };

        // 6. Commit: the manifest is deterministic, so writing it again is harmless
        // (it repairs a crash between steps 5 and 6).
        let mpath = self.manifest_path(&oh);
        if !mpath.exists() {
            let manifest = manifest_value(&node, &refs);
            let tmp = stage.dir.join("manifest.json");
            write_file(&tmp, &manifest.encode(), policy.file_mode())?;
            let mdir = mpath.parent().expect("sharded path");
            self.ensure_dir(mdir)?;
            fs::rename(&tmp, &mpath).map_err(io_at(&mpath))?;
            fsync_dir(mdir)?;
        }
        drop(stage);
        Ok(Committed {
            oh,
            node,
            refs,
            already_present,
        })
    }

    fn is_glue(&self, oh: &Id) -> bool {
        fs::symlink_metadata(self.object_path(oh)).is_ok_and(|m| m.file_type().is_symlink())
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
        .encode();

        let tmp = lease.tmp.join(format!("claim-{}", random_hex(8)));
        write_file(&tmp, &record, self.header.read.file_mode())?;
        let dst = self.claim_path(ih);
        self.ensure_dir(dst.parent().expect("sharded path"))?;
        let linked = fs::hard_link(&tmp, &dst);
        let outcome = match linked {
            Ok(()) => ClaimOutcome::New,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let existing = fs::read(&dst).map_err(io_at(&dst))?;
                if fs::metadata(&tmp).map_err(io_at(&tmp))?.nlink() == 2 {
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
            Err(e) => return Err(io_at(&dst)(e)),
        };
        let _ = fs::remove_file(&tmp);
        Ok(outcome)
    }

    fn record_conflict(&self, ih: &Id, tmp: &Path, outputs_v: &Value) -> Result<()> {
        let base = self.claim_path(ih);
        let alt_dir = base.with_extension("alt");
        self.ensure_dir(&alt_dir)?;
        let alt = alt_dir.join(format!("{}.json", Digest::of(&outputs_v.encode()).to_hex()));
        match fs::hard_link(tmp, &alt) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_at(&alt)(e)),
        }
        let marker = base.with_extension("conflict");
        match fs::OpenOptions::new().write(true).create_new(true).mode(self.header.read.file_mode()).open(&marker) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_at(&marker)(e)),
        }
        Ok(())
    }

    /// Look up the canonical realisation of `ih`.
    pub fn lookup(&self, ih: &Id) -> Result<Option<Realisation>> {
        let path = self.claim_path(ih);
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_at(&path)(e)),
        };
        Ok(Some(Realisation {
            outputs: parse_claim_outputs(&path, &data)?,
            conflicted: path.with_extension("conflict").exists(),
        }))
    }

    /// Logical deletion (§6.2 phase 1): remove the manifest, then move the object
    /// aside within its shard directory. Works for any user with write access.
    pub fn trash(&self, oh: &Id) -> Result<bool> {
        let m = self.manifest_path(oh);
        match fs::remove_file(&m) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_at(&m)(e)),
        }
        let o = self.object_path(oh);
        let t = o.with_file_name(format!(".trash-{}-{}", oh.digest.to_hex(), random_hex(4)));
        match fs::rename(&o, &t) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_at(&o)(e)),
        }
    }

    /// Directories outside objects: created with the store's meta-directory mode.
    fn ensure_dir(&self, dir: &Path) -> Result<()> {
        match fs::create_dir(dir) {
            Ok(()) => set_mode(dir, meta_dir_mode(&self.header)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(io_at(dir)(e)),
        }
    }

    fn take_lease(&self) -> Result<Lease> {
        let name = random_hex(16);
        let file = self.root.join("roots/tmp").join(&name);
        let info = lease_info().encode();
        write_file(&file, &info, 0o640)?;
        let tmp = self.root.join("tmp").join(&name);
        if let Err(e) = fs::create_dir(&tmp) {
            let _ = fs::remove_file(&file);
            return Err(io_at(&tmp)(e));
        }
        Ok(Lease { file, tmp })
    }

    /// Recovery on open (D-27 step 5): dead leases of this host, our own trash.
    fn recover(&self) {
        let host = hostname();
        let boot = boot_id();
        if let Ok(it) = fs::read_dir(self.root.join("roots/tmp")) {
            for e in it.flatten() {
                let Ok(data) = fs::read(e.path()) else { continue };
                let Ok(Value::Object(m)) = Value::decode_lenient(&data) else { continue };
                let same_host = m.get("host") == Some(&Value::str(&host));
                let alive = m.get("boot_id") == Some(&Value::str(&boot))
                    && matches!(m.get("pid"), Some(Value::Int(p)) if Path::new(&format!("/proc/{p}")).exists());
                if same_host && !alive {
                    let _ = force_remove(&self.root.join("tmp").join(e.file_name()));
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        let uid = unsafe { libc::getuid() };
        if let Ok(shards) = fs::read_dir(self.root.join("o")) {
            for shard in shards.flatten() {
                let Ok(it) = fs::read_dir(shard.path()) else { continue };
                for e in it.flatten() {
                    let is_trash = e.file_name().as_encoded_bytes().starts_with(b".trash-");
                    if is_trash && e.metadata().is_ok_and(|m| m.uid() == uid) {
                        let _ = force_remove(&e.path());
                    }
                }
            }
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(l) = &self.lease {
            let _ = force_remove(&l.tmp);
            let _ = fs::remove_file(&l.file);
        }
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
    let v = Value::decode_canonical(data)?;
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

/// The manifest (§4.4): a pure function of the object and its references.
pub fn manifest_value(node: &Node, refs: &BTreeSet<Digest>) -> Value {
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
        ("nix_refs", Value::Array(vec![])),
        ("abs_refs", Value::Array(vec![])),
    ])
}

fn meta_dir_mode(h: &Header) -> u32 {
    let base = match h.read {
        ReadPolicy::Group => 0o750,
        ReadPolicy::World => 0o755,
    };
    if h.shared { base | 0o020 | 0o2000 } else { base }
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).map_err(io_at(p))
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io_at(path))?;
    f.write_all(data).map_err(io_at(path))?;
    f.sync_all().map_err(io_at(path))?;
    drop(f);
    set_mode(path, mode)
}

fn fsync_dir(dir: &Path) -> Result<()> {
    fs::File::open(dir).and_then(|f| f.sync_all()).map_err(io_at(dir))
}

fn syncfs(path: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(path).map_err(io_at(path))?;
    // SAFETY: f is an open file descriptor.
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        return Err(io_at(path)(io::Error::last_os_error()));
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
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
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

fn hostname() -> String {
    read_trimmed("/proc/sys/kernel/hostname")
}

fn boot_id() -> String {
    read_trimmed("/proc/sys/kernel/random/boot_id")
}

fn lease_info() -> Value {
    Value::object([
        ("host", Value::str(hostname())),
        ("boot_id", Value::str(boot_id())),
        ("pid", Value::Int(i64::from(std::process::id()))),
        ("since", Value::Int(unix_now())),
    ])
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("/dev/urandom");
    b
}

fn random_hex(n: usize) -> String {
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
