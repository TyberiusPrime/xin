//! Garbage collection of a store (§8, D-41, D-148).
//!
//! Live are the build closures of the snapshots that keep their outputs (every snapshot in a
//! history, or with [`Snapshots::Trim`] and [`Snapshots::Prune`] those a [`Policy`] keeps),
//! plus the objects behind every snapshot's graph and lock (they are what lets an old snapshot
//! be rebuilt; with `Prune` only those of the snapshots that stay), plus extra roots (the
//! result view), all closed over manifest `refs`. Everything else in `o/` is deleted in two
//! phases (§6.2), except copied ingests whose source no longer holds them: those may be
//! irreplaceable and are only listed, unless pruning (D-143, D-148). Recipes, realisations,
//! execution records, logs, snapshots, import records and failed attempts are never collected
//! here.
//!
//! The policy's window is activity-based, not calendar-based (Q-14): HEAD, bookmarks, all of
//! today, all of the last earlier day with changes, and the earliest and median changing
//! snapshot of each of the `days` days with changes before that.
//!
//! Stores that projects attach (D-42) also honour the projects' roots and the temp
//! roots of running processes. A shared store's GC is not exclusive: it takes `gc.lock`,
//! then reads the temp roots; writers write their temp root, then check the lock.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs_err as fs;

use crate::canon::Value;
use crate::hash::{Digest, Oh, Snap};
use crate::keep::{
    Roots, Sources, Window, job_ih, obj, sharded_entries, snapshot_objects, str_list,
};
use crate::report::{Pass, Report, passed};
use crate::store::{Producer, Result, Store, StoreError};

pub use crate::keep::{Keep, Policy, Retention};

pub const GC_LOCK: &str = "gc.lock";

/// Which snapshots keep their outputs (D-148).
#[derive(Clone, Debug, Default)]
pub enum Snapshots {
    /// Every snapshot in a history: only what no snapshot reaches goes.
    #[default]
    All,
    /// Those the policy keeps; the others keep their graph, lock and sources (D-41).
    Trim(Policy),
    /// Those the policy keeps, after `prune_history` with the same policy: the others' graph,
    /// lock and sources go too (a dry run sees what the prune would leave), and so does
    /// ingested data whose source changed or is gone (D-143).
    Prune(Policy),
}

