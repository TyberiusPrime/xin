//! What removal keeps (D-118): one model behind `xin store gc`, `xin store prune`,
//! `xin store forget` and pruned clones (D-100). Each one computes the roots to keep and
//! closes them over references with the helpers here; then gc and forget sweep the rest of
//! `o/`, prune sweeps the history, its records and the pins, and a pruned clone copies what is
//! kept.
//!
//! - Which snapshots stay: [`Store::window`] (HEADs, bookmarks, the retention rules of D-41
//!   and D-116, and `xin store prune`'s cut-off and views, D-105).
//! - What a snapshot roots: [`Roots`], from its own objects ([`snapshot_objects`]) and its
//!   jobs' entries ([`Roots::add_job`]).
//! - Closing over references: [`Sources::close`]: objects, Nix paths, and the objects of
//!   copied Nix imports.
//! - Which lock pins snapshots used: [`PinsUsed`] (D-100, D-113).

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Ih, Lock, Oh, Snap, TypedId};
use crate::history::HistoryEntry;
use crate::lock::LockEntry;
use crate::nix::{ImportMode, NixArchive, NixImport, NixPath};
use crate::report::{Pass, Report, passed};
use crate::store::{Result, Store, StoreError};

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

/// Every string in a value, depth first.
fn strings<'v>(v: &'v Value, f: &mut impl FnMut(&'v str)) {
    match v {
        Value::Str(s) => f(s),
        Value::Array(a) => a.iter().for_each(|x| strings(x, f)),
        Value::Object(m) => m.values().for_each(|x| strings(x, f)),
        _ => {}
    }
}

/// Ids of a kind named anywhere in a value.
pub(crate) fn ids_in<K: TypedId>(v: &Value, out: &mut BTreeSet<K>) {
    strings(v, &mut |s| {
        if let Ok(id) = s.parse::<K>() {
            out.insert(id);
        }
    });
}

/// The strings of an array (a list of job ids or output names); none for anything else.
pub(crate) fn str_list(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// A job entry's IH (`ih`), if it has one.
pub(crate) fn job_ih(j: &BTreeMap<String, Value>) -> Option<Ih> {
    str_of(j, "ih").and_then(|s| Ih::parse(s).ok())
}

/// A `nix` job entry's store path (`nix_path`).
fn job_nix_path(j: &BTreeMap<String, Value>) -> Option<NixPath> {
    str_of(j, "nix_path").and_then(|p| NixPath::new(p).ok())
}

/// The objects a snapshot record holds itself: its graph, the files the graph was made from
/// (D-66), and with `locks` its locks before and after the build.
pub(crate) fn snapshot_objects(m: &BTreeMap<String, Value>, locks: bool) -> BTreeSet<Oh> {
    let keys: &[&str] = if locks {
        &["graph", "config_before", "config_after"]
    } else {
        &["graph"]
    };
    let mut out: BTreeSet<Oh> = keys
        .iter()
        .filter_map(|k| str_of(m, k).and_then(|s| Oh::parse(s).ok()))
        .collect();
    for s in m
        .get("sources")
        .and_then(obj)
        .into_iter()
        .flat_map(|s| s.values())
    {
        if let Value::Str(s) = s
            && let Ok(id) = Oh::parse(s)
        {
            out.insert(id);
        }
    }
    out
}

/// The entries of a sharded directory of the store (`o/`, `d/`, `x/`, `l/`, `m/`): every
/// name in every shard; none if the directory doesn't exist.
pub(crate) fn sharded_entries(store: &Store, dir: &str) -> Result<Vec<fs::DirEntry>> {
    let shards = match fs::read_dir(store.root().join(dir)) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(passed(e)),
    };
    let mut out = vec![];
    for sh in shards {
        let sh = sh.pass()?;
        if !sh.file_type().pass()?.is_dir() {
            continue;
        }
        for e in fs::read_dir(sh.path()).pass()? {
            out.push(e.pass()?);
        }
    }
    Ok(out)
}

/// A store object or a Nix path: what a closure walks.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Item {
    Object(Oh),
    Nix(NixPath),
}

/// Roots to keep, or to close over.
#[derive(Clone, Debug, Default)]
pub(crate) struct Roots {
    pub objects: BTreeSet<Oh>,
    pub nix: BTreeSet<NixPath>,
}

