//! Snapshots (§4.7, D-38, D-53): when a graph arrives, one content-addressed record of what
//! was given (the graph, the lock before, the targets); HEAD and a dated history entry point
//! to it at once, and the jobs then run carry it in their execution records. When that
//! version is done (or superseded), its result: what happened to every evaluated job, and
//! the lock after.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use fs_err as fs;

use xin_store::{
    ClaimOutcome, HistoryEntry, Ingested, Lock, Oh, Referenced, Report, Snap, Store, StoreError,
    Value, passed,
};

use crate::eval::{Evaluation, Status};
use crate::format::Leaf;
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
    /// The files the graph was made from (the graph's `sources`, D-66): kept in the snapshot.
    pub sources: &'a [String],
    /// The outputs the targets' view links (D-114): what an older snapshot keeps in GC.
    /// `None`: no view (a move), GC keeps everything.
    pub leaves: Option<&'a [Leaf]>,
    /// The ephemeral jobs (D-115): GC keeps their outputs only where `leaves` name them.
    pub ephemeral: &'a [String],
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn bytes_object(store: &Store, b: Option<&[u8]>) -> Result<Value, Report<StoreError>> {
    Ok(match b {
        Some(b) => Value::id(store.put_bytes_object(b)?),
        None => Value::Null,
    })
}

/// A graph arrived: write its snapshot and advance HEAD. Returns the snapshot id and history entry.
pub fn begin(
    store: &Store,
    input: &SnapshotInput,
) -> Result<(Snap, HistoryEntry), Report<StoreError>> {
    let mut fields = vec![
        ("v", Value::Int(2)),
        ("parent", store.head()?.map_or(Value::Null, Value::id)),
        ("time_ms", Value::Int(now_ms())),
        ("project_vcs", vcs(input.root)),
        ("graph", Value::id(store.put_bytes_object(input.graph)?)),
        ("config_before", bytes_object(store, input.lock_before)?),
        (
            "targets",
            Value::Array(input.targets.iter().map(Value::str).collect()),
        ),
    ];
    if let Some(leaves) = input.leaves {
        let mut by_job: BTreeMap<&str, std::collections::BTreeSet<&str>> = BTreeMap::new();
        for l in leaves {
            by_job.entry(&l.job).or_default().insert(&l.output);
        }
        let v = by_job.into_iter().map(|(j, o)| {
            (
                j.to_owned(),
                Value::Array(o.into_iter().map(Value::str).collect()),
            )
        });
        fields.push(("target_outputs", Value::object(v)));
    }
    if !input.ephemeral.is_empty() {
        fields.push((
            "ephemeral",
            Value::Array(input.ephemeral.iter().map(Value::str).collect()),
        ));
    }
    if !input.sources.is_empty() {
        fields.push(("sources", sources(store, input)?));
    }
    let snap = Value::object(fields);
    let id = store.put_snapshot(&snap)?;
    let entry = store.advance_head(&id)?;
    Ok((id, entry))
}

/// What xin built for the graph program while it ran, for its reads (D-139) and its editors
/// (D-102): the snapshot of the graph the program then wrote records it too (D-145). Only
/// final statuses.
#[derive(Clone, Debug, Default)]
pub struct ProgramBuilds {
    pub nodes: BTreeMap<String, Status>,
    /// The lock keys each of its jobs used (D-100).
    pub lock_used: BTreeMap<String, BTreeSet<Lock>>,
}

/// The version of `snap` is done (or superseded): record what happened to its jobs.
pub fn finish(
    store: &Store,
    snap: &Snap,
    lock_after: Option<&[u8]>,
    eval: &Evaluation,
) -> Result<(), Report<StoreError>> {
    finish_with_view(store, snap, lock_after, eval, None, None)
}

/// [`finish`], also recording the result view (D-60): where it went and what it left out, and
/// the jobs built for the program while it ran (D-145). A job in both is recorded as the
/// program's build settled it: that is where it ran; the build then found it cached.
pub fn finish_with_view(
    store: &Store,
    snap: &Snap,
    lock_after: Option<&[u8]>,
    eval: &Evaluation,
    view: Option<&ViewOutcome>,
    program: Option<&ProgramBuilds>,
) -> Result<(), Report<StoreError>> {
    let empty = ProgramBuilds::default();
    let program = program.unwrap_or(&empty);
    let mut jobs: BTreeMap<String, Value> = BTreeMap::new();
    for (id, st) in &eval.nodes {
        if program.nodes.contains_key(id) {
            continue;
        }
        let mut e = job_entry(st);
        // Not done when the build was interrupted (Ctrl-C): not superseded by a version.
        if let (Value::Object(m), true, Status::Superseded { .. }) = (&mut e, eval.interrupted, st)
        {
            m.insert("state".into(), Value::str("interrupted"));
        }
        jobs.insert(id.clone(), e);
    }
    for (id, st) in &program.nodes {
        jobs.insert(id.clone(), job_entry(st));
    }
    // The lock entries each used (D-100), in either build.
    for (id, e) in &mut jobs {
        let keys: BTreeSet<Lock> = [eval.lock_used.get(id), program.lock_used.get(id)]
            .into_iter()
            .flatten()
            .flatten()
            .copied()
            .collect();
        if let (Value::Object(m), false) = (e, keys.is_empty()) {
            m.insert(
                "lock".into(),
                Value::Array(keys.iter().map(|k| Value::id(*k)).collect()),
            );
        }
    }
    let mut result = vec![
        ("v", Value::Int(1)),
        // Jobs name the lock entries they used: a job without `lock` used none.
        ("lock_per_job", Value::Bool(true)),
        ("end_ms", Value::Int(now_ms())),
        ("config_after", bytes_object(store, lock_after)?),
        ("jobs", Value::object(jobs)),
    ];
    if !eval.nested_locks.is_empty() {
        // D-205: nested projects' locks after it, by folder.
        let mut locks = BTreeMap::new();
        for (project, text) in &eval.nested_locks {
            locks.insert(project.clone(), Value::id(store.put_bytes_object(text)?));
        }
        result.push(("nested_locks", Value::Object(locks)));
    }
    if let Some(v) = view {
        let dir = v
            .dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let missing = v
            .missing
            .iter()
            .map(|(at, why)| (at.clone(), Value::str(why)));
        result.push((
            "view",
            Value::object([
                ("dir", Value::str(dir)),
                ("linked", Value::Int(v.linked as i64)),
                ("missing", Value::object(missing)),
            ]),
        ));
    }
    store.put_snapshot_result(snap, &Value::object(result))
}

