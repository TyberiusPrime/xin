//! The graph program (D-74) as the CLI runs it: what its reads need is built in this process
//! (D-126, D-139; `xin eval`: `xin build`s of ours), its output and messages go to the terminal; and [`load`], the graph of `xin build` and
//! `xin watch`, from the program or the graph file.

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_store::{Pass, Report, passed};

use crate::context::Ctx;
use crate::{build, err, error, interrupt, style, watch};

/// What the graph program needs from the CLI (D-74, D-77): its editors' build, evaluated here
/// (D-126) or, without `rounds`, a `xin build -f <graph> xin-editor`, a child of ours, in our
/// cgroup scope; its output, marked; xin's messages about it, coloured. Its reads are built by
/// [`ReadBuilds`] (D-139).
struct ProgramHost<'a> {
    builds: &'a Builds<'a>,
    /// The files the program read, as it said when it ended.
    loaded: xin_py::MadeFrom,
    /// `xin build --profile` (D-131): the project root, where the statistics go.
    profile: Option<PathBuf>,
    /// How long the program waited for answers to its reads, if it asked for a build.
    waited: Option<Duration>,
    /// The programs that nest this one (D-205), outermost first, and itself: canonical.
    chain: Vec<PathBuf>,
}

impl ProgramHost<'_> {
    /// The own store of the nested project in `root`, unless it is ours.
    fn own_store(&self, root: &Path) -> Option<PathBuf> {
        let own = root.join(".xin/store");
        if !own.join(xin_store::store::HEADER).exists() {
            return None;
        }
        let ours = match (&self.builds.rounds, &self.builds.store) {
            (Some(r), _) => r.store().root().to_owned(),
            (None, Some(given)) => given.clone(),
            (None, None) => self.builds.root.join(".xin/store"),
        };
        let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        (real(&own) != real(&ours)).then_some(own)
    }
}

/// How the program's builds run: in this process with `rounds` (D-126), else as children.
struct Builds<'a> {
    store: Option<PathBuf>,
    /// Stops this run (`xin watch`, D-110): its children are registered there.
    stopper: Option<Arc<watch::Stopper>>,
    /// The build's setup, to evaluate builds in this process (D-126).
    rounds: Option<&'a build::Rounds<'a>>,
    /// The project root.
    root: PathBuf,
    /// The project that nests this one (D-205), whose store a child `xin build` uses.
    outer: Option<PathBuf>,
}