impl Roots {
    /// The objects and Nix paths named in `v` (a recipe's base and inputs, a job's outputs);
    /// a path inside a Nix store path names that store path.
    pub fn add(&mut self, v: &Value) {
        strings(v, &mut |s| {
            if let Ok(id) = Oh::parse(s) {
                self.objects.insert(id);
            } else if let Some(rest) = s.strip_prefix("/nix/store/") {
                let base = rest.split('/').next().unwrap_or("");
                if let Ok(p) = NixPath::new(&format!("/nix/store/{base}")) {
                    self.nix.insert(p);
                }
            }
        });
    }

    /// A job entry's results: its outputs (those named in `only`, if given) and its Nix path.
    pub fn add_job(&mut self, j: &BTreeMap<String, Value>, only: Option<&BTreeSet<&str>>) {
        match only {
            None => {
                if let Some(o) = j.get("outputs") {
                    self.add(o);
                }
            }
            Some(names) => {
                for (name, oh) in j.get("outputs").and_then(obj).into_iter().flatten() {
                    if names.contains(name.as_str()) {
                        self.add(oh);
                    }
                }
            }
        }
        if let Some(p) = job_nix_path(j) {
            self.nix.insert(p);
        }
    }

    pub fn items(self) -> impl Iterator<Item = Item> {
        let objects = self.objects.into_iter().map(Item::Object);
        objects.chain(self.nix.into_iter().map(Item::Nix))
    }
}

/// What a closure reached.
#[derive(Debug, Default)]
pub(crate) struct Closure {
    pub objects: BTreeSet<Oh>,
    pub nix: BTreeSet<NixPath>,
}

/// The stores a closure reads from, and what it makes of what they lack.
pub(crate) struct Sources<'a> {
    pub stores: Vec<&'a Store>,
    /// A missing object or Nix import record is an error; else it is a leaf (GC: a glue stub
    /// into a store that is gone, a Nix path without a record).
    strict: bool,
}

impl<'a> Sources<'a> {
    /// One store, lenient (GC).
    pub fn lenient(store: &'a Store) -> Self {
        Sources {
            stores: vec![store],
            strict: false,
        }
    }

    /// These stores, in order; what none has is an error (a pruned clone).
    pub fn strict(stores: Vec<&'a Store>) -> Self {
        Sources {
            stores,
            strict: true,
        }
    }

    /// The store to take `oh` from: the first with a real copy, else the first that reaches
    /// it through a glue stub.
    pub fn find(&self, oh: &Oh) -> Option<usize> {
        let s = &self.stores;
        s.iter()
            .position(|s| s.has_object(oh) && !s.is_glue(oh))
            .or_else(|| s.iter().position(|s| s.available(oh)))
    }

    /// The first store with `oh`'s manifest but maybe not the object: one a minimal clone
    /// left out (D-144). A pruned clone follows its references all the same.
    pub fn described(&self, oh: &Oh) -> Option<usize> {
        self.stores
            .iter()
            .position(|s| s.manifest_path(oh).exists())
    }

    /// `p`'s import record, from the first store that has one.
    pub fn nix_import(&self, p: &NixPath) -> Result<Option<NixImport>> {
        if !self.strict {
            return Ok(self.stores[0].nix_import(p).ok().flatten());
        }
        self.stores
            .iter()
            .find_map(|s| s.nix_import(p).transpose())
            .transpose()
    }

    /// How archived Nix path `p` was made (D-106), from the first store that knows.
    pub fn nix_archive(&self, p: &NixPath) -> Result<Option<NixArchive>> {
        if !self.strict {
            return Ok(self.stores[0].nix_archive(p).ok().flatten());
        }
        self.stores
            .iter()
            .find_map(|s| s.nix_archive(p).transpose())
            .transpose()
    }

    /// What an object references (`refs`, `nix_refs`); what a Nix path references, what it
    /// was archived from, and the object of a copied import.
    fn next(&self, item: &Item) -> Result<Vec<Item>> {
        let mut out = vec![];
        match item {
            Item::Object(oh) => {
                let found = self.find(oh);
                let found = match self.strict {
                    true => found.or_else(|| self.described(oh)),
                    false => found,
                };
                let Some(i) = found else {
                    return match self.strict {
                        true => Err(Report::new(StoreError::MissingRef(*oh))),
                        false => Ok(out),
                    };
                };
                let s = self.stores[i];
                out.extend(s.refs(oh)?.into_iter().map(Item::Object));
                out.extend(s.nix_refs(oh)?.into_iter().map(Item::Nix));
            }
            Item::Nix(p) => {
                match self.nix_import(p)? {
                    Some(rec) => {
                        out.extend(rec.refs.into_iter().map(Item::Nix));
                        if let ImportMode::Copied(oh) = rec.mode {
                            out.push(Item::Object(oh));
                        }
                    }
                    None if self.strict => {
                        return Err(Report::new(StoreError::NixNotImported(p.clone())));
                    }
                    None => {}
                }
                if let Some(a) = self.nix_archive(p)? {
                    out.extend(a.paths.into_iter().map(Item::Nix));
                }
            }
        }
        Ok(out)
    }

