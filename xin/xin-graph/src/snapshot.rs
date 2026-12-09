//! Snapshots (§4.7, D-38, D-53): when a graph arrives, one content-addressed record of what
//! was given (the graph, the lock before, the targets); HEAD and a dated history entry point
//! to it at once, and the jobs then run carry it in their execution records. When that
//! version is done (or superseded), its result: what happened to every evaluated job, and
//! the lock after.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use xin_store::{ClaimOutcome, HistoryEntry, Id, Ingested, Referenced, Store, StoreError, Value};

use crate::eval::{Evaluation, Status};
use crate::results::ViewOutcome;

/// What a snapshot is made of.
pub struct SnapshotInput<'a> {
    /// The graph document as read.
    pub graph: &'a [u8],
    /// The lock file before the evaluation (`None`: there was none).
    pub lock_before: Option<&'a [u8]>,
    /// The job ids asked for (empty: all).
    pub targets: &'a [String],
    pub root: &'a Path,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn bytes_object(store: &Store, b: Option<&[u8]>) -> Result<Value, StoreError> {
    Ok(match b {
        Some(b) => Value::id(store.put_bytes_object(b)?),
        None => Value::Null,
    })
}

/// A graph arrived: write its snapshot and advance HEAD. Returns the snapshot id and history entry.
pub fn begin(store: &Store, input: &SnapshotInput) -> Result<(Id, HistoryEntry), StoreError> {
    let snap = Value::object([
        ("v", Value::Int(2)),
        ("parent", store.head()?.map_or(Value::Null, Value::id)),
        ("time_ms", Value::Int(now_ms())),
        ("project_vcs", vcs(input.root)),
        ("graph", Value::id(store.put_bytes_object(input.graph)?)),
        ("config_before", bytes_object(store, input.lock_before)?),
        ("targets", Value::Array(input.targets.iter().map(Value::str).collect())),
    ]);
    let id = store.put_snapshot(&snap)?;
    let entry = store.advance_head(&id)?;
    Ok((id, entry))
}

/// The version of `snap` is done (or superseded): record what happened to its jobs.
pub fn finish(store: &Store, snap: &Id, lock_after: Option<&[u8]>, eval: &Evaluation) -> Result<(), StoreError> {
    finish_with_view(store, snap, lock_after, eval, None)
}

/// [`finish`], also recording the result view (D-60): where it went and what it left out.
pub fn finish_with_view(store: &Store, snap: &Id, lock_after: Option<&[u8]>, eval: &Evaluation, view: Option<&ViewOutcome>) -> Result<(), StoreError> {
    let jobs: BTreeMap<String, Value> = eval.nodes.iter().map(|(id, st)| (id.clone(), job_entry(st))).collect();
    let mut result = vec![
        ("v", Value::Int(1)),
        ("end_ms", Value::Int(now_ms())),
        ("config_after", bytes_object(store, lock_after)?),
        ("jobs", Value::object(jobs)),
    ];
    if let Some(v) = view {
        let dir = v.dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let missing = v.missing.iter().map(|(at, why)| (at.clone(), Value::str(why)));
        result.push(("view", Value::object([("dir", Value::str(dir)), ("linked", Value::Int(v.linked as i64)), ("missing", Value::object(missing))])));
    }
    store.put_snapshot_result(snap, &Value::object(result))
}

/// [`begin`] and [`finish`] at once, for what is recorded after the fact (moves, D-45).
pub fn record(store: &Store, input: &SnapshotInput, lock_after: Option<&[u8]>, eval: &Evaluation) -> Result<(Id, HistoryEntry), StoreError> {
    let (id, entry) = begin(store, input)?;
    finish(store, &id, lock_after, eval)?;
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
        Status::Referenced { oh, how } => {
            m.push(("outputs", Value::object([("out", Value::id(*oh))])));
            m.push(("changed", Value::Bool(*how == Referenced::Pinned)));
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
        Status::Superseded { ih } => m.push(("ih", ih.map_or(Value::Null, Value::id))),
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
