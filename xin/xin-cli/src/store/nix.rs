//! `xin store nix archive` (D-106): the `nix` nodes' paths into the store, with what they were
//! made from.

use std::process::ExitCode;

use clap::Subcommand;
use xin_sandbox::nix::archive as na;
use xin_store::{LockFile, Pass};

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
}

/// `xin store nix archive` (D-106).
pub(super) fn run(cx: &Ctx, cmd: StoreNixCmd) -> Res<ExitCode> {
    let StoreNixCmd::Archive { jobs, dry_run } = cmd;
    let root = cx
        .root()
        .context("`xin store nix archive` works on a project's store: run it in the project")?;
    let lock = LockFile::load(&root.join(LOCK)).pass()?;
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
    let label = |n: &na::Pinned| {
        if n.used_by.is_empty() {
            n.describe()
        } else {
            n.used_by.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    };
    let (mut already, mut failed) = (0, 0);
    for n in &nodes {
        let todo: Vec<&xin_store::NixPath> = n
            .paths
            .iter()
            .filter(|p| !matches!(store.nix_archive(p), Ok(Some(_))))
            .collect();
        already += n.paths.len() - todo.len();
        if todo.is_empty() {
            continue;
        }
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
