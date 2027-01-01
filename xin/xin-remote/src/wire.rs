//! How objects and Nix paths travel between two stores over a byte stream: a push (D-52), and a
//! job's inputs and outputs on their way to and from a worker (D-211).
//!
//! Messages are a 4-byte big-endian length and a JSON document (`Value::pretty`); an object
//! travels as its manifest in a message, followed by its content stream (D-49) of exactly the
//! manifest's size. The sender offers ([`offer`]), the receiver answers what it lacks
//! ([`Wanted::answer`]) and takes that ([`Wanted::take`]), checking each.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use xin_store::archive::{ArchiveError, ContentReader, Layout, Unpacker, tree_from_manifest};
use xin_store::{
    ImportMode, NixImport, NixPath, Oh, Pass, Passed, Report, ScanSpec, Store, StoreError, Value,
    passed,
};

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Archive(#[from] Passed<ArchiveError>),
    #[error("{path}: its NAR hash is {got}, but Nix recorded {want}")]
    NarHash {
        path: NixPath,
        got: String,
        want: String,
    },
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("protocol: {0}")]
    Protocol(String),
    /// The receiver said why it stopped.
    #[error("the receiving store: {0}")]
    Refused(String),
    #[error("{job}: {why}")]
    Job { job: String, why: String },
}

pub type Result<T, E = Report<PushError>> = std::result::Result<T, E>;

/// Messages bigger than this are refused (a manifest of a million files fits).
const MAX_MESSAGE: u32 = 1 << 30;

pub fn write_msg(w: &mut impl Write, v: &Value) -> io::Result<()> {
    let b = v.pretty();
    let n = u32::try_from(b.len())
        .ok()
        .filter(|n| *n <= MAX_MESSAGE)
        .ok_or_else(|| io::Error::other("message too big"))?;
    w.write_all(&n.to_be_bytes())?;
    w.write_all(&b)
}

/// The next message; `None` at a clean end of the stream.
pub fn read_msg(r: &mut impl Read) -> Result<Option<BTreeMap<String, Value>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(passed(e)),
    }
    let n = u32::from_be_bytes(len);
    if n > MAX_MESSAGE {
        return Err(Report::new(PushError::Protocol(format!(
            "a message of {n} bytes"
        ))));
    }
    let mut b = vec![0u8; n as usize];
    r.read_exact(&mut b).pass()?;
    match Value::decode_lenient(&b) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        Ok(_) => Err(Report::new(PushError::Protocol(
            "a message that is not an object".into(),
        ))),
        Err(e) => Err(Report::new(PushError::Protocol(format!(
            "unreadable message: {e}"
        )))),
    }
}

/// The receiver's answer; its `error` becomes [`PushError::Refused`].
pub fn answer(r: &mut impl Read) -> Result<BTreeMap<String, Value>> {
    let m = read_msg(r)?.ok_or_else(|| PushError::Protocol("the receiver hung up".into()))?;
    if let Some(Value::Str(e)) = m.get("error") {
        return Err(Report::new(PushError::Refused(e.clone())));
    }
    Ok(m)
}

/// `{"objects": [oh…], "nix": [path…]}`: what the sender offers (`have?`) and what the receiver
/// lacks (`missing`).
#[derive(Serialize, Deserialize)]
struct Lists {
    objects: Vec<Oh>,
    nix: Vec<NixPath>,
}

/// The references an object's manifest lists.
#[derive(Deserialize)]
struct ManifestRefs {
    refs: Vec<Oh>,
    nix_refs: Vec<NixPath>,
}

/// A message `{key: t}`.
pub fn msg<T: Serialize>(key: &str, t: &T) -> Result<Value> {
    Ok(Value::object([(
        key,
        xin_store::to_value(t).pass::<StoreError>().pass()?,
    )]))
}

pub fn dec<T: DeserializeOwned>(v: &Value) -> Result<T> {
    Ok(xin_store::from_value(v).map_err(|e| PushError::Protocol(e.to_string()))?)
}

/// What [`offer`] sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sent {
    pub objects: usize,
    /// Nix paths.
    pub nix: usize,
    /// Content bytes.
    pub bytes: u64,
}