    /// Everything `roots` reach.
    pub fn close(&self, roots: Roots) -> Result<Closure> {
        let mut out = Closure::default();
        for item in crate::walk::reach(roots.items(), |i| self.next(i))? {
            match item {
                Item::Object(oh) => out.objects.insert(oh),
                Item::Nix(p) => out.nix.insert(p),
            };
        }
        Ok(out)
    }

    /// The Nix paths `roots` reach through import records and archives, not through the
    /// objects of copied imports.
    pub fn nix_closure(
        &self,
        roots: impl IntoIterator<Item = NixPath>,
    ) -> Result<BTreeSet<NixPath>> {
        let only_nix = |i: &Item| {
            let next = self.next(i)?;
            Ok::<_, Report<StoreError>>(next.into_iter().filter(|i| matches!(i, Item::Nix(_))))
        };
        Ok(
            crate::walk::reach(roots.into_iter().map(Item::Nix), only_nix)?
                .into_iter()
                .filter_map(|i| match i {
                    Item::Nix(p) => Some(p),
                    Item::Object(_) => None,
                })
                .collect(),
        )
    }
}

/// The lock pins some jobs used (D-100, D-113): the lock keys their snapshot result lists per
/// job, or, for a result from before those (no `lock_per_job`), the jobs' ids (a pin whose
/// `used_by` names one of them counts).
#[derive(Clone, Debug, Default)]
pub struct PinsUsed {
    pub keys: BTreeSet<Lock>,
    pub jobs: BTreeSet<String>,
}

impl PinsUsed {
    /// Add `jobs` of snapshot result `result`.
    pub fn add<'v>(
        &mut self,
        result: &BTreeMap<String, Value>,
        jobs: impl IntoIterator<Item = (&'v String, &'v Value)>,
    ) {
        let per_job = result.get("lock_per_job") == Some(&Value::Bool(true));
        for (id, j) in jobs {
            match (per_job, j) {
                (true, Value::Object(j)) => {
                    if let Some(l) = j.get("lock") {
                        ids_in_array(l, &mut self.keys);
                    }
                }
                _ => {
                    self.jobs.insert(id.clone());
                }
            }
        }
    }

    /// Whether the lock entry `e` under `key` is one of them.
    pub fn contains(&self, key: &Lock, e: &LockEntry) -> bool {
        self.keys.contains(key) || !e.used_by.is_disjoint(&self.jobs)
    }
}

