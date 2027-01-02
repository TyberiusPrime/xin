//! `xin build`, `xin watch` (D-36, D-53, D-60, D-61), `xin eval` and `xin init` (D-74): run the
//! graph program, evaluate its graph, and say what each job did.

use crate::format::{Block, duration, human, outs, short, status};
use crate::impure::{Allowed, waiting_line};
use std::cell::{Cell, RefCell};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, TryLockError, mpsc};
use std::time::Duration;

use clap_complete::engine::ArgValueCompleter;
use fs_err as fs;
use xin_graph::eval::{Carried, EvalError, Version};
use xin_graph::results::Live;
use xin_graph::snapshot::ProgramBuilds;
use xin_graph::worker::Workers;
use xin_graph::{Evaluation, Graph, Status};
use xin_store::{Ih, LockFile, Oh, Pass, Report, Snap, Store};

use crate::context::{Ctx, LOCK, refresh_roots};
use crate::error::Wrap;
use crate::program::{Loaded, load, run_program};
use crate::util::{parse_memory, supervisor};
use crate::workers::{OnArgs, Placed};
use crate::{Res, complete, err, interrupt, job, keys, log, snapshot, statusbar, style, watch};
use xin_sandbox::JobKind;
use xin_sandbox::cgroup::Supervisor;

/// How many lines of a failed run's stderr its FAILED line shows.
const STDERR_TAIL: usize = 10;

/// `xin build`'s arguments.
#[derive(clap::Args)]
pub(crate) struct BuildArgs {
    /// The graph program (`.py`) or graph file (`.json`); its directory is the project
    /// root [default: `xinfile.py` if there is one, else `xin.json`]. A program's graph is
    /// written to `xin.json` next to it.
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Exports, job ids or globs (quoted: `'align/*'`, `'qc/**'`, as in `xin.tree`) to
    /// build, with what they need. Default: the `default` export (without one, every node
    /// nothing uses, but not ingests and references), in `results/`. One export: `results-<name>/`; else their
    /// union, in `results-adhoc/`.
    #[arg(add = ArgValueCompleter::new(complete::jobs))]
    targets: Vec<String>,
    /// Use at most this many CPUs for builds (default: all this process may use).
    #[arg(short = 'j', long)]
    cores: Option<usize>,
    /// Reserve at most this much memory for builds, e.g. `16G` (default: 90% of what
    /// is available now).
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
    #[command(flatten)]
    on: OnArgs,
    /// Show only the jobs that did something or went wrong: no cache hits, no leaves
    /// that were already there, and no summary unless something failed.
    #[arg(short, long)]
    quiet: bool,
    /// Run the graph program under Python's profiler: show where its time went, and write
    /// the statistics to `.xin/profile.pstats`.
    #[arg(long, conflicts_with = "dry_run")]
    profile: bool,
    /// Only say what the build would do, from the graph `xin eval` wrote: what is
    /// here, what would be glued from which store or downloaded from which remote, what
    /// would run, and what is unknown until that ran. Runs nothing and writes nothing. Exit
    /// code 0: nothing to do, 1: something would fail, 2: something would be done,
    /// 3: only impure jobs wait for their result.
    #[arg(short = 'n', long)]
    dry_run: bool,
    #[command(flatten)]
    allow: AllowArgs,
}

/// The impure jobs a build may run.
#[derive(clap::Args)]
struct AllowArgs {
    /// Run this impure job (an id or a quoted glob; repeatable): without it, one that has no result
    /// waits. `<job>@<grant>`: only if the job is still what `xin job impure` showed with
    /// that grant.
    #[arg(long, value_name = "JOB", add = ArgValueCompleter::new(complete::jobs))]
    run: Vec<String>,
}

/// `xin run`'s arguments.
#[derive(clap::Args)]
pub(crate) struct RunArgs {
    /// Impure jobs, as ids or quoted globs. `<job>@<grant>`: only if the job is still what `xin job
    /// impure` showed with that grant.
    #[arg(required = true, add = ArgValueCompleter::new(complete::jobs))]
    jobs: Vec<String>,
    /// The graph program or graph file, as for `build`.
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Use at most this many CPUs for builds (default: all this process may use).
    #[arg(short = 'j', long)]
    cores: Option<usize>,
    /// Reserve at most this much memory for builds, e.g. `16G` (default: 90% of what
    /// is available now).
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
    /// Show only the jobs that did something or went wrong, as for `build`.
    #[arg(short, long)]
    quiet: bool,
    /// Only say what would be done, as for `build`.
    #[arg(short = 'n', long)]
    dry_run: bool,
    #[command(flatten)]
    on: OnArgs,
}

/// `xin watch`'s arguments.
#[derive(clap::Args)]
pub(crate) struct WatchArgs {
    /// The graph program or graph file, as for `build`.
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Exports or job ids to build (with what they need), as for `build`.
    #[arg(add = ArgValueCompleter::new(complete::jobs))]
    targets: Vec<String>,
    /// Use at most this many CPUs for builds (default: all this process may use).
    #[arg(short = 'j', long)]
    cores: Option<usize>,
    /// Reserve at most this much memory for builds, e.g. `16G` (default: 90% of what
    /// is available now).
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
    #[command(flatten)]
    allow: AllowArgs,
    #[command(flatten)]
    on: OnArgs,
}

/// `xin build`.
pub(crate) fn build(cx: &Ctx, a: BuildArgs, show_status: bool) -> Res<ExitCode> {
    let budget = xin_graph::Budget::detect().limited(a.cores, a.memory);
    let allowed = Allowed::new(&a.allow.run)?;
    let placed = Placed::new(&a.on)?;
    if a.dry_run {
        let file = a.file.as_deref();
        return crate::plan::plan(
            cx,
            file,
            &a.targets,
            budget,
            placed.workers().as_ref(),
            a.quiet,
            &allowed,
        );
    }
    let how = How {
        watching: false,
        quiet: a.quiet,
        show_status,
        profile: a.profile,
    };
    run(
        cx,
        a.file.as_deref(),
        &a.targets,
        budget,
        &placed,
        how,
        &allowed,
    )
}

/// `xin run` (D-197).
pub(crate) fn run_impure(cx: &Ctx, a: RunArgs, show_status: bool) -> Res<ExitCode> {
    let budget = xin_graph::Budget::detect().limited(a.cores, a.memory);
    let allowed = Allowed::new(&a.jobs)?;
    let placed = Placed::new(&a.on)?;
    let targets = allowed.jobs();
    let file = a.file.as_deref();
    if a.dry_run {
        return crate::plan::plan(
            cx,
            file,
            &targets,
            budget,
            placed.workers().as_ref(),
            a.quiet,
            &allowed,
        );
    }
    let how = How {
        watching: false,
        quiet: a.quiet,
        show_status,
        profile: false,
    };
    let code = run(cx, file, &targets, budget, &placed, how, &allowed)?;
    if let Ok(store) = cx.open_to_read() {
        allowed.outdated(&store)?;
    }
    Ok(code)
}

/// `xin watch`.
pub(crate) fn watch(cx: &Ctx, a: WatchArgs, show_status: bool) -> Res<ExitCode> {
    let budget = xin_graph::Budget::detect().limited(a.cores, a.memory);
    let placed = Placed::new(&a.on)?;
    let how = How {
        watching: true,
        quiet: false,
        show_status,
        profile: false,
    };
    let allowed = Allowed::new(&a.allow.run)?;
    run(
        cx,
        a.file.as_deref(),
        &a.targets,
        budget,
        &placed,
        how,
        &allowed,
    )
}

/// `xin eval`: run the program, write its graph. `profile`: under Python's profiler (D-131).
pub(crate) fn eval(cx: &Ctx, file: &Path, profile: bool) -> Res<ExitCode> {
    let ev = run_program(file, cx.given.as_deref(), profile).pass()?;
    let graph = xin_graph::parse(&ev.text)
        .wrap(|e| format!("{}: {e}", file.with_file_name("xin.json").display()))?;
    println!(
        "{}: {} node(s)",
        file.with_file_name("xin.json").display(),
        graph.nodes.len()
    );
    Ok(ExitCode::SUCCESS)
}