impl Builds<'_> {
    /// The run's stop: the stopper's, or Ctrl-C.
    fn stop(&self) -> &AtomicBool {
        match &self.stopper {
            Some(s) => s.flag(),
            None => &interrupt::INTERRUPTED,
        }
    }

    /// Build `export` of the graph file `graph`: in this process with `rounds` (D-126), else
    /// `xin build -f <graph> <export>`, a child of ours, ended once `halt` is set. Quiet
    /// (D-78): a build whose jobs are all cached says nothing.
    fn build_export(
        &self,
        graph: &Path,
        export: &str,
        halt: Option<&AtomicBool>,
    ) -> Result<(), String> {
        if let Some(r) = self.rounds {
            return r.build(graph, export, self.stop());
        }
        let exe = std::env::current_exe().map_err(|e| format!("can't find xin itself: {e}"))?;
        let mut cmd = Command::new(exe);
        if let Some(s) = &self.store {
            cmd.arg("--store").arg(s);
        } else if let Some(outer) = &self.outer {
            let ours = Ctx::new(None)
                .project_store(outer)
                .map_err(|e| e.to_string())?;
            cmd.arg("--store").arg(ours.root());
        }
        // Our status line stays ours: the child's output scrolls above it.
        cmd.args([
            "--color",
            style::child_arg(),
            "--no-status",
            "build",
            "--quiet",
            "-f",
        ])
        .arg(graph)
        .arg(export);
        // It ends with us: as a stop does, a SIGTERM (D-110). (The signal comes when the thread
        // that started it ends: this one, which waits for it.)
        // SAFETY: prctl(2) is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("can't run xin build: {e}"))?;
        if let Some(s) = &self.stopper {
            s.started(child.id(), libc::SIGTERM);
        }
        let mut halted = false;
        let st = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {}
                Err(e) => break Err(e),
            }
            if !halted && halt.is_some_and(|h| h.load(Ordering::SeqCst)) {
                halted = true;
                // SAFETY: a signal to our own child, which we haven't waited for yet.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if let Some(s) = &self.stopper {
            s.ended(child.id());
            if s.asked() {
                return Err("stopped".into());
            }
        }
        match st {
            Ok(_) if halted => Err("stopped".into()),
            Ok(st) if st.success() => Ok(()),
            Ok(_) => Err("xin build failed (see above)".into()),
            Err(e) => Err(format!("can't wait for xin build: {e}")),
        }
    }

    /// `xin eval`'s build for reads: each graph a child `xin build` of the export so far, one
    /// after the other; its jobs are done when it ends, and found in its view.
    fn children(
        &self,
        versions: mpsc::Receiver<String>,
        settled: &dyn Fn(&str, xin_py::Settled),
        halt: &AtomicBool,
    ) -> Result<(), String> {
        let file = self.root.join(xin_py::IFD_GRAPH);
        while let Ok(text) = versions.recv() {
            let text = versions.try_iter().last().unwrap_or(text);
            if halt.load(Ordering::SeqCst) {
                break;
            }
            fs::write(&file, &text).map_err(|e| e.to_string())?;
            let r = self.build_export(&file, xin_py::IFD_EXPORT, Some(halt));
            if halt.load(Ordering::SeqCst) {
                break;
            }
            let g = xin_graph::parse(&text).map_err(|e| format!("the graph for reads: {e}"))?;
            let export = g
                .target(&[xin_py::IFD_EXPORT.to_owned()])
                .map_err(|e| e.to_string())?;
            let view = self.root.join(xin_py::IFD_VIEW);
            let mut jobs: BTreeMap<&str, BTreeMap<String, Result<PathBuf, String>>> =
                BTreeMap::new();
            for leaf in &export.leaves {
                let p = fs::canonicalize(view.join(&leaf.at)).map_err(|e| e.to_string());
                jobs.entry(&leaf.job)
                    .or_default()
                    .insert(leaf.output.clone(), p);
            }
            for (job, paths) in jobs {
                if paths.values().all(Result::is_ok) {
                    settled(job, Ok(xin_py::Outputs { paths, all: false }));
                } else {
                    let why = match &r {
                        Err(why) => why.clone(),
                        Ok(()) => "isn't in the build's view".to_owned(),
                    };
                    settled(job, Err(why));
                }
            }
        }
        Ok(())
    }
}

/// Builds what the program's reads need (D-139): in this process with `rounds`, one evaluation
/// that takes each batch of reads as a new version; else a child `xin build` per batch.
struct ReadBuilds<'a>(&'a Builds<'a>);

impl xin_py::Ifd for ReadBuilds<'_> {
    fn build(
        &self,
        versions: mpsc::Receiver<String>,
        settled: &dyn Fn(&str, xin_py::Settled),
        halt: &AtomicBool,
    ) -> Result<(), String> {
        match self.0.rounds {
            Some(r) => r.serve_reads(versions, settled, halt, self.0.stop()),
            None => self.0.children(versions, settled, halt),
        }
    }
}

