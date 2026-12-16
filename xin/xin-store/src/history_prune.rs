//! Pruning the history of a project store (D-105): forget the snapshots that `gc` no longer
//! keeps the outputs of (or those before a cut-off), and with them the recipes, execution
//! records and logs no remaining snapshot needs. Failed runs of a job that later succeeded go
//! too. Each gap left in a history gets a marker, `refs/…/history/<ms>-pruned-<rand>.json`,
//! which readers of entries skip (its name has no snapshot hash).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;

use serde::{Deserialize, Serialize};

use crate::canon::Value;
use crate::codec::{from_slice, to_value};
use crate::gc::{Keep, Window, obj, str_of};
use crate::hash::{Digest, HashKind, Id};
use crate::history::HistoryEntry;
use crate::report::{Pass, Report, passed};
use crate::store::{Result, Store, StoreError, V1, force_remove, random_hex, write_file};

/// An execution record: its store-relative path and its fields.
type Record = (String, BTreeMap<String, Value>);

#[derive(Clone, Debug, Default)]
pub struct PruneOptions {
    /// Only report.
    pub dry_run: bool,
    /// What `gc` keeps (D-41, D-116). Ignored with `before_ms`.
    pub retention: crate::Retention,
    /// Instead of the window: keep the snapshots made at or after this time (Unix ms).
    pub before_ms: Option<i64>,
    /// More snapshots to keep (those a result view in the project is named after).
    pub keep: Vec<Id>,
}

/// What [`Store::prune_history`] did (or, dry run, would do).
#[derive(Clone, Debug, Default)]
pub struct PruneReport {
    /// Snapshots in the histories before.
    pub snapshots: usize,
    /// Pruned snapshots, oldest first: (time_ms, snapshot).
    pub pruned: Vec<(i64, Id)>,
    /// Kept snapshots and why.
    pub kept: BTreeMap<Id, BTreeSet<Keep>>,
    /// Recipes (`d/`) removed.
    pub recipes: usize,
    /// Execution records removed: of jobs no kept snapshot has, and failed runs with a later
    /// success.
    pub records: usize,
    pub failed_records: usize,
    /// Logs removed, and their bytes.
    pub logs: usize,
    pub log_bytes: u64,
    /// Kept failed attempts (`failed/`) removed with their records.
    pub attempts: usize,
}

/// A gap in a history (D-105): `count` snapshots made between `first_ms` and `last_ms`
/// were pruned at `at_ms`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneMarker {
    #[serde(default)]
    pub first_ms: i64,
    #[serde(default)]
    pub last_ms: i64,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub at_ms: i64,
}

/// Statuses of a run that count as failed: anything but a success or a differing download
/// (that one is evidence for `xin check`).
fn failed(rec: &BTreeMap<String, Value>) -> bool {
    !matches!(str_of(rec, "status"), Some("ok" | "mismatch"))
}

fn int(m: &BTreeMap<String, Value>, k: &str) -> i64 {
    match m.get(k) {
        Some(Value::Int(i)) => *i,
        _ => 0,
    }
}

