//! Garbage collection of a project store (§8, D-41).
//!
//! Live are the objects that a *kept* snapshot needs, plus the objects behind every
//! snapshot's graph and lock (they are what lets an old snapshot be rebuilt), plus extra
//! roots (the result view), all closed over manifest `refs`. Everything else in `o/` is
//! deleted in two phases (§6.2), except copied ingests: those may be irreplaceable and are
//! only listed unless `remove_ingested`. Recipes, realisations, execution records, logs,
//! snapshots and import records are never collected. `failed/` is emptied.
//!
//! Which snapshots are kept is activity-based, not calendar-based (Q-14):
//! HEAD, bookmarks, all of today, all of the last earlier day with changes, and the
//! earliest and the median changing snapshot of each of the `active_days` days with
//! changes before that.
//!
//! Stores that projects attach (D-42) also honour the projects' roots and the temp
//! roots of running processes. A shared store's GC is not exclusive: it takes `gc.lock`,
//! then reads the temp roots; writers write their temp root, then check the lock.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Digest, HashKind, Id};
use crate::history::HistoryEntry;
use crate::nix::{ImportMode, NixPath};
use crate::report::{Pass, Report, passed};
use crate::store::{Producer, Result, Store, StoreError};

pub const GC_LOCK: &str = "gc.lock";

#[derive(Clone, Debug)]
pub struct GcOptions {
    /// Only report.
    pub dry_run: bool,
    /// Delete dead objects that were copied in by `ingest` too.
    pub remove_ingested: bool,
    /// Which snapshots keep their outputs (D-41, D-116).
    pub retention: Retention,
    /// More live objects (the project's result view).
    pub extra_roots: Vec<Id>,
    /// Project roots not refreshed for this many days are reported as stale (D-42).
    pub stale_days: i64,
    /// Only these objects may be deleted (`xin store locations makeitso --remove`): liveness is
    /// computed as always, but nothing else is touched (no Nix roots, no failed attempts).
    pub only: Option<BTreeSet<Id>>,
}

impl Default for GcOptions {
    fn default() -> Self {
        GcOptions {
            dry_run: false,
            remove_ingested: false,
            retention: Retention::default(),
            extra_roots: Vec::new(),
            stale_days: 90,
            only: None,
        }
    }
}

/// Which snapshots GC keeps (D-116): HEADs and bookmarks always, and the union of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    /// The activity window (D-41): today, the last earlier day with changes, and the earliest
    /// and median snapshot of this many earlier days with changes. `None`: no window.
    pub days: Option<usize>,
    /// The latest this many snapshots of each history (0: none).
    pub last: usize,
    /// The latest this many snapshots of each set of targets in each history (0: none).
    pub last_per_target: usize,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            days: Some(30),
            last: 0,
            last_per_target: 0,
        }
    }
}

/// Why a snapshot is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Keep {
    Head,
    Bookmark,
    Today,
    LastActiveDay,
    Earliest,
    Median,
    /// Made at or after the cut-off of `xin store prune --before` (D-105).
    After,
    /// A result view in the project is named after it (`xin-results@<snap>/`, D-105).
    View,
    /// One of the latest of its history ([`Retention::last`], D-116).
    Last,
    /// One of the latest of its set of targets ([`Retention::last_per_target`], D-116).
    LastOfTarget,
}

#[derive(Clone, Debug)]
pub struct DeadIngest {
    pub oh: Id,
    pub bytes: u64,
    /// Where it was ingested from, and when (unix seconds).
    pub sources: Vec<(Vec<u8>, i64)>,
}

