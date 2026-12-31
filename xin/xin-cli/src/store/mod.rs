//! `xin store …`: create, list, remove and repair stores, collect garbage (`gc.rs`) and prune
//! the history with it (`prune.rs`), make pruned clones (`pruned_clone.rs`), forget results (`forget.rs`),
//! check where results are (`locations.rs`), archive Nix paths and check the archives (`nix.rs`).

mod forget;
pub(crate) mod gc;
pub(crate) mod locations;
mod mv;
mod nix;
mod prune;
mod pruned_clone;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use fs_err as fs;
use xin_store::{InitOptions, Pass, Store, Value};

use crate::context::{Ctx, Project};
use crate::util::dry_run_hint;
use crate::{Res, complete, err, snapshot};
use gc::GcArgs;

#[derive(Subcommand)]
pub(crate) enum StoreCmd {
    // D-52
    /// Receive a push on stdin, answering on stdout (`xin push` runs this over ssh).
    Receive,
    /// Create a store (at PATH, or at --store).
    Init {
        path: Option<PathBuf>,
        /// A store for several users (one group): its directories are group-writable and
        /// setgid, and its GC honours other processes instead of needing the store alone.
        #[arg(long)]
        shared: bool,
        /// Objects readable by everyone, not just the group.
        #[arg(long)]
        world: bool,
    },
    /// List the project's stores: its own and those its graph (`xin.json`) declares.
    List,
    /// List the project roots registered in a store (at --store).
    Roots {
        /// Mark roots not refreshed for this many days as stale.
        #[arg(long, default_value_t = 90)]
        stale_days: i64,
    },
    /// Remove a project's root from a store (at --store).
    ///
    /// What only it kept alive becomes collectable. For projects that are gone; a live project
    /// re-registers on its next build.
    Unroot {
        /// The project id (as `xin store roots` shows it), or a unique prefix.
        project: String,
    },
    /// Remove jobs' outputs from the store: a build brings them back when it needs them (from
    /// a remote, or by running the job again).
    ///
    /// Their manifests stay, so builds still know what the outputs referred to;
    /// --include-manifests removes them too (also of outputs already gone).
    ///
    /// Takes exports (their jobs, not what they need) and globs over job ids as `xin build`
    /// does (`'align/*'`, `'qc/**'`): build jobs only, from the latest build with a
    /// result (or --snap). And what `xin job log` takes: a job id (all its outputs), `job:output`, a path in the
    /// result view, a hash prefix. And a path in `/nix/store`: the copy `xin store nix archive` made
    /// of it, which `archive` makes again. An object that another object staying in the store refers
    /// to is kept (that one would break); ones given together go together.
    Forget {
        #[arg(add = ArgValueCompleter::new(complete::jobs), required = true)]
        what: Vec<String>,
        /// Only say what would be removed.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Resolve exports and globs in this snapshot instead of the latest build with a result.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Remove the outputs' manifests too.
        #[arg(long)]
        include_manifests: bool,
    },
    // D-41, D-104, D-148
    /// Collect garbage: what no snapshot reaches.
    ///
    /// Plain, it deletes only what no snapshot in the history has: ephemeral outputs, the
    /// objects of forgotten or pruned snapshots, unused Nix roots, unused ingested data still
    /// unchanged at its source. It keeps ingested data whose source has changed or is gone (it
    /// may be the only copy).
    ///
    /// --trim, --prune and --failed do more, in that order, and only show what they would do
    /// unless given --yes. The retention window of --trim and --prune: HEAD, bookmarks,
    /// snapshots a result view is named after (`results@<snapshot>/`), today, the last
    /// earlier day with changes, and the earliest and median build of each earlier day with
    /// changes (see --days, and the program's `xin.project.retention`); or with --before, those made
    /// since a date. Every snapshot inside it keeps its outputs.
    ///
    /// --prune forgets the snapshots outside the window, and with them the recipes, execution
    /// records and logs of jobs no remaining snapshot has and whose result is gone from the
    /// store, the failed runs of every job that succeeded later, and the pins in the
    /// project's `xin.lock` that only pruned snapshots used. The history says where snapshots
    /// were pruned.
    Gc(GcArgs),
    /// Delete the trash of earlier collections, whoever owns it.
    ///
    /// Each user's own trash goes when they next build or run another command that writes to
    /// the store; this is for the trash of users who don't. Other users' trash needs root (e.g. a cron job for a shared store).
    Sweep {
        /// Only show what would be deleted.
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    // D-100
    /// Make a new store with only what building some targets needs, as of one snapshot.
    ///
    /// The snapshot is the latest build with a result, or any other with --snap. For each job those targets
    /// need: its recipe, realisation, the attempt that made it (record and logs), its outputs and
    /// what its recipe reads, with their closure (Nix imports too). Plus the snapshot itself
    /// (graph, lock, source files) as HEAD. Nothing else: no other snapshots, bookmarks, failed
    /// attempts or caches. Every object is hashed again as it is copied. Every job needed must
    /// have a result in that snapshot.
    PrunedClone {
        /// Where the new store goes: a new or empty directory.
        dir: PathBuf,
        /// Exports, job ids or globs, as `xin build` takes them. Default: what a plain
        /// `xin build` builds.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// Clone from this snapshot instead of the latest build with a result.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Copy the data of references into the new store, as ingested inputs: the store holds
        /// everything then. Their data must still be what the build read.
        #[arg(long)]
        ingest_references: bool,
        /// Leave out the outputs of these kinds of job: `builds`, `netbuilds`, `fetches`,
        /// `ingests`, `references` (repeatable or comma-separated). Their records, results and
        /// manifests come along, their data doesn't: `xin build` or `xin check` in the clone
        /// makes them again and compares. Ingested and referenced data must be put where the
        /// graph reads it: `xin check --include ingests,references` compares it. Refused if a
        /// job's runs gave different outputs.
        #[arg(long, value_enum, value_delimiter = ',')]
        leave_out: Vec<pruned_clone::LeaveOut>,
    },
    /// Where jobs' results are, compared with where the graph wants them (`meta.store`).
    #[command(subcommand)]
    Locations(locations::LocationsCmd),
    /// The Nix paths of the project's `nix` nodes.
    #[command(subcommand)]
    Nix(nix::StoreNixCmd),
    // D-73
    /// Repair the project after it or one of its stores moved.
    ///
    /// Re-registers Nix GC roots, points glue stubs at the graph's `stores`, refreshes the
    /// project's roots there, and points the result views' broken links at their targets again.
    /// (A moved store: fix its path in the graph first.)
    Attach,
    // D-168
    /// Move a store (at FROM, or at --store) to TO, and repair what leads to it.
    ///
    /// TO must not exist yet. On one filesystem the store is renamed; to another it is copied
    /// (keeping its read-only files, their times and the hard links between them), checked, and
    /// only then the original removed. Ctrl-C stops the copy and removes it: the store stays where
    /// it was. Refused while another process uses the store.
    ///
    /// A project store leaves a link behind at `.xin/store` (and moving it back onto that link
    /// replaces the link); the project and its clones are repaired as `xin store attach` would.
    /// A shared store: the projects that use it are repaired if they are yours and on this host;
    /// in each, change the store's path in its `xin.project.store(…)`. The others are listed with what to
    /// run there.
    Mv {
        #[arg(num_args = 1..=2, required = true, value_name = "[FROM] TO")]
        paths: Vec<PathBuf>,
    },
    /// Convert a store of an older format to this one (at PATH, or at --store).
    ///
    /// Moves each manifest's file tree into a file of its own. Run it while nothing else uses
    /// the store; an interrupted upgrade goes on when run again.
    Upgrade { path: Option<PathBuf> },
    /// Remove a store and everything in it (at PATH, or at --store).
    ///
    /// Only says what it would remove, unless given --yes.
    Rm {
        path: Option<PathBuf>,
        /// Only show what would be removed.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Remove it.
        #[arg(short, long)]
        yes: bool,
        /// Remove even if other processes hold a lease on the store.
        #[arg(long)]
        force: bool,
    },
}

/// `xin store …`.
pub(crate) fn run(cx: &Ctx, cmd: StoreCmd) -> Res<ExitCode> {
    match cmd {
        StoreCmd::Receive => {
            let s = cx.open()?;
            let out = std::io::BufWriter::new(std::io::stdout().lock());
            xin_remote::push::receive(&s, std::io::BufReader::new(std::io::stdin().lock()), out)
                .pass()?;
        }
        StoreCmd::Init {
            path,
            shared,
            world,
        } => init(&cx.path_or(path), shared, world)?,
        StoreCmd::List => list(cx)?,
        StoreCmd::Roots { stale_days } => roots(cx, stale_days)?,
        StoreCmd::Mv { paths } => return mv::mv(cx, &paths),
        StoreCmd::Unroot { project } => unroot(cx, &project)?,
        StoreCmd::Forget {
            what,
            dry_run,
            snap,
            include_manifests,
        } => {
            let s = cx.open()?;
            let snap = snapshot::resolve_given(&s, snap.as_deref())?;
            return forget::forget(&s, &what, snap.as_ref(), dry_run, include_manifests);
        }
        StoreCmd::Gc(a) => return gc::gc(cx, &a),
        StoreCmd::Sweep { dry_run } => return gc::sweep(&cx.open()?, dry_run),
        StoreCmd::PrunedClone {
            dir,
            targets,
            snap,
            ingest_references,
            leave_out,
        } => {
            let s = cx.open()?;
            let snap = snapshot::resolve_given(&s, snap.as_deref())?;
            pruned_clone::pruned_clone(
                &s,
                &cx.store_path,
                &dir,
                &targets,
                snap.as_ref(),
                ingest_references,
                &leave_out,
            )?;
        }
        StoreCmd::Locations(cmd) => return locations::run(cx, cmd),
        StoreCmd::Nix(cmd) => return nix::run(cx, cmd),
        StoreCmd::Attach => attach(cx)?,
        StoreCmd::Upgrade { path } => upgrade(&cx.path_or(path))?,
        StoreCmd::Rm {
            path,
            dry_run,
            yes,
            force,
        } => return rm(&cx.path_or(path), dry_run, yes, force),
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin store init`.
fn init(path: &std::path::Path, shared: bool, world: bool) -> Res<()> {
    let read = if world {
        xin_store::ReadPolicy::World
    } else {
        xin_store::ReadPolicy::Group
    };
    let s = Store::init(path, InitOptions { read, shared }).pass()?;
    println!(
        "created {}store {} at {}",
        if shared { "shared " } else { "" },
        s.header().store_id,
        path.display()
    );
    if shared {
        let decl = Value::object([
            ("name", Value::str("<name>")),
            (
                "path",
                Value::str(fs::canonicalize(path).pass()?.to_string_lossy()),
            ),
            ("id", Value::str(&s.header().store_id)),
        ]);
        print!(
            "for a project's graph (`stores`):\n{}",
            String::from_utf8_lossy(&decl.pretty())
        );
    }
    Ok(())
}

/// `xin store list`: the project's own store, and those its graph declares (D-42).
fn list(cx: &Ctx) -> Res<()> {
    let Project { root, graph } = cx.project()?;
    println!("{:<16} {}", "(project)", cx.store_path.display());
    for s in &graph.stores {
        let path = root.join(&s.path);
        let state = match Store::open_unleased(&path, s.id.as_deref()) {
            Ok(o) if o.header().shared => "shared".to_owned(),
            Ok(_) => "ok".to_owned(),
            Err(e) => format!("unavailable: {e}"),
        };
        let also = if s.aliases.is_empty() {
            String::new()
        } else {
            format!("  also named {}", s.aliases.join(", "))
        };
        println!("{:<16} {}  ({state}){also}", s.name, path.display());
    }
    Ok(())
}

/// `xin store roots`.
fn roots(cx: &Ctx, stale_days: i64) -> Res<()> {
    let s = cx.open_to_read()?;
    let roots = s.project_roots().pass()?;
    if roots.is_empty() {
        println!("no project roots");
    }
    let cutoff = jiff::Timestamp::now().as_second()
        - jiff::SignedDuration::from_hours(24 * stale_days).as_secs();
    for r in roots {
        let stale = r.updated < cutoff;
        println!(
            "{}  {:>6} object(s)  updated {} UTC{}  uid {} on {}  {}",
            r.project,
            r.objects.len(),
            crate::format::utc(r.updated * 1000),
            if stale { " (STALE)" } else { "" },
            r.uid,
            r.host,
            String::from_utf8_lossy(&r.path)
        );
    }
    Ok(())
}

/// `xin store unroot`.
fn unroot(cx: &Ctx, project: &str) -> Res<()> {
    let s = cx.open()?;
    let matching: Vec<_> = s
        .project_roots()
        .pass()?
        .into_iter()
        .filter(|r| r.project.starts_with(project))
        .collect();
    match matching.as_slice() {
        [] => Err(err!("no project root matches {project:?}")),
        [r] => {
            s.remove_project_root(&r.project).pass()?;
            println!(
                "removed the root of project {} ({}, {} objects); the next `xin store gc` may collect them",
                r.project,
                String::from_utf8_lossy(&r.path),
                r.objects.len()
            );
            Ok(())
        }
        _ => Err(err!(
            "{project:?} is ambiguous ({} projects)",
            matching.len()
        )),
    }
}

/// `xin store upgrade`.
fn upgrade(path: &std::path::Path) -> Res<()> {
    let u = xin_store::store::upgrade(path).pass()?;
    if u.from == xin_store::store::STORE_FORMAT {
        println!(
            "{}: already of the current format ({})",
            path.display(),
            u.from
        );
    } else {
        println!(
            "{}: upgraded from format {} to {}: {} manifest(s) have their tree in a file of their own",
            path.display(),
            u.from,
            xin_store::store::STORE_FORMAT,
            u.manifests
        );
    }
    Ok(())
}

/// `xin store rm`: dry run unless `--yes` (D-148).
fn rm(path: &std::path::Path, dry_run: bool, yes: bool, force: bool) -> Res<ExitCode> {
    let s = Store::open(path, None).pass()?;
    let summary = format!(
        "store {} at {} ({} objects)",
        s.header().store_id,
        path.display(),
        s.object_count()
    );
    if dry_run || !yes {
        println!("would remove {summary}");
        if !dry_run {
            dry_run_hint();
        }
        return Ok(ExitCode::SUCCESS);
    }
    s.destroy(force).pass()?;
    println!("removed {summary}");
    Ok(ExitCode::SUCCESS)
}

/// `xin store attach` (D-42, D-73, D-138): after the project or an attached store moved, re-register
/// the Nix GC roots of every store we can write, point broken glue stubs at the attached stores
/// that have their objects, refresh the project's roots, and repair the result views' links.
fn attach(cx: &Ctx) -> Res<()> {
    let store = cx.open()?;
    let project = cx.project()?;
    let attached = project.open_stores(&store)?;
    let stores =
        std::iter::once(("(project)", &store)).chain(attached.iter().map(|(n, s)| (n.as_str(), s)));
    for (name, s) in stores {
        if !s.writable() {
            continue;
        }
        let done = xin_sandbox::nix::reregister_roots(s).pass()?;
        if !done.is_empty() {
            println!("{name}: re-registered {} Nix GC root(s)", done.len());
        }
    }
    for (name, s) in &attached {
        let n = store.repoint_glue(s).pass()?;
        if n > 0 {
            println!("{name}: repointed {n} glue stub(s)");
        }
    }
    project.refresh_roots(&store, &attached);
    let stores: Vec<&Store> = std::iter::once(&store)
        .chain(attached.iter().map(|(_, s)| s))
        .collect();
    repair_result_links(&project.root, &store, &stores)
}

/// Point the result links of the project at `root`, whose store is `store`, at their targets in
/// `stores` again, and say which can't be.
fn repair_result_links(root: &Path, store: &Store, stores: &[&Store]) -> Res<()> {
    let references: Vec<_> = store.references().pass()?.into_values().collect();
    let r = xin_graph::results::repair_views(root, stores, &references).pass()?;
    if r.fixed > 0 {
        println!("repaired {} result link(s)", r.fixed);
    }
    if !r.left.is_empty() {
        println!(
            "{} result link(s) still point nowhere; building their export again rewrites them:",
            r.left.len()
        );
        for l in &r.left {
            let shown = l.strip_prefix(root).unwrap_or(l);
            println!("  {}", shown.display());
        }
    }
    Ok(())
}