/// `xin init`.
pub(crate) fn init(dir: &Path) -> Res<ExitCode> {
    let r = xin_py::init::init(dir).pass()?;
    for l in &r.done {
        println!("{l}");
    }
    for w in &r.warnings {
        eprintln!("xin: {} {w}", style::warning());
    }
    let cd = if dir == Path::new(".") {
        String::new()
    } else {
        format!("cd {} && ", dir.display())
    };
    println!("next: {cd}xin build");
    Ok(ExitCode::SUCCESS)
}

/// How a build runs and reports.
#[derive(Clone, Copy)]
struct How {
    /// `xin watch`: one version after another.
    watching: bool,
    /// `xin build -q` (D-78).
    quiet: bool,
    /// The status line (D-107).
    show_status: bool,
    /// `xin build --profile` (D-131).
    profile: bool,
}

/// What the graph program's builds need, set up once by `xin build` and `xin watch`: they are
/// evaluated in this process (D-126; the build for reads, D-139, and the editors'), with its
/// supervisor and project store, and write no snapshot.
pub(crate) struct Rounds<'a> {
    sup: &'a Supervisor,
    store: &'a Store,
    root: PathBuf,
    budget: xin_graph::Budget,
    /// What the current run of the program built, for its reads and its editors, for the
    /// snapshot of the graph that run writes (D-145).
    built: Mutex<ProgramBuilds>,
    /// …handed to that snapshot, until its version is done.
    built_for: Mutex<BTreeMap<Snap, ProgramBuilds>>,
    /// Held (shared) while the program's builds evaluate: they may be using an ephemeral
    /// job's outputs, which the build's versions then leave alone (D-151).
    busy: RwLock<()>,
    /// For the program of a project nested in ours (D-205).
    nested: Option<NestedIn>,
}

/// The builds of a nested project's program (D-205) are ours: in our store.
struct NestedIn {
    /// Our project root, which is registered in the stores used.
    outer: PathBuf,
    /// The nested project's own store, looked into first of the attached ones.
    store: Option<PathBuf>,
}

impl<'a> Rounds<'a> {
    pub(crate) fn new(
        sup: &'a Supervisor,
        store: &'a Store,
        root: PathBuf,
        budget: xin_graph::Budget,
    ) -> Self {
        Rounds {
            sup,
            store,
            root,
            budget,
            built: Mutex::default(),
            built_for: Mutex::default(),
            busy: RwLock::default(),
            nested: None,
        }
    }

    pub(crate) fn store(&self) -> &'a Store {
        self.store
    }

    /// For the program of the project in `root`, nested in ours (D-205), with a store of its own
    /// or not.
    pub(crate) fn nested(&self, root: PathBuf, store: Option<PathBuf>) -> Rounds<'a> {
        let outer = self
            .nested
            .as_ref()
            .map_or(&self.root, |n| &n.outer)
            .clone();
        Rounds {
            nested: Some(NestedIn { outer, store }),
            ..Rounds::new(self.sup, self.store, root, self.budget.clone())
        }
    }

    /// What was built for the program of the project nested below `id` was built for ours.
    pub(crate) fn take_builds_of(&self, id: &str, nested: &Rounds) {
        let theirs = std::mem::take(&mut *guard(&nested.built));
        let mut ours = guard(&self.built);
        for (job, st) in theirs.nodes {
            ours.nodes.entry(format!("{id}/{job}")).or_insert(st);
        }
        for (job, keys) in theirs.lock_used {
            let used = ours.lock_used.entry(format!("{id}/{job}")).or_default();
            used.extend(keys);
        }
    }

    /// The graph the program wrote has snapshot `snap`: what was built for the program is
    /// recorded there when the version is done.
    pub(crate) fn hand_builds_to(&self, snap: &Snap) {
        let built = std::mem::take(&mut *guard(&self.built));
        guard(&self.built_for).insert(*snap, built);
    }

    /// Remove the outputs of the ephemeral jobs `eval` is done with (D-151), unless anything
    /// keeps them (as GC sees it: the result links, other snapshots, `refs`, other processes'
    /// temp roots). Not while the program's builds run, nor while another process has the
    /// store: GC collects them later then. Returns what went: job ids and bytes.
    fn remove_spent(&self, graph: &Graph, eval: &Evaluation) -> Result<Vec<(String, u64)>, String> {
        let spent = eval.spent_ephemeral(graph);
        let store = self.store;
        let present: BTreeSet<Oh> = spent
            .values()
            .flatten()
            .filter(|oh| store.has_object(oh))
            .copied()
            .collect();
        if present.is_empty() {
            return Ok(Vec::new());
        }
        let _quiet = match self.busy.try_write() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Ok(Vec::new()),
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let roots = crate::store::gc::result_link_roots(store, Some(&self.root), &mut |_| {})
            .map_err(|e| e.to_string())?;
        let r = match store.gc(&xin_store::GcOptions {
            extra_roots: roots,
            only: Some(present),
            ..Default::default()
        }) {
            Ok(r) => r,
            Err(e) if matches!(e.current_context(), xin_store::StoreError::InUse(_)) => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e.to_string()),
        };
        let gone: BTreeMap<Oh, u64> = r.deleted.into_iter().collect();
        Ok(spent
            .into_iter()
            .filter_map(|(id, outs)| {
                let bytes: Vec<u64> = outs.iter().filter_map(|o| gone.get(o).copied()).collect();
                (!bytes.is_empty()).then(|| (id, bytes.iter().sum()))
            })
            .collect())
    }

    /// A new run of the program: what was built for the last one goes to no snapshot.
    pub(crate) fn forget_builds(&self) {
        *guard(&self.built) = ProgramBuilds::default();
    }

    /// What was built for the program, for the snapshot `snap`: only jobs of its graph.
    fn builds_for(&self, snap: &Snap, graph: &Graph) -> Option<ProgramBuilds> {
        let mut built = guard(&self.built_for).remove(snap)?;
        built.nodes.retain(|id, _| graph.nodes.contains_key(id));
        Some(built)
    }

    /// Build the export `export` of the graph file `graph` into its view, quietly (D-78).
    /// `stop` stops it. `Err` is a message for the program.
    pub(crate) fn build(
        &self,
        graph: &Path,
        export: &str,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        let text = fs::read_to_string(graph).map_err(|e| e.to_string())?;
        let g = xin_graph::parse(&text).map_err(|e| format!("{}: {e}", graph.display()))?;
        let failed = self.evaluate(g, export, stop, None, &|_, _| {})?;
        if stop.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        match failed {
            0 => Ok(()),
            n => Err(format!("{n} node(s) failed or wait (see above)")),
        }
    }

    /// The build for the graph program's reads (D-139): each graph from `versions` is a new
    /// version of one evaluation, and `settled` hears of each job as it is done. `halt` (or
    /// `stop`, the run's) cancels what runs.
    pub(crate) fn serve_reads(
        &self,
        versions: mpsc::Receiver<String>,
        settled: &dyn Fn(&str, xin_py::Settled),
        halt: &AtomicBool,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        let Ok(first) = versions.recv() else {
            return Ok(());
        };
        let mut w = Versions {
            rx: versions,
            halt,
            stores: String::new(),
            next: Some(first),
            error: None,
        };
        let store = self.store;
        let tell = |id: &str, st: &Status| {
            if halt.load(Ordering::SeqCst) {
                return;
            }
            match xin_graph::results::output_paths(store, id, st) {
                Some(paths) => settled(id, Ok(xin_py::Outputs { paths, all: true })),
                None if matches!(st, Status::Superseded { .. }) => {}
                None => settled(id, Err(format!("{} (see above)", st.state()))),
            }
        };
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            // The run's stop (Ctrl-C, a save under `xin watch`) halts the build too.
            s.spawn(|| {
                while !over.load(Ordering::SeqCst) {
                    if stop.load(Ordering::SeqCst) {
                        halt.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let mut go = || {
                // Another set of stores or remotes: the next evaluation, once this one is done.
                while let Some(text) = w.next.take() {
                    if halt.load(Ordering::SeqCst) {
                        break;
                    }
                    let g = parse_version(&text)?;
                    w.stores = stores_of(&g);
                    self.evaluate(g, xin_py::IFD_EXPORT, halt, Some(&mut w), &tell)?;
                    if let Some(e) = w.error.take() {
                        return Err(e);
                    }
                }
                Ok(())
            };
            let r = go();
            over.store(true, Ordering::SeqCst);
            r
        })
    }

    /// Evaluate `export` of `g`, quietly, with new versions from `watch`; `tell` hears of each
    /// job as it settles (also those a version carried over). Returns how many nodes of the
    /// last version failed or wait to be run (D-197). What settles is kept for the snapshot (D-145).
    fn evaluate(
        &self,
        mut g: Graph,
        export: &str,
        stop: &AtomicBool,
        watch: Option<&mut dyn xin_graph::eval::Watch>,
        tell: &dyn Fn(&str, &Status),
    ) -> Result<usize, String> {
        let _busy = self.busy.read().unwrap_or_else(|e| e.into_inner());
        // The first final status: a later version (the next batch of reads) or build (the
        // editors') finds the job cached, but this run made it there (a read node can't
        // change in a run, D-67).
        let keep = |id: &str, st: &Status| {
            if !matches!(st, Status::Superseded { .. }) {
                guard(&self.built)
                    .nodes
                    .entry(id.to_owned())
                    .or_insert_with(|| st.clone());
            }
        };
        let targets = [export.to_owned()];
        let (store, root) = (self.store, self.root.as_path());
        if let Some(path) = self.nested.as_ref().and_then(|n| n.store.clone()) {
            g.stores.insert(
                0,
                xin_graph::format::StoreDecl {
                    name: format!("its-own-{}", g.stores.len()),
                    path,
                    id: None,
                    aliases: vec![],
                },
            );
        }
        let home = self.nested.as_ref().map_or(root, |n| &n.outer);
        let attached = g.open_stores(root, store).map_err(|e| e.to_string())?;
        let open = g.open_remotes(&xin_remote::default_marks_dir());
        let remotes = xin_graph::world::tiers(&open);
        let lock = root.join(LOCK);
        let ecx = xin_graph::Context {
            store,
            sup: self.sup,
            root,
            lock: &lock,
            attached: &attached,
            remotes: &remotes,
            hosts: Some(&host_line),
            check: None,
            load: None,
            interrupt: Some(stop),
            drain: None,
            exit: None,
            plan: None,
            // The program reads nothing that comes from one (D-197).
            impure: None,
            workers: None,
        };
        let first = version_of(g, export)?;
        // A status of its own: the build's line keeps counting the build's jobs.
        let status = statusbar::Status::default();
        // A build for the program holds nothing.
        let externs = crate::externs::Externs::default();
        let report = Progress {
            externs: &externs,
            held: RefCell::default(),
            store,
            root,
            attached: &attached,
            targets: &targets,
            how: How {
                watching: false,
                quiet: true,
                show_status: false,
                profile: false,
            },
            status: &status,
            remotes: first.graph.remotes.iter().map(|r| r.name.clone()).collect(),
            failed_nodes: Cell::new(0),
            waiting: Cell::new(0),
            drained: Cell::new(false),
            live: RefCell::new(None),
            journal: RefCell::new(None),
            current: RefCell::new(first.graph.clone()),
            twins: RefCell::default(),
            told: RefCell::default(),
            before: RefCell::new(snapshot::Before::new(store)),
            start_again: Cell::new(false),
            rounds: None,
            for_program: true,
            home,
            workers: None,
        };
        let r = xin_graph::eval::evaluate_versions(
            &ecx,
            first,
            self.budget.clone(),
            watch,
            &mut |id, st| {
                report.settled(id, st);
                keep(id, st);
                tell(id, st);
            },
            &mut |version, carried| {
                report.started(version, carried);
                for (id, st) in carried {
                    keep(id, st);
                    tell(id, st);
                }
            },
            &mut |version, eval| {
                let mut b = guard(&self.built);
                for (id, keys) in &eval.lock_used {
                    b.lock_used.entry(id.clone()).or_default().extend(keys);
                }
                drop(b);
                report.done(version, eval)
            },
        );
        refresh_roots(store, &attached, home, &report.current.borrow());
        r.map_err(|e| e.to_string())?;
        Ok(report.failed_nodes.get() + report.waiting.get())
    }
}

/// The graphs of the program's reads (D-139), as versions of one evaluation.
struct Versions<'h> {
    rx: mpsc::Receiver<String>,
    halt: &'h AtomicBool,
    /// The stores and remotes the evaluation opened.
    stores: String,
    /// A graph with other stores or remotes: for the next evaluation.
    next: Option<String>,
    /// Why a graph couldn't be taken.
    error: Option<String>,
}

