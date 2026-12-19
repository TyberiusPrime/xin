//! `xin store prune` (D-105): forget old snapshots, the records and logs only they needed, and
//! the pins only they used (D-113).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fs_err as fs;
use xin_store::{Lock, LockFile, Oh, Pass, Snap, Store};

use super::gc::{declared_retention, keep_words, retention_with};
use crate::context::Ctx;
use crate::format::human;
use crate::util::confirm;
use crate::{Res, err};

/// `xin store prune`'s options.
#[derive(clap::Args)]
pub(crate) struct PruneArgs {
    /// Only show what would be pruned.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Don't ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// How many earlier days with changes keep their earliest and median build (as in
    /// `xin store gc`; default: the program's `xin.retention`, else 30).
    #[arg(long, conflicts_with = "before")]
    days: Option<usize>,
    /// Instead: prune every snapshot made before this local date or time
    /// (`2026-11-30`, `2026-11-30 14:00`).
    #[arg(long, value_name = "DATE")]
    before: Option<String>,
    /// List every kept snapshot.
    #[arg(short, long)]
    verbose: bool,
    /// Leave `xin.lock` as it is (else the pins only pruned snapshots used go too).
    #[arg(long)]
    keep_pins: bool,
}

/// A local date or date and time (`2026-11-30`, `2026-11-30 14:00`) as Unix ms.
fn local_time_ms(s: &str) -> Res<i64> {
    let t = s.trim().replace(' ', "T");
    let dt = match t.parse::<jiff::civil::DateTime>() {
        Ok(dt) => dt,
        Err(_) => t
            .parse::<jiff::civil::Date>()
            .map_err(|_| {
                err!("{s:?}: not a date (2026-11-30) or a date and time (2026-11-30 14:00)")
            })?
            .to_datetime(jiff::civil::Time::midnight()),
    };
    Ok(jiff::tz::TimeZone::system()
        .to_timestamp(dt)
        .pass()?
        .as_millisecond())
}

/// The snapshots the result views of the project and its clones are named after
/// (`results@<8 hex>/`; bookmarks are kept anyway).
fn view_snapshots(cx: &Ctx, s: &Store) -> Res<Vec<Snap>> {
    let mut roots: Vec<PathBuf> = cx.root().into_iter().collect();
    roots.extend(s.worktrees().pass()?.into_iter().filter_map(|w| w.root));
    let all = s.all_history().pass()?;
    let mut out = vec![];
    for root in roots {
        let Ok(it) = fs::read_dir(&root) else {
            continue;
        };
        for e in it.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(hex) = name.strip_prefix(xin_graph::results::VIEW_PREFIX) else {
                continue;
            };
            if hex.len() >= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.extend(
                    all.iter()
                        .filter(|h| h.snap.digest.to_hex().starts_with(hex))
                        .map(|h| h.snap),
                );
            }
        }
    }
    Ok(out)
}

