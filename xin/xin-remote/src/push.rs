//! Push (D-52): copy jobs' results into a server's store over ssh. `xin push` runs
//! `ssh <host> xin --store <path> store receive` and talks to it over the pipe; the server
//! (`xin serve`) then hands the new claims out, signed, like any other. Access control is
//! ssh's: whoever may write the store may push.
//!
//! What is copied is D-45's copy: the outputs' runtime closure (each object checked: it must
//! hash the same), every Nix path it references as a *copied* import (D-14, D-47: a pushed
//! result must be usable from that store alone), the recipe, an execution record
//! (`kind: copy`) and the claim. Only what the receiver lacks is sent.
//!
//! The protocol (version 1): messages are a 4-byte big-endian length and a JSON document
//! (`Value::pretty`); an object travels as its manifest in a message, followed by its
//! content stream (D-49) of exactly the manifest's size.
//! - → `{"v": 1, "xin-push": 1}` ← `{"v": 1, "store_id"}`
//! - → `{"have?": {"objects": [oh…], "nix": [path…]}}` ← `{"missing": {"objects", "nix"}}`
//! - → per missing Nix path `{"nix": <import record>, "layout"}` + content, read straight
//!   from `/nix/store` (or `"manifest"` instead of `"layout"` for a path the sender has as
//!   a copied import); the receiver checks it against the record's `nar_hash`
//! - → per missing object, references first: `{"object": oh, "manifest"}` + content
//! - → per job `{"claim": {"job", "ih", "outputs", "recipe", "record"}}`
//! - → `{"done": true}` ← `{"claims": {ih: "new" | "same" | "conflict"}}`
//!
//! The receiver answers `{"error": why}` and stops at the first problem.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use xin_store::archive::{ArchiveError, ContentReader, Layout, Unpacker, tree_from_manifest};
use xin_store::{
    ClaimOutcome, HashKind, Id, ImportMode, NixImport, NixPath, Pass, Passed, Report, ScanSpec,
    Store, StoreError, Value, io_kind, passed,
};

use crate::proto::{IhId, OhId};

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
    #[error("push protocol: {0}")]
    Protocol(String),
    /// The receiver said why it stopped.
    #[error("the receiving store: {0}")]
    Refused(String),
    #[error("{job}: {why}")]
    Job { job: String, why: String },
}

type Result<T, E = Report<PushError>> = std::result::Result<T, E>;

/// Messages bigger than this are refused (a manifest of a million files fits).
const MAX_MESSAGE: u32 = 1 << 30;

/// A job's result to push.
#[derive(Clone, Debug)]
pub struct PushJob {
    pub job: String,
    pub ih: Id,
    pub outputs: BTreeMap<String, Id>,
}

/// What [`send`] did.
#[derive(Clone, Debug, Default)]
pub struct Pushed {
    /// The receiving store's `store_id`.
    pub store_id: String,
    pub objects: usize,
    /// Nix paths copied.
    pub nix: usize,
    /// Content bytes sent.
    pub bytes: u64,
    /// Per job: the claim's outcome there.
    pub claims: Vec<(String, String)>,
}

fn write_msg(w: &mut impl Write, v: &Value) -> io::Result<()> {
    let b = v.pretty();
    let n = u32::try_from(b.len())
        .ok()
        .filter(|n| *n <= MAX_MESSAGE)
        .ok_or_else(|| io::Error::other("message too big"))?;
    w.write_all(&n.to_be_bytes())?;
    w.write_all(&b)
}