impl xin_graph::eval::Watch for Versions<'_> {
    fn next(&mut self, stop: &AtomicBool) -> Option<Version> {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(text) => {
                    // Each graph holds the ones before: the newest is enough.
                    let text = self.rx.try_iter().last().unwrap_or(text);
                    let g = match parse_version(&text) {
                        Ok(g) => g,
                        Err(e) => {
                            self.error = Some(e);
                            return None;
                        }
                    };
                    if stores_of(&g) != self.stores {
                        self.next = Some(text);
                        return None;
                    }
                    return match version_of(g, xin_py::IFD_EXPORT) {
                        Ok(v) => Some(v),
                        Err(e) => {
                            self.error = Some(e);
                            None
                        }
                    };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop.load(Ordering::SeqCst) || self.halt.load(Ordering::SeqCst) {
                        return None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

fn parse_version(text: &str) -> Result<Graph, String> {
    xin_graph::parse(text).map_err(|e| format!("the graph for reads: {e}"))
}

/// What an evaluation opens for `g`: its stores and remotes.
fn stores_of(g: &Graph) -> String {
    format!("{:?} {:?}", g.stores, g.remotes)
}

/// A version of `g` that builds `export`.
fn version_of(g: Graph, export: &str) -> Result<Version, String> {
    let target = g.target(&[export.to_owned()]).map_err(|e| e.to_string())?;
    Ok(Version {
        graph: Arc::new(g),
        snapshot: None,
        changed: Default::default(),
        targets: Some(target.jobs.clone()),
        linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
        held: Default::default(),
        starts_nothing: false,
    })
}

fn run(
    cx: &Ctx,
    file: Option<&Path>,
    targets: &[String],
    budget: xin_graph::Budget,
    placed: &Placed,
    how: How,
    allowed: &Allowed,
) -> Res<ExitCode> {
    let watching = how.watching;
    // D-74: the program if there is one, else the graph file.
    let file = match file {
        Some(f) => f.to_owned(),
        None if Path::new(xin_py::PROGRAM).exists() => PathBuf::from(xin_py::PROGRAM),
        None if Path::new("xin.json").exists() => PathBuf::from("xin.json"),
        None => {
            return Err(err!(
                "no graph program (`{}`) or graph file (`xin.json`) here, in {}: \
                 `xin init` writes an example program, `--file` names another",
                xin_py::PROGRAM,
                std::env::current_dir()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|_| ".".into())
            ));
        }
    };
    let program = file
        .extension()
        .is_some_and(|e| e == "py")
        .then(|| file.clone());
    // First: it may re-execute us in a delegated scope, where the program's builds for reads run too.
    let sup = Arc::new(supervisor()?);
    // Ctrl-C stops cleanly from here on; a second one kills.
    interrupt::install();
    // What goes on now, on the terminal's last row (D-107).
    let status = statusbar::Status::new(watching);
    let bar = statusbar::Bar::start(
        &status,
        how.show_status,
        Some(sup.scope().to_owned()),
        budget.cpus.len(),
    );
    // Keys go with the status line: both need the terminal (Enter: what runs now).
    let externs = crate::externs::Externs::default();
    // Also when this returns early.
    let _externs_end = crate::externs::EndWith(&externs);
    let keys = bar
        .as_ref()
        .and_then(|_| keys::Keys::start(&status, watching.then_some(&externs)));
    let stop_hint = if keys.is_some() {
        if watching {
            "Enter: what runs now, x: finish what runs, q: finish, then exit, ?: more keys, Ctrl-C to stop"
        } else {
            "Enter: what runs now, x: finish what runs, ?: more keys, Ctrl-C to stop"
        }
    } else {
        "Ctrl-C to stop"
    };
    let what = match &program {
        Some(p) => format!("{}, the files it loaded", p.display()),
        None => file.display().to_string(),
    };
    let watch_header = || {
        println!(
            "{}",
            style::header(&format!(
                "--- watching {what} and the sources of its ingest nodes ({stop_hint})"
            ))
        )
    };
    let mut header_shown = false;
    let store_arg = cx.given.as_deref();
    // The project store, before the program runs: its builds for reads use it (D-126), and the
    // objects they make stay protected by this process's temp roots until it ends.
    let dir = match file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let root = fs::canonicalize(dir).pass()?;
    let store = Arc::new(cx.project_store(&root)?);
    placed.ask(&store);
    externs.open(&store, &sup, &root, budget.cpus.len(), &status);
    // A clone records where it is, so GC finds its result links (D-68).
    store.refresh_worktree_root(&root).pass()?;
    let lock_path = root.join(LOCK);
    let rounds = Rounds::new(&sup, &store, root.clone(), budget.clone());
    let load_open = |profile: bool| {
        let l = load(
            program.as_deref(),
            &file,
            store_arg,
            targets,
            Some(&rounds),
            profile,
        )?;
        // The error names the store: the graph's file (maybe one made from the program) is noise.
        match l.graph.open_stores(&root, &store).pass() {
            Ok(attached) => Ok((l, attached)),
            Err(error) => Err(l.unusable(error)),
        }
    };
    let workers = placed.workers();
    let mut profile = how.profile;
    // Once, but for `xin watch` when the graph declares other stores or remotes: what is open
    // stays so for a whole evaluation, so it starts again with those (D-53).
    let (interrupted, failed, waiting) = loop {
        // Before the program: the pins its builds for reads make are this snapshot's changes.
        let lock_before = fs::read(&lock_path).ok();
        let loaded = match load_open(std::mem::take(&mut profile)) {
            Ok(l) => l,
            // `xin watch` starts with a broken program or graph file too: it waits for a fix.
            Err(e) if watching => {
                e.report();
                if !std::mem::replace(&mut header_shown, true) {
                    watch_header();
                }
                match watch::until_loaded(e.watch, &status, &mut || {
                    rounds.forget_builds();
                    load_open(false)
                })
                .pass()?
                {
                    Some(l) => l,
                    None => return Ok(ExitCode::from(130)),
                }
            }
            Err(e) => return Err(e.error),
        };
        let (
            Loaded {
                file,
                text,
                made_from,
                relied,
                graph,
                target,
            },
            attached,
        ) = loaded;
        for (name, s) in &attached {
            if !s.writable() {
                eprintln!(
                    "xin: attached store {name} is read-only for you: what this project uses from it is not protected from its GC"
                );
            }
        }
        allowed.check(&graph)?;
        let open = graph.open_remotes(&xin_remote::default_marks_dir());
        let remotes = xin_graph::world::tiers(&open);
        let may = |g: &Graph, id: &str| allowed.may(&root, g, id);
        let on = |id: &str, e: xin_graph::eval::ImpureEvent| allowed.told(id, e);
        let impure = xin_graph::eval::Impure { may: &may, on: &on };
        let ecx = xin_graph::Context {
            store: &store,
            sup: &*sup,
            root: &root,
            lock: &lock_path,
            attached: &attached,
            remotes: &remotes,
            hosts: Some(&host_line),
            check: None,
            load: Some(&|l| status.load(l)),
            interrupt: Some(&interrupt::INTERRUPTED),
            drain: Some(&interrupt::DRAIN),
            exit: Some(&interrupt::EXIT),
            plan: None,
            impure: Some(&impure),
            workers: workers.as_ref(),
        };
        // The snapshot first: every job then started knows where it comes from (D-53).
        let (snap, _) = xin_graph::snapshot::begin(
            &store,
            &xin_graph::snapshot::SnapshotInput {
                graph: text.as_bytes(),
                lock_before: lock_before.as_deref(),
                targets,
                root: &root,
                sources: &graph.sources,
                leaves: Some(&target.leaves),
                ephemeral: &graph.ephemeral_jobs(),
            },
        )
        .pass()?;
        rounds.hand_builds_to(&snap);
        // Those that ran before xin watch started again (other stores) still do.
        let held = externs.offer(&graph, &target.jobs, Some(&relied.jobs));
        let mut watcher = match watching {
            true => {
                let program = program
                    .as_ref()
                    .map(|p| watch::Program::new(p.clone(), cx.given.clone(), &made_from, &relied));
                Some(
                    watch::FileWatch::new(
                        file,
                        root.clone(),
                        &store,
                        targets.to_vec(),
                        text.clone(),
                        &graph,
                        program,
                    )
                    .pass()?
                    .reporting_to(status.clone())
                    .with_externs(externs.clone(), held.clone())
                    .with_rounds(&rounds),
                )
            }
            false => None,
        };
        if watching && !std::mem::replace(&mut header_shown, true) {
            watch_header();
        }
        let first = Version {
            graph: Arc::new(graph.clone()),
            snapshot: Some(snap),
            changed: Default::default(),
            targets: Some(target.jobs.clone()),
            linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
            held,
            starts_nothing: false,
        };
        let report = Progress {
            store: &store,
            root: &root,
            attached: &attached,
            targets,
            how,
            status: &status,
            externs: &externs,
            held: RefCell::default(),
            remotes: graph.remotes.iter().map(|r| r.name.clone()).collect(),
            failed_nodes: Cell::new(0),
            waiting: Cell::new(0),
            drained: Cell::new(false),
            live: RefCell::new(None),
            journal: RefCell::new(None),
            current: RefCell::new(first.graph.clone()),
            twins: RefCell::default(),
            told: RefCell::default(),
            before: RefCell::new(snapshot::Before::new(&store)),
            start_again: Cell::new(false),
            rounds: Some(&rounds),
            for_program: false,
            home: &root,
            workers: workers.as_ref(),
        };
        let result = xin_graph::eval::evaluate_versions(
            &ecx,
            first,
            budget.clone(),
            watcher
                .as_mut()
                .map(|w| w as &mut dyn xin_graph::eval::Watch),
            &mut |id, st| report.settled(id, st),
            &mut |version, carried| report.started(version, carried),
            &mut |version, eval| report.done(version, eval),
        );
        // Register what we glued, also after an error: our temp roots end with this process.
        refresh_roots(&store, &attached, &root, &report.current.borrow());
        result.pass()?;
        if report.start_again.get() && !interrupt::interrupted() {
            status.broken(None);
            // The program runs again: what was built for its last run belongs to no snapshot.
            rounds.forget_builds();
            continue;
        }
        let held = report.held.borrow();
        if !held.is_empty() {
            let jobs: Vec<&str> = held.iter().map(String::as_str).collect();
            println!(
                "not built: {} (its own watcher ran instead)",
                jobs.join(", ")
            );
        }
        break (
            interrupt::interrupted() || report.drained.get(),
            report.failed_nodes.get() > 0,
            report.waiting.get() > 0,
        );
    };
    drop(keys);
    drop(bar);
    if let Ok(store) = cx.open_to_read() {
        placed.bye(&store);
    }
    if !how.quiet {
        for l in placed.summary() {
            println!("{l}");
        }
    }
    Ok(if interrupted {
        ExitCode::from(130)
    } else if failed {
        ExitCode::FAILURE
    } else if waiting {
        ExitCode::from(ONLY_WAITING)
    } else {
        ExitCode::SUCCESS
    })
}

/// The exit code of a build, or a dry run, in which nothing went wrong or is left to do but for
/// impure jobs without a result, and what needs them (D-197).
pub(crate) const ONLY_WAITING: u8 = 3;

/// What `xin watch` says when a version is done: it waits for the next, or ends (`q`, D-169).
fn watching_on() -> &'static str {
    if interrupt::EXIT.load(std::sync::atomic::Ordering::SeqCst) {
        "exiting (q)"
    } else {
        "watching for changes"
    }
}

/// What a build says as its versions are evaluated: a line per job as it settles, the result
/// view kept up to date (D-60), and a summary per version.
struct Progress<'a> {
    store: &'a Store,
    root: &'a Path,
    attached: &'a [(String, Store)],
    targets: &'a [String],
    how: How,
    status: &'a statusbar::Status,
    /// Told what settled (D-208).
    externs: &'a crate::externs::Externs,
    /// The jobs held in the version being evaluated.
    held: RefCell<BTreeSet<String>>,
    /// The graph's remotes (D-48), for cache hits there.
    remotes: Vec<String>,
    /// Of the last version done.
    failed_nodes: Cell<usize>,
    /// …and its impure jobs without a result (D-197).
    waiting: Cell<usize>,
    /// The last version done was stopped by `x` (D-122).
    drained: Cell<bool>,
    /// The view of the version being evaluated, assembled as its jobs settle (D-60).
    live: RefCell<Option<Live>>,
    /// The journal of the version being evaluated (D-170): what `xin snapshot failed` reads
    /// while it runs.
    journal: RefCell<Option<xin_store::Journal>>,
    /// The graph of the version being evaluated: where it declared its nodes, for FAILED lines.
    current: RefCell<Arc<Graph>>,
    /// The version being evaluated needs other stores or remotes: `xin watch` starts again
    /// once what runs is done (D-53).
    start_again: Cell<bool>,
    /// Its nodes with one recipe under several ids (D-201).
    twins: RefCell<BTreeMap<String, Arc<Vec<String>>>>,
    /// Those that have their line, by their first id: whether it went well.
    told: RefCell<BTreeMap<String, bool>>,
    /// What each job gave before, to say when a job that ran gave the same outputs again.
    before: RefCell<snapshot::Before<'a>>,
    /// The program's builds: what they built goes into each version's snapshot (D-145).
    rounds: Option<&'a Rounds<'a>>,
    /// A build for the program's reads or editors: its runs may end up in no snapshot, so its
    /// `built` lines name the ih (D-153).
    for_program: bool,
    /// The project root the stores know us by: `root`, but for a nested project's (D-205), which
    /// gets no view either.
    home: &'a Path,
    /// The workers jobs may run on (D-211).
    workers: Option<&'a Workers<'a>>,
}

