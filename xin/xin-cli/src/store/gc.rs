//! `xin store gc` (D-41, D-104, D-148): collect what no snapshot reaches; with `--trim` also
//! the outputs of snapshots outside the retention window, with `--prune` those snapshots
//! themselves (`prune.rs`), with `--failed` the kept failed attempts. And the retention rules
//! (D-116) these share.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ArgGroup;
use fs_err as fs;
use xin_store::{Oh, Pass, Policy, Snapshots, Store, Value};

use super::prune;
use crate::context::Ctx;
use crate::format::human;
use crate::util::dry_run_hint;
use crate::{Res, err};

/// `xin store gc`'s options.
#[derive(clap::Args)]
#[command(group(ArgGroup::new("window").args(["trim", "prune"]).multiple(true)))]
pub(crate) struct GcArgs {
    /// Also delete the outputs of the snapshots outside the retention window: they can be
    /// built again. Needs --yes.
    #[arg(long)]
    trim: bool,
    /// Also forget the snapshots outside the retention window, with the records and logs
    /// only they needed and the pins only they used, and delete ingested data whose source
    /// has changed or is gone. Can't be undone. Needs --yes.
    #[arg(long)]
    prune: bool,
    /// Also delete the kept failed attempts (in a shared store, your own), as `xin failed gc`.
    /// Needs --yes.
    #[arg(long)]
    failed: bool,
    /// Only show what would be deleted.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Do what --trim, --prune and --failed would do (without it, they only show it).
    #[arg(short, long)]
    yes: bool,
    /// The retention window of --trim and --prune: how many earlier days with changes keep
    /// their earliest and median build (default: the program's `xin.project.retention`, else 30).
    #[arg(long, requires = "window", conflicts_with = "before")]
    days: Option<usize>,
    /// Instead of the retention window: the snapshots made before this UTC date or time
    /// (`2026-11-30`, `2026-11-30 14:00`) are outside it.
    #[arg(long, value_name = "DATE", requires = "window")]
    before: Option<String>,
    /// With --prune: leave `xin.lock` as it is (else the pins only pruned snapshots used go).
    #[arg(long, requires = "prune")]
    keep_pins: bool,
    /// List every snapshot inside the retention window.
    #[arg(short, long)]
    verbose: bool,
    /// Report project roots (of a shared store) not refreshed for this many days.
    #[arg(long, default_value_t = 90)]
    stale_days: i64,
}

/// `xin store gc` (D-41, D-104, D-148).
pub(super) fn gc(cx: &Ctx, a: &GcArgs) -> Res<ExitCode> {
    let s = &cx.open()?;
    // Plain gc deletes nothing a snapshot has: it needs no --yes.
    let asked = a.trim || a.prune || a.failed;
    let dry_run = a.dry_run || (asked && !a.yes);
    let declared = declared_retention(s);
    let retention = retention_with(declared, a.days);
    let policy = if a.trim || a.prune {
        let p = Policy {
            retention,
            before_ms: a.before.as_deref().map(prune::utc_time_ms).transpose()?,
            views: prune::view_snapshots(cx, s)?,
        };
        match &a.before {
            Some(b) => println!("retention: the snapshots made since {b} UTC"),
            None => println!("retention: {}", retention_words(&retention)),
        }
        Some(p)
    } else {
        None
    };
    if a.prune {
        let keep_pins = a.keep_pins || declared.is_some_and(|d| !d.prune_pins);
        let p = policy.clone().expect("--prune has a policy");
        prune::prune(cx, s, p, dry_run, a.verbose, keep_pins)?;
    }
    let snapshots = match policy {
        Some(p) if a.prune => Snapshots::Prune(p),
        Some(p) => Snapshots::Trim(p),
        None => Snapshots::All,
    };
    collect(cx, s, a, snapshots, dry_run, &retention)?;
    if a.failed {
        crate::failed::gc(s, dry_run)?;
    }
    if dry_run && !a.dry_run {
        dry_run_hint();
    }
    Ok(ExitCode::SUCCESS)
}