/// Offer `objects` and `nix` (each closed over what it references) from `store`, and send what
/// the other side lacks.
pub fn offer(
    store: &Store,
    objects: &BTreeSet<Oh>,
    nix: &BTreeSet<NixPath>,
    r: &mut impl Read,
    w: &mut impl Write,
) -> Result<Sent> {
    write_msg(
        w,
        &msg(
            "have?",
            &Lists {
                objects: objects.iter().copied().collect(),
                nix: nix.iter().cloned().collect(),
            },
        )?,
    )
    .pass()?;
    w.flush().pass()?;
    let missing = answer(r)?;
    let Some(missing) = missing.get("missing") else {
        return Err(Report::new(PushError::Protocol(
            "expected `missing`".into(),
        )));
    };
    let Lists {
        objects: missing_objects,
        nix: missing_nix,
    } = dec(missing)?;
    let missing_objects: BTreeSet<Oh> = missing_objects.into_iter().collect();

    let mut sent = Sent::default();
    // Nix paths first: objects that reference them can only be committed after. A path
    // in /nix/store is read once, as it is sent: no hash of ours is needed, the receiver
    // checks Nix's NAR hash.
    for p in &missing_nix {
        let rec = store
            .nix_import(p)
            .pass()?
            .ok_or_else(|| StoreError::NixNotImported(p.clone()))
            .pass()?;
        let mut stream = match rec.mode {
            ImportMode::Copied(oh) => {
                let manifest = store.wire_manifest(&oh).pass()?;
                let node = tree_from_manifest(&Value::Object(manifest.clone())).pass()?;
                write_msg(
                    w,
                    &Value::object([
                        ("nix", rec.to_value()),
                        ("manifest", Value::Object(manifest)),
                    ]),
                )
                .pass()?;
                ContentReader::new(&store.mount_source(&oh).pass()?, &node, 0)
            }
            ImportMode::Rooted => {
                let layout = Layout::of(p.as_path()).pass()?;
                write_msg(
                    w,
                    &Value::object([("nix", rec.to_value()), ("layout", layout.to_value())]),
                )
                .pass()?;
                ContentReader::of_layout(p.as_path(), &layout)
            }
        };
        sent.bytes += io::copy(&mut stream, w).pass()?;
        sent.nix += 1;
    }

    // Objects, references before the objects that reference them.
    if let Some(oh) = missing_objects.iter().find(|oh| !objects.contains(oh)) {
        return Err(Report::new(PushError::Protocol(format!(
            "the receiver asked for {oh}, which wasn't offered"
        ))));
    }
    // Only objects the receiver misses are followed.
    let order = xin_store::walk::post_order(missing_objects.iter().copied(), |oh| {
        Ok::<_, Report<StoreError>>(
            store
                .refs(oh)?
                .into_iter()
                .filter(|r| missing_objects.contains(r)),
        )
    })
    .pass()?;
    for oh in order {
        let manifest = store.wire_manifest(&oh).pass()?;
        let node = tree_from_manifest(&Value::Object(manifest.clone())).pass()?;
        let src = store.mount_source(&oh).pass()?;
        write_msg(
            w,
            &Value::object([
                ("object", Value::id(oh)),
                ("manifest", Value::Object(manifest)),
            ]),
        )
        .pass()?;
        sent.bytes += io::copy(&mut ContentReader::new(&src, &node, 0), w).pass()?;
        sent.objects += 1;
    }
    Ok(sent)
}

/// The objects an offer (the value of a `have?` message) names.
pub fn offered(have: &Value) -> Result<BTreeSet<Oh>> {
    Ok(dec::<Lists>(have)?.objects.into_iter().collect())
}

/// What a receiver lacks of an offer, and so takes.
#[derive(Debug)]
pub struct Wanted {
    objects: BTreeSet<Oh>,
    nix: BTreeSet<NixPath>,
}

impl Wanted {
    /// Answer the offer `have` (the value of a `have?` message) with what `store` lacks of it.
    pub fn answer(store: &Store, have: &Value, w: &mut impl Write) -> Result<Wanted> {
        let Lists {
            objects,
            nix: offered,
        } = dec(have)?;
        // In a shared store, GC must not take what we are about to count as present (D-42).
        store.protect(objects.iter().copied()).pass()?;
        store.protect_nix(&offered).pass()?;
        let want_objects: Vec<Oh> = objects
            .into_iter()
            .filter(|oh| !store.available(oh))
            .collect();
        let want_nix: Vec<NixPath> = offered
            .into_iter()
            .filter(|p| !store.nix_available(p))
            .collect();
        write_msg(
            w,
            &msg(
                "missing",
                &Lists {
                    objects: want_objects.clone(),
                    nix: want_nix.clone(),
                },
            )?,
        )
        .pass()?;
        w.flush().pass()?;
        Ok(Wanted {
            objects: want_objects.into_iter().collect(),
            nix: want_nix.into_iter().collect(),
        })
    }

