//! `xin store nix archive` (D-106): the `nix` nodes' paths into the store, with what they were
//! made from; `verify` (D-192): is all of it still there?

use std::process::ExitCode;

use clap::Subcommand;
use xin_sandbox::nix::archive as na;
use xin_sandbox::nix::offline::Offline;
use xin_store::{LockFile, NixFault, Pass};

use crate::context::{Ctx, LOCK};
use crate::error::Context;
use crate::format::human;
use crate::{Res, err};

#[derive(Subcommand)]
pub(crate) enum StoreNixCmd {
    /// Copy the `nix` nodes' paths into the store, with what they were made from.
    ///
    /// For each path pinned in `xin.lock`: the path and its runtime closure, its derivation
    /// and every derivation it was built from, the plain sources, the downloads (the outputs
    /// of fixed-output derivations) and the flake's sources, nixpkgs included. The store then
    /// no longer needs the host's Nix store for them, and has what it takes to rebuild them
    /// without network. Paths already archived are skipped.
    Archive {
        /// Only the `nix` nodes these jobs use (job ids, as in `xin.lock`).
        jobs: Vec<String>,
        /// Only list what would be archived.
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Check that the store still has all of what `archive` copied, undamaged.
    ///
    /// For each path pinned in `xin.lock`, reads every copy in its archive (what it needs at
    /// run time and what it was made from) and compares it with the hash Nix recorded. Needs
    /// neither Nix nor the network, and doesn't build anything. Exit status 1 if a path isn't archived, or if
    /// anything is missing or damaged.
    ///
    /// With `--eval` it also checks that the archive has what a rebuild starts from: it
    /// evaluates each tool from the archived sources alone, in an empty Nix store without
    /// network. That must give the archived derivation, and every source and download its build
    /// needs must be in the archive.
    Verify {
        /// Only the `nix` nodes these jobs use (job ids, as in `xin.lock`).
        jobs: Vec<String>,
        /// Also evaluate the archived sources, cut off from this machine and the network.
        ///
        /// Needs Nix, and room for the sources (nixpkgs: about 500 MB) in the temporary
        /// directory (`TMPDIR`).
        #[arg(long)]
        eval: bool,
    },
}

/// The jobs that use a node, or what it is.
fn label(n: &na::Pinned) -> String {
    if n.used_by.is_empty() {
        n.describe()
    } else {
        n.used_by.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

/// `xin store nix archive|verify` (D-106, D-192, D-193).
pub(super) fn run(cx: &Ctx, cmd: StoreNixCmd) -> Res<ExitCode> {
    let root = cx
        .root()
        .context("`xin store nix` works on a project's store: run it in the project")?;
    let lock = LockFile::load(&root.join(LOCK)).pass()?;
    let (jobs, dry_run) = match cmd {
        StoreNixCmd::Archive { jobs, dry_run } => (jobs, dry_run),
        StoreNixCmd::Verify { jobs, eval } => {
            let nodes = na::pinned_nodes(&lock, &root, &jobs).pass()?;
            return verify(cx, &nodes, &jobs, eval);
        }
    };
    let nodes = na::pinned_nodes(&lock, &root, &jobs).pass()?;
    if nodes.is_empty() {
        println!(
            "no nix nodes pinned in xin.lock{}",
            if jobs.is_empty() {
                ""
            } else {
                " for these jobs"
            }
        );
        return Ok(ExitCode::SUCCESS);
    }
    let store = cx.open()?;
    let (mut already, mut failed) = (0, 0);
    for n in &nodes {
        let todo = na::unarchived(&store, n);
        already += n.paths.len() - todo.len();
        // Archived ones too, when not a dry run: older archives get what they lack.
        if dry_run {
            for p in todo {
                println!("would archive {}: {p}", label(n));
            }
            continue;
        }
        match na::archive(&store, n) {
            Ok(done) => {
                for a in done {
                    println!("archived {}: {}", label(n), a.path);
                    match &a.drv {
                        Some(d) => println!(
                            "  built by {}: {} derivation(s), {} download(s); {} flake source(s)",
                            d.basename(),
                            a.derivations,
                            a.fods,
                            a.sources
                        ),
                        None => println!(
                            "  no derivation makes it (a source or a written file); {} flake source(s)",
                            a.sources
                        ),
                    }
                    if a.copied > 0 {
                        println!(
                            "  copied {} Nix path(s), {}",
                            a.copied,
                            human(a.copied_bytes)
                        );
                    }
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("xin: archiving {} failed: {e}", label(n));
            }
        }
    }
    if already > 0 {
        println!("{already} path(s) already archived");
    }
    if failed > 0 {
        return Err(err!("{failed} nix node(s) not archived"));
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin store nix verify` (D-192, D-193).
fn verify(cx: &Ctx, nodes: &[na::Pinned], jobs: &[String], eval: bool) -> Res<ExitCode> {
    // "All is well" about a job that has no pin would mislead.
    if let Some(j) = jobs
        .iter()
        .find(|j| !nodes.iter().any(|n| n.used_by.contains(*j)))
    {
        return Err(err!("{j}: uses no nix node pinned in xin.lock"));
    }
    if nodes.is_empty() {
        println!("no nix nodes pinned in xin.lock");
        return Ok(ExitCode::SUCCESS);
    }
    let store = cx.open_to_read()?;
    let mut checked = na::Checked::default();
    let offline = eval.then(Offline::new).transpose().pass()?;
    let (mut bad, mut again, mut damaged) = (0, false, false);
    for n in nodes {
        let found = match na::verify(&store, n, &mut checked, offline.as_ref()) {
            Ok(found) => found,
            Err(e) => {
                bad += 1;
                println!("FAULTY  {}\n  {e}", label(n));
                continue;
            }
        };
        for v in found {
            if v.faults.is_empty() {
                println!("ok      {}: {} ({} Nix path(s))", label(n), v.path, v.paths);
                continue;
            }
            bad += 1;
            println!("FAULTY  {}: {}", label(n), v.path);
            for (q, f) in &v.faults {
                match f {
                    NixFault::Damaged { .. } | NixFault::Unreadable(_) => damaged = true,
                    NixFault::NotArchived
                    | NixFault::NotImported
                    | NixFault::Rooted
                    | NixFault::Missing(_)
                    | NixFault::NoSourceInfo => again = true,
                    _ => {}
                }
                println!("  {q}: {}", f.to_string().replace('\n', "\n    "));
            }
        }
    }
    println!(
        "read {} Nix path(s), {}",
        checked.paths(),
        human(checked.bytes)
    );
    if again {
        eprintln!("xin: `xin store nix archive` copies what is missing");
    }
    if damaged {
        eprintln!("xin: a damaged copy is not replaced by archiving again");
    }
    Ok(if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