/// The projects whose result views keep what they show (D-55): `project` (the one `s` was
/// opened in), the one `s` is in, and its clones (D-68). A moved store (D-168) is in none, and
/// doesn't say where its project is: that is known only when it is opened there, so a clone of
/// it gets an error. `warn` hears of a clone whose views can't be read.
pub(super) fn viewing_projects(
    s: &Store,
    project: Option<&Path>,
    warn: &mut dyn FnMut(String),
) -> Res<BTreeSet<PathBuf>> {
    let at = fs::canonicalize(s.root()).pass()?;
    let own = xin_graph::results::project_root(&at);
    if own.is_none() && s.worktree().is_some() {
        return Err(err!(
            "the store ({}) was moved out of its project, so this clone can't tell which results \
             the project's result links keep: run it in the project (or, if that is gone, with \
             `--store {}`)",
            at.display(),
            at.display()
        ));
    }
    let mut roots: BTreeSet<PathBuf> = own.into_iter().collect();
    roots.extend(project.map(Path::to_path_buf));
    for wt in s.worktrees().pass()? {
        let here = wt.root.as_ref().filter(|r| {
            fs::read_to_string(r.join(".xin").join(xin_store::history::WORKTREE_FILE))
                .is_ok_and(|id| id.trim() == wt.id)
        });
        match here {
            Some(root) => {
                roots.insert(root.clone());
            }
            None => warn(format!(
                "clone {} ({}) is gone: its HEAD and history are kept, its result links can't be read",
                wt.id,
                wt.root
                    .as_deref()
                    .map_or("no path recorded".into(), |p| p.display().to_string())
            )),
        }
    }
    Ok(roots)
}

/// What the result links in the [`viewing_projects`] keep alive.
pub(crate) fn result_link_roots(
    s: &Store,
    project: Option<&Path>,
    warn: &mut dyn FnMut(String),
) -> Res<Vec<Oh>> {
    let mut objects = Vec::new();
    for root in viewing_projects(s, project, warn)? {
        objects.extend(xin_graph::results::linked_objects(&root).pass()?);
    }
    Ok(objects)
}

/// The objects part of `xin store gc`.
fn collect(
    cx: &Ctx,
    s: &Store,
    a: &GcArgs,
    snapshots: Snapshots,
    dry_run: bool,
    retention: &xin_store::Retention,
) -> Res<()> {
    let all = matches!(snapshots, Snapshots::All);
    let project = cx.root();
    if project.is_none() && !s.header().shared {
        eprintln!("xin: not a project store (<project>/.xin/store): no result view to keep alive");
    }
    let extra_roots = result_link_roots(s, project.as_deref(), &mut |w| eprintln!("xin: {w}"))?;
    let r = s
        .gc(&xin_store::GcOptions {
            dry_run,
            snapshots,
            extra_roots,
            stale_days: a.stale_days,
            only: None,
        })
        .pass()?;
    let would = if dry_run { "would be " } else { "" };
    if all {
        println!(
            "snapshots: {} in the history, all keeping their outputs",
            r.snapshots
        );
    } else {
        println!(
            "snapshots: {} in the history, {} inside the retention window keeping their outputs",
            r.snapshots,
            r.kept.len()
        );
        if a.verbose {
            for (t, snap, why) in &r.kept {
                println!(
                    "  {} UTC  {}  {}",
                    crate::format::utc(*t),
                    &snap.to_string()[..17],
                    keep_words(why, retention)
                );
            }
        }
    }
    println!(
        "objects:   {} live, {} {would}deleted ({})",
        r.live_objects,
        r.deleted.len(),
        human(r.freed_bytes())
    );
    // Ingested data is how a program evolves: not worth a word (what is still at its source
    // counts among the objects), unless a prune deletes what isn't.
    if a.prune && !r.dead_ingests.is_empty() {
        let total: u64 = r.dead_ingests.iter().map(|d| d.bytes).sum();
        println!(
            "ingested:  {} unused object(s) whose source changed or is gone {would}deleted ({})",
            r.dead_ingests.len(),
            human(total)
        );
    }
    if !r.nix_released.is_empty() {
        println!(
            "nix roots: {} {would}released (`nix-collect-garbage` may then delete them):",
            r.nix_released.len()
        );
        for n in &r.nix_released {
            println!("  /nix/store/{n}");
        }
    }
    if r.partials_removed > 0 {
        println!(
            "partial:   {} unfinished download(s) removed",
            r.partials_removed
        );
    }
    if !r.project_roots.is_empty() || r.temp_roots > 0 {
        let stale: Vec<_> = r.project_roots.iter().filter(|x| x.stale).collect();
        println!(
            "roots:     {} project(s) use this store, {} object(s) in use by running processes",
            r.project_roots.len(),
            r.temp_roots
        );
        if !stale.is_empty() {
            println!(
                "\n{} project root(s) not refreshed for {} days; still honoured. `xin store unroot <id>` drops one:",
                stale.len(),
                a.stale_days
            );
            for x in stale {
                println!(
                    "  {}  {} object(s), updated {} UTC by uid {} on {}: {}",
                    x.root.project,
                    x.root.objects.len(),
                    crate::format::utc(x.root.updated * 1000),
                    x.root.uid,
                    x.root.host,
                    String::from_utf8_lossy(&x.root.path)
                );
            }
        }
    }
    // A project store: tell the stores we use what we still need (dead stubs are gone).
    if cx.root().is_some() && !dry_run {
        let project = match cx.project() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("xin: can't refresh this project's roots in its other stores: {e}");
                return Ok(());
            }
        };
        let attached = project.open_stores(s)?;
        for (name, n) in project.refresh_roots(s, &attached) {
            println!("roots:     refreshed in store {name} ({n} object(s))");
        }
    }
    Ok(())
}