impl Progress<'_> {
    /// A job settled.
    fn settled(&self, id: &str, st: &Status) {
        let Some(line) = self.line(id, st) else {
            return;
        };
        self.status.settled(id, st);
        self.externs.settled(id, st);
        if let Some(j) = self.journal.borrow_mut().as_mut()
            && let Err(e) = j.record(id, &xin_graph::snapshot::job_entry(st))
        {
            eprintln!("xin: {id}: can't write to the snapshot's journal: {e}");
        }
        if !(self.how.quiet && unremarkable(st))
            && let Some(line) = self.once(id, st, line)
        {
            println!("{}", style::status(&line));
        }
        // Its results can be looked at now, not only when the whole graph is done.
        if let Some(l) = self.live.borrow().as_ref()
            && let Err(e) = l.settled(self.store, id, st)
        {
            eprintln!("xin: {id}: can't update {}/: {e}", l.dir().display());
        }
    }

    /// The line of a job whose recipe has several ids (D-201): one for all of them, with their
    /// number. `None` for the others, unless something else happened to them.
    fn once(&self, id: &str, st: &Status, line: String) -> Option<String> {
        let twins = self.twins.borrow();
        let Some(ids) = twins.get(id) else {
            return Some(line);
        };
        // Whose fault it is differs.
        if matches!(st, Status::Skipped { .. }) {
            return Some(line);
        }
        match self.told.borrow_mut().entry(ids[0].clone()) {
            Entry::Vacant(e) => {
                e.insert(st.ok());
                let (first, rest) = line.split_at(line.find('\n').unwrap_or(line.len()));
                Some(format!("{first}  ({} ids){rest}", ids.len()))
            }
            Entry::Occupied(e) if *e.get() == st.ok() => None,
            Entry::Occupied(_) => Some(line),
        }
    }

    /// A version started: a new result view.
    fn started(&self, version: &Version, carried: &[Carried]) {
        self.status.version_started();
        self.externs.version(version, carried);
        self.held.replace(version.held.clone());
        self.start_again.set(version.starts_nothing);
        self.current.replace(version.graph.clone());
        // An error here is one of the evaluation's, which says it.
        *self.twins.borrow_mut() =
            xin_graph::format::twins(&version.graph, version.targets.as_deref(), &version.held)
                .unwrap_or_default();
        self.told.borrow_mut().clear();
        self.before.borrow_mut().refresh();
        *self.journal.borrow_mut() = version.snapshot.and_then(|snap| {
            self.store
                .snapshot_journal(&snap)
                .inspect_err(|e| eprintln!("xin: can't start the snapshot's journal: {e}"))
                .ok()
        });
        let mut live = self.live.borrow_mut();
        *live = None;
        if self.home != self.root {
            return;
        }
        let t = match version.graph.target(self.targets) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("xin: no result view: {e}");
                return;
            }
        };
        match Live::start(self.root, self.store, &t, carried) {
            Ok(l) => *live = Some(l),
            Err(e) => eprintln!("xin: can't start {}-live/: {e}", t.view),
        }
    }

    /// A version is done (or interrupted, or superseded): finish its snapshot (a build for reads
    /// has none), summarize.
    fn done(&self, version: &Version, eval: Evaluation) -> Result<(), Report<EvalError>> {
        let snap = version.snapshot;
        self.journal.borrow_mut().take();
        let lock_after = fs::read(self.root.join(LOCK)).ok();
        let store = self.store;
        self.drained.set(eval.drained);
        let program = match (&snap, self.rounds) {
            (Some(snap), Some(r)) => r.builds_for(snap, &version.graph),
            _ => None,
        };
        if eval.interrupted || eval.superseded {
            if let Some(snap) = &snap {
                xin_graph::snapshot::finish_with_view(
                    store,
                    snap,
                    lock_after.as_deref(),
                    &eval,
                    None,
                    program.as_ref(),
                )
                .pass()?;
            }
            if eval.interrupted {
                self.interrupted(snap.as_ref(), &eval);
            } else if !(self.how.quiet && eval.cancelled.is_empty()) {
                // The build for reads takes a version per batch of reads (D-139): quiet.
                superseded(snap.as_ref(), &eval);
            }
            return Ok(());
        }
        refresh_roots(store, self.attached, self.home, &version.graph);
        let view = match self.live.borrow_mut().take() {
            Some(l) => Some(
                l.finish(store, &eval)
                    .pass::<xin_store::StoreError>()
                    .pass()?,
            ),
            None => None,
        };
        if let Some(snap) = &snap {
            xin_graph::snapshot::finish_with_view(
                store,
                snap,
                lock_after.as_deref(),
                &eval,
                view.as_ref(),
                program.as_ref(),
            )
            .pass()?;
        }
        // The main build only: the program's builds (D-139) write no snapshot of their own.
        let removed = match self.rounds {
            Some(r) => r.remove_spent(&version.graph, &eval).unwrap_or_else(|e| {
                eprintln!(
                    "xin: {} couldn't remove the outputs of ephemeral jobs (`xin store gc` will): {e}",
                    style::warning()
                );
                Vec::new()
            }),
            None => Vec::new(),
        };
        for (name, t) in &eval.transfers {
            let resumed = if t.resumed > 0 {
                format!(", {} resumed", t.resumed)
            } else {
                String::new()
            };
            println!(
                "downloaded {} object(s), {} ({} transferred) from remote {name}{resumed}",
                t.objects,
                human(t.bytes),
                human(t.received)
            );
        }
        for (name, jobs) in &eval.unplaced {
            let jobs: Vec<&str> = jobs.iter().map(String::as_str).collect();
            eprintln!(
                "xin: {} store {name} can't be written to (read-only for us, or not open): the outputs of {} were downloaded into the project store instead",
                style::warning(),
                jobs.join(" ")
            );
        }
        for (name, m) in &eval.soft_misses {
            eprintln!("xin: remote {name} was down: {}", m.why);
            if !m.jobs.is_empty() {
                eprintln!(
                    "xin: decided without it (it may have had them): {}",
                    m.jobs.join(" ")
                );
            }
        }
        let failed_nodes = eval.nodes.iter().filter(|(_, s)| s.wrong()).count();
        self.failed_nodes.set(failed_nodes);
        let count = |f: fn(&Status) -> bool| eval.nodes.iter().filter(|(_, s)| f(s)).count();
        let waiting = count(|s| matches!(s, Status::Waiting { .. }));
        self.waiting.set(waiting);
        let (took, at) = self.status.version_done();
        if self.how.quiet && failed_nodes == 0 {
            return Ok(());
        }
        let skipped = count(|s| matches!(s, Status::Skipped { .. }));
        let held = count(|s| matches!(s, Status::Held { .. }));
        // The time of day only when watching: where a version ended, when scrolling back.
        let at = if self.how.watching { at } else { String::new() };
        let (mark, rest) = statusbar::summary(
            eval.nodes.len(),
            failed_nodes - skipped,
            skipped,
            waiting,
            held,
            Some((took, &at)),
        );
        let paint = |(text, sgr): (&str, Option<&str>)| match sgr {
            Some(sgr) => style::paint(style::Stream::Out, sgr, text),
            None => text.to_owned(),
        };
        let rest: String = rest.iter().map(|(t, c)| paint((t, *c))).collect();
        println!(
            "{} {}{rest}{}",
            style::header("--- graph done:"),
            paint(mark),
            snap_suffix(snap.as_ref())
        );
        if let Some(v) = &view {
            view_summary(v);
        }
        if !removed.is_empty() {
            let total: u64 = removed.iter().map(|(_, b)| b).sum();
            let jobs: Vec<&str> = removed.iter().map(|(id, _)| id.as_str()).collect();
            println!(
                "{}",
                style::quiet(&format!(
                    "removed the outputs of ephemeral {} ({}): what uses them is done",
                    jobs.join(" "),
                    human(total)
                ))
            );
        }
        if self.how.watching {
            println!("{}", style::quiet(watching_on()));
        }
        Ok(())
    }

    /// An interrupted version: how far it got, and what it left undone.
    fn interrupted(&self, snap: Option<&Snap>, eval: &Evaluation) {
        let open: Vec<&str> = eval
            .nodes
            .iter()
            .filter(|(_, s)| matches!(s, Status::Superseded { .. }))
            .map(|(id, _)| id.as_str())
            .collect();
        let failed_nodes = eval
            .nodes
            .iter()
            .filter(|(_, s)| s.wrong() && !matches!(s, Status::Superseded { .. }))
            .count();
        self.failed_nodes.set(failed_nodes);
        let what = if eval.drained {
            "stopped (x)"
        } else {
            "interrupted"
        };
        println!(
            "{}",
            style::header(&format!(
                "--- {what}: {} of {} node(s) done, {failed_nodes} failed, {} not done{}",
                eval.nodes.len() - open.len(),
                eval.nodes.len(),
                open.len(),
                snap_suffix(snap)
            ))
        );
        // What it interrupted: the running jobs it cancelled first, then what hadn't started.
        const SHOWN: usize = 20;
        let running = eval
            .cancelled
            .iter()
            .map(|id| format!("    {id}  (was running: cancelled)"));
        let waiting = open
            .iter()
            .filter(|id| !eval.cancelled.iter().any(|c| c == *id))
            .map(|id| format!("    {id}  (not started)"));
        let lines: Vec<String> = running.chain(waiting).collect();
        for l in lines.iter().take(SHOWN) {
            println!("{l}");
        }
        if lines.len() > SHOWN {
            println!(
                "    … and {} more{}",
                lines.len() - SHOWN,
                snap.map_or_else(String::new, |s| format!(
                    " (xin snapshot show {})",
                    crate::format::snap8(s)
                ))
            );
        }
        if eval.drained && self.how.watching {
            println!("{}", style::quiet(watching_on()));
        }
    }

    /// A job's line (D-78); `None` for a superseded one, which has none.
    fn line(&self, id: &str, st: &Status) -> Option<String> {
        let store = self.store;
        // A hit whose outputs aren't here (now) is known (D-146), also as it settles.
        let known;
        let st = match st {
            Status::Cached {
                ih,
                outputs,
                from,
                into,
            } if !outputs.values().all(|oh| store.available(oh)) => {
                known = Status::Known {
                    ih: *ih,
                    outputs: outputs.clone(),
                    from: from.clone(),
                    into: into.clone(),
                };
                &known
            }
            st => st,
        };
        Some(match st {
            Status::Ingested { oh, how } => status(
                "ingested",
                &format!(
                    "{id}  {}{}",
                    short(oh),
                    match how {
                        xin_store::Ingested::Cached => " (unchanged)".to_owned(),
                        xin_store::Ingested::Copied => String::new(),
                        xin_store::Ingested::Glued { from } => format!(" (from store {from})"),
                    }
                ),
            ),
            Status::Written { oh, new } => status(
                "written",
                &format!(
                    "{id}  {}{}",
                    short(oh),
                    if *new { "" } else { " (unchanged)" }
                ),
            ),
            Status::Referenced { oh, how } => status(
                "referenced",
                &format!(
                    "{id}  {}{}",
                    short(oh),
                    match how {
                        xin_store::Referenced::Unchanged => " (unchanged)",
                        xin_store::Referenced::Rehashed => " (re-read changed files; same content)",
                        xin_store::Referenced::Pinned => " (pinned in xin.lock)",
                    }
                ),
            ),
            Status::Resolved { path, how } => status("nix", &format!("{id}  {path} ({how:?})")),
            Status::Fetched {
                oh,
                how,
                pin,
                from,
                into,
                download,
                ..
            } => {
                let pinned_now = from.is_none() && *how == xin_sandbox::fetch::How::Pinned;
                let cached = *how == xin_sandbox::fetch::How::Cached;
                // Placed (D-43): where the download went.
                let placed = into
                    .as_ref()
                    .filter(|i| from.as_ref() != Some(*i))
                    .map(|s| format!(" into store {s}"))
                    .unwrap_or_default();
                let how = match (how, from) {
                    (_, Some(s)) if self.remotes.contains(s) => {
                        format!("from remote {s}{placed}")
                    }
                    (_, Some(s)) => format!("from store {s}"),
                    (xin_sandbox::fetch::How::Cached, None) => "in store".to_owned(),
                    (xin_sandbox::fetch::How::Downloaded, None) => format!("downloaded{placed}"),
                    (xin_sandbox::fetch::How::Pinned, None) => {
                        format!("downloaded{placed}, pinned in xin.lock")
                    }
                };
                // Like a build: how long it took; and what came over the wire (compressed, as
                // sent), how fast.
                let (took, rate) = match download {
                    Some(d) => (
                        format!("  {}", duration(d.wall)),
                        d.received
                            .map(|(bytes, t)| format!(", {}", crate::format::rate(bytes, t)))
                            .unwrap_or_default(),
                    ),
                    None => Default::default(),
                };
                // D-111: a git fetch without a commit was just frozen at one: say which, and how
                // to move on.
                let frozen = match self.current.borrow().nodes.get(id) {
                    Some(xin_graph::Node::Fetch {
                        spec: xin_sandbox::fetch::FetchSpec::Git { rev, .. },
                        ..
                    }) if pinned_now => {
                        let what = rev.as_ref().map_or_else(
                            || "the default branch's head now".to_owned(),
                            |r| format!("what {r} names now"),
                        );
                        format!(
                            "\ngit without a commit: pinned to {}, {what}; \"xin lock update {}\" takes the newest",
                            &pin[..pin.len().min(12)],
                            xin_graph::shell_word(id)
                        )
                    }
                    _ => String::new(),
                };
                // D-154: content that was already known (here, in another store, on a remote)
                // is `cached`, like a job's; `fetched` is a download from upstream.
                let label = if cached { "cached" } else { "fetched" };
                status(
                    label,
                    &format!(
                        "{id}  {}{took}{rate}  ({how}; {}){frozen}",
                        short(oh),
                        &pin[..pin.len().min(12)]
                    ),
                )
            }
            Status::Placed { into, .. } => status(
                "placed",
                &format!(
                    "{id}  (into store {})",
                    crate::store::locations::store_label(into)
                ),
            ),
            Status::Cached {
                from: None,
                outputs,
                ..
            } => status("cached", &format!("{id}  {}", outs(outputs))),
            Status::Cached {
                from: Some(s),
                outputs,
                ..
            } if self.remotes.contains(s) => status(
                "cached",
                &format!("{id}  {}  (on remote {s}, downloaded)", outs(outputs)),
            ),
            Status::Cached {
                from: Some(s),
                outputs,
                ..
            } => status(
                "cached",
                &format!("{id}  {}  (from store {s})", outs(outputs)),
            ),
            Status::Known { from, outputs, .. } => status(
                "known",
                &format!(
                    "{id}  {}  ({})",
                    outs(outputs),
                    match from {
                        Some(s) if self.remotes.contains(s) => format!("on remote {s}"),
                        Some(s) => format!("in store {s}, without its bytes"),
                        None => "its bytes collected".to_owned(),
                    }
                ),
            ),
            Status::Built {
                wall,
                claim,
                ih,
                into,
                outputs,
                again_for,
                ..
            } => {
                let conflict = match claim {
                    xin_store::ClaimOutcome::Conflict { .. } => format!(
                        "  CONFLICT: differs from an earlier build of ih {}",
                        short(ih)
                    ),
                    _ => String::new(),
                };
                let into = into
                    .as_ref()
                    .map(|s| format!("  (into store {s})"))
                    .unwrap_or_default();
                // An early cutoff as it happens: the job ran (its recipe is new) and gave what
                // it gave the last time, so what uses it stays cached.
                let same = match self.before.borrow_mut().outputs(id) {
                    // D-115, D-146: why a job that counted as known ran after all. Its
                    // outputs came out the same, or it would be a conflict.
                    _ if again_for.is_some() && conflict.is_empty() => {
                        let s = if outputs.len() == 1 { "" } else { "s" };
                        match again_for.as_deref() {
                            Some(by) if by != id => format!(
                                "  (its outputs weren't here, {by} needs them: same output{s} as before)"
                            ),
                            _ => format!("  (its outputs weren't here: same output{s} as before)"),
                        }
                    }
                    Some(prev) if conflict.is_empty() => {
                        let same: Vec<&str> = outputs
                            .iter()
                            .filter(|(n, oh)| prev.get(*n).is_some_and(|p| *p == oh.to_string()))
                            .map(|(n, _)| n.as_str())
                            .collect();
                        match (same.len(), outputs.len()) {
                            (0, _) => String::new(),
                            (k, n) if k == n && n == 1 => "  (same output as before)".to_owned(),
                            (k, n) if k == n => "  (same outputs as before)".to_owned(),
                            _ => format!("  (same as before: {})", same.join(", ")),
                        }
                    }
                    _ => String::new(),
                };
                let there = self
                    .ran_on(id)
                    .map(|w| format!("  (on {w})"))
                    .unwrap_or_default();
                // For the program: the ih, which finds this run when no snapshot has it (D-153).
                let ih = if self.for_program {
                    format!(" (ih_{})", short(ih))
                } else {
                    String::new()
                };
                status(
                    "built",
                    &format!(
                        "{id}{ih}  {}  {:.1}s{there}{into}{same}{conflict}",
                        outs(outputs),
                        wall.as_secs_f64()
                    ),
                )
            }
            Status::Failed {
                why,
                ih,
                kept,
                record,
                wall,
            } => self.failed(
                id,
                // Without a record it didn't get to run there, and the error says so.
                &match self.ran_on(id).filter(|_| record.is_some()) {
                    Some(w) => format!("{} (on {w})", why.trim_end()),
                    None => why.clone(),
                },
                ih.as_ref(),
                kept.as_deref(),
                record.as_deref(),
                *wall,
            ),
            Status::Blocked { ih } => status(
                "BLOCKED",
                &format!(
                    "{id}: conflicting realisations for ih {} (builds of the same inputs gave different outputs)",
                    short(ih)
                ),
            ),
            Status::Skipped { because } => {
                status("skipped", &format!("{id}{}: {because}", self.declared(id)))
            }
            // Only a check (`xin check`) runs a pinned netbuild or fetch again to compare.
            Status::Differs { .. } => status(
                "DIFFERS",
                &format!("{id}: the network gave other content than its pin"),
            ),
            Status::Held { by } if by.contains(id) => {
                status("held", &format!("{id}: its extern runs instead"))
            }
            Status::Held { by } => {
                let externs = self.held.borrow();
                let (theirs, waiting): (Vec<&str>, Vec<&str>) = by
                    .iter()
                    .map(String::as_str)
                    .partition(|j| externs.contains(*j));
                let runs = if theirs.len() == 1 { "runs" } else { "run" };
                let theirs = (!theirs.is_empty())
                    .then(|| format!("an extern {runs} in place of {}", theirs.join(", ")));
                let waiting =
                    (!waiting.is_empty()).then(|| format!("waits for {}", waiting.join(", ")));
                let why: Vec<String> = waiting.into_iter().chain(theirs).collect();
                status("held", &format!("{id}: {}", why.join("; ")))
            }
            Status::Waiting { ih, gone } => status(
                "waiting",
                &waiting_line(
                    &self.store.running().unwrap_or_default(),
                    id,
                    ih,
                    gone.as_ref(),
                ),
            ),
            Status::Superseded { .. } => return None,
            // Only a dry run (`xin build -n`, D-147) has these; it says them itself.
            Status::Planned { .. } | Status::Unknown { .. } => status(st.state(), id),
        })
    }

    /// The worker the job `id` ran on, if not here.
    fn ran_on(&self, id: &str) -> Option<&str> {
        let w = self.workers?;
        Some(w.sites[w.of(&self.current.borrow(), id)?].name())
    }

    /// The `FAILED` block of a job ([`failed_block`]), where the current graph declared it.
    fn failed(
        &self,
        id: &str,
        why: &str,
        ih: Option<&Ih>,
        kept: Option<&str>,
        record: Option<&str>,
        wall: std::time::Duration,
    ) -> String {
        let trace = self
            .current
            .borrow()
            .declared_stack(id)
            .map(|s| xin_graph::format::trace_lines(&s).join("\n"));
        failed_block(self.store, id, why, ih, kept, record, wall, trace)
    }

    /// ` (<where>)`: where the graph program declared a job, outermost call first.
    fn declared(&self, id: &str) -> String {
        self.current
            .borrow()
            .declared(id)
            .map(|d| format!(" ({d})"))
            .unwrap_or_default()
    }
}