/// [`begin`] and [`finish`] at once, for what is recorded after the fact (moves, D-45).
pub fn record(
    store: &Store,
    input: &SnapshotInput,
    lock_after: Option<&[u8]>,
    eval: &Evaluation,
) -> Result<(Snap, HistoryEntry), Report<StoreError>> {
    let (id, entry) = begin(store, input)?;
    finish(store, &id, lock_after, eval)?;
    Ok((id, entry))
}

fn outputs(o: &BTreeMap<String, Oh>) -> Value {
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
        Status::Written { oh, new } => {
            m.push(("outputs", Value::object([("out", Value::id(*oh))])));
            m.push(("changed", Value::Bool(*new)));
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
        Status::Cached { ih, outputs: o, .. } | Status::Known { ih, outputs: o, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
        }
        Status::Built {
            ih,
            outputs: o,
            claim,
            wall,
            ..
        } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
            m.push(("wall_ms", Value::Int(wall.as_millis() as i64)));
            m.push((
                "conflict",
                Value::Bool(matches!(claim, ClaimOutcome::Conflict { .. })),
            ));
        }
        // A dry run (D-147) writes no snapshot.
        Status::Planned { .. } | Status::Unknown { .. } => {}
        Status::Placed {
            ih,
            outputs: o,
            from,
            ..
        } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("outputs", outputs(o)));
            m.push(("from", opt_str(from)));
        }
        Status::Failed {
            why,
            ih,
            record,
            kept,
            wall,
        } => {
            m.push(("ih", ih.map_or(Value::Null, Value::id)));
            m.push(("why", Value::str(why)));
            m.push(("record", opt_str(record)));
            m.push(("kept", opt_str(kept)));
            m.push(("wall", Value::str(format!("{:.2}s", wall.as_secs_f32()))));
        }
        Status::Blocked { ih } => m.push(("ih", Value::id(*ih))),
        Status::Differs { ih, record, .. } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("record", opt_str(record)));
        }
        Status::Superseded { ih } => m.push(("ih", ih.map_or(Value::Null, Value::id))),
        Status::Skipped { because } => m.push(("why", Value::str(because))),
        Status::Waiting { ih, gone } => {
            m.push(("ih", Value::id(*ih)));
            m.push(("gone", gone.map_or(Value::Null, Value::id)));
        }
        Status::Held { by } => m.push(("by", Value::Array(by.iter().map(Value::str).collect()))),
    }
    // Where the outputs went (or were found): an attached store's name, null for the
    // project store (D-43).
    if m.iter().any(|(k, _)| *k == "outputs") {
        m.push(("store", st.store().map_or(Value::Null, Value::str)));
    }
    Value::object(m)
}

/// The files the graph was made from, as objects (D-66): path → oh, `null` if it is gone.
fn sources(store: &Store, input: &SnapshotInput) -> Result<Value, Report<StoreError>> {
    let mut m = BTreeMap::new();
    for p in input.sources {
        let v = match fs::read(input.root.join(p)) {
            Ok(b) => Value::id(store.put_bytes_object(&b)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(e) => return Err(passed(e)),
        };
        m.insert(p.clone(), v);
    }
    Ok(Value::object(m))
}

/// The project's version-control state: jj's if it is a jj repository (colocated ones too,
/// where git's HEAD is only the parent of the working copy, D-66), else git's.
fn vcs(root: &Path) -> Value {
    jj(root).unwrap_or_else(|| git(root))
}

/// `{"jj": {change, commit, op}}` of the working copy. Like every jj command, the first call
/// snapshots the working copy, so `commit` has exactly its files now; `op` is the operation
/// after that.
fn jj(root: &Path) -> Option<Value> {
    let jj = |args: &[&str]| {
        let out = Command::new("jj")
            .current_dir(root)
            .args(["--no-pager", "--color", "never"])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let at = jj(&[
        "log",
        "-r",
        "@",
        "--no-graph",
        "-T",
        r#"change_id ++ " " ++ commit_id"#,
    ])?;
    let (change, commit) = at.split_once(' ')?;
    let op = jj(&[
        "--ignore-working-copy",
        "op",
        "log",
        "-n",
        "1",
        "--no-graph",
        "-T",
        "id",
    ])?;
    Some(Value::object([(
        "jj",
        Value::object([
            ("change", Value::str(change)),
            ("commit", Value::str(commit)),
            ("op", Value::str(op)),
        ]),
    )]))
}

/// The project's git state, if it is a git work tree.
fn git(root: &Path) -> Value {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    match git(&["rev-parse", "HEAD"]) {
        Some(commit) => Value::object([
            ("git", Value::str(commit)),
            (
                "dirty",
                Value::Bool(git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty())),
            ),
        ]),
        None => Value::Null,
    }
}