/// Ids of a kind among the strings of an array (not deeper).
fn ids_in_array<K: TypedId>(v: &Value, out: &mut BTreeSet<K>) {
    if let Value::Array(a) = v {
        for k in a {
            if let Value::Str(k) = k
                && let Ok(k) = k.parse::<K>()
            {
                out.insert(k);
            }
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
    /// A result view in the project is named after it (`results@<snap>/`, D-105).
    View,
    /// One of the latest of its history ([`Retention::last`], D-116).
    Last,
    /// One of the latest of its set of targets ([`Retention::last_per_target`], D-116).
    LastOfTarget,
}

/// One history entry as the window sees it.
#[derive(Clone, Debug)]
pub struct WindowEntry {
    pub time_ms: i64,
    pub snap: Snap,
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
) -> BTreeMap<Snap, BTreeSet<Keep>> {
    let mut keep: BTreeMap<Snap, BTreeSet<Keep>> = BTreeMap::new();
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

/// A job's result, for change detection: did it work, and what did it produce.
fn job_signature(j: &BTreeMap<String, Value>) -> String {
    let ok = !matches!(str_of(j, "state"), Some("failed" | "blocked" | "skipped"));
    let outputs = j
        .get("outputs")
        .map(|o| String::from_utf8_lossy(&o.encode()).into_owned());
    format!("{ok} {outputs:?} {:?}", str_of(j, "nix_path"))
}

/// Which snapshots a removal keeps: the retention rules (D-41, D-116), or with `before_ms`
/// (`xin store prune --before`, D-105) those made at or after it instead; HEADs and bookmarks
/// always, and `views` (snapshots a result view is named after).
#[derive(Clone, Debug, Default)]
pub(crate) struct Policy {
    pub retention: Retention,
    pub before_ms: Option<i64>,
    pub views: Vec<Snap>,
}

/// The snapshots of every working directory, and which of them a removal keeps.
pub(crate) struct Window {
    /// Each working directory (`None`: the project, else a clone, D-68) with its history.
    pub histories: Vec<(Option<String>, Vec<HistoryEntry>)>,
    /// Every snapshot in a history, with its result merged in.
    pub snaps: BTreeMap<Snap, BTreeMap<String, Value>>,
    pub keep: BTreeMap<Snap, BTreeSet<Keep>>,
    /// The snapshots that keep their build closure (D-114): HEADs, bookmarks, the latest of
    /// each target set in each history, and those that don't name their targets' outputs.
    pub full: BTreeSet<Snap>,
}

impl Store {
    /// The snapshots of every working directory, and which of them `policy` keeps.
    pub(crate) fn window(&self, policy: &Policy, now_ms: i64) -> Result<Window> {
        let retention = &policy.retention;
        // Every working directory: the project and its clones (D-68), each with its own
        // history and HEAD.
        let wts: Vec<Option<String>> = std::iter::once(None)
            .chain(self.worktrees()?.into_iter().map(|w| Some(w.id)))
            .collect();
        let mut snaps: BTreeMap<Snap, BTreeMap<String, Value>> = BTreeMap::new();
        let mut keep: BTreeMap<Snap, BTreeSet<Keep>> = BTreeMap::new();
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
            let mut latest: BTreeMap<Vec<u8>, Snap> = BTreeMap::new();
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
        if let Some(before) = policy.before_ms {
            keep.retain(|_, why| why.contains(&Keep::Head) || why.contains(&Keep::Bookmark));
            for (_, h) in &histories {
                for e in h.iter().filter(|e| e.time_ms >= before) {
                    keep.entry(e.snap).or_default().insert(Keep::After);
                }
            }
        }
        for s in &policy.views {
            keep.entry(*s).or_default().insert(Keep::View);
        }
        Ok(Window {
            histories,
            snaps,
            keep,
            full,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Digest;

    const DAY: i64 = 86_400_000;
    const HOUR: i64 = 3_600_000;

    fn id(n: u8) -> Snap {
        Snap::new(Digest::of(&[n]))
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

    #[test]
    fn roots_are_the_objects_and_nix_paths_named() {
        let oh = Oh::new(Digest::of(b"x"));
        let nix = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-hello";
        let v = Value::object([
            ("base", Value::id(oh)),
            (
                "inputs",
                Value::Array(vec![Value::str(format!("{nix}/bin/hello"))]),
            ),
            ("argv", Value::Array(vec![Value::str("/bin/sh")])),
        ]);
        let mut r = Roots::default();
        r.add(&v);
        assert_eq!(r.objects, [oh].into());
        assert_eq!(r.nix, [NixPath::new(nix).unwrap()].into());
    }

    #[test]
    fn pins_used_by_key_or_by_job_name() {
        let key = |n: u8| Lock::new(Digest::of(&[n]));
        let entry = |by: &[&str]| LockEntry {
            spec: Value::Null,
            pin: Value::Null,
            used_by: by.iter().map(|s| s.to_string()).collect(),
            first_pinned: 0,
        };
        let job = |keys: &[Lock]| {
            Value::object([(
                "lock",
                Value::Array(keys.iter().map(|k| Value::id(*k)).collect()),
            )])
        };
        let jobs: BTreeMap<String, Value> = [
            ("a".to_owned(), job(&[key(1)])),
            ("b".to_owned(), job(&[key(2)])),
        ]
        .into();
        // The result lists each job's keys: the keys count, not the names.
        let per_job: BTreeMap<String, Value> =
            [("lock_per_job".to_owned(), Value::Bool(true))].into();
        let mut used = PinsUsed::default();
        used.add(&per_job, jobs.iter().filter(|(id, _)| *id == "a"));
        assert!(used.contains(&key(1), &entry(&["b"])));
        assert!(!used.contains(&key(2), &entry(&["b"])));
        // An older result: by the job names in the pins.
        let mut used = PinsUsed::default();
        used.add(&BTreeMap::new(), jobs.iter().filter(|(id, _)| *id == "a"));
        assert!(used.contains(&key(2), &entry(&["a", "c"])));
        assert!(!used.contains(&key(1), &entry(&["b"])));
    }
}