/// The `FAILED` block of a job, as a build prints it and `xin snapshot failed` (D-174): the
/// error under the job id, how long it ran, where it was declared (`trace`, its lines), the end
/// of its stderr, its stdout, then where to look further. `ih`: what ran (without one nothing
/// ran: a nix node, an input that failed to resolve, and the error is all there is).
#[allow(clippy::too_many_arguments)]
pub(crate) fn failed_block(
    store: &Store,
    id: &str,
    why: &str,
    ih: Option<&Ih>,
    kept: Option<&str>,
    record: Option<&str>,
    wall: std::time::Duration,
    trace: Option<String>,
) -> String {
    let ran = ih.is_some();
    // D-78: each command in double quotes. They name the run by its ih, not the job id
    // (D-153): a job built for the program's reads before the program failed is in no
    // snapshot, and the job id would find an older run.
    let (q, head) = match ih {
        Some(ih) => {
            let at = format!("ih_{}", short(ih));
            (at.clone(), format!("{id} ({at})"))
        }
        None => (xin_graph::shell_word(id), id.to_owned()),
    };
    let mut b = Block::new("FAILED", &head);
    b.indented(why.trim_end());
    if ran {
        b.field("time-till-failure", &crate::format::duration(wall));
    }
    b.optional_field("trace", trace);
    let tail = |which| record.and_then(|r| log::log_tail(store, r, which, STDERR_TAIL));
    // The end of its stderr, which usually says what went wrong.
    match tail("stderr") {
        Some(t) if t.total == 0 => b.field("stderr", "(empty)"),
        Some(t) if t.lines.len() < t.total => {
            b.field(
                "stderr",
                &format!(
                    "last {} of {} lines; all: \"xin job log {q} --stderr\"",
                    t.lines.len(),
                    t.total
                ),
            );
            b.quoted(&t.lines);
        }
        Some(t) => {
            b.field("stderr", &format!("all {} line(s)", t.total));
            b.quoted(&t.lines);
        }
        None if ran => b.field("logs", &format!("\"xin job log {q}\"")),
        None => {}
    }
    match tail("stdout") {
        Some(t) if t.total == 0 => b.field("stdout", "(empty)"),
        Some(t) => b.field(
            "stdout",
            &format!("{} line(s): \"xin job log {q} --stdout\"", t.total),
        ),
        None => {}
    }
    // D-79: where its outputs are.
    b.optional_field("outputs", kept.map(|rel| job::kept_dir(store, rel)));
    if ran {
        b.field("script", &format!("\"xin job show {q}\""));
    }
    b.optional_field("inspect", kept.map(|_| format!("\"xin job enter {q}\"")));
    b.finish() + "\n"
}

