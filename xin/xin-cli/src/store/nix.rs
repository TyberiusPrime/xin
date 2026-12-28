//! `xin store nix archive` (D-106): the `nix` nodes' paths into the store, with what they were
//! made from; `verify` (D-192): is all of it still there? `restore` (D-194): back into Nix.

use std::process::ExitCode;

use clap::Subcommand;
use xin_sandbox::nix::archive as na;
use xin_sandbox::nix::offline::Offline;
use xin_sandbox::nix::restore::{Hindrance, Options};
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
    /// Put archived tools back into a Nix store.
    ///
    /// For each path pinned in `xin.lock`, copies it and what it needs at run time from this
    /// store into this machine's Nix store, without network, and keeps Nix from deleting it. What
    /// is there already is left alone.
    ///
    /// Nix checks every copy: sources, downloads and derivations by their content, what a binary
    /// cache built by the cache's signature. What was built here has neither (a Python
    /// environment put together for the project, say). It is left out and listed; either build
    /// it again with Nix (`--all` restores what it was made from), or have Nix take the copy
    /// (`--no-check-sigs`). Exit status 1 if anything was left out.
    Restore {
        /// Only the `nix` nodes these jobs use (job ids, as in `xin.lock`).
        jobs: Vec<String>,
        /// Also restore what the tools were made from: derivations, sources and downloads.
        #[arg(long)]
        all: bool,
        /// Another Nix store, as `nix --store` takes it: a directory, `ssh://host`, ….
        #[arg(long, value_name = "NIX_STORE")]
        to: Option<String>,
        /// Take copies nobody signed as they are. Nix allows it only to its trusted users
        /// (`trusted-users`); do it only for a xin store you trust.
        #[arg(long)]
        no_check_sigs: bool,
        /// Only say what would be restored.
        #[arg(short = 'n', long)]
        dry_run: bool,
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

/// `xin store nix archive|verify|restore` (D-106, D-192, D-193, D-194).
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
        StoreNixCmd::Restore {
            jobs,
            all,
            to,
            no_check_sigs,
            dry_run,
        } => {
            let nodes = na::pinned_nodes(&lock, &root, &jobs).pass()?;
            let opts = Options {
                all,
                to,
                no_check_sigs,
                dry_run,
            };
            return restore(cx, &nodes, &jobs, &opts);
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

/// Is there a node to look at? Says so if not. "All is well" about a job that has no pin would
/// mislead: that is an error.
fn any_pinned(nodes: &[na::Pinned], jobs: &[String]) -> Res<bool> {
    if let Some(j) = jobs
        .iter()
        .find(|j| !nodes.iter().any(|n| n.used_by.contains(*j)))
    {
        return Err(err!("{j}: uses no nix node pinned in xin.lock"));
    }
    if nodes.is_empty() {
        println!("no nix nodes pinned in xin.lock");
    }
    Ok(!nodes.is_empty())
}

/// `xin store nix restore` (D-194).
fn restore(cx: &Ctx, nodes: &[na::Pinned], jobs: &[String], opts: &Options) -> Res<ExitCode> {
    if !any_pinned(nodes, jobs)? {
        return Ok(ExitCode::SUCCESS);
    }
    let store = cx.open()?;
    let done = xin_sandbox::nix::restore::restore(&store, nodes, opts).pass()?;
    let (mut bad, mut unsigned) = (0, Vec::new());
    for (n, paths) in nodes.iter().zip(&done.nodes) {
        for r in paths {
            if r.hindered.is_empty() {
                println!("ok          {}: {}", label(n), r.path);
                continue;
            }
            bad += 1;
            println!("INCOMPLETE  {}: {}", label(n), r.path);
            for (p, why) in &r.hindered {
                println!("  {p}: {why}");
            }
            if r.hindered.iter().any(|(_, h)| *h == Hindrance::Unsigned) {
                unsigned.push(r);
            }
        }
    }
    println!(
        "{} {} Nix path(s), {}; {} there already",
        if opts.dry_run {
            "would restore"
        } else {
            "restored"
        },
        done.copied,
        human(done.bytes),
        done.there
    );
    if !unsigned.is_empty() {
        eprintln!("xin: Nix takes only what is signed, or named by its content. For the others:");
        if opts.all {
            for d in unsigned.iter().filter_map(|r| r.drv.as_ref()) {
                let store = opts
                    .to
                    .as_ref()
                    .map_or(String::new(), |t| format!(" --store {t}"));
                eprintln!("  nix-store{store} --realise {d}   # builds it again");
            }
        } else {
            eprintln!(
                "  --all            also restores what they were made from, to build them again"
            );
        }
        eprintln!("  --no-check-sigs  takes the copies as they are, for a user Nix trusts");
    }
    Ok(if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// `xin store nix verify` (D-192, D-193).
fn verify(cx: &Ctx, nodes: &[na::Pinned], jobs: &[String], eval: bool) -> Res<ExitCode> {
    if !any_pinned(nodes, jobs)? {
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