/// A registered project root, as GC saw it (D-42). Stale roots are honoured too.
#[derive(Clone, Debug)]
pub struct RootStatus {
    pub root: crate::shared::ProjectRoot,
    pub stale: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GcReport {
    pub snapshots: usize,
    /// Kept snapshots, oldest first: (time_ms, snapshot, reasons).
    pub kept: Vec<(i64, Id, Vec<Keep>)>,
    /// Those of them that keep their build closure; the others keep only their targets'
    /// runtime closure (D-114).
    pub full: BTreeSet<Id>,
    pub live_objects: usize,
    /// Deleted (or, dry run, deletable) objects and their sizes.
    pub deleted: Vec<(Id, u64)>,
    /// Dead copied ingests: kept unless `remove_ingested` (then they are in `deleted` too).
    pub dead_ingests: Vec<DeadIngest>,
    /// `roots/nix` links removed: Nix's own GC may now collect these paths.
    pub nix_released: Vec<String>,
    pub failed_removed: usize,
    /// Partial downloads no process was working on (D-51); not counted in a dry run.
    pub partials_removed: usize,
    /// Project roots registered in this store (D-42).
    pub project_roots: Vec<RootStatus>,
    /// Objects protected by temp roots of running processes.
    pub temp_roots: usize,
}

impl GcReport {
    pub fn freed_bytes(&self) -> u64 {
        self.deleted.iter().map(|(_, b)| b).sum()
    }
}

/// One history entry as the window sees it.
#[derive(Clone, Debug)]
pub struct WindowEntry {
    pub time_ms: i64,
    pub snap: Id,
    /// Did this snapshot change anything compared with what came before?
    pub changed: bool,
}

/// The activity-based window. `day` maps unix ms to a day number (local time in
/// production, so "today" is the user's today).
pub fn select_window(
    entries: &[WindowEntry],
    now_ms: i64,
    active_days: usize,
    day: impl Fn(i64) -> i64,
) -> BTreeMap<Id, BTreeSet<Keep>> {
    let mut keep: BTreeMap<Id, BTreeSet<Keep>> = BTreeMap::new();
    let today = day(now_ms);
    let mut by_day: BTreeMap<i64, Vec<&WindowEntry>> = BTreeMap::new();
    for e in entries {
        by_day.entry(day(e.time_ms)).or_default().push(e);
    }
    let mut earlier_active = by_day
        .iter()
        .rev()
        .filter(|(d, es)| **d < today && es.iter().any(|e| e.changed));
    for e in by_day.get(&today).into_iter().flatten() {
        keep.entry(e.snap).or_default().insert(Keep::Today);
    }
    if let Some((_, es)) = earlier_active.next() {
        for e in es {
            keep.entry(e.snap).or_default().insert(Keep::LastActiveDay);
        }
    }
    for (_, es) in earlier_active.take(active_days) {
        let mut changed: Vec<&&WindowEntry> = es.iter().filter(|e| e.changed).collect();
        changed.sort_by_key(|e| (e.time_ms, e.snap));
        keep.entry(changed[0].snap)
            .or_default()
            .insert(Keep::Earliest);
        keep.entry(changed[changed.len() / 2].snap)
            .or_default()
            .insert(Keep::Median);
    }
    keep
}

/// The local calendar day of a unix ms time, as a number that sorts by date.
pub fn local_day(ms: i64) -> i64 {
    match jiff::Timestamp::from_millisecond(ms) {
        Ok(t) => {
            let d = jiff::tz::TimeZone::system().to_datetime(t).date();
            i64::from(d.year()) * 1000 + i64::from(d.day_of_year())
        }
        Err(_) => ms.div_euclid(86_400_000),
    }
}

pub(crate) fn obj(v: &Value) -> Option<&BTreeMap<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

pub(crate) fn str_of<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> Option<&'a str> {
    match m.get(k) {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    }
}

/// A job's result, for change detection: did it work, and what did it produce.
fn job_signature(j: &BTreeMap<String, Value>) -> String {
    let ok = !matches!(str_of(j, "state"), Some("failed" | "blocked" | "skipped"));
    let outputs = j
        .get("outputs")
        .map(|o| String::from_utf8_lossy(&o.encode()).into_owned());
    format!("{ok} {outputs:?} {:?}", str_of(j, "nix_path"))
}