/// `; snapshot <id>`, or nothing for a build for reads.
fn snap_suffix(snap: Option<&Snap>) -> String {
    snap.map_or_else(String::new, |s| {
        format!("; snapshot {}", crate::format::snap8(s))
    })
}

/// A superseded version (`xin watch`): what it carried over.
fn superseded(snap: Option<&Snap>, eval: &Evaluation) {
    let kept = eval
        .nodes
        .iter()
        .filter(|(_, s)| matches!(s, Status::Superseded { .. }))
        .count()
        - eval.cancelled.len();
    let cancelled = match eval.cancelled.as_slice() {
        [] => String::new(),
        c => format!("; cancelled: {}", c.join(" ")),
    };
    println!(
        "{}",
        style::header(&format!(
            "--- {} superseded ({kept} unfinished job(s) carried over{cancelled})",
            snap.map_or_else(
                || "version".to_owned(),
                |s| format!("snapshot {}", crate::format::snap8(s))
            )
        ))
    );
}

/// The result view of a finished version: how many entries, and what it left out.
fn view_summary(v: &xin_graph::results::ViewOutcome) {
    let name = v
        .dir
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if v.complete() {
        println!(
            "    {name}/: {} entr{}",
            v.linked,
            if v.linked == 1 { "y" } else { "ies" }
        );
    } else {
        println!(
            "    {name}/: {} of {} entries; left out:",
            v.linked,
            v.linked + v.missing.len()
        );
        const SHOWN: usize = 20;
        for (at, why) in v.missing.iter().take(SHOWN) {
            println!("      {at}: {why}");
        }
        if v.missing.len() > SHOWN {
            println!(
                "      … and {} more (xin snapshot show)",
                v.missing.len() - SHOWN
            );
        }
    }
}

