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
use crate::hash::{Digest, Ih, Log, Oh, Snap};
use crate::history::HistoryEntry;
use crate::keep::{Keep, Policy, Window, ids_in, job_ih, obj, sharded_entries, str_of};
use crate::place::{Opts, place_atomically_overwrite, sibling_tmp};
use crate::report::{Pass, Report, passed};
use crate::store::{Result, Store, StoreError, V1, force_remove, random_hex};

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
    pub keep: Vec<Snap>,
}

/// What [`Store::prune_history`] did (or, dry run, would do).
#[derive(Clone, Debug, Default)]
pub struct PruneReport {
    /// Snapshots in the histories before.
    pub snapshots: usize,
    /// Pruned snapshots, oldest first: (time_ms, snapshot).
    pub pruned: Vec<(i64, Snap)>,
    /// Kept snapshots and why.
    pub kept: BTreeMap<Snap, BTreeSet<Keep>>,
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
    /// Manifests of absent objects (GC keeps them, D-146) that nothing kept names, removed.
    pub manifests: usize,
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
    fn known_ihs(&self) -> Result<BTreeSet<Ih>> {
        let mut out = BTreeSet::new();
        for (dir, suffix) in [("d", ".json"), ("x", "")] {
            for e in sharded_entries(self, dir)? {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(d) = name
                    .strip_suffix(suffix)
                    .and_then(|h| Digest::from_hex(h).ok())
                {
                    out.insert(Ih::new(d));
                }
            }
        }
        Ok(out)
    }

    /// Every log in `l/`, with its size.
    fn all_logs(&self) -> Result<Vec<(Log, u64)>> {
        let mut out = vec![];
        for e in sharded_entries(self, "l")? {
            if let Ok(d) = Digest::from_hex(e.file_name().to_string_lossy().trim_suffix(".zst")) {
                out.push((Log::new(d), e.metadata().pass()?.len()));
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
        let policy = Policy {
            retention: opts.retention,
            before_ms: opts.before_ms,
            views: opts.keep.clone(),
        };
        let Window {
            histories,
            snaps,
            keep,
            ..
        } = self.window(&policy, now_ms)?;
        let mut report = PruneReport {
            snapshots: snaps.len(),
            ..Default::default()
        };
        let mut pruned: BTreeSet<(i64, Snap)> = BTreeSet::new();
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
        let mut live: BTreeSet<Ih> = BTreeSet::new();
        for snap in keep.keys() {
            let v = match snaps.get(snap) {
                Some(m) => Value::Object(m.clone()),
                None => match self.snapshot(snap) {
                    Ok(v) => v,
                    Err(_) => continue,
                },
            };
            if let Some(jobs) = obj(&v).and_then(|m| m.get("jobs")).and_then(obj) {
                live.extend(jobs.values().filter_map(obj).filter_map(job_ih));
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
        let mut records: BTreeMap<Ih, Vec<Record>> = BTreeMap::new();
        let live = crate::walk::reach(live, |ih| {
            let recs: Vec<Record> = self
                .exec_records(ih)?
                .into_iter()
                .map(|(rel, v)| (rel, obj(&v).cloned().unwrap_or_default()))
                .collect();
            let mut named = BTreeSet::new();
            for (_, r) in &recs {
                ids_in(&Value::Object(r.clone()), &mut named);
            }
            records.insert(*ih, recs);
            Ok::<_, Report<StoreError>>(named)
        })?;

        // Failed runs of a job that later succeeded (by job id; IH for records without one).
        let key = |ih: &Ih, r: &BTreeMap<String, Value>| {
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
        let mut kept_logs: BTreeSet<Log> = BTreeSet::new();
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
                    ids_in(&Value::Object(r.clone()), &mut kept_logs);
                }
            }
        }
        // Archived Nix paths' build logs (D-106) stay with their archives.
        kept_logs.extend(self.nix_archive_logs()?);
        let dead: Vec<Ih> = known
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
            if self.recipe_path(ih).exists() {
                report.recipes += 1;
            }
        }
        report.records = drop_records.len();
        // Kept failed attempts of the IHs that go, and of the records that go.
        let dead_set: BTreeSet<Ih> = dead.iter().copied().collect();
        let mut attempts: BTreeSet<String> =
            drop_records.iter().filter_map(|(_, f)| f.clone()).collect();
        for (ih, _, rel) in self.list_failed()? {
            if dead_set.contains(&ih) {
                attempts.insert(rel);
            }
        }
        attempts.retain(|rel| self.root().join(rel).exists());
        report.attempts = attempts.len();
        let logs: Vec<(Log, u64)> = self
            .all_logs()?
            .into_iter()
            .filter(|(l, _)| !kept_logs.contains(l))
            .collect();
        report.logs = logs.len();
        report.log_bytes = logs.iter().map(|(_, b)| b).sum();
        let manifests = self.unneeded_manifests(&keep, &snaps, &live)?;
        report.manifests = manifests.len();
        if opts.dry_run {
            return Ok(report);
        }

        // Histories first (markers, then entries), so an interrupted prune leaves a history
        // that says what it did; then the snapshots, records, recipes, attempts and logs.
        for (wt, h) in &histories {
            self.mark_gaps(wt.as_deref(), h, &keep, now_ms)?;
        }
        let still: BTreeSet<Snap> = histories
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
            remove_file(&self.recipe_path(ih))?;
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
        for oh in &manifests {
            self.remove_manifest(oh)?;
        }
        Ok(report)
    }

    /// The manifests of absent objects (D-146) that neither a kept snapshot nor a job still
    /// needed (`live`) reaches, through the manifests' `refs`.
    fn unneeded_manifests(
        &self,
        keep: &BTreeMap<Snap, BTreeSet<Keep>>,
        snaps: &BTreeMap<Snap, BTreeMap<String, Value>>,
        live: &BTreeSet<Ih>,
    ) -> Result<Vec<Oh>> {
        let mut roots: BTreeSet<Oh> = BTreeSet::new();
        for snap in keep.keys() {
            match snaps.get(snap) {
                Some(m) => ids_in(&Value::Object(m.clone()), &mut roots),
                None => {
                    if let Ok(v) = self.snapshot(snap) {
                        ids_in(&v, &mut roots);
                    }
                }
            }
        }
        for ih in live {
            if let Some(r) = self.lookup(ih)? {
                roots.extend(r.outputs.values().copied());
            }
        }
        // A manifest that can't be read refers to nothing.
        let needed = crate::walk::reach(roots, |oh| {
            Ok::<_, std::convert::Infallible>(self.refs(oh).unwrap_or_default())
        })
        .unwrap_or_else(|e| match e {});
        let mut out = vec![];
        for e in sharded_entries(self, "m")? {
            let name = e.file_name();
            let Some(oh) = name
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|hex| Digest::from_hex(hex).ok())
                .map(Oh::new)
            else {
                continue;
            };
            if !needed.contains(&oh) && !self.available(&oh) {
                out.push(oh);
            }
        }
        Ok(out)
    }

    /// Write a marker for each run of pruned entries in one history.
    fn mark_gaps(
        &self,
        wt: Option<&str>,
        h: &[HistoryEntry],
        keep: &BTreeMap<Snap, BTreeSet<Keep>>,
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
            place_atomically_overwrite(&sibling_tmp(&path), &path, &v.pretty(), Opts::mode(0o640))
                .pass()?;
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