/// Strings in a value that name objects or Nix paths (recipes: base and inputs).
pub(crate) fn collect_refs(v: &Value, objects: &mut BTreeSet<Id>, nix: &mut BTreeSet<NixPath>) {
    match v {
        Value::Str(s) => {
            if let Ok(id) = Id::parse_as(HashKind::Oh, s) {
                objects.insert(id);
            } else if let Some(rest) = s.strip_prefix("/nix/store/") {
                let base = rest.split('/').next().unwrap_or("");
                if let Ok(p) = NixPath::new(&format!("/nix/store/{base}")) {
                    nix.insert(p);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_refs(x, objects, nix)),
        Value::Object(m) => m.values().for_each(|x| collect_refs(x, objects, nix)),
        _ => {}
    }
}

/// The snapshots of every working directory and which of them keep their outputs (D-41).
pub(crate) struct Window {
    /// Each working directory (`None`: the project, else a clone, D-68) with its history.
    pub histories: Vec<(Option<String>, Vec<HistoryEntry>)>,
    /// Every snapshot in a history, with its result merged in.
    pub snaps: BTreeMap<Id, BTreeMap<String, Value>>,
    pub keep: BTreeMap<Id, BTreeSet<Keep>>,
    /// The snapshots that keep their build closure (D-114): HEADs, bookmarks, the latest of
    /// each target set in each history, and those that don't name their targets' outputs.
    pub full: BTreeSet<Id>,
}

impl Store {
    /// HEADs, bookmarks and the activity-based window of every working directory (D-41).
    pub(crate) fn window(&self, retention: &Retention, now_ms: i64) -> Result<Window> {
        // Every working directory: the project and its clones (D-68), each with its own
        // history and HEAD.
        let wts: Vec<Option<String>> = std::iter::once(None)
            .chain(self.worktrees()?.into_iter().map(|w| Some(w.id)))
            .collect();
        let mut snaps: BTreeMap<Id, BTreeMap<String, Value>> = BTreeMap::new();
        let mut keep: BTreeMap<Id, BTreeSet<Keep>> = BTreeMap::new();
        let mut histories = Vec::new();
        let mut full = BTreeSet::new();
        for wt in wts {
            let history = self.history_of(wt.as_deref())?;
            for e in &history {
                if let std::collections::btree_map::Entry::Vacant(slot) = snaps.entry(e.snap) {
                    let v = self.snapshot(&e.snap)?;
                    slot.insert(obj(&v).cloned().unwrap_or_default());
                }
            }

            // Change detection along the history.
            let mut entries = Vec::new();
            let mut last_job: BTreeMap<String, String> = BTreeMap::new();
            let (mut last_graph, mut last_lock) = (None::<String>, None::<String>);
            for e in &history {
                let m = &snaps[&e.snap];
                let graph = str_of(m, "graph").map(str::to_owned);
                let lock = str_of(m, "config_after").map(str::to_owned);
                let mut changed = graph != last_graph || lock != last_lock;
                (last_graph, last_lock) = (graph, lock);
                if let Some(jobs) = m.get("jobs").and_then(obj) {
                    for (id, j) in jobs {
                        let sig = job_signature(obj(j).unwrap_or(&BTreeMap::new()));
                        if last_job.get(id) != Some(&sig) {
                            changed = true;
                            last_job.insert(id.clone(), sig);
                        }
                    }
                }
                entries.push(WindowEntry {
                    time_ms: e.time_ms,
                    snap: e.snap,
                    changed,
                });
            }
            if let Some(days) = retention.days {
                for (snap, why) in select_window(&entries, now_ms, days, local_day) {
                    keep.entry(snap).or_default().extend(why);
                }
            }
            for e in history.iter().rev().take(retention.last) {
                keep.entry(e.snap).or_default().insert(Keep::Last);
            }
            if retention.last_per_target > 0 {
                let mut seen: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
                for e in history.iter().rev() {
                    let n = seen
                        .entry(
                            snaps[&e.snap]
                                .get("targets")
                                .map(Value::encode)
                                .unwrap_or_default(),
                        )
                        .or_default();
                    if *n < retention.last_per_target {
                        *n += 1;
                        keep.entry(e.snap).or_default().insert(Keep::LastOfTarget);
                    }
                }
            }
            if let Some(h) = self.head_of(wt.as_deref())? {
                keep.entry(h).or_default().insert(Keep::Head);
                full.insert(h);
            }
            // The latest snapshot of each target set (D-114): switching between them rebuilds
            // no intermediates.
            let mut latest: BTreeMap<Vec<u8>, Id> = BTreeMap::new();
            for e in &history {
                let m = &snaps[&e.snap];
                latest.insert(
                    m.get("targets").map(Value::encode).unwrap_or_default(),
                    e.snap,
                );
                if !m.contains_key("target_outputs") {
                    full.insert(e.snap);
                }
            }
            full.extend(latest.into_values());
            histories.push((wt, history));
        }
        for (_, b) in self.bookmarks()? {
            keep.entry(b).or_default().insert(Keep::Bookmark);
            full.insert(b);
        }
        Ok(Window {
            histories,
            snaps,
            keep,
            full,
        })
    }
}

/// Holds `gc.lock`; removed on drop.
/// `gc.lock`, held while it lives ([`Store::lock_exclusive`], GC).
pub struct GcLock(PathBuf);

impl Drop for GcLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Store {
    /// Collect garbage (D-41). A project store is needed to ourselves: fails with
    /// `InUse` while other processes hold leases, and builds that open the store
    /// meanwhile wait for us. A shared store honours temp roots instead (D-42).
    pub fn gc(&self, opts: &GcOptions) -> Result<GcReport> {
        if !self.writable() {
            return Err(Report::new(StoreError::ReadOnly));
        }
        let shared = self.header().shared;
        let _lock = if opts.dry_run {
            None
        } else {
            Some(self.take_gc_lock()?)
        };
        // Take the lock first, then check the leases (or read their temp roots); `open`
        // (or `protect`) does it the other way round. So either they see our lock, or
        // we see their lease.
        let others = self.other_leases();
        if others > 0 && !opts.dry_run && !shared {
            return Err(Report::new(StoreError::InUse(others)));
        }

        let mut report = GcReport::default();
        let now = jiff::Timestamp::now();
        let Window {
            histories,
            snaps,
            keep,
            full,
        } = self.window(&opts.retention, now.as_millisecond())?;
        report.snapshots = snaps.len();
        let all: Vec<(i64, Id)> = histories
            .iter()
            .flat_map(|(_, h)| h.iter().map(|e| (e.time_ms, e.snap)))
            .collect();

        // Roots: the result view, the projects that use this store, running processes.
        let mut objects: BTreeSet<Id> = opts.extra_roots.iter().copied().collect();
        let mut nix: BTreeSet<NixPath> = BTreeSet::new();
        let stale_before =
            (now - jiff::SignedDuration::from_hours(24 * opts.stale_days)).as_second();
        for root in self.project_roots()? {
            objects.extend(root.objects.iter().copied());
            let stale = root.updated < stale_before;
            report.project_roots.push(RootStatus { root, stale });
        }
        let (temp, temp_nix) = self.temp_roots()?;
        report.temp_roots = temp.len();
        objects.extend(temp);
        nix.extend(temp_nix);
        for (snap, m) in &snaps {
            for k in ["graph", "config_before", "config_after"] {
                if let Some(id) = str_of(m, k).and_then(|s| Id::parse_as(HashKind::Oh, s).ok()) {
                    objects.insert(id);
                }
            }
            // The files the graph was made from (D-66): kept like the graph.
            for s in m
                .get("sources")
                .and_then(obj)
                .into_iter()
                .flat_map(|s| s.values())
            {
                if let Value::Str(s) = s
                    && let Ok(id) = Id::parse_as(HashKind::Oh, s)
                {
                    objects.insert(id);
                }
            }
            if !keep.contains_key(snap) {
                continue;
            }
            if !full.contains(snap) {
                // Only the targets' outputs: their runtime closure follows from `refs`.
                let jobs = m.get("jobs").and_then(obj);
                for (id, outs) in m.get("target_outputs").and_then(obj).into_iter().flatten() {
                    let Some(j) = jobs.and_then(|js| js.get(id)).and_then(obj) else {
                        continue;
                    };
                    let names: BTreeSet<&str> = match outs {
                        Value::Array(a) => a
                            .iter()
                            .filter_map(|o| {
                                if let Value::Str(s) = o {
                                    Some(s.as_str())
                                } else {
                                    None
                                }
                            })
                            .collect(),
                        _ => BTreeSet::new(),
                    };
                    for (name, oh) in j.get("outputs").and_then(obj).into_iter().flatten() {
                        if names.contains(name.as_str()) {
                            collect_refs(oh, &mut objects, &mut nix);
                        }
                    }
                    if let Some(p) = str_of(j, "nix_path").and_then(|p| NixPath::new(p).ok()) {
                        nix.insert(p);
                    }
                }
                continue;
            }
            // Ephemeral jobs (D-115): their outputs are no root, not even as another job's
            // input, unless the view links them.
            let linked = m.get("target_outputs").and_then(obj);
            let ephemeral: BTreeSet<&str> = match m.get("ephemeral") {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(|v| {
                        if let Value::Str(s) = v {
                            Some(s.as_str())
                        } else {
                            None
                        }
                    })
                    .filter(|id| !linked.is_some_and(|l| l.contains_key(*id)))
                    .collect(),
                _ => BTreeSet::new(),
            };
            let jobs = m.get("jobs").and_then(obj);
            let mut dropped = BTreeSet::new();
            for (id, j) in jobs.into_iter().flatten() {
                let Some(j) = obj(j) else { continue };
                if ephemeral.contains(id.as_str())
                    && let Some(o) = j.get("outputs")
                {
                    collect_refs(o, &mut dropped, &mut BTreeSet::new());
                }
            }
            for (id, j) in jobs.into_iter().flatten() {
                let Some(j) = obj(j) else { continue };
                if !ephemeral.contains(id.as_str()) {
                    if let Some(o) = j.get("outputs") {
                        collect_refs(o, &mut objects, &mut nix);
                    }
                    if let Some(p) = str_of(j, "nix_path").and_then(|p| NixPath::new(p).ok()) {
                        nix.insert(p);
                    }
                }
                // The recipe's inputs and base: what it takes to run the job again.
                if let Some(ih) = str_of(j, "ih").and_then(|s| Id::parse_as(HashKind::Ih, s).ok())
                    && let Ok(data) = fs::read(self.recipe_path(&ih))
                    && let Ok(recipe) = Value::decode_lenient(&data)
                {
                    let mut inputs = BTreeSet::new();
                    collect_refs(&recipe, &mut inputs, &mut nix);
                    objects.extend(inputs.difference(&dropped));
                }
            }
        }
        report.full = full
            .iter()
            .filter(|s| keep.contains_key(*s))
            .copied()
            .collect();
        let mut all = all;
        all.sort();
        for (t, snap) in all {
            if let Some(why) = keep.get(&snap)
                && !report.kept.iter().any(|(_, s, _)| *s == snap)
            {
                report.kept.push((t, snap, why.iter().copied().collect()));
            }
        }
        for (snap, why) in &keep {
            if !report.kept.iter().any(|(_, s, _)| s == snap) {
                report.kept.push((0, *snap, why.iter().copied().collect()));
            }
        }

        // Closure over refs; Nix paths of live objects; copied Nix imports are objects.
        let mut live = BTreeSet::new();
        loop {
            // Objects not available (glue stubs) are live but have nothing to follow.
            let roots: Vec<Id> = objects
                .iter()
                .copied()
                .filter(|o| !live.contains(o))
                .collect();
            live.extend(crate::walk::reach(roots, |oh| {
                if !self.available(oh) {
                    return Ok(Vec::new());
                }
                nix.extend(self.nix_refs(oh)?);
                self.refs(oh)
            })?);
            let nix_closure = self.nix_closure_lenient(&nix);
            let copied: BTreeSet<Id> = nix_closure
                .iter()
                .filter_map(|p| match self.nix_import(p).ok().flatten()?.mode {
                    ImportMode::Copied(id) => Some(id),
                    ImportMode::Rooted => None,
                })
                .filter(|id| !live.contains(id))
                .collect();
            nix = nix_closure;
            if copied.is_empty() {
                break;
            }
            objects.extend(copied);
        }
        report.live_objects = live.iter().filter(|o| self.available(o)).count();

        // Dead objects.
        for oh in self.all_objects()? {
            if live.contains(&oh) || opts.only.as_ref().is_some_and(|only| !only.contains(&oh)) {
                continue;
            }
            let bytes = if self.is_glue(&oh) {
                0
            } else {
                tree_size(&self.object_path(&oh))
            };
            let producers = self.producers(&oh).unwrap_or_default();
            let sources: Vec<(Vec<u8>, i64)> = producers
                .iter()
                .filter_map(|p| match p {
                    Producer::Ingest { path, first_seen } => Some((path.clone(), *first_seen)),
                    Producer::Job(_) => None,
                })
                .collect();
            // A glue stub is never the only copy.
            let only_ingested = !self.is_glue(&oh)
                && !sources.is_empty()
                && producers
                    .iter()
                    .all(|p| matches!(p, Producer::Ingest { .. }));
            if only_ingested {
                report.dead_ingests.push(DeadIngest { oh, bytes, sources });
                if !opts.remove_ingested {
                    continue;
                }
            }
            report.deleted.push((oh, bytes));
        }

        // Nix roots no live path depends on.
        let mut release = Vec::new();
        for (link, p) in self
            .nix_root_links()?
            .into_iter()
            .filter(|_| opts.only.is_none())
        {
            let name = p.basename().to_owned();
            if self.nix_closure_lenient(&[p].into()).is_disjoint(&nix) {
                release.push((link, name));
            }
        }
        release.sort();
        report.nix_released = release.iter().map(|(_, n)| n.clone()).collect();

        // In a shared store, only our own failed attempts.
        let uid = unsafe { libc::getuid() };
        let failed: Vec<String> = self
            .list_failed()?
            .into_iter()
            .map(|(_, _, rel)| rel)
            .filter(|rel| {
                !shared || fs::symlink_metadata(self.root().join(rel)).is_ok_and(|m| m.uid() == uid)
            })
            .filter(|_| opts.only.is_none())
            .collect();
        report.failed_removed = failed.len();
        if opts.dry_run {
            return Ok(report);
        }
        for (oh, _) in &report.deleted {
            self.trash(oh)?;
        }
        self.sweep_trash();
        for (path, _) in &release {
            fs::remove_file(path).pass()?;
        }
        if shared || opts.only.is_some() {
            for rel in &failed {
                crate::store::force_remove(&self.root().join(rel)).pass()?;
                // The ih directory, once it is empty.
                if let Some(dir) = Path::new(rel).parent() {
                    self.remove_failed_dir_if_empty(dir);
                }
            }
        } else {
            self.gc_failed(0)?;
        }
        if opts.only.is_none() {
            report.partials_removed = self.clear_partials()?;
        }
        Ok(report)
    }

    fn recipe_path(&self, ih: &Id) -> PathBuf {
        self.root()
            .join("d")
            .join(format!("{}.json", ih.digest.sharded_path()))
    }

    /// The Nix closure from the import records, and what archived paths were made from
    /// (D-106); paths without a record count as leaves.
    fn nix_closure_lenient(&self, roots: &BTreeSet<NixPath>) -> BTreeSet<NixPath> {
        let next = |p: &NixPath| {
            let mut out = Vec::new();
            if let Ok(Some(rec)) = self.nix_import(p) {
                out.extend(rec.refs);
            }
            if let Ok(Some(a)) = self.nix_archive(p) {
                out.extend(a.paths);
            }
            Ok::<_, Infallible>(out)
        };
        crate::walk::reach(roots.iter().cloned(), next).unwrap_or_else(|e| match e {})
    }

    /// Every object (and glue stub) in `o/`.
    fn all_objects(&self) -> Result<Vec<Id>> {
        let mut out = Vec::new();
        let shards = match fs::read_dir(self.root().join("o")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for sh in shards {
            for e in fs::read_dir(sh.pass()?.path()).pass()? {
                let name = e.pass()?.file_name();
                if let Ok(d) = Digest::from_hex(&name.to_string_lossy()) {
                    out.push(Id::new(HashKind::Oh, d));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Have this (project) store to ourselves, like a GC (D-41): take `gc.lock`, then refuse
    /// if other processes hold leases. Builds that open the store meanwhile wait.
    pub fn lock_exclusive(&self) -> Result<GcLock> {
        let lock = self.take_gc_lock()?;
        match self.other_leases() {
            0 => Ok(lock),
            n => Err(Report::new(StoreError::InUse(n))),
        }
    }

    fn take_gc_lock(&self) -> Result<GcLock> {
        let path = self.root().join(GC_LOCK);
        if gc_lock_held(&path).is_none() {
            // Stale: left by a dead GC on this host.
            let _ = fs::remove_file(&path);
        }
        let mut f = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(Report::new(StoreError::Invalid(format!(
                    "another garbage collection is running ({})",
                    path.display()
                ))));
            }
            Err(e) => return Err(passed(e)),
        };
        io::Write::write_all(&mut f, &crate::store::lease_info().pretty()).pass()?;
        Ok(GcLock(path))
    }
}

/// Is a GC running? `Some(description)` if `gc.lock` exists and its owner may be alive.
pub(crate) fn gc_lock_held(path: &Path) -> Option<String> {
    let data = fs::read(path).ok()?;
    match crate::from_slice::<crate::store::LeaseInfo>(&data) {
        Ok(lease) if crate::store::lease_is_dead(&lease) => None,
        _ => Some(String::from_utf8_lossy(&data).into_owned()),
    }
}

/// While a GC runs, opening the store for writing waits (polling).
pub(crate) fn wait_for_gc(root: &Path) {
    let path = root.join(GC_LOCK);
    while gc_lock_held(&path).is_some() {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// What [`Store::sweep_all_trash`] did.
#[derive(Debug, Default)]
pub struct SweepReport {
    /// Trash entries removed, with their bytes.
    pub removed: usize,
    pub bytes: u64,
    /// Entries that could not be removed (another user's object without root rights).
    pub left: Vec<(PathBuf, String)>,
}

impl Store {
    /// The logically deleted objects (`o/<sh>/.trash-*`, §6.2 phase 1).
    pub(crate) fn trash_entries(&self) -> Vec<(PathBuf, std::fs::Metadata)> {
        let mut out = Vec::new();
        let Ok(shards) = fs::read_dir(self.root().join("o")) else {
            return out;
        };
        for shard in shards.flatten() {
            let Ok(it) = fs::read_dir(shard.path()) else {
                continue;
            };
            for e in it.flatten() {
                if e.file_name().as_encoded_bytes().starts_with(b".trash-")
                    && let Ok(m) = e.metadata()
                {
                    out.push((e.path(), m));
                }
            }
        }
        out
    }

    /// Physical reclaim of *all* trash, whoever owns it (§6.2 phase 2, `xin store gc --sweep`,
    /// D-42): for the trash of users who never open the store again. Only an object's
    /// owner can make it writable (D-26), so for other users' trash this needs root,
    /// e.g. from cron. Trash is already gone from the store, so no lock is needed.
    pub fn sweep_all_trash(&self) -> SweepReport {
        let mut r = SweepReport::default();
        for (path, _) in self.trash_entries() {
            let bytes = tree_size(&path);
            match crate::store::force_remove(&path) {
                Ok(()) => {
                    r.removed += 1;
                    r.bytes += bytes;
                }
                Err(e) => r.left.push((path, e.to_string())),
            }
        }
        r
    }
}

/// Bytes in a tree (files and symlinks, not following them).
fn tree_size(p: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else {
        return 0;
    };
    if m.is_dir() {
        fs::read_dir(p)
            .map(|it| it.flatten().map(|e| tree_size(&e.path())).sum())
            .unwrap_or(0)
    } else {
        m.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;
    const HOUR: i64 = 3_600_000;

    fn id(n: u8) -> Id {
        Id::new(HashKind::Snap, Digest::of(&[n]))
    }

    fn e(day: i64, hour: i64, n: u8, changed: bool) -> WindowEntry {
        WindowEntry {
            time_ms: day * DAY + hour * HOUR,
            snap: id(n),
            changed,
        }
    }

    #[test]
    fn window_is_activity_based() {
        let utc = |ms: i64| ms.div_euclid(DAY);
        let entries = vec![
            // Day 1: old, beyond the active window of 2.
            e(1, 9, 1, true),
            // Day 3: earliest 2, median of [2, 3, 4, 5] is 4 (the upper one); 6 changed nothing.
            e(3, 8, 2, true),
            e(3, 9, 3, true),
            e(3, 10, 6, false),
            e(3, 11, 4, true),
            e(3, 12, 5, true),
            // Day 5: only an unchanged build: not an active day.
            e(5, 9, 7, false),
            // Day 8: three changes.
            e(8, 9, 8, true),
            e(8, 10, 9, true),
            e(8, 11, 10, true),
            // Day 10: the last active day before today, kept completely.
            e(10, 9, 11, true),
            e(10, 10, 12, false),
            // Day 20 = today: everything.
            e(20, 1, 13, false),
            e(20, 2, 14, true),
        ];
        let k = select_window(&entries, 20 * DAY + 5 * HOUR, 2, utc);
        let kept: Vec<(u8, Vec<Keep>)> = (1..=14)
            .filter_map(|n| k.get(&id(n)).map(|w| (n, w.iter().copied().collect())))
            .collect();
        use Keep::*;
        assert_eq!(
            kept,
            vec![
                (2, vec![Earliest]),
                (4, vec![Median]),
                (8, vec![Earliest]),
                (9, vec![Median]),
                (11, vec![LastActiveDay]),
                (12, vec![LastActiveDay]),
                (13, vec![Today]),
                (14, vec![Today]),
            ]
        );
        // A single change on a day is both its earliest and its median.
        let k = select_window(
            &[e(1, 1, 1, true), e(2, 1, 2, true), e(3, 1, 3, true)],
            3 * DAY,
            5,
            utc,
        );
        assert_eq!(k[&id(1)], [Earliest, Median].into());
        // Idempotent: a day thinned to its earliest and median (`xin store prune`) keeps both.
        let day3 = [
            e(3, 8, 2, true),
            e(3, 11, 4, true),
            e(10, 9, 11, true),
            e(20, 1, 13, true),
        ];
        let k = select_window(&day3, 20 * DAY, 2, utc);
        assert_eq!(
            (k[&id(2)].clone(), k[&id(4)].clone()),
            ([Earliest].into(), [Median].into())
        );
    }
}