impl Snapshots {
    fn policy(&self) -> Option<&Policy> {
        match self {
            Snapshots::All => None,
            Snapshots::Trim(p) | Snapshots::Prune(p) => Some(p),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GcOptions {
    /// Only report.
    pub dry_run: bool,
    pub snapshots: Snapshots,
    /// More live objects (the project's result view).
    pub extra_roots: Vec<Oh>,
    /// Project roots not refreshed for this many days are reported as stale (D-42).
    pub stale_days: i64,
    /// Only these objects may be deleted (`xin store locations makeitso --remove`): liveness is
    /// computed as always, but nothing else is touched (no Nix roots, no partial downloads).
    pub only: Option<BTreeSet<Oh>>,
}

impl Default for GcOptions {
    fn default() -> Self {
        GcOptions {
            dry_run: false,
            snapshots: Snapshots::All,
            extra_roots: Vec::new(),
            stale_days: 90,
            only: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DeadIngest {
    pub oh: Oh,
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
    /// The snapshots that keep their outputs, oldest first: (time_ms, snapshot, reasons; none
    /// for [`Snapshots::All`]).
    pub kept: Vec<(i64, Snap, Vec<Keep>)>,
    pub live_objects: usize,
    /// Deleted (or, dry run, deletable) objects and their sizes.
    pub deleted: Vec<(Oh, u64)>,
    /// Dead copied ingests whose sources changed or are gone: kept unless pruning (then they
    /// are in `deleted` too).
    pub dead_ingests: Vec<DeadIngest>,
    /// Dead copied ingests whose source still holds them (by the ingest stat cache): deleted
    /// like any object, they are in `deleted`.
    pub ingests_at_source: usize,
    /// `roots/nix` links removed: Nix's own GC may now collect these paths.
    pub nix_released: Vec<String>,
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

/// Holds `gc.lock` while it lives ([`Store::lock_exclusive`], GC); removed on drop.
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
            mut keep,
        } = self.window(
            opts.snapshots.policy().unwrap_or(&Policy::default()),
            now.as_millisecond(),
        )?;
        if let Snapshots::All = opts.snapshots {
            keep = snaps.keys().map(|s| (*s, BTreeSet::new())).collect();
        }
        let pruning = matches!(opts.snapshots, Snapshots::Prune(_));
        report.snapshots = snaps.len();

        // Roots: the result view, the projects that use this store, running processes.
        let mut roots = Roots {
            objects: opts.extra_roots.iter().copied().collect(),
            nix: BTreeSet::new(),
        };
        let stale_before =
            (now - jiff::SignedDuration::from_hours(24 * opts.stale_days)).as_second();
        for root in self.project_roots()? {
            roots.objects.extend(root.objects.iter().copied());
            let stale = root.updated < stale_before;
            report.project_roots.push(RootStatus { root, stale });
        }
        let (temp, temp_nix) = self.temp_roots()?;
        report.temp_roots = temp.len();
        roots.objects.extend(temp);
        roots.nix.extend(temp_nix);
        // Every snapshot's graph, locks and sources (they let it be rebuilt), but those a prune
        // removes; a kept one's results.
        for (snap, m) in &snaps {
            let kept = keep.contains_key(snap);
            if kept || !pruning {
                roots.objects.extend(snapshot_objects(m, true));
            }
            if kept {
                self.snapshot_roots(m, &mut roots);
            }
        }
        let mut all: Vec<(i64, Snap)> = histories
            .iter()
            .flat_map(|(_, h)| h.iter().map(|e| (e.time_ms, e.snap)))
            .collect();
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

        // Closed over references (objects that aren't here, like glue stubs into a store
        // that is gone, are live but have nothing to follow).
        let sources = Sources::lenient(self);
        let live = sources.close(roots)?;
        report.live_objects = live.objects.iter().filter(|o| self.available(o)).count();

        // Dead objects: of `o/`, or only of those that may go (no need to list it all).
        let candidates = match &opts.only {
            Some(only) => only
                .iter()
                .filter(|oh| fs::symlink_metadata(self.object_path(oh)).is_ok())
                .copied()
                .collect(),
            None => self.all_objects()?,
        };
        for oh in candidates {
            if live.objects.contains(&oh) {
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
            // Its source still holds it: ingesting it again gives it back.
            let at_source = only_ingested
                && sources.iter().any(|(path, _)| {
                    self.ingest_source_holds(Path::new(std::ffi::OsStr::from_bytes(path)), &oh)
                });
            if at_source {
                report.ingests_at_source += 1;
            } else if only_ingested {
                report.dead_ingests.push(DeadIngest { oh, bytes, sources });
                if !pruning {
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
            if sources.nix_closure([p])?.is_disjoint(&live.nix) {
                release.push((link, name));
            }
        }
        release.sort();
        report.nix_released = release.iter().map(|(_, n)| n.clone()).collect();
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
        if opts.only.is_none() {
            report.partials_removed = self.clear_partials()?;
        }
        Ok(report)
    }

    /// What a kept snapshot roots: its build closure, every job's outputs but ephemeral jobs'
    /// the view doesn't link (D-115), and what every job's recipe reads, but those.
    fn snapshot_roots(&self, m: &BTreeMap<String, Value>, roots: &mut Roots) {
        let jobs = m.get("jobs").and_then(obj);
        let linked = m.get("target_outputs").and_then(obj);
        let ephemeral: BTreeSet<&str> = str_list(m.get("ephemeral"))
            .into_iter()
            .filter(|id| !linked.is_some_and(|l| l.contains_key(*id)))
            .collect();
        let mut dropped = Roots::default();
        for (id, j) in jobs.into_iter().flatten() {
            if ephemeral.contains(id.as_str())
                && let Some(o) = obj(j).and_then(|j| j.get("outputs"))
            {
                dropped.add(o);
            }
        }
        for (id, j) in jobs.into_iter().flatten() {
            let Some(j) = obj(j) else { continue };
            if !ephemeral.contains(id.as_str()) {
                roots.add_job(j, None);
            }
            // The recipe's inputs and base: what it takes to run the job again.
            if let Some(ih) = job_ih(j)
                && let Some(recipe) = self.recipe(&ih).ok().flatten()
            {
                let mut inputs = Roots::default();
                inputs.add(&recipe);
                roots
                    .objects
                    .extend(inputs.objects.difference(&dropped.objects));
                roots.nix.extend(inputs.nix);
            }
        }
    }

    /// Every object (and glue stub) in `o/`.
    fn all_objects(&self) -> Result<Vec<Oh>> {
        let mut out: Vec<Oh> = sharded_entries(self, "o")?
            .into_iter()
            .filter_map(|e| Digest::from_hex(&e.file_name().to_string_lossy()).ok())
            .map(Oh::new)
            .collect();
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

    pub(crate) fn take_gc_lock(&self) -> Result<GcLock> {
        let path = self.root().join(GC_LOCK);
        // One at a time: between our check and our removal another process could replace the
        // stale lock with its own. Locked on the store's directory, which is always there.
        let dir = fs::File::open(self.root()).pass()?;
        crate::store::flock(&dir, self.root(), libc::LOCK_EX).pass()?;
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
        // Ours from here: if it can't be written (a full disk), it is removed again. An
        // unreadable lock would count as held for good.
        let lock = GcLock(path);
        // The other users of a shared store must be able to read it, whatever our umask.
        let mode = self.header().read.file_mode();
        f.set_permissions(std::fs::Permissions::from_mode(mode))
            .pass()?;
        io::Write::write_all(&mut f, &crate::store::lease_info().pretty()).pass()?;
        Ok(lock)
    }
}

/// Is a GC running? `Some(description)` if `gc.lock` exists and its owner may be alive: also
/// if we can't read who that is.
pub(crate) fn gc_lock_held(path: &Path) -> Option<String> {
    let data = match fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => return Some(e.to_string()),
    };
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

/// What [`Store::sweep_all_trash`] did (or, dry run, would do).
#[derive(Debug, Default)]
pub struct SweepReport {
    /// Trash entries removed (or, dry run, there), with their bytes.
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

    /// Physical reclaim of *all* trash, whoever owns it (§6.2 phase 2, `xin store sweep`,
    /// D-42, D-148): for the trash of users who never open the store again. Only an object's
    /// owner can make it writable (D-26), so for other users' trash this needs root,
    /// e.g. from cron. Trash is already gone from the store, so no lock is needed.
    pub fn sweep_all_trash(&self, dry_run: bool) -> SweepReport {
        let mut r = SweepReport::default();
        for (path, _) in self.trash_entries() {
            let bytes = tree_size(&path);
            if dry_run {
                r.removed += 1;
                r.bytes += bytes;
                continue;
            }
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

    /// D-41, D-42: of several GCs that find a dead one's lock at once, one gets it.
    #[test]
    fn one_gc_takes_a_stale_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        // This host's, of a process that can't be there (above the largest pid).
        let crate::Value::Object(mut dead) = crate::store::lease_info() else {
            panic!("an object")
        };
        dead.insert("pid".into(), crate::Value::Int(1 << 30));
        let dead = crate::Value::Object(dead).pretty();
        let path = s.root().join(GC_LOCK);
        for round in 0..300 {
            fs::write(&path, &dead).unwrap();
            let start = std::sync::Barrier::new(4);
            let locks: Vec<GcLock> = std::thread::scope(|scope| {
                let all: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            s.take_gc_lock().ok()
                        })
                    })
                    .collect();
                all.into_iter().filter_map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(locks.len(), 1, "round {round}");
            assert!(path.exists());
            drop(locks);
            assert!(!path.exists());
        }
    }
}
