//! Snapshots (§4.7, D-38): after every evaluation, one content-addressed record of what
//! the graph was, what the lock was before and after (§4.7a), and what happened to
//! every evaluated job. HEAD and a dated history entry point to it.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use xin_store::{ClaimOutcome, HistoryEntry, Id, Ingested, Store, StoreError, Value};

use crate::eval::{Evaluation, Status};

/// What a snapshot is made of, besides the evaluation.
pub struct SnapshotInput<'a> {
    /// The graph document as read.
    pub graph: &'a [u8],
    /// The lock file before and after the evaluation (`None`: there was none).
    pub lock_before: Option<&'a [u8]>,
    pub lock_after: Option<&'a [u8]>,
    /// The job ids asked for (empty: all).
    pub targets: &'a [String],
    pub root: &'a Path,
}

/// Write the snapshot and advance HEAD. Returns the snapshot id and history entry.
pub fn record(store: &Store, input: &SnapshotInput, eval: &Evaluation) -> Result<(Id, HistoryEntry), StoreError> {
    let graph = store.put_bytes_object(input.graph)?;
    let obj = |b: Option<&[u8]>| -> Result<Value, StoreError> {
        Ok(match b {
            Some(b) => Value::id(store.put_bytes_object(b)?),
            None => Value::Null,
        })
    };
    let lock_before = obj(input.lock_before)?;
    let lock_after = if input.lock_after == input.lock_before { lock_before.clone() } else { obj(input.lock_after)? };
    let jobs: BTreeMap<String, Value> = eval.nodes.iter().map(|(id, st)| (id.clone(), job_entry(st))).collect();
    let time_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let snap = Value::object([
        ("v", Value::Int(1)),
        ("parent", store.head()?.map_or(Value::Null, Value::id)),
        ("time_ms", Value::Int(time_ms)),
        ("project_vcs", vcs(input.root)),
        ("graph", Value::id(graph)),
        ("config_before", lock_before),
        ("config_after", lock_after),
        ("targets", Value::Array(input.targets.iter().map(Value::str).collect())),
        ("jobs", Value::object(jobs)),
    ]);
    let id = store.put_snapshot(&snap)?;
    let entry = store.advance_head(&id)?;
    Ok((id, entry))
}

fn outputs(o: &BTreeMap<String, Id>) -> Value {
    Value::object(o.iter().map(|(k, v)| (k.clone(), Value::id(*v))))
}

fn opt_str(s: &Option<String>) -> Value {
    s.as_deref().map_or(Value::Null, Value::str)
}

/// One job's entry: `state` plus what identifies its result.
pub fn job_entry(st: &Status) -> Value {
    let state = st.state();
    let mut m: Vec<(&str, Value)> = vec![("state", Value::str(state))];
    match st {
        Status::Ingested { oh, how } => {
            m.push(("outputs", Value::object([("out", Value::id(*oh))])));
            m.push(("changed", Value::Bool(*how != Ingested::Cached)));
        }
        Status::Fetched { oh, ih, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", Value::object([("out", Value::id(*oh))])));
        }
        Status::Resolved { path, .. } => m.push(("nix_path", Value::str(path.as_str()))),
        Status::Cached { ih, outputs: o, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
        }
        Status::Built { ih, outputs: o, claim, wall, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
            m.push(("wall_ms", Value::Int(wall.as_millis() as i64)));
            m.push(("conflict", Value::Bool(matches!(claim, ClaimOutcome::Conflict { .. }))));
        }
        Status::Placed { ih, outputs: o, from, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
            m.push(("from", opt_str(from)));
        }
        Status::Failed { why, ih, record, kept } => {
            m.push(("ih", ih.map_or(Value::Null, Value::id)));
            m.push(("why", Value::str(why)));
            m.push(("record", opt_str(record)));
            m.push(("kept", opt_str(kept)));
        }
        Status::Blocked { ih } => m.push(("ih", Value::id(*ih))),
        Status::Skipped { because } => m.push(("why", Value::str(because))),
    }
    // Where the outputs went (or were found): an attached store's name, null for the
    // project store (D-43).
    if m.iter().any(|(k, _)| *k == "outputs") {
        m.push(("store", st.store().map_or(Value::Null, Value::str)));
    }
    Value::object(m)
}

/// The project's git state, if it is a git work tree (jj colocated repos included).
fn vcs(root: &Path) -> Value {
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    match git(&["rev-parse", "HEAD"]) {
        Some(commit) => Value::object([
            ("git", Value::str(commit)),
            ("dirty", Value::Bool(git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty()))),
        ]),
        None => Value::Null,
    }
}