impl xin_py::Host for ProgramHost<'_> {
    fn ifd_asked(&mut self, jobs: &[&str]) {
        println!(
            "{}",
            style::header(&format!("--- IFD: building {}", jobs.join(", ")))
        );
    }

    fn ifd_waited(&mut self, waited: Duration) {
        self.waited = Some(waited);
    }

    fn editor(&mut self, jobs: &[&str], graph: &Path) -> Result<(), String> {
        println!(
            "{}",
            style::header(&format!("--- for editors: building {}", jobs.join(", ")))
        );
        self.builds
            .build_export(graph, xin_py::editor::EDITOR_EXPORT, None)
    }

    fn nest(&mut self, id: &str, program: &Path, shown: &str) -> xin_py::Nested {
        let root = program.parent().expect("a file has a parent").to_owned();
        if let Some(i) = self.chain.iter().position(|p| p == program) {
            let through: Vec<String> = self.chain[i..]
                .iter()
                .chain([&program.to_owned()])
                .map(|p| p.display().to_string())
                .collect();
            return xin_py::Nested::failed(format!(
                "a project can't be nested in itself: {}",
                through.join(" → ")
            ));
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => return xin_py::Nested::failed(format!("can't find xin itself: {e}")),
        };
        let own = self.own_store(&root);
        // Its builds for reads: into our store, with its paths and its lock.
        let rounds = self
            .builds
            .rounds
            .map(|r| r.nested(root.clone(), own.clone()));
        let builds = Builds {
            store: self.builds.store.clone(),
            stopper: self.builds.stopper.clone(),
            rounds: rounds.as_ref(),
            root,
            outer: own.is_none().then(|| {
                let b = self.builds;
                b.outer.as_ref().unwrap_or(&b.root).clone()
            }),
        };
        let mut host = ProgramHost {
            builds: &builds,
            loaded: xin_py::MadeFrom::new(),
            profile: None,
            waited: None,
            chain: [&self.chain[..], &[program.to_owned()]].concat(),
        };
        let mut nested =
            xin_py::evaluate_nested(program, &exe, &mut host, &ReadBuilds(&builds), shown);
        if let (Some(ours), Some(its)) = (self.builds.rounds, &rounds) {
            ours.take_builds_of(id, its);
        }
        nested.store = own;
        nested
    }

    fn note(&mut self, text: &str) {
        println!("{text}");
    }

    fn output(&mut self, line: &str, _stderr: bool) {
        eprintln!("{}", style::program_line(line));
    }

    fn message(&mut self, level: xin_py::Level, text: &str) {
        eprintln!("{}", style::message(level, text));
    }

    fn loaded(&mut self, files: &xin_py::MadeFrom) {
        self.loaded = files.clone();
    }

    fn profile(&self) -> bool {
        self.profile.is_some()
    }

    fn profiled(&mut self, report: &str, pstats: &[u8]) {
        print!("{report}");
        let Some(root) = &self.profile else { return };
        let file = root.join(PROFILE);
        match fs::write(&file, pstats) {
            Ok(()) => println!(
                "{}",
                style::quiet(&format!(
                    "    statistics: {} (pstats; e.g. snakeviz)",
                    file.strip_prefix(root).unwrap_or(&file).display()
                ))
            ),
            Err(e) => eprintln!("xin: can't write the profile: {e}"),
        }
    }

    fn child(&mut self, pid: u32, running: bool) {
        if let Some(s) = &self.builds.stopper {
            if running {
                s.started(pid, libc::SIGKILL)
            } else {
                s.ended(pid)
            }
        }
    }
}

/// Run the graph program at `program`, writing its graph next to it (D-74).
pub(crate) fn run_program(
    program: &Path,
    store: Option<&Path>,
    profile: bool,
) -> Result<xin_py::Evaluation, Report<xin_py::PyError>> {
    run_program_loaded(program, store, None, None, profile).0
}

/// [`run_program`], and the files it read (also when it failed; at least the program), with
/// their fingerprints from before they were read (D-109).
/// `stopper` can stop it (D-110). With `rounds`, its builds for reads are evaluated in this process (D-139).
/// `profile`: under Python's profiler (D-131).
pub(crate) fn run_program_loaded(
    program: &Path,
    store: Option<&Path>,
    stopper: Option<Arc<watch::Stopper>>,
    rounds: Option<&build::Rounds>,
    profile: bool,
) -> (
    Result<xin_py::Evaluation, Report<xin_py::PyError>>,
    xin_py::MadeFrom,
) {
    let fp = xin_py::fingerprint(program);
    let root = fs::canonicalize(program)
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
        .unwrap_or_else(|| PathBuf::from("."));
    let builds = Builds {
        store: store.map(Path::to_owned),
        stopper,
        rounds,
        root: root.clone(),
        outer: None,
    };
    let mut host = ProgramHost {
        builds: &builds,
        loaded: xin_py::MadeFrom::new(),
        profile: profile.then_some(root),
        waited: None,
        chain: fs::canonicalize(program).into_iter().collect(),
    };
    let start = Instant::now();
    let r = std::env::current_exe()
        .pass()
        .and_then(|exe| xin_py::evaluate(program, &exe, &mut host, &ReadBuilds(&builds)));
    // The end of the builds for reads, set off from what follows: the build itself (D-155).
    if let Some(waited) = host.waited {
        println!();
        println!(
            "{}",
            style::header(&format!(
                "--- IFD done: waited {:.2}s for reads, of {:.2}s for the program",
                waited.as_secs_f64(),
                start.elapsed().as_secs_f64()
            ))
        );
    }
    let mut loaded = host.loaded;
    if loaded.is_empty() {
        loaded.insert(
            fs::canonicalize(program).unwrap_or_else(|_| program.to_owned()),
            fp,
        );
    }
    if let Some(root) = program.parent() {
        remove_old_own_views(if root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            root
        });
    }
    (r, loaded)
}