/// The lock key whose first pin would give a job that settled as `st` a result (D-197, D-159): an
/// impure job that waits without a pin, or a netbuild that failed without one (then `ih` is its
/// recipe hash; that of any other job is no such key's).
pub(crate) fn unpinned_key(st: &Status) -> Option<xin_store::Lock> {
    let (kind, ih) = match st {
        Status::Waiting { ih, gone: None } => (JobKind::Impure, ih),
        Status::Failed { ih: Some(ih), .. } => (JobKind::Netbuild, ih),
        _ => return None,
    };
    Some(LockFile::key(&xin_graph::eval::output_key(kind, ih)))
}

/// A job state `xin build -q` leaves out (D-78): a cache hit, or a leaf that was already
/// there (unchanged, pinned, in the store).
fn unremarkable(st: &xin_graph::Status) -> bool {
    match st {
        Status::Cached { from, .. } => from.is_none(),
        Status::Known { .. } => true,
        Status::Ingested { how, .. } => matches!(how, xin_store::Ingested::Cached),
        Status::Written { new, .. } => !new,
        Status::Referenced { how, .. } => matches!(how, xin_store::Referenced::Unchanged),
        Status::Resolved { how, .. } => matches!(
            how,
            xin_sandbox::nix::How::Pinned | xin_sandbox::nix::How::Unchanged
        ),
        Status::Fetched { how, from, .. } => {
            from.is_none() && matches!(how, xin_sandbox::fetch::How::Cached)
        }
        _ => false,
    }
}