/// `xin store sweep` (D-148): only the trash of earlier collections, whoever owns it.
pub(super) fn sweep(s: &Store, dry_run: bool) -> Res<ExitCode> {
    let r = s.sweep_all_trash(dry_run);
    println!(
        "{} {} trash entr{} ({})",
        if dry_run { "would sweep" } else { "swept" },
        r.removed,
        if r.removed == 1 { "y" } else { "ies" },
        human(r.bytes)
    );
    for (p, e) in &r.left {
        eprintln!("xin: could not remove {}: {e}", p.display());
    }
    if !r.left.is_empty() {
        eprintln!(
            "xin: {} entr(ies) left: other users' trash needs root",
            r.left.len()
        );
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// The program's `xin.project.retention` (D-116), from HEAD's graph; `None`: not declared (or no
/// HEAD, or a graph this xin can't read).
pub(super) fn declared_retention(s: &Store) -> Option<xin_graph::format::RetentionDecl> {
    let head = s.head().ok()??;
    let snap = s.snapshot(&head).ok()?;
    let Value::Object(m) = snap else { return None };
    let Some(Value::Str(g)) = m.get("graph") else {
        return None;
    };
    let oh = Oh::parse(g).ok()?;
    let text = fs::read_to_string(s.object_path(&oh)).ok()?;
    xin_graph::parse(&text).ok()?.retention
}

/// The declared retention, `--days` overriding its window.
pub(super) fn retention_with(
    declared: Option<xin_graph::format::RetentionDecl>,
    days: Option<usize>,
) -> xin_store::Retention {
    let mut r = declared.map(|d| d.keep).unwrap_or_default();
    if days.is_some() {
        r.days = days;
    }
    r
}

/// `last 10, the days with changes of the last 30`, for a report.
fn retention_words(r: &xin_store::Retention) -> String {
    let mut w = vec![];
    match r.days {
        Some(d) => w.push(format!(
            "today, the last day with changes and {d} earlier ones"
        )),
        None => w.push("no days with changes".to_owned()),
    }
    if r.last > 0 {
        w.push(format!("the last {}", r.last));
    }
    if r.last_per_target > 0 {
        w.push(format!(
            "the last {} of each set of targets",
            r.last_per_target
        ));
    }
    w.join(", ")
}

pub(super) fn keep_words(why: &[xin_store::Keep], r: &xin_store::Retention) -> String {
    why.iter()
        .map(|k| match k {
            xin_store::Keep::Last => format!("last {}", r.last),
            xin_store::Keep::LastOfTarget => format!("last {} of its targets", r.last_per_target),
            k => keep_word(*k).to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn keep_word(k: xin_store::Keep) -> &'static str {
    match k {
        xin_store::Keep::Head => "HEAD",
        xin_store::Keep::Bookmark => "bookmark",
        xin_store::Keep::Today => "today",
        xin_store::Keep::LastActiveDay => "last day with changes",
        xin_store::Keep::Earliest => "earliest of its day",
        xin_store::Keep::Median => "median of its day",
        xin_store::Keep::After => "after the cut-off",
        xin_store::Keep::View => "a result view",
        xin_store::Keep::Last | xin_store::Keep::LastOfTarget => "kept by retention",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retention_in_words() {
        let words = |days, last, last_per_target| {
            retention_words(&xin_store::Retention {
                days,
                last,
                last_per_target,
            })
        };
        assert_eq!(
            words(Some(30), 10, 3),
            "today, the last day with changes and 30 earlier ones, the last 10, the last 3 of each set of targets"
        );
        assert_eq!(words(None, 1, 0), "no days with changes, the last 1");
        assert_eq!(
            words(None, 0, 1),
            "no days with changes, the last 1 of each set of targets"
        );
    }
}