/// The next message; `None` at a clean end of the stream.
fn read_msg(r: &mut impl Read) -> Result<Option<BTreeMap<String, Value>>> {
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
fn answer(r: &mut impl Read) -> Result<BTreeMap<String, Value>> {
    let m = read_msg(r)?.ok_or_else(|| PushError::Protocol("the receiver hung up".into()))?;
    if let Some(Value::Str(e)) = m.get("error") {
        return Err(Report::new(PushError::Refused(e.clone())));
    }
    Ok(m)
}

/// `{"objects": [oh…], "nix": [path…]}`: what the sender offers (`have?`) and what the receiver
/// lacks (`missing`).
#[serde_as]
#[derive(Serialize, Deserialize)]
struct Lists {
    #[serde_as(as = "Vec<OhId>")]
    objects: Vec<Id>,
    nix: Vec<NixPath>,
}

/// The `claim` message: a job's result, with the recipe (or `null`) and the execution record.
#[serde_as]
#[derive(Serialize, Deserialize)]
struct ClaimMsg {
    #[serde(default)]
    job: String,
    #[serde_as(as = "IhId")]
    ih: Id,
    #[serde_as(as = "BTreeMap<_, OhId>")]
    outputs: BTreeMap<String, Id>,
    #[serde(default = "null")]
    recipe: Value,
    #[serde(default = "null")]
    record: Value,
}

fn null() -> Value {
    Value::Null
}

/// The references an object's manifest lists.
#[serde_as]
#[derive(Deserialize)]
struct ManifestRefs {
    #[serde_as(as = "Vec<OhId>")]
    refs: Vec<Id>,
    nix_refs: Vec<NixPath>,
}

/// A message `{key: t}`.
fn msg<T: Serialize>(key: &str, t: &T) -> Result<Value> {
    Ok(Value::object([(
        key,
        xin_store::to_value(t).pass::<StoreError>().pass()?,
    )]))
}

fn dec<T: DeserializeOwned>(v: &Value) -> Result<T> {
    Ok(xin_store::from_value(v).map_err(|e| PushError::Protocol(e.to_string()))?)
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Push `jobs` from `project` to the receiver at the other end of `r`/`w`, which `to`
/// names for the log. Each job's outputs must be in `project` (real objects or glue).
/// Writes an execution record per job in `project` too.
pub fn send(
    project: &Store,
    jobs: &[PushJob],
    to: &str,
    mut r: impl Read,
    mut w: impl Write,
) -> Result<Pushed> {
    let result = send_inner(project, jobs, to, &mut r, &mut w);
    // A receiver that stopped mid-stream says why; a broken pipe on our side doesn't.
    match result {
        Err(e)
            if matches!(e.current_context(), PushError::Io(_))
                && io_kind(&e) == Some(io::ErrorKind::BrokenPipe) =>
        {
            match read_msg(&mut r) {
                Ok(Some(m)) => match m.get("error") {
                    Some(Value::Str(why)) => Err(e.change_context(PushError::Refused(why.clone()))),
                    _ => Err(e),
                },
                _ => Err(e),
            }
        }
        r => r,
    }
}

fn send_inner(
    project: &Store,
    jobs: &[PushJob],
    to: &str,
    r: &mut impl Read,
    w: &mut impl Write,
) -> Result<Pushed> {
    let start_ms = now_ms();
    let t0 = Instant::now();
    let mut done = Pushed::default();
    write_msg(
        w,
        &Value::object([("v", Value::Int(1)), ("xin-push", Value::Int(1))]),
    )
    .pass()?;
    w.flush().pass()?;
    done.store_id = match answer(r)?.get("store_id") {
        Some(Value::Str(s)) => s.clone(),
        _ => return Err(Report::new(PushError::Protocol("no store_id".into()))),
    };

    for j in jobs {
        if let Some(oh) = j.outputs.values().find(|oh| !project.available(oh)) {
            return Err(Report::new(PushError::Job {
                job: j.job.clone(),
                why: format!("its output {oh} is not here"),
            }));
        }
    }
    let objects = project
        .closure(jobs.iter().flat_map(|j| j.outputs.values().copied()))
        .pass()?;
    let mut nix = BTreeSet::new();
    for oh in &objects {
        nix.extend(project.nix_refs(oh).pass()?);
    }
    let nix = project.nix_closure(nix).pass()?;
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
    let missing_objects: BTreeSet<Id> = missing_objects.into_iter().collect();

    // Nix paths first: objects that reference them can only be committed after. A path
    // in /nix/store is read once, as it is sent: no hash of ours is needed, the receiver
    // checks Nix's NAR hash.
    for p in &missing_nix {
        let rec = project
            .nix_import(p)
            .pass()?
            .ok_or_else(|| StoreError::NixNotImported(p.clone()))
            .pass()?;
        let mut stream = match rec.mode {
            ImportMode::Copied(oh) => {
                let manifest = project.wire_manifest(&oh).pass()?;
                let node = tree_from_manifest(&Value::Object(manifest.clone())).pass()?;
                write_msg(
                    w,
                    &Value::object([
                        ("nix", rec.to_value()),
                        ("manifest", Value::Object(manifest)),
                    ]),
                )
                .pass()?;
                ContentReader::new(&project.mount_source(&oh).pass()?, &node, 0)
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
        done.bytes += io::copy(&mut stream, w).pass()?;
        done.nix += 1;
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
            project
                .refs(oh)?
                .into_iter()
                .filter(|r| missing_objects.contains(r)),
        )
    })
    .pass()?;
    for oh in order {
        let manifest = project.wire_manifest(&oh).pass()?;
        let node = tree_from_manifest(&Value::Object(manifest.clone())).pass()?;
        let src = project.mount_source(&oh).pass()?;
        write_msg(
            w,
            &Value::object([
                ("object", Value::id(oh)),
                ("manifest", Value::Object(manifest)),
            ]),
        )
        .pass()?;
        done.bytes += io::copy(&mut ContentReader::new(&src, &node, 0), w).pass()?;
        done.objects += 1;
    }

    let ms = |d: u128| Value::Int(d.min(xin_store::canon::MAX_SAFE_INT as u128) as i64);
    let mut records = Vec::new();
    for j in jobs {
        let outputs = Value::object(j.outputs.iter().map(|(k, v)| (k.clone(), Value::id(*v))));
        let record = Value::object([
            ("v", Value::Int(1)),
            ("ih", Value::id(j.ih)),
            ("kind", Value::str("copy")),
            ("job_id", Value::str(&j.job)),
            ("from", Value::Null),
            ("to", Value::str(to)),
            ("to_store_id", Value::str(&done.store_id)),
            ("objects", Value::Int(done.objects as i64)),
            ("start_ms", Value::Int(start_ms)),
            ("wall_ms", ms(t0.elapsed().as_millis())),
            ("status", Value::str("ok")),
            ("detail", Value::Null),
            ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ("outputs", outputs.clone()),
        ]);
        let recipe = project.recipe(&j.ih).pass()?.unwrap_or(Value::Null);
        let claim = ClaimMsg {
            job: j.job.clone(),
            ih: j.ih,
            outputs: j.outputs.clone(),
            recipe,
            record: record.clone(),
        };
        write_msg(w, &msg("claim", &claim)?).pass()?;
        records.push(record);
    }
    write_msg(w, &Value::object([("done", Value::Bool(true))])).pass()?;
    w.flush().pass()?;
    let end = answer(r)?;
    let Some(Value::Object(claims)) = end.get("claims") else {
        return Err(Report::new(PushError::Protocol("expected `claims`".into())));
    };
    for (j, record) in jobs.iter().zip(&records) {
        let outcome = match claims.get(&j.ih.to_string()) {
            Some(Value::Str(s)) => s.clone(),
            _ => {
                return Err(Report::new(PushError::Protocol(format!(
                    "no claim outcome for {}",
                    j.ih
                ))));
            }
        };
        project.put_exec_record(&j.ih, record).pass()?;
        done.claims.push((j.job.clone(), outcome));
    }
    Ok(done)
}

/// Serve one push into `store` (`xin store receive`): answer on `w`, read from `r`. A
/// problem is also told to the sender before it is returned.
pub fn receive(store: &Store, mut r: impl Read, mut w: impl Write) -> Result<()> {
    let result = receive_inner(store, &mut r, &mut w);
    if let Err(e) = &result {
        let _ = write_msg(
            &mut w,
            &Value::object([("error", Value::str(e.to_string()))]),
        );
        let _ = w.flush();
    }
    result
}

fn receive_inner(store: &Store, r: &mut impl Read, w: &mut impl Write) -> Result<()> {
    let next = |r: &mut _| {
        read_msg(r)?.ok_or_else(|| Report::new(PushError::Protocol("the sender hung up".into())))
    };
    let hello = next(r)?;
    if hello.get("xin-push") != Some(&Value::Int(1)) {
        return Err(Report::new(PushError::Protocol(
            "not a version 1 push".into(),
        )));
    }
    write_msg(
        w,
        &Value::object([
            ("v", Value::Int(1)),
            ("store_id", Value::str(&store.header().store_id)),
        ]),
    )
    .pass()?;
    w.flush().pass()?;

    let have = next(r)?;
    let Some(have) = have.get("have?") else {
        return Err(Report::new(PushError::Protocol("expected `have?`".into())));
    };
    let Lists {
        objects,
        nix: offered,
    } = dec(have)?;
    // In a shared store, GC must not take what we are about to count as present (D-42).
    store.protect(objects.iter().copied()).pass()?;
    store.protect_nix(&offered).pass()?;
    let want_objects: Vec<Id> = objects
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

    let mut claims = BTreeMap::new();
    loop {
        let m = next(r)?;
        if m.contains_key("done") {
            break;
        }
        if let Some(rec) = m.get("nix") {
            let rec = NixImport::from_value(rec).map_err(PushError::Protocol)?;
            if !want_nix.contains(&rec.path) {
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
            let oh = receive_object(store, None, shape, r, ScanSpec::default(), Some(&rec))?;
            // Stored as a copy here, whatever it was at the sender (D-47).
            store
                .put_nix_import(&NixImport {
                    mode: ImportMode::Copied(oh),
                    ..rec
                })
                .pass()?;
        } else if m.contains_key("object") {
            let Some(Value::Str(oh)) = m.get("object") else {
                return Err(Report::new(PushError::Protocol("expected an id".into())));
            };
            let oh =
                Id::parse_as(HashKind::Oh, oh).map_err(|e| PushError::Protocol(e.to_string()))?;
            if !want_objects.contains(&oh) {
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
            receive_object(store, Some(oh), Shape::Tree(node), r, scan, None)?;
        } else if let Some(c) = m.get("claim") {
            let ClaimMsg {
                ih,
                outputs,
                recipe,
                record,
                ..
            } = dec(c)?;
            for oh in outputs.values() {
                if !store.available(oh) {
                    return Err(Report::new(PushError::Protocol(format!(
                        "claim of {ih}: output {oh} is not here"
                    ))));
                }
            }
            if recipe != Value::Null && store.put_recipe(&recipe).pass()? != ih {
                return Err(Report::new(PushError::Protocol(format!(
                    "the recipe sent for {ih} hashes differently"
                ))));
            }
            let record = match &record {
                Value::Object(_) => Some(store.put_exec_record(&ih, &record).pass()?),
                _ => None,
            };
            let outcome = match store.claim(&ih, &outputs, record.as_deref()).pass()? {
                ClaimOutcome::New => "new",
                ClaimOutcome::Same => "same",
                ClaimOutcome::Conflict { .. } => "conflict",
            };
            claims.insert(ih.to_string(), Value::str(outcome));
        } else {
            return Err(Report::new(PushError::Protocol(format!(
                "unknown message with {:?}",
                m.keys().collect::<Vec<_>>()
            ))));
        }
    }
    write_msg(w, &Value::object([("claims", Value::Object(claims))])).pass()?;
    w.flush().pass()?;
    Ok(())
}

/// How an object is described before its content: a manifest (checked per file) or a
/// layout (a Nix path, checked whole against its NAR hash).
enum Shape {
    Tree(xin_store::Node),
    Layout(Layout),
}

/// Unpack an object from its shape and the content stream that follows on `r`, check it,
/// and commit it. `expect`: the OH it must have (by its manifest, and again sealed). `nix`:
/// the Nix path it is a copy of: its NAR hash must be the record's. Returns its OH.
fn receive_object(
    store: &Store,
    expect: Option<Id>,
    shape: Shape,
    r: &mut impl Read,
    scan: ScanSpec,
    nix: Option<&NixImport>,
) -> Result<Id> {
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
    Ok(got)
}