/// A line per fork host (D-91): when its prelude has run, or why its jobs run cold.
pub(crate) fn host_line(e: &xin_graph::hosts::HostEvent) {
    let cpus = if e.cpus > 1 {
        format!(" ({} cpus)", e.cpus)
    } else {
        String::new()
    };
    let line = match &e.what {
        xin_graph::hosts::HostWhat::Started(after) => status(
            "host",
            &format!("{}{cpus}  started in {:.1}s", e.id, after.as_secs_f64()),
        ),
        xin_graph::hosts::HostWhat::Unusable { why, stderr } => {
            let mut b = Block::new(
                "host",
                &format!("{}{cpus}  NOT USED: {why}; its jobs run cold", e.id),
            );
            b.indented(stderr);
            b.finish()
        }
    };
    println!("{}", style::status(&line));
}

/// A lock that a panic elsewhere doesn't poison for us: what it guards stays usable.
fn guard<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// `xin build -q` leaves out what was already there, never what did something (D-78).
    #[test]
    fn quiet_leaves_out() {
        let ih = xin_store::Ih::new(xin_store::Digest::of(b"x"));
        let cached = |from: Option<&str>| Status::Cached {
            ih,
            outputs: Default::default(),
            from: from.map(str::to_owned),
            into: None,
        };
        assert!(unremarkable(&cached(None)));
        assert!(!unremarkable(&cached(Some("shared"))));
        assert!(!unremarkable(&Status::Failed {
            why: "x".into(),
            ih: None,
            record: None,
            kept: None,
            wall: Duration::from_secs(0)
        }));
        assert!(!unremarkable(&Status::Skipped {
            because: "x".into()
        }));
        assert!(!unremarkable(&Status::Blocked { ih }));
    }

    /// …for each kind of leaf: unchanged, or something happened.
    #[test]
    fn quiet_leaves_out_unchanged_leaves() {
        use xin_sandbox::{fetch, nix};
        use xin_store::{Ingested, Referenced};
        let ih = xin_store::Ih::new(xin_store::Digest::of(b"x"));
        let oh = Oh::new(xin_store::Digest::of(b"y"));

        let ingested = |how| unremarkable(&Status::Ingested { oh, how });
        assert!(ingested(Ingested::Cached));
        assert!(!ingested(Ingested::Copied));
        assert!(!ingested(Ingested::Glued { from: "lab".into() }));

        let written = |new| unremarkable(&Status::Written { oh, new });
        assert!(written(false) && !written(true));

        let referenced = |how| unremarkable(&Status::Referenced { oh, how });
        assert!(referenced(Referenced::Unchanged));
        assert!(!referenced(Referenced::Rehashed) && !referenced(Referenced::Pinned));

        let fetched = |how, from: Option<&str>| {
            unremarkable(&Status::Fetched {
                oh,
                ih,
                how,
                pin: "p".into(),
                from: from.map(str::to_owned),
                into: None,
                download: None,
            })
        };
        assert!(fetched(fetch::How::Cached, None));
        assert!(!fetched(fetch::How::Cached, Some("lab")));
        assert!(!fetched(fetch::How::Downloaded, None));
        assert!(!fetched(fetch::How::Pinned, None));

        let path =
            xin_store::NixPath::new("/nix/store/00000000000000000000000000000000-x").unwrap();
        let resolved = |how| {
            unremarkable(&Status::Resolved {
                path: path.clone(),
                how,
            })
        };
        assert!(resolved(nix::How::Pinned) && resolved(nix::How::Unchanged));
        assert!(unremarkable(&Status::Known {
            ih,
            outputs: Default::default(),
            from: None,
            into: None
        }));
    }

    #[test]
    fn stores_and_remotes_tell_evaluations_apart() {
        let graph = |stores: &str| {
            xin_graph::parse(&format!(r#"{{"xin": 1, {stores} "nodes": {{}}}}"#)).unwrap()
        };
        let none = stores_of(&graph(""));
        assert_eq!(none, stores_of(&graph(r#""exports": {},"#)));
        let lab = stores_of(&graph(r#""stores": [{"name": "lab", "path": "/lab"}],"#));
        let moved = stores_of(&graph(r#""stores": [{"name": "lab", "path": "/l"}],"#));
        assert!(none != lab && lab != moved);
    }

    #[test]
    fn a_snapshot_is_named_if_there_is_one() {
        assert_eq!(snap_suffix(None), "");
        let snap = Snap::new(xin_store::Digest::of(b"x"));
        assert_eq!(
            snap_suffix(Some(&snap)),
            format!("; snapshot {}", crate::format::snap8(&snap))
        );
    }
}
