//! `xin store locations verify|makeitso` (D-45): where jobs' results are, compared with where
//! the graph wants them (`meta.store`, D-43).

use std::process::ExitCode;

use clap::Subcommand;
use fs_err as fs;
use xin_graph::locations as loc;
use xin_store::{Pass, Store};

use crate::Res;
use crate::context::{Ctx, Project};
use crate::format::{human, status};

#[derive(Subcommand)]
pub(crate) enum LocationsCmd {
    /// List the jobs whose result is not in the store the graph wants it in.
    ///
    /// That is the store their `meta.store` names, or the project store; shows where it is
    /// instead. Exit status 1 if there are any.
    Verify {
        /// List every job, not only the misplaced ones.
        #[arg(short, long)]
        all: bool,
    },
    /// Copy every misplaced job's result into the store the graph wants it in.
    ///
    /// Up into a shared store, down into the project store, or across, and claims it there.
    /// Logged like a build: execution records and a snapshot.
    #[command(name = "makeitso")]
    MakeItSo {
        /// Also drop the other copies: the project's own copy of a result placed elsewhere
        /// (needs the project store to ourselves), and in other stores whatever no other
        /// project and no running process needs. Result links that led there are pointed at
        /// the copy that stays.
        #[arg(long)]
        remove: bool,
    },
}

/// `xin store locations verify|makeitso` (D-45).
pub(super) fn run(cx: &Ctx, cmd: LocationsCmd) -> Res<ExitCode> {
    let reads = matches!(cmd, LocationsCmd::Verify { .. });
    let store = if reads {
        cx.open_to_read()?
    } else {
        cx.open()?
    };
    let project = cx.project()?;
    let stores = if reads {
        project.open_stores_to_read(&store)?
    } else {
        project.open_stores(&store)?
    };
    let Project { root, graph } = &project;
    match cmd {
        LocationsCmd::Verify { all } => {
            let mut misplaced = 0;
            for l in loc::locations(&store, &stores, graph).pass()? {
                let ok = l.placed() && !l.missing;
                misplaced += usize::from(!ok);
                if ok && !all {
                    continue;
                }
                let held: Vec<String> = l.holders.iter().map(store_label).collect();
                let extra = if l.extra().is_empty() {
                    String::new()
                } else {
                    "  (copies elsewhere)".into()
                };
                println!(
                    "{:<9} {}  wants {}  held by: {}{}{}",
                    if ok { "ok" } else { "MISPLACED" },
                    l.job,
                    store_label(&l.wanted),
                    if held.is_empty() {
                        "-".into()
                    } else {
                        held.join(", ")
                    },
                    if l.missing {
                        "  (outputs gone: rebuild)"
                    } else {
                        ""
                    },
                    extra
                );
            }
            if misplaced == 0 {
                println!("every job is where the graph wants it");
            }
            Ok(if misplaced == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        LocationsCmd::MakeItSo { remove } => {
            let done = loc::make_it_so(&store, &stores, graph, remove).pass()?;
            for (job, st) in &done.placed {
                if let xin_graph::Status::Placed { from, into, .. } = st {
                    println!(
                        "{}",
                        status(
                            "placed",
                            &format!("{job}  {} -> {}", store_label(from), store_label(into))
                        )
                    );
                }
            }
            for (job, why) in &done.skipped {
                eprintln!("{}", status("skipped", &format!("{job}: {why}")));
            }
            if done.unglued_local > 0 {
                println!(
                    "{}",
                    status(
                        "removed",
                        &format!(
                            "{} local cop(ies) of results placed elsewhere",
                            done.unglued_local
                        )
                    )
                );
            }
            for (name, r) in &done.removed {
                match r {
                    Ok(r) => println!(
                        "{}",
                        status(
                            "removed",
                            &format!(
                                "{} object(s) ({}) from {}; still in use there: kept",
                                r.deleted.len(),
                                human(r.freed_bytes()),
                                store_label(name)
                            )
                        )
                    ),
                    Err(e) => eprintln!("xin: can't remove from {}: {e}", store_label(name)),
                }
            }
            project.refresh_roots(&store, &stores);
            if remove {
                // Result links that led to a copy that went.
                let all: Vec<&Store> = std::iter::once(&store)
                    .chain(stores.iter().map(|(_, s)| s))
                    .collect();
                // In a clone of a moved store, only its own are known.
                let roots = super::gc::viewing_projects(&store, Some(root), &mut |_| {})
                    .unwrap_or_else(|_| [root.clone()].into());
                for root in &roots {
                    super::repair_result_links(root, &store, &all)?;
                }
            }
            if !done.placed.is_empty() {
                // Logged like a build: a snapshot of the moved jobs.
                let text = fs::read(root.join("xin.json")).pass()?;
                let lock = fs::read(project.lock()).ok();
                let targets: Vec<String> = done.placed.iter().map(|(j, _)| j.clone()).collect();
                let eval = xin_graph::Evaluation {
                    nodes: done.placed,
                    ..Default::default()
                };
                let (snap, _) = xin_graph::snapshot::record(
                    &store,
                    &xin_graph::snapshot::SnapshotInput {
                        graph: &text,
                        lock_before: lock.as_deref(),
                        targets: &targets,
                        root,
                        sources: &graph.sources,
                        leaves: None,
                        ephemeral: &graph.ephemeral_jobs(),
                    },
                    lock.as_deref(),
                    &eval,
                )
                .pass()?;
                println!("snapshot {}", crate::format::snap8(&snap));
            } else if done.skipped.is_empty() {
                println!("nothing to do: every job is where the graph wants it");
            }
            Ok(if done.skipped.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

/// A store's name in the graph, `(project)` for the project's own.
pub(crate) fn store_label(n: &Option<String>) -> String {
    n.clone().unwrap_or_else(|| "(project)".into())
}