/// `xin store prune` (D-105).
pub(super) fn prune(cx: &Ctx, a: &PruneArgs) -> Res<ExitCode> {
    let s = &cx.open()?;
    let PruneArgs {
        dry_run,
        yes,
        days,
        ref before,
        verbose,
        keep_pins,
    } = *a;
    let before = before.as_deref();
    let declared = declared_retention(s);
    let retention = retention_with(declared, days);
    let keep_pins = keep_pins || declared.is_some_and(|d| !d.prune_pins);
    let opts = xin_store::PruneOptions {
        dry_run: true,
        retention,
        before_ms: before.map(local_time_ms).transpose()?,
        keep: view_snapshots(cx, s)?,
    };
    // First what it would do; then, confirmed, do it.
    let r = s.prune_history(&opts).pass()?;
    let would = "would be ";
    let span = match (r.pruned.first(), r.pruned.last()) {
        (Some((a, _)), Some((b, _))) => format!(
            " ({} to {} UTC)",
            crate::format::utc(*a),
            crate::format::utc(*b)
        ),
        _ => String::new(),
    };
    println!(
        "snapshots: {} in the history, {} {would}pruned{span}, {} kept",
        r.snapshots,
        r.pruned.len(),
        r.kept.len()
    );
    if verbose {
        let all = s.all_history().pass()?;
        for e in all.iter().filter(|e| r.kept.contains_key(&e.snap)) {
            let why: Vec<xin_store::Keep> = r.kept[&e.snap].iter().copied().collect();
            println!(
                "  {} UTC  {}  {}",
                crate::format::utc(e.time_ms),
                &e.snap.to_string()[..17],
                keep_words(&why, &retention)
            );
        }
    }
    let failed = match r.failed_records {
        0 => String::new(),
        n => format!(" ({n} of failed runs that later succeeded)"),
    };
    println!(
        "records:   {} execution record(s){failed} and {} recipe(s) {would}removed",
        r.records, r.recipes
    );
    println!(
        "logs:      {} {would}removed ({})",
        r.logs,
        human(r.log_bytes)
    );
    if r.attempts > 0 {
        println!("failed:    {} kept attempt(s) {would}removed", r.attempts);
    }
    if r.manifests > 0 {
        println!(
            "manifests: {} of outputs no longer here {would}removed",
            r.manifests
        );
    }
    // D-113: the pins only pruned snapshots used.
    let pins = match cx.lock().filter(|l| l.exists()) {
        Some(_) if keep_pins => {
            println!("pins:      kept (--keep-pins)");
            None
        }
        Some(lock) => {
            let p = pins_to_prune(s, &lock, &r.kept)?;
            println!(
                "pins:      {} in xin.lock, {} {would}removed (used only by pruned snapshots)",
                p.of,
                p.gone.len()
            );
            if verbose {
                for (kind, jobs) in p.gone.values() {
                    println!("  {kind}  {jobs}");
                }
            }
            Some((lock, p))
        }
        None => None,
    };
    let no_pins = pins.as_ref().is_none_or(|(_, p)| p.gone.is_empty());
    if r.pruned.is_empty()
        && r.records == 0
        && r.logs == 0
        && r.attempts == 0
        && r.manifests == 0
        && no_pins
    {
        println!("nothing to prune");
        return Ok(ExitCode::SUCCESS);
    }
    if dry_run {
        return Ok(ExitCode::SUCCESS);
    }
    if !yes && !confirm("prune them? This can't be undone")? {
        println!("not pruned");
        return Ok(ExitCode::FAILURE);
    }
    let r = s
        .prune_history(&xin_store::PruneOptions {
            dry_run: false,
            ..opts
        })
        .pass()?;
    let mut forgot = 0;
    if let Some((lock, p)) = pins
        && !p.gone.is_empty()
    {
        let mut l = LockFile::load(&lock).pass()?;
        let keep: BTreeSet<Lock> = l
            .entries()
            .map(|(k, _)| *k)
            .filter(|k| !p.gone.contains_key(k))
            .collect();
        forgot = l.retain_keys(&keep);
        l.save().pass()?;
    }
    println!(
        "pruned {} snapshot(s), {} record(s), {} log(s) ({}), {forgot} pin(s); `xin store gc` collects the objects only they needed",
        r.pruned.len(),
        r.records,
        r.logs,
        human(r.log_bytes)
    );
    Ok(ExitCode::SUCCESS)
}

/// The entries of a project's lock that only pruned snapshots used (D-113).
struct PinsToPrune {
    /// Entries in the lock.
    of: usize,
    /// Those to remove: their kind and the jobs that used them, for `-v`.
    gone: BTreeMap<Lock, (String, String)>,
}

/// D-113: an entry of `lock` stays if a snapshot in `kept` used it (by its result's lock keys,
/// by job id for results from before those, by the lock it started with for one without a
/// result), or if it was pinned since the oldest kept snapshot.
fn pins_to_prune(
    s: &Store,
    lock: &Path,
    kept: &BTreeMap<Snap, BTreeSet<xin_store::Keep>>,
) -> Res<PinsToPrune> {
    let l = LockFile::load(lock).pass()?;
    let mut used = xin_store::PinsUsed::default();
    for snap in kept.keys() {
        match s.snapshot_result(snap).pass()? {
            Some(xin_store::Value::Object(r)) => {
                if let Some(xin_store::Value::Object(js)) = r.get("jobs") {
                    used.add(&r, js);
                }
            }
            _ => {
                // Killed before it was done: every pin it started with.
                if let xin_store::Value::Object(rec) = s.snapshot_record(snap).pass()?
                    && let Some(xin_store::Value::Str(oh)) = rec.get("config_before")
                    && let Ok(oh) = Oh::parse(oh)
                {
                    let before =
                        LockFile::parse(lock, &fs::read(s.object_path(&oh)).pass()?).pass()?;
                    used.keys.extend(before.entries().map(|(k, _)| *k));
                }
            }
        }
    }
    let oldest_s = s
        .all_history()
        .pass()?
        .iter()
        .filter(|h| kept.contains_key(&h.snap))
        .map(|h| h.time_ms / 1000)
        .min();
    let gone = l
        .entries()
        .filter(|(k, e)| !used.contains(k, e) && oldest_s.is_some_and(|t| e.first_pinned < t))
        .map(|(k, e)| {
            let kind = match &e.spec {
                xin_store::Value::Object(m) => match m.get("kind") {
                    Some(xin_store::Value::Str(k)) => k.clone(),
                    _ => "?".into(),
                },
                _ => "?".into(),
            };
            (
                *k,
                (
                    kind,
                    e.used_by.iter().cloned().collect::<Vec<_>>().join(", "),
                ),
            )
        })
        .collect();
    Ok(PinsToPrune {
        of: l.entries().count(),
        gone,
    })
}
