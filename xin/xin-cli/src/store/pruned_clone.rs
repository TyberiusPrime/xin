//! `xin store pruned-clone` (D-100): a new store with what a build of some targets needs.

use crate::err;
use crate::error::{Context, Wrap};
use std::collections::BTreeSet;
use std::path::Path;

use fs_err as fs;
use xin_store::{Oh, Pass, Snap, Store, Value};

use crate::Res;
use crate::context::project_of;
use crate::format::human;
use crate::format::snap8;
use crate::snapshot::jobs;

/// Kinds of job whose outputs a clone can leave out (D-144); named as `xin check` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum LeaveOut {
    /// Build jobs
    Builds,
    /// Netbuilds: made again, compared with their pin
    Netbuilds,
    /// Fetches: downloaded again, compared with their pin
    Fetches,
    /// Ingests: the data is brought along otherwise; `xin check --include ingests` compares it
    Ingests,
    /// References: as ingests
    References,
}

impl LeaveOut {
    /// The kind in their recipes, or of source.
    fn kind(self) -> &'static str {
        match self {
            LeaveOut::Builds => "build",
            LeaveOut::Netbuilds => "netbuild",
            LeaveOut::Fetches => "fetch",
            LeaveOut::Ingests => "ingest",
            LeaveOut::References => "reference",
        }
    }
}

/// Clone into `dest` what building `targets` (as `xin build` takes them; none: what a plain
/// build builds) needs in snapshot `given` (default: the latest build with a result).
pub fn pruned_clone(
    store: &Store,
    store_path: &Path,
    dest: &Path,
    targets: &[String],
    given: Option<&Snap>,
    ingest_references: bool,
    leave_out: &[LeaveOut],
) -> Res<()> {
    if ingest_references && leave_out.contains(&LeaveOut::References) {
        return Err(err!(
            "--ingest-references puts the data of references in, --leave-out references leaves it out: one or the other"
        ));
    }
    let leave_out: BTreeSet<&str> = leave_out.iter().map(|k| k.kind()).collect();
    let snap = match given {
        Some(s) => *s,
        None => crate::snapshot::latest_with_result(store)?
            .context("nothing to clone: no build has a result yet")?,
    };
    let (m, _) = jobs(store, &snap)?;
    crate::snapshot::need_result(&snap, &m)?;
    let graph = match m.get("graph") {
        Some(Value::Str(g)) => {
            let text = fs::read_to_string(store.object_path(&Oh::parse(g).pass()?)).pass()?;
            xin_graph::parse(&text).wrap(|e| {
                format!(
                    "snapshot {}: its graph doesn't parse any more: {e}",
                    snap8(&snap)
                )
            })?
        }
        _ => return Err(err!("snapshot {} has no graph", snap8(&snap))),
    };
    let target = graph.target(targets).pass()?;
    let needed: BTreeSet<String> = xin_graph::format::topo_order(&graph, Some(&target.jobs))
        .pass()?
        .into_iter()
        .collect();
    // Results placed in the project's other stores (D-43) are copied from there.
    let attached = match project_of(store_path) {
        Some(root) if !graph.stores.is_empty() => graph.open_stores(&root, store).pass()?,
        _ => vec![],
    };
    let others: Vec<&Store> = attached.iter().map(|(_, s)| s).collect();
    let p = store
        .pruned_clone(
            dest,
            &snap,
            targets,
            &needed,
            &others,
            ingest_references,
            &leave_out,
        )
        .pass()?;
    if p.nix_roots > 0 {
        // D-106: those paths stay in this host's Nix store only.
        eprintln!(
            "xin: warning: {} Nix path(s) of nix nodes are only rooted in this host's /nix/store, not copied: \
             the clone needs this host's Nix for them. `xin store nix archive` before cloning makes it self-contained.",
            p.nix_roots
        );
        let to = Store::open(dest, None).pass()?;
        if let Err(e) = xin_sandbox::nix::reregister_roots(&to) {
            eprintln!(
                "xin: {}: couldn't register its Nix GC roots ({e}); `xin store attach` there does it",
                dest.display()
            );
        }
    }
    let what = if targets.is_empty() {
        "a plain build".to_owned()
    } else {
        targets.join(" ")
    };
    println!(
        "{}: snapshot {} (cut from {}), {} of {} job(s), what {what} needs",
        dest.display(),
        snap8(&p.snapshot),
        snap8(&snap),
        p.jobs,
        p.jobs_before
    );
    println!(
        "  {} object(s), {}; {} Nix path(s){}; {} execution record(s)",
        p.objects,
        human(p.bytes),
        p.nix,
        if p.nix_copied > 0 {
            format!(" ({} copied)", p.nix_copied)
        } else {
            String::new()
        },
        p.exec_records
    );
    if !leave_out.is_empty() {
        println!(
            "  {} job output(s) left out, {}: `xin build` there makes them again and compares",
            p.left_out,
            human(p.left_out_bytes)
        );
    }
    if p.pins_before > 0 {
        println!(
            "  {} of {} lock pin(s){}",
            p.pins,
            p.pins_before,
            if p.pins_by_name {
                ": by the jobs named in them (the build doesn't say which it used)"
            } else {
                ", the ones these jobs used"
            }
        );
    }
    if !p.references.is_empty() {
        println!(
            "  {} reference(s): their data is not in the store, but where it was:",
            p.references.len()
        );
        for r in &p.references {
            println!("    {}", r.display());
        }
    }
    if !p.ingested.is_empty() {
        println!(
            "  {} reference(s) ingested: their data is in the store now",
            p.ingested.len()
        );
    }
    Ok(())
}