/// The views of xin's own exports from before D-112, in the project root: their links go, and
/// the directories that leaves empty.
fn remove_old_own_views(root: &Path) {
    for export in xin_graph::format::OWN_EXPORTS {
        for suffix in ["", "-live", "-partial"] {
            let dir = root.join(format!(
                "{}-{export}{suffix}",
                xin_graph::results::RESULTS_DIR
            ));
            if dir.is_dir()
                && let Err(e) = xin_graph::results::remove_view(&dir)
            {
                eprintln!("xin: can't remove the old view {}: {e}", dir.display());
            }
        }
    }
}

/// Where `xin build --profile` writes the program's statistics, under the project root (D-131).
const PROFILE: &str = ".xin/profile.pstats";

/// A graph read for `xin build` and `xin watch`: from the program, or the graph file.
pub(crate) struct Loaded {
    /// The graph file.
    pub file: PathBuf,
    pub text: String,
    /// The files the program was made from (none for a graph file).
    pub made_from: xin_py::MadeFrom,
    /// What the program's run depended on of the sources (D-206).
    pub relied: xin_py::Relied,
    pub graph: xin_graph::Graph,
    pub target: xin_graph::Target,
}

impl Loaded {
    /// It was read, but can't be built (a store it declares doesn't open).
    pub fn unusable(self, error: xin_store::Report<crate::error::CliError>) -> NotLoaded {
        let watch = if self.made_from.is_empty() {
            let fp = xin_py::fingerprint(&self.file);
            xin_py::MadeFrom::from([(self.file, fp)])
        } else {
            self.made_from
        };
        NotLoaded { error, watch }
    }
}

/// Why a graph couldn't be read, and the files to watch for a fix.
pub(crate) struct NotLoaded {
    pub error: xin_store::Report<crate::error::CliError>,
    /// With their fingerprints from before they were read (D-109).
    pub watch: xin_py::MadeFrom,
}

impl NotLoaded {
    /// Say why (unless the graph program's error was shown already).
    pub fn report(&self) {
        if !matches!(
            self.error.downcast_ref::<xin_py::PyError>(),
            Some(xin_py::PyError::Reported(_))
        ) {
            eprintln!("{} {}", style::xin_error(), self.error);
            error::print_trace(&self.error);
        }
    }
}

/// Run the program (if `program`), read the graph file `file` and find `targets` in it.
pub(crate) fn load(
    program: Option<&Path>,
    file: &Path,
    store: Option<&Path>,
    targets: &[String],
    rounds: Option<&build::Rounds>,
    profile: bool,
) -> Result<Loaded, NotLoaded> {
    let fail =
        |error: xin_store::Report<crate::error::CliError>, watch: &xin_py::MadeFrom| NotLoaded {
            error,
            watch: watch.clone(),
        };
    let (file, text, made_from, relied) = match program {
        Some(p) => {
            let (r, loaded) = run_program_loaded(p, store, None, rounds, profile);
            let ev = r.map_err(|e| fail(passed(e), &loaded))?;
            let file = fs::canonicalize(p)
                .map_err(|e| fail(passed(e), &loaded))?
                .with_file_name("xin.json");
            (file, ev.text, ev.made_from, ev.relied)
        }
        None => {
            let read = xin_py::MadeFrom::from([(file.to_owned(), xin_py::fingerprint(file))]);
            let text = fs::read_to_string(file).map_err(|e| fail(passed(e), &read))?;
            (
                file.to_owned(),
                text,
                xin_py::MadeFrom::new(),
                xin_py::Relied::default(),
            )
        }
    };
    let watch = if made_from.is_empty() {
        xin_py::MadeFrom::from([(file.clone(), xin_py::fingerprint(&file))])
    } else {
        made_from.clone()
    };
    let graph =
        xin_graph::parse(&text).map_err(|e| fail(err!("{}: {e}", file.display()), &watch))?;
    // What this build targets (D-61): checked before anything runs.
    let target = graph
        .target(targets)
        .map_err(|e| fail(err!("{}: {e}", file.display()), &watch))?;
    Ok(Loaded {
        file,
        text,
        made_from,
        relied,
        graph,
        target,
    })
}