    /// If `m` announces an object or a Nix path: take the content that follows it on `r` into
    /// `store`, checked. Returns its size; `None`: another message.
    pub fn take(
        &self,
        store: &Store,
        m: &BTreeMap<String, Value>,
        r: &mut impl Read,
    ) -> Result<Option<u64>> {
        if let Some(rec) = m.get("nix") {
            let rec = NixImport::from_value(rec).map_err(PushError::Protocol)?;
            if !self.nix.contains(&rec.path) {
                return Err(Report::new(PushError::Protocol(format!(
                    "{} was not asked for",
                    rec.path
                ))));
            }
            let shape = match (m.get("manifest"), m.get("layout")) {
                (Some(manifest), None) => Shape::Tree(tree_from_manifest(manifest).pass()?),
                (None, Some(layout)) => Shape::Layout(Layout::from_value(layout).pass()?),
                _ => {
                    return Err(Report::new(PushError::Protocol(format!(
                        "{}: expected a manifest or a layout",
                        rec.path
                    ))));
                }
            };
            let (oh, bytes) =
                receive_object(store, None, shape, r, ScanSpec::default(), Some(&rec))?;
            // Stored as a copy here, whatever it was at the sender (D-47).
            store
                .put_nix_import(&NixImport {
                    mode: ImportMode::Copied(oh),
                    ..rec
                })
                .pass()?;
            Ok(Some(bytes))
        } else if m.contains_key("object") {
            let Some(Value::Str(oh)) = m.get("object") else {
                return Err(Report::new(PushError::Protocol("expected an id".into())));
            };
            let oh = Oh::parse(oh).map_err(|e| PushError::Protocol(e.to_string()))?;
            if !self.objects.contains(&oh) {
                return Err(Report::new(PushError::Protocol(format!(
                    "{oh} was not asked for"
                ))));
            }
            let Some(Value::Object(manifest)) = m.get("manifest") else {
                return Err(Report::new(PushError::Protocol(
                    "expected a manifest".into(),
                )));
            };
            let ManifestRefs { refs, nix_refs } = dec(&Value::Object(manifest.clone()))?;
            let scan = ScanSpec {
                candidates: refs.iter().map(|r| r.digest).collect(),
                nix: nix_refs.into_iter().map(|p| (p.hash_part(), p)).collect(),
                forbidden: Vec::new(),
            };
            let node = tree_from_manifest(&Value::Object(manifest.clone())).pass()?;
            let (_, bytes) = receive_object(store, Some(oh), Shape::Tree(node), r, scan, None)?;
            Ok(Some(bytes))
        } else {
            Ok(None)
        }
    }
}

/// How an object is described before its content: a manifest (checked per file) or a
/// layout (a Nix path, checked whole against its NAR hash).
enum Shape {
    Tree(xin_store::Node),
    Layout(Layout),
}

/// Unpack an object from its shape and the content stream that follows on `r`, check it,
/// and commit it. `expect`: the OH it must have (by its manifest, and again sealed). `nix`:
/// the Nix path it is a copy of: its NAR hash must be the record's. Returns its OH and its content's size.
fn receive_object(
    store: &Store,
    expect: Option<Oh>,
    shape: Shape,
    r: &mut impl Read,
    scan: ScanSpec,
    nix: Option<&NixImport>,
) -> Result<(Oh, u64)> {
    let stage = store.stage().pass()?;
    let (mut u, mut left) = match &shape {
        Shape::Tree(node) => {
            if let Some(oh) = expect
                && node.oh() != oh
            {
                return Err(Report::new(PushError::Protocol(format!(
                    "the manifest sent for {oh} describes {}",
                    node.oh()
                ))));
            }
            (
                Unpacker::new(&stage.payload(), node).pass()?,
                node.total_size(),
            )
        }
        Shape::Layout(layout) => (
            Unpacker::of_layout(&stage.payload(), layout).pass()?,
            layout.total_size(),
        ),
    };
    let size = left;
    let mut buf = vec![0u8; 1 << 20];
    while left > 0 {
        let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        r.read_exact(&mut buf[..n]).pass()?;
        u.write(&buf[..n]).pass()?;
        left -= n as u64;
    }
    if let Some(rec) = nix {
        let got = xin_store::nar::nar_hash(&stage.payload()).pass()?;
        if got != rec.nar_hash {
            return Err(Report::new(PushError::NarHash {
                path: rec.path.clone(),
                got,
                want: rec.nar_hash.clone(),
            }));
        }
    }
    let got = store.commit(&stage, &scan).pass()?.oh;
    if let Some(oh) = expect
        && got != oh
    {
        return Err(passed(StoreError::Invalid(format!(
            "{oh} pushed hashes as {got}"
        ))));
    }
    Ok((got, size))
}
