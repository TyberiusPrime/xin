//! `xin store gc` (D-41, D-104), and the retention rules (D-116) it shares with `xin store
//! prune`.

use std::process::ExitCode;

use fs_err as fs;
use xin_store::{Oh, Pass, Store, Value};

use crate::Res;
use crate::context::Ctx;
use crate::format::human;

/// `xin store gc`'s options.
#[derive(clap::Args)]
pub(crate) struct GcArgs {
    /// Only show what would be deleted.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Also delete unused objects that were copied in by `ingest` whose source has changed
    /// or is gone, so they can be irreplaceable. (Those still unchanged at their source are
    /// always deleted.)
    #[arg(long)]
    remove_ingested: bool,
    /// How many earlier days with changes keep their earliest and median build (default:
    /// the program's `xin.retention`, else 30).
    #[arg(long)]
    days: Option<usize>,
    /// List every kept snapshot.
    #[arg(short, long)]
    verbose: bool,
    /// Report project roots (of a shared store) not refreshed for this many days.
    #[arg(long, default_value_t = 90)]
    stale_days: i64,
    /// Don't collect: only delete the trash of earlier collections, whoever owns it.
    /// Other users' trash needs root (e.g. a cron job for a shared store).
    #[arg(long, conflicts_with_all = ["dry_run", "remove_ingested"])]
    sweep: bool,
}

/// `xin store gc` (D-41, D-104).
pub(super) fn gc(cx: &Ctx, a: &GcArgs) -> Res<ExitCode> {
    let s = &cx.open()?;
    if a.sweep {
        return sweep(s);
    }
    let GcArgs {
        dry_run,
        remove_ingested,
        days,
        verbose,
        stale_days,
        sweep: _,
    } = *a;
    // Every working directory's result links (D-55): the project's and its clones' (D-68).
    let mut extra_roots = Vec::new();
    match xin_graph::results::project_root(&fs::canonicalize(&cx.store_path).pass()?) {
        Some(root) => extra_roots.extend(xin_graph::results::linked_objects(&root).pass()?),
        None if s.header().shared => {}
        None => eprintln!(
            "xin: not a project store (<project>/.xin/store): no result view to keep alive"
        ),
    }
    for wt in s.worktrees().pass()? {
        let here = wt.root.as_ref().filter(|r| {
            fs::read_to_string(r.join(".xin").join(xin_store::history::WORKTREE_FILE))
                .is_ok_and(|id| id.trim() == wt.id)
        });
        match here {
            Some(root) => extra_roots.extend(xin_graph::results::linked_objects(root).pass()?),
            None => eprintln!(
                "xin: clone {} ({}) is gone: its HEAD and history are kept, its result links can't be read",
                wt.id,
                wt.root
                    .as_deref()
                    .map_or("no path recorded".into(), |p| p.display().to_string())
            ),
        }
    }
    let declared = declared_retention(s);
    let retention = retention_with(declared, days);
    if declared.is_some() || days.is_some() {
        println!("retention: {}", retention_words(&retention));
    }
    let r = s
        .gc(&xin_store::GcOptions {
            dry_run,
            remove_ingested,
            retention,
            extra_roots,
            stale_days,
            only: None,
        })
        .pass()?;
    let would = if dry_run { "would be " } else { "" };
    println!(
        "snapshots: {} in the history, keeping the outputs of {}",
        r.snapshots,
        r.kept.len()
    );
    if verbose {
        for (t, snap, why) in &r.kept {
            let what = if r.full.contains(snap) {
                "build closure"
            } else {
                "targets"
            };
            println!(
                "  {} UTC  {}  {} ({what})",
                crate::format::utc(*t),
                &snap.to_string()[..17],
                keep_words(why, &retention)
            );
        }
    }
    println!(
        "objects:   {} live, {} {would}deleted ({})",
        r.live_objects,
        r.deleted.len(),
        human(r.freed_bytes())
    );
    if r.ingests_at_source > 0 {
        println!(
            "ingested:  {} unused object(s) {would}deleted: still unchanged at their source",
            r.ingests_at_source
        );
    }
    if !r.dead_ingests.is_empty() {
        let total: u64 = r.dead_ingests.iter().map(|d| d.bytes).sum();
        if remove_ingested {
            println!("ingested data {would}deleted ({}):", human(total));
        } else {
            println!(
                "\nWARNING: {} ingested object(s) ({}) are no longer used, and their source has changed or is gone:\n\
                 this may be the only copy. Kept; --remove-ingested deletes them.",
                r.dead_ingests.len(),
                human(total)
            );
        }
        for d in &r.dead_ingests {
            let (path, first) = d
                .sources
                .iter()
                .max_by_key(|(_, t)| *t)
                .cloned()
                .unwrap_or_default();
            println!(
                "  {}  {:>9}  {} (ingested {} UTC{})",
                &d.oh.to_string()[..15],
                human(d.bytes),
                String::from_utf8_lossy(&path),
                crate::format::utc(first * 1000),
                if d.sources.len() > 1 {
                    format!(", +{} more source(s)", d.sources.len() - 1)
                } else {
                    String::new()
                }
            );
        }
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
    println!(
        "failed:    {} {}attempt(s) {would}removed",
        r.failed_removed,
        if s.header().shared { "of your " } else { "" }
    );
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
                "\n{} project root(s) not refreshed for {stale_days} days; still honoured. `xin store unroot <id>` drops one:",
                stale.len()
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
                return Ok(ExitCode::SUCCESS);
            }
        };
        let attached = project.open_stores(s)?;
        for (name, n) in project.refresh_roots(s, &attached) {
            println!("roots:     refreshed in store {name} ({n} object(s))");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin store gc --sweep`: only the trash of earlier collections.
fn sweep(s: &Store) -> Res<ExitCode> {
    let r = s.sweep_all_trash();
    println!(
        "swept {} trash entr{} ({})",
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

/// The program's `xin.retention` (D-116), from HEAD's graph; `None`: not declared (or no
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