/// Ids of a kind named anywhere in a value.
fn ids_in(v: &Value, kind: HashKind, out: &mut BTreeSet<Id>) {
    match v {
        Value::Str(s) => {
            if let Ok(id) = Id::parse_as(kind, s) {
                out.insert(id);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| ids_in(x, kind, out)),
        Value::Object(m) => m.values().for_each(|x| ids_in(x, kind, out)),
        _ => {}
    }
}

impl Store {
    fn history_dir(wt: Option<&str>) -> PathBuf {
        let refs = wt.map_or_else(PathBuf::new, |id| Path::new("worktrees").join(id));
        Path::new("refs").join(refs).join("history")
    }

    /// The prune markers of a working directory's history (D-105), oldest first.
    pub fn prune_markers_of(&self, wt: Option<&str>) -> Result<Vec<PruneMarker>> {
        let dir = self.root().join(Self::history_dir(wt));
        let it = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(passed(e)),
        };
        let mut out = vec![];
        for e in it {
            let e = e.pass()?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.contains("-pruned-") || !name.ends_with(".json") {
                continue;
            }
            let Ok(rec) = from_slice::<V1<PruneMarker>>(&fs::read(e.path()).pass()?) else {
                continue;
            };
            out.push(rec.rec);
        }
        out.sort_by_key(|m| (m.first_ms, m.last_ms, m.at_ms));
        Ok(out)
    }

    /// Our working directory's prune markers.
    pub fn prune_markers(&self) -> Result<Vec<PruneMarker>> {
        self.prune_markers_of(self.worktree())
    }

    /// Every IH with a recipe or execution records.
    fn known_ihs(&self) -> Result<BTreeSet<Id>> {
        let mut out = BTreeSet::new();
        for (dir, suffix) in [("d", ".json"), ("x", "")] {
            let shards = match fs::read_dir(self.root().join(dir)) {
                Ok(it) => it,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(passed(e)),
            };
            for sh in shards {
                let sh = sh.pass()?;
                if !sh.file_type().pass()?.is_dir() {
                    continue;
                }
                for e in fs::read_dir(sh.path()).pass()? {
                    let name = e.pass()?.file_name().to_string_lossy().into_owned();
                    let Some(hex) = name.strip_suffix(suffix) else {
                        continue;
                    };
                    if let Ok(d) = Digest::from_hex(hex) {
                        out.insert(Id::new(HashKind::Ih, d));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Every log in `l/`, with its size.
    fn all_logs(&self) -> Result<Vec<(Id, u64)>> {
        let mut out = vec![];
        let shards = match fs::read_dir(self.root().join("l")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for sh in shards {
            let sh = sh.pass()?;
            if !sh.file_type().pass()?.is_dir() {
                continue;
            }
            for e in fs::read_dir(sh.path()).pass()? {
                let e = e.pass()?;
                if let Ok(d) = Digest::from_hex(e.file_name().to_string_lossy().trim_suffix(".zst"))
                {
                    out.push((Id::new(HashKind::Log, d), e.metadata().pass()?.len()));
                }
            }
        }
        Ok(out)
    }

    /// Prune the history (D-105). Needs the project store to ourselves, like a GC.
    pub fn prune_history(&self, opts: &PruneOptions) -> Result<PruneReport> {
        if !self.writable() {
            return Err(Report::new(StoreError::ReadOnly));
        }
        if self.header().shared {
            return Err(Report::new(StoreError::Invalid(
                "a shared store has no history to prune: prune the projects' own stores".into(),
            )));
        }
        let _lock = if opts.dry_run {
            None
        } else {
            match self.lock_exclusive() {
                Ok(l) => Some(l),
                Err(e) => match *e.current_context() {
                    StoreError::InUse(n) => {
                        let why = format!(
                            "the store is in use by {n} other process(es): prune it when nothing else uses it"
                        );
                        return Err(e.change_context(StoreError::Invalid(why)));
                    }
                    _ => return Err(e),
                },
            }
        };
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let Window {
            histories,
            snaps,
            mut keep,
            ..
        } = self.window(&opts.retention, now_ms)?;
        if let Some(before) = opts.before_ms {
            keep.retain(|_, why| why.contains(&Keep::Head) || why.contains(&Keep::Bookmark));
            for (_, h) in &histories {
                for e in h.iter().filter(|e| e.time_ms >= before) {
                    keep.entry(e.snap).or_default().insert(Keep::After);
                }
            }
        }
        for s in &opts.keep {
            keep.entry(*s).or_default().insert(Keep::View);
        }
        let mut report = PruneReport {
            snapshots: snaps.len(),
            ..Default::default()
        };
        let mut pruned: BTreeSet<(i64, Id)> = BTreeSet::new();
        for (_, h) in &histories {
            pruned.extend(
                h.iter()
                    .filter(|e| !keep.contains_key(&e.snap))
                    .map(|e| (e.time_ms, e.snap)),
            );
        }
        report.pruned = pruned.into_iter().collect();
        report.kept = keep
            .iter()
            .filter(|(s, _)| snaps.contains_key(s))
            .map(|(s, w)| (*s, w.clone()))
            .collect();

        // The IHs still needed: the jobs of every kept snapshot, and every job whose result is
        // still in the store (the cache, and what `xin job log <path>` finds), then whatever
        // their records name (fork hosts, D-91).
        let mut live: BTreeSet<Id> = BTreeSet::new();
        for snap in keep.keys() {
            let v = match snaps.get(snap) {
                Some(m) => Value::Object(m.clone()),
                None => match self.snapshot(snap) {
                    Ok(v) => v,
                    Err(_) => continue,
                },
            };
            if let Some(jobs) = obj(&v).and_then(|m| m.get("jobs")).and_then(obj) {
                for j in jobs.values().filter_map(obj) {
                    if let Some(ih) =
                        str_of(j, "ih").and_then(|s| Id::parse_as(HashKind::Ih, s).ok())
                    {
                        live.insert(ih);
                    }
                }
            }
        }
        let known = self.known_ihs()?;
        for ih in &known {
            if !live.contains(ih)
                && let Some(r) = self.lookup(ih)?
                && !r.outputs.is_empty()
                && r.outputs.values().all(|oh| self.available(oh))
            {
                live.insert(*ih);
            }
        }
        let mut records: BTreeMap<Id, Vec<Record>> = BTreeMap::new();
        let mut todo: Vec<Id> = live.iter().copied().collect();
        while let Some(ih) = todo.pop() {
            let recs: Vec<Record> = self
                .exec_records(&ih)?
                .into_iter()
                .map(|(rel, v)| (rel, obj(&v).cloned().unwrap_or_default()))
                .collect();
            let mut named = BTreeSet::new();
            for (_, r) in &recs {
                ids_in(&Value::Object(r.clone()), HashKind::Ih, &mut named);
            }
            records.insert(ih, recs);
            for n in named {
                if live.insert(n) {
                    todo.push(n);
                }
            }
        }

        // Failed runs of a job that later succeeded (by job id; IH for records without one).
        let key = |ih: &Id, r: &BTreeMap<String, Value>| {
            str_of(r, "job_id").map_or_else(|| ih.to_string(), str::to_owned)
        };
        let mut last_ok: BTreeMap<String, i64> = BTreeMap::new();
        for (ih, recs) in &records {
            for (_, r) in recs.iter().filter(|(_, r)| !failed(r)) {
                let t = last_ok.entry(key(ih, r)).or_insert(i64::MIN);
                *t = (*t).max(int(r, "start_ms"));
            }
        }
        let mut drop_records: Vec<(String, Option<String>)> = vec![];
        let mut kept_logs: BTreeSet<Id> = BTreeSet::new();
        for (ih, recs) in &records {
            for (rel, r) in recs {
                if failed(r)
                    && last_ok
                        .get(&key(ih, r))
                        .is_some_and(|t| *t > int(r, "start_ms"))
                {
                    drop_records.push((rel.clone(), str_of(r, "failed").map(str::to_owned)));
                    report.failed_records += 1;
                } else {
                    ids_in(&Value::Object(r.clone()), HashKind::Log, &mut kept_logs);
                }
            }
        }
        let dead: Vec<Id> = known
            .iter()
            .filter(|ih| !live.contains(ih))
            .copied()
            .collect();
        let mut dead_dirs = vec![];
        for ih in &dead {
            let recs = self.exec_records(ih)?;
            for (rel, r) in &recs {
                drop_records.push((
                    rel.clone(),
                    obj(r).and_then(|m| str_of(m, "failed")).map(str::to_owned),
                ));
            }
            dead_dirs.push(format!("x/{}", ih.digest.sharded_path()));
            if self
                .root()
                .join("d")
                .join(format!("{}.json", ih.digest.sharded_path()))
                .exists()
            {
                report.recipes += 1;
            }
        }
        report.records = drop_records.len();
        // Kept failed attempts of the IHs that go, and of the records that go.
        let dead_set: BTreeSet<Id> = dead.iter().copied().collect();
        let mut attempts: BTreeSet<String> =
            drop_records.iter().filter_map(|(_, f)| f.clone()).collect();
        for (ih, _, rel) in self.list_failed()? {
            if dead_set.contains(&ih) {
                attempts.insert(rel);
            }
        }
        attempts.retain(|rel| self.root().join(rel).exists());
        report.attempts = attempts.len();
        let logs: Vec<(Id, u64)> = self
            .all_logs()?
            .into_iter()
            .filter(|(l, _)| !kept_logs.contains(l))
            .collect();
        report.logs = logs.len();
        report.log_bytes = logs.iter().map(|(_, b)| b).sum();
        if opts.dry_run {
            return Ok(report);
        }

        // Histories first (markers, then entries), so an interrupted prune leaves a history
        // that says what it did; then the snapshots, records, recipes, attempts and logs.
        for (wt, h) in &histories {
            self.mark_gaps(wt.as_deref(), h, &keep, now_ms)?;
        }
        let still: BTreeSet<Id> = histories
            .iter()
            .flat_map(|(_, h)| {
                h.iter()
                    .filter(|e| keep.contains_key(&e.snap))
                    .map(|e| e.snap)
            })
            .chain(keep.keys().copied())
            .collect();
        for (wt, h) in &histories {
            let dir = self.root().join(Self::history_dir(wt.as_deref()));
            for e in h.iter().filter(|e| !keep.contains_key(&e.snap)) {
                remove_file(&dir.join(format!("{:015}-{}", e.time_ms, e.snap.digest.to_hex())))?;
            }
        }
        for (_, snap) in &report.pruned {
            if still.contains(snap) {
                continue;
            }
            let base = self.root().join("s").join(snap.digest.sharded_path());
            remove_file(&base.with_extension("json"))?;
            remove_file(&base.with_extension("result.json"))?;
        }
        for (rel, _) in &drop_records {
            remove_file(&self.root().join(rel))?;
        }
        for (dir, ih) in dead_dirs.iter().zip(&dead) {
            let _ = fs::remove_dir(self.root().join(dir));
            remove_file(
                &self
                    .root()
                    .join("d")
                    .join(format!("{}.json", ih.digest.sharded_path())),
            )?;
        }
        for rel in &attempts {
            force_remove(&self.root().join(rel)).pass()?;
            if let Some(dir) = Path::new(rel).parent() {
                self.remove_failed_dir_if_empty(dir);
            }
        }
        for (l, _) in &logs {
            remove_file(&self.log_path(l))?;
        }
        Ok(report)
    }

    /// Write a marker for each run of pruned entries in one history.
    fn mark_gaps(
        &self,
        wt: Option<&str>,
        h: &[HistoryEntry],
        keep: &BTreeMap<Id, BTreeSet<Keep>>,
        now_ms: i64,
    ) -> Result<()> {
        let dir = self.root().join(Self::history_dir(wt));
        let mut gaps: Vec<Vec<&HistoryEntry>> = vec![];
        let mut open = false;
        for e in h {
            if keep.contains_key(&e.snap) {
                open = false;
            } else {
                if !open {
                    gaps.push(vec![]);
                    open = true;
                }
                gaps.last_mut().expect("just pushed").push(e);
            }
        }
        for g in gaps {
            let (first, last) = (g[0].time_ms, g[g.len() - 1].time_ms);
            let marker = PruneMarker {
                first_ms: first,
                last_ms: last,
                count: g.len(),
                at_ms: now_ms,
            };
            let v = to_value(&V1 { v: 1, rec: marker }).pass()?;
            let path = dir.join(format!("{first:015}-pruned-{}.json", random_hex(4)));
            let tmp = dir.join(format!(".tmp-{}", random_hex(8)));
            write_file(&tmp, &v.pretty(), 0o640)?;
            fs::rename(&tmp, &path).pass()?;
        }
        Ok(())
    }
}

fn remove_file(p: &Path) -> Result<()> {
    match fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(passed(e)),
    }
}
