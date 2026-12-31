//! `xin watch` (D-53): watch the graph file and the sources of ingest nodes (and of Nix
//! nodes with a flake in the project) with inotify; each change is a new version of the
//! graph, with its snapshot written at once. inotify only says *that* something may have
//! changed: whether it did is decided by comparing the file and the sources' fingerprints.
//! With a graph program (D-74), the program is run again when a file it was made from or a
//! source it depended on changed (D-206), and the graph file is what it wrote.
//! `xin.lock` is a source too (D-108): the jobs whose pins are gone or different are
//! evaluated anew (and the program is run again if what it read needs one of them, D-207).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_graph::eval::{Version, Watch};
use xin_graph::format::{RemoteDecl, StoreDecl};
use xin_graph::{Graph, Node};
use xin_store::{Digest, Store};

use crate::externs::Externs;
use crate::statusbar::Status;

/// How often `stop` is checked while nothing happens.
const TICK: Duration = Duration::from_millis(100);
/// Events are collected until this long has been quiet (an editor's or generator's burst of
/// writes is one change).
const SETTLE: Duration = Duration::from_millis(200);
/// …but no longer than this.
const SETTLE_MAX: Duration = Duration::from_secs(2);

/// The graph program behind the graph file, and the files it was made from.
pub struct Program {
    path: PathBuf,
    /// `--store`, for its builds for reads.
    store: Option<PathBuf>,
    /// The files the last run was made from, with their fingerprints from before it read
    /// them (D-109): an edit saved while it ran is a change.
    made_from: xin_py::MadeFrom,
    /// What the last run depended on of the sources (D-206). `None`: it failed, so any change
    /// of a source runs the program again.
    relied: Option<xin_py::Relied>,
}

impl Program {
    pub fn new(
        path: PathBuf,
        store: Option<PathBuf>,
        made_from: &xin_py::MadeFrom,
        relied: &xin_py::Relied,
    ) -> Self {
        Program {
            path,
            store,
            made_from: made_from.clone(),
            relied: Some(relied.clone()),
        }
    }

    fn remember(&mut self, files: xin_py::MadeFrom, relied: Option<xin_py::Relied>) {
        self.made_from = files;
        self.relied = relied;
    }

    /// The first file the last run was made from that changed since, or source that became a
    /// directory or a file, or went.
    fn changed(&self) -> Option<&Path> {
        self.made_from
            .iter()
            .find(|(f, fp)| xin_py::fingerprint(f) != **fp)
            .map(|(f, _)| f.as_path())
            .or_else(|| self.relied.as_ref()?.changed())
    }

    /// Those of the `changed` jobs (whose source or pin changed; ids of `graph`) that the last
    /// run depended on: what it read, or what a job it read needs (D-206, D-207). All of them
    /// if that isn't known.
    fn depends_on(&self, graph: &Graph, mut changed: Vec<String>) -> Vec<String> {
        let Some(relied) = &self.relied else {
            return changed;
        };
        let read: Vec<String> = relied.jobs.iter().cloned().collect();
        // An error: a job it read isn't in the graph.
        if let Ok(needed) = xin_graph::topo_order(graph, Some(&read)) {
            changed.retain(|id| needed.contains(id));
        }
        changed
    }
}

pub struct FileWatch<'a> {
    pub file: PathBuf,
    program: Option<Program>,
    pub root: PathBuf,
    pub store: &'a Store,
    pub targets: Vec<String>,
    /// The graph file the current version was made from.
    text: String,
    /// The graph file as last read (also when it didn't parse: reported once).
    seen: String,
    /// Per watched node: its source's fingerprint (`None`: missing or unreadable).
    sources: BTreeMap<String, Option<Digest>>,
    inotify: Inotify,
    /// Something may have changed since the last look.
    dirty: bool,
    /// What goes on, for the status line; whether jobs still run.
    status: Status,
    /// This look printed something already (after its blank line).
    began: bool,
    /// `xin.lock`'s pins as last read (D-108).
    pins: Pins,
    /// The jobs whose pins went or changed since the last version.
    lock_jobs: BTreeSet<String>,
    /// First pins taken as a change already ([`Self::first_pins`]).
    taken: BTreeMap<(String, xin_store::Lock), xin_store::Value>,
    /// Why `xin.lock` didn't load, as last reported.
    lock_error: Option<String>,
    /// The externs of this watch (D-208), and the jobs they held in the last version.
    externs: Externs,
    held: BTreeSet<String>,
    /// To build for the program's reads in this process (D-126, D-139).
    rounds: Option<&'a crate::build::Rounds<'a>>,
    /// The stores and remotes of the first version: those that are open (D-53).
    opened: Declared,
}

/// The stores and remotes a graph declares.
#[derive(PartialEq, Eq)]
struct Declared {
    stores: Vec<StoreDecl>,
    remotes: Vec<RemoteDecl>,
}

impl Declared {
    fn of(graph: &Graph) -> Self {
        Declared {
            stores: graph.stores.clone(),
            remotes: graph.remotes.clone(),
        }
    }
}

/// The pins of the project's lock file, and of those of nested projects (D-205): folder (ours:
/// `""`) and key → pin and the jobs that use it.
type Pins = BTreeMap<(String, xin_store::Lock), (xin_store::Value, BTreeSet<String>)>;

fn read_pins(root: &Path, graph: Option<&Graph>) -> Result<Pins, String> {
    // Folder → its jobs' ids there → here (more than one if it is nested twice).
    let mut nested: BTreeMap<&str, BTreeMap<&str, BTreeSet<&String>>> = BTreeMap::new();
    for (id, n) in graph.into_iter().flat_map(|g| &g.nested) {
        let jobs = nested.entry(&n.project).or_default();
        jobs.entry(&n.job).or_default().insert(id);
    }
    let mut pins = Pins::new();
    for (folder, jobs) in [("", None)]
        .into_iter()
        .chain(nested.iter().map(|(f, jobs)| (*f, Some(jobs))))
    {
        let l = xin_store::LockFile::load(&root.join(folder).join("xin.lock"))
            .map_err(|e| e.to_string())?;
        for (k, e) in l.entries() {
            let used_by = match jobs {
                None => e.used_by.clone(),
                Some(jobs) => {
                    let ours = e.used_by.iter().filter_map(|j| jobs.get(j.as_str()));
                    ours.flatten().map(|id| (*id).clone()).collect()
                }
            };
            pins.insert((folder.to_owned(), *k), (e.pin.clone(), used_by));
        }
    }
    Ok(pins)
}

/// The jobs whose pins are in `before` but gone from `now`, or different there. New pins
/// change nothing: xin's own saves, a build for reads' (D-108). But see
/// [`FileWatch::first_pins`].
fn lock_changes(before: &Pins, now: &Pins) -> BTreeSet<String> {
    before
        .iter()
        .filter(|(k, (pin, _))| now.get(*k).is_none_or(|(p, _)| p != pin))
        .flat_map(|(_, (_, jobs))| jobs.iter().cloned())
        .collect()
}

impl<'a> FileWatch<'a> {
    /// Watch from this state on: `text` is what the first version was made from.
    pub fn new(
        file: PathBuf,
        root: PathBuf,
        store: &'a Store,
        targets: Vec<String>,
        text: String,
        graph: &Graph,
        program: Option<Program>,
    ) -> io::Result<Self> {
        let sources = fingerprints(&root, graph);
        let pins = read_pins(&root, Some(graph)).unwrap_or_default();
        let mut w = FileWatch {
            file,
            program,
            root,
            store,
            targets,
            seen: text.clone(),
            text,
            sources,
            inotify: Inotify::new()?,
            // What changed between reading the graph and setting up the watches is found
            // by the first look.
            dirty: true,
            status: Status::default(),
            began: false,
            pins,
            lock_jobs: BTreeSet::new(),
            taken: BTreeMap::new(),
            lock_error: None,
            externs: Externs::default(),
            held: BTreeSet::new(),
            rounds: None,
            opened: Declared::of(graph),
        };
        w.watch(graph)?;
        Ok(w)
    }

    /// Tell `status` what the watcher does, and ask it whether jobs run.
    pub fn reporting_to(mut self, status: Status) -> Self {
        self.status = status;
        self
    }

    /// Build for the program's reads in this process, with `rounds` (D-126, D-139).
    pub fn with_rounds(mut self, rounds: &'a crate::build::Rounds<'a>) -> Self {
        self.rounds = Some(rounds);
        self
    }

    /// The externs, whose starts and ends are new versions too (D-208), and the jobs they hold in
    /// the first one.
    pub fn with_externs(mut self, externs: Externs, held: BTreeSet<String>) -> Self {
        self.externs = externs;
        self.held = held;
        self
    }

    /// Whether an extern was started or ended since the last version. Not once xin only finishes
    /// what runs, to end (`x` and `q`): a new version would start more.
    fn toggled(&self) -> bool {
        let set = |f: &AtomicBool| f.load(Ordering::SeqCst);
        self.externs.held() != self.held
            && !(set(&crate::interrupt::EXIT) && set(&crate::interrupt::DRAIN))
    }

    /// The pins that give a job a result it had none for in the current version (D-197): of an
    /// impure job that waits, or a netbuild that failed (`xin lock adopt`). Each once, with the
    /// jobs it is for (the pin may not name them: adopted by its `ih_…`).
    fn first_pins(
        &self,
    ) -> Vec<(
        (String, xin_store::Lock),
        xin_store::Value,
        BTreeSet<String>,
    )> {
        let mut unpinned = self.status.unpinned();
        unpinned.extend(self.rounds.iter().flat_map(|r| r.unpinned()));
        if unpinned.is_empty() {
            return vec![];
        }
        let mut first = vec![];
        for (k, (pin, named)) in &self.pins {
            let jobs = unpinned.iter().filter(|(key, _)| *key == k.1);
            let mut jobs: BTreeSet<String> = jobs.map(|(_, id)| id.clone()).collect();
            if !jobs.is_empty() && self.taken.get(k) != Some(pin) {
                jobs.extend(named.iter().cloned());
                first.push((k.clone(), pin.clone(), jobs));
            }
        }
        first
    }

    /// Watch the directories that hold the graph file and the sources (all of a source
    /// tree's directories: inotify isn't recursive). Adding a watch again is a no-op, so this
    /// is redone after every look, to cover new directories and sources.
    fn watch(&mut self, graph: &Graph) -> io::Result<()> {
        let mut dirs = BTreeSet::new();
        file_dirs(&self.file, &mut dirs);
        for f in self.program.iter().flat_map(|p| p.made_from.keys()) {
            file_dirs(f, &mut dirs);
        }
        for n in graph.nested.values() {
            file_dirs(&self.root.join(&n.project).join("xin.lock"), &mut dirs);
        }
        for path in declared_paths(&self.root, graph).into_values() {
            let path = link_dirs(&path, &mut dirs);
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => tree_dirs(&path, &mut dirs),
                // A file is watched through its directory: editors replace files by renaming.
                _ => {
                    dirs.insert(existing_dir(&path));
                }
            }
        }
        for d in &dirs {
            self.inotify.add(d)?;
        }
        Ok(())
    }

    /// Wait for inotify events (until a quiet [`SETTLE`]), an extern's start or end, or a
    /// first pin, checking `stop`. False if stopped.
    fn wait(&mut self, stop: &AtomicBool) -> io::Result<bool> {
        while !self.dirty {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            // A pin seen before the job without it had settled.
            if self.toggled() || !self.first_pins().is_empty() {
                return Ok(true);
            }
            self.dirty = self.inotify.wait(TICK)?;
        }
        self.status
            .phase(Some("change seen: checking what changed".into()));
        let start = Instant::now();
        while start.elapsed() < SETTLE_MAX && self.inotify.wait(SETTLE)? {}
        self.dirty = false;
        Ok(true)
    }

    /// Before the first line a look prints: a blank line, so that each run the watcher
    /// starts stands apart.
    fn begin(&mut self) {
        if !self.began {
            println!();
            self.began = true;
        }
    }

    /// After a failed run of the program or a graph file that doesn't parse: what happens now.
    fn meanwhile(&self) -> &'static str {
        if self.status.busy() {
            "the previous version's jobs keep running"
        } else {
            "nothing runs until the next change"
        }
    }

    /// One look: a new version if something changed (and the graph is usable).
    fn poll(&mut self) -> Option<Version> {
        self.began = false;
        let v = self.look().or_else(|| self.held_anew());
        // A file the program read changed while it ran, perhaps where no watch saw it yet
        // (a source it read for the first time): look again at once (D-117).
        if self.program.as_ref().is_some_and(|p| p.changed().is_some()) {
            self.dirty = true;
        }
        self.status.phase(None);
        v
    }

    /// Read `xin.lock`, and those of nested projects (D-205): whose pins changed since the last
    /// time. False if one doesn't load (said once).
    fn look_at_lock(&mut self) -> bool {
        let before = xin_graph::parse(&self.text).ok();
        match read_pins(&self.root, before.as_ref()) {
            Ok(now) => {
                self.lock_jobs.extend(lock_changes(&self.pins, &now));
                self.pins = now;
                self.taken.retain(|k, _| self.pins.contains_key(k));
                for (k, pin, jobs) in self.first_pins() {
                    self.taken.insert(k, pin);
                    self.lock_jobs.extend(jobs);
                }
                self.lock_error = None;
                true
            }
            Err(e) => {
                if self.lock_error.as_ref() != Some(&e) {
                    self.begin();
                    eprintln!("{} {e} ({})", crate::style::xin_error(), self.meanwhile());
                    self.status.broken(Some("xin.lock doesn't load".into()));
                    self.lock_error = Some(e);
                }
                false
            }
        }
    }

    fn look(&mut self) -> Option<Version> {
        if !self.look_at_lock() {
            return None;
        }
        let ran = self.rerun();
        if ran == Rerun::Stopped {
            return None;
        }
        let failed = ran == Rerun::Failed;
        let ran = ran != Rerun::No;
        // While the program ran, only its files and sources were looked at (D-110).
        if ran && !self.look_at_lock() {
            return None;
        }
        let text = fs::read_to_string(&self.file).unwrap_or_default();
        let parsed = xin_graph::parse(&text)
            .map_err(|e| e.to_string())
            .and_then(|g| {
                let t = g.target(&self.targets).map_err(|e| e.to_string())?;
                Ok((g, t))
            });
        let (graph, target) = match parsed {
            Ok(g) => g,
            Err(e) => {
                if text != self.seen {
                    // Perhaps half-written by a generator: wait for the next change.
                    self.begin();
                    eprintln!(
                        "{} {}: {e} ({})",
                        crate::style::xin_error(),
                        self.file.display(),
                        self.meanwhile()
                    );
                    self.status.broken(Some(format!(
                        "{} doesn't load",
                        self.file.file_name().unwrap_or_default().to_string_lossy()
                    )));
                    self.seen = text;
                }
                return None;
            }
        };
        self.seen.clone_from(&text);
        if let Err(e) = self.watch(&graph) {
            eprintln!("xin: can't watch the sources: {e}");
        }
        let sources = fingerprints(&self.root, &graph);
        if !failed {
            self.status.broken(None);
        }
        let lock_changed: BTreeSet<String> = self
            .lock_jobs
            .iter()
            .filter(|j| graph.nodes.contains_key(*j))
            .cloned()
            .collect();
        self.lock_jobs.clear();
        let read = self.program.as_ref().and_then(|p| p.relied.as_ref());
        let held = self
            .externs
            .offer(&graph, &target.jobs, read.map(|r| &r.jobs));
        if text == self.text
            && sources == self.sources
            && lock_changed.is_empty()
            && !self.toggled()
        {
            if ran && !failed {
                println!(
                    "{}",
                    crate::style::header("--- the same graph: nothing to do")
                );
                println!("{}", crate::style::quiet("watching for changes"));
            }
            return None;
        }
        self.version(graph, target, text, sources, lock_changed, held, ran)
    }

    /// An extern was started or ended, but what is on disk makes no version (the graph file
    /// doesn't load, the program failed): the last version once more, with other jobs held.
    fn held_anew(&mut self) -> Option<Version> {
        if !self.toggled() || self.lock_error.is_some() || crate::interrupt::interrupted() {
            return None;
        }
        let graph = xin_graph::parse(&self.text).ok()?;
        let target = graph.target(&self.targets).ok()?;
        let read = self.program.as_ref().and_then(|p| p.relied.as_ref());
        let held = self
            .externs
            .offer(&graph, &target.jobs, read.map(|r| &r.jobs));
        let sources = fingerprints(&self.root, &graph);
        let lock_changed = std::mem::take(&mut self.lock_jobs)
            .into_iter()
            .filter(|j| graph.nodes.contains_key(j))
            .collect();
        let text = self.text.clone();
        self.version(graph, target, text, sources, lock_changed, held, false)
    }

    /// The version of `graph` (whose file is `text`), with its snapshot, saying what is new in
    /// it unless the program just `ran`.
    #[allow(clippy::too_many_arguments)]
    fn version(
        &mut self,
        graph: Graph,
        target: xin_graph::Target,
        text: String,
        sources: BTreeMap<String, Option<Digest>>,
        lock_changed: BTreeSet<String>,
        held: BTreeSet<String>,
        ran: bool,
    ) -> Option<Version> {
        let sources_changed: BTreeSet<String> = sources
            .iter()
            .filter(|(id, fp)| self.sources.get(*id) != Some(*fp))
            .map(|(id, _)| id.clone())
            .collect();
        if let Some(others) = self.not_open(&Declared::of(&graph)) {
            let at = if ran {
                String::new()
            } else {
                self.begin();
                format!("{} {} changed: ", now(), self.what().display())
            };
            let when = if self.status.busy() {
                " once the running jobs it keeps are done"
            } else {
                ""
            };
            println!(
                "{}",
                crate::style::header(&format!("--- {at}other {others}: starting again{when}"))
            );
            self.status
                .broken(Some(format!("other {others}: starting again")));
            self.text = text;
            self.sources = sources;
            return Some(Version {
                graph: Arc::new(graph),
                // Written when it starts.
                snapshot: None,
                changed: sources_changed.into_iter().chain(lock_changed).collect(),
                linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
                targets: Some(target.jobs),
                held,
                starts_nothing: true,
            });
        }
        let lock_before = fs::read(self.root.join("xin.lock")).ok();
        let snapshot = match xin_graph::snapshot::begin(
            self.store,
            &xin_graph::snapshot::SnapshotInput {
                graph: text.as_bytes(),
                lock_before: lock_before.as_deref(),
                targets: &self.targets,
                root: &self.root,
                sources: &graph.sources,
                leaves: Some(&target.leaves),
                ephemeral: &graph.ephemeral_jobs(),
            },
        ) {
            Ok((snap, _)) => {
                if let Some(r) = self.rounds {
                    r.hand_builds_to(&snap);
                }
                snap
            }
            Err(e) => {
                eprintln!("xin: can't write a snapshot: {e}");
                return None;
            }
        };
        // After a run of the program, what changed (and when) was said before it (D-80).
        let mut what = Vec::new();
        if text != self.text {
            what.push(self.what().display().to_string());
        }
        if !sources_changed.is_empty() {
            what.push(format!("the sources of {}", names(&sources_changed)));
        }
        let mut what = if what.is_empty() {
            String::new()
        } else {
            format!("{} changed", what.join(" and "))
        };
        if !lock_changed.is_empty() {
            what.push_str(&format!(
                "{}xin.lock changed for {}",
                if what.is_empty() { "" } else { ", " },
                names(&lock_changed)
            ));
        }
        for (jobs, how) in [
            (&held - &self.held, "starts"),
            (&self.held - &held, "ended"),
        ] {
            if !jobs.is_empty() {
                what.push_str(&format!(
                    "{}the extern of {} {how}",
                    if what.is_empty() { "" } else { ", " },
                    names(&jobs)
                ));
            }
        }
        let what = if ran {
            String::new()
        } else {
            format!("{} {what}: ", now())
        };
        let changed: BTreeSet<String> = sources_changed.into_iter().chain(lock_changed).collect();
        if !ran {
            self.begin();
        }
        println!(
            "{}",
            crate::style::header(&format!(
                "--- {what}new version, snapshot {}",
                crate::format::snap8(&snapshot)
            ))
        );
        // Of what this version nests; a pin that isn't new changes nothing.
        if let Ok(pins) = read_pins(&self.root, Some(&graph)) {
            self.pins
                .extend(pins.into_iter().filter(|(k, _)| !k.0.is_empty()));
        }
        self.text = text;
        self.sources = sources;
        self.held.clone_from(&held);
        Some(Version {
            graph: Arc::new(graph),
            snapshot: Some(snapshot),
            changed,
            linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
            targets: Some(target.jobs),
            held,
            starts_nothing: false,
        })
    }
}

impl FileWatch<'_> {
    /// What a version declares that isn't open: the stores and remotes of an evaluation are
    /// those it started with, so `xin watch` starts again for others (D-53).
    fn not_open(&self, now: &Declared) -> Option<&'static str> {
        match (
            now.stores != self.opened.stores,
            now.remotes != self.opened.remotes,
        ) {
            (true, true) => Some("stores and remotes"),
            (true, false) => Some("stores"),
            (false, true) => Some("remotes"),
            (false, false) => None,
        }
    }

    /// What the user edits: the program, or the graph file.
    fn what(&self) -> &Path {
        self.program.as_ref().map_or(&self.file, |p| &p.path)
    }

    /// Run the graph program again if a file it was made from, or a source, changed, saying
    /// so first, so that its output comes under that line (D-80). It writes the graph file
    /// only when the graph changed.
    fn rerun(&mut self) -> Rerun {
        let Some(p) = &self.program else {
            return Rerun::No;
        };
        let graph = xin_graph::parse(&self.text).ok();
        let sources = graph.as_ref().map(|g| fingerprints(&self.root, g));
        let changed_sources: Vec<String> = match (&graph, &sources) {
            (Some(g), Some(now)) => {
                let changed = now
                    .iter()
                    .filter(|(id, fp)| self.sources.get(*id) != Some(*fp))
                    .map(|(id, _)| id.clone())
                    .collect();
                p.depends_on(g, changed)
            }
            _ => Vec::new(),
        };
        let changed_pins: Vec<String> = self.lock_jobs.iter().cloned().collect();
        let changed_pins = match &graph {
            Some(g) => p.depends_on(g, changed_pins),
            None => changed_pins,
        };
        let what = match (
            p.changed(),
            changed_sources.is_empty(),
            changed_pins.is_empty(),
        ) {
            (Some(f), ..) => format!(
                "{} changed",
                f.strip_prefix(&self.root).unwrap_or(f).display()
            ),
            (None, false, _) => format!("the sources of {} changed", changed_sources.join(", ")),
            (None, true, false) => format!("xin.lock changed for {}", changed_pins.join(", ")),
            (None, true, true) => return Rerun::No,
        };
        let program = p.path.file_name().map_or_else(
            || p.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let path = p.path.clone();
        let store = p.store.clone();
        self.begin();
        println!(
            "{}",
            crate::style::header(&format!("--- {} {what}: running {program}", now()))
        );
        self.status.phase(Some(format!("running {program}")));
        // Until a run isn't stopped by a change (D-110).
        let mut sources = graph.as_ref().map(|g| fingerprints(&self.root, g));
        let (r, loaded) = loop {
            // A change from here on stops this run: the files as they are before it reads them.
            if let Some(p) = &mut self.program {
                for (f, fp) in &mut p.made_from {
                    *fp = xin_py::fingerprint(f);
                }
                if let Some(r) = &mut p.relied {
                    r.refresh();
                }
            }
            // What was built for an earlier run belongs to no snapshot of this run.
            if let Some(r) = self.rounds {
                r.forget_builds();
            }
            let stopper = Arc::new(Stopper::default());
            let (r, loaded, why) = std::thread::scope(|scope| {
                let s = stopper.clone();
                let run = scope.spawn(|| {
                    crate::program::run_program_loaded(
                        &path,
                        store.as_deref(),
                        Some(s),
                        self.rounds,
                        false,
                    )
                });
                let mut why: Option<Option<String>> = None;
                while !run.is_finished() {
                    if why.is_none() && crate::interrupt::interrupted() {
                        stopper.stop();
                        why = Some(None);
                    }
                    if why.is_some() || !self.inotify.wait(TICK).unwrap_or(false) {
                        continue;
                    }
                    let start = Instant::now();
                    while start.elapsed() < SETTLE_MAX && self.inotify.wait(SETTLE).unwrap_or(false)
                    {
                    }
                    if let Some(what) = self.changed_meanwhile(graph.as_ref(), sources.as_ref()) {
                        stopper.stop();
                        why = Some(Some(what));
                    }
                }
                let (r, loaded) = run.join().expect("the program's thread doesn't panic");
                (r, loaded, why)
            });
            match why {
                None => break (r, loaded),
                // Ctrl-C: xin stops.
                Some(None) => return Rerun::Stopped,
                Some(Some(what)) => {
                    println!(
                        "{}",
                        crate::style::header(&format!(
                            "--- {} {what}: stopping {program}, running it again",
                            now()
                        ))
                    );
                    sources = graph.as_ref().map(|g| fingerprints(&self.root, g));
                }
            }
        };
        match r {
            Ok(ev) => {
                if let Some(p) = &mut self.program {
                    p.remember(ev.made_from, Some(ev.relied));
                }
            }
            Err(e) => {
                // Reported once: the next change of what it read tries again.
                if !matches!(e.current_context(), xin_py::PyError::Reported(_)) {
                    eprintln!("{} {e}", crate::style::xin_error());
                    crate::error::print_trace(&e);
                }
                println!(
                    "{}",
                    crate::style::quiet(&format!("{program} failed: {}", self.meanwhile()))
                );
                self.status.broken(Some(format!("{program} failed")));
                if let Some(p) = &mut self.program {
                    p.remember(loaded, None);
                }
                return Rerun::Failed;
            }
        }
        Rerun::Ran
    }
}

impl FileWatch<'_> {
    /// While the program runs (D-110): what changed of the files it is made from (as last
    /// known), or of the sources of `graph` since `sources` that it depended on. One it reads
    /// for the first time in this run is looked at when the run is done (D-117).
    fn changed_meanwhile(
        &self,
        graph: Option<&Graph>,
        sources: Option<&BTreeMap<String, Option<Digest>>>,
    ) -> Option<String> {
        if let Some(f) = self.program.as_ref().and_then(|p| p.changed()) {
            return Some(format!(
                "{} changed",
                f.strip_prefix(&self.root).unwrap_or(f).display()
            ));
        }
        let (graph, before) = (graph?, sources?);
        let changed: Vec<String> = fingerprints(&self.root, graph)
            .into_iter()
            .filter(|(id, fp)| before.get(id) != Some(fp))
            .map(|(id, _)| id)
            .collect();
        let changed = match &self.program {
            Some(p) => p.depends_on(graph, changed),
            None => changed,
        };
        (!changed.is_empty()).then(|| format!("the sources of {} changed", changed.join(", ")))
    }
}

/// Whether [`FileWatch::rerun`] ran the program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rerun {
    No,
    Ran,
    Failed,
    /// Stopped by Ctrl-C.
    Stopped,
}

/// Stops a run of the graph program (D-110): its child processes register here, with the
/// signal that stops each (the program's bwrap: SIGKILL; `xin eval`'s `xin build` for reads: SIGTERM,
/// its clean stop). A build in this process (D-126, D-139) stops on [`Stopper::flag`].
#[derive(Default)]
pub struct Stopper {
    asked: AtomicBool,
    children: std::sync::Mutex<Vec<(u32, libc::c_int)>>,
}

impl Stopper {
    /// Set when the run is stopped: the build for reads in this process stops with it.
    pub fn flag(&self) -> &AtomicBool {
        &self.asked
    }

    /// Stop the run: signal its children, and those that start from now on.
    pub fn stop(&self) {
        let children = self.children.lock().expect("not poisoned");
        self.asked.store(true, Ordering::SeqCst);
        for (pid, sig) in children.iter() {
            kill(*pid, *sig);
        }
    }

    /// Whether the run was stopped.
    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }

    /// `pid` is a child of the run (stopped at once if the run is).
    pub fn started(&self, pid: u32, sig: libc::c_int) {
        let mut children = self.children.lock().expect("not poisoned");
        if self.asked() {
            kill(pid, sig);
        }
        children.push((pid, sig));
    }

    /// `pid` is about to be waited for: no longer signalled (its pid may be reused after).
    pub fn ended(&self, pid: u32) {
        self.children
            .lock()
            .expect("not poisoned")
            .retain(|(p, _)| *p != pid);
    }
}

fn kill(pid: u32, sig: libc::c_int) {
    // SAFETY: kill(2) on our own child, not yet waited for (registered until then).
    unsafe { libc::kill(pid as libc::pid_t, sig) };
}

impl Watch for FileWatch<'_> {
    fn next(&mut self, stop: &AtomicBool) -> Option<Version> {
        loop {
            match self.wait(stop) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(e) => {
                    eprintln!("xin: watching stopped: {e}");
                    return None;
                }
            }
            if let Some(v) = self.poll() {
                return Some(v);
            }
            // Not at once again for one that can't be a version now (the lock doesn't load, say).
            if self.toggled() || !self.first_pins().is_empty() {
                std::thread::sleep(TICK);
            }
        }
    }
}

/// Until the graph loads (`xin watch` started with a broken program or graph file): wait for one of
/// `files` to change, or `lock` (it may pin what the program read, D-197), then `attempt` again;
/// its failures say what to watch next. `None`: interrupted (Ctrl-C).
pub fn until_loaded<T>(
    mut files: xin_py::MadeFrom,
    lock: &Path,
    status: &Status,
    attempt: &mut dyn FnMut() -> Result<T, crate::program::NotLoaded>,
) -> io::Result<Option<T>> {
    let name = |f: &Path| {
        let cwd = std::env::current_dir().unwrap_or_default();
        f.strip_prefix(&cwd).unwrap_or(f).display().to_string()
    };
    loop {
        let inotify = Inotify::new()?;
        let mut dirs = BTreeSet::new();
        for f in files.keys() {
            file_dirs(f, &mut dirs);
        }
        let broken = files.keys().last().map(|f| name(f)).unwrap_or_default();
        // As it is now: the attempt may have pinned something itself.
        files.insert(lock.to_owned(), xin_py::fingerprint(lock));
        file_dirs(lock, &mut dirs);
        for d in &dirs {
            inotify.add(d)?;
        }
        status.broken(Some(format!("{broken} doesn't load: fix it")));
        println!(
            "{}",
            crate::style::quiet("nothing runs: watching for changes")
        );
        // The fingerprints are from before the attempt read the files (D-109): what changed
        // since, also before the watches were set up, is found by the first look.
        let mut look = true;
        let changed = loop {
            // `q` (D-169): there is no version to finish.
            if crate::interrupt::interrupted()
                || crate::interrupt::EXIT.load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(None);
            }
            if !look && !inotify.wait(TICK)? {
                continue;
            }
            if !look {
                let start = Instant::now();
                while start.elapsed() < SETTLE_MAX && inotify.wait(SETTLE)? {}
            }
            look = false;
            if let Some((f, _)) = files.iter().find(|(f, fp)| xin_py::fingerprint(f) != **fp) {
                break f.clone();
            }
        };
        println!();
        println!(
            "{}",
            crate::style::header(&format!(
                "--- {} {} changed: trying again",
                now(),
                name(&changed)
            ))
        );
        status.phase(Some("loading the graph".into()));
        let r = attempt();
        status.phase(None);
        match r {
            Ok(l) => {
                status.broken(None);
                return Ok(Some(l));
            }
            Err(e) => {
                e.report();
                files = e.watch;
            }
        }
    }
}

/// The local time, for the line that starts a rerun or a new version (D-80): where it
/// began, when scrolling back.
pub(crate) fn now() -> String {
    jiff::tz::TimeZone::system()
        .to_datetime(jiff::Timestamp::now())
        .strftime("%H:%M:%S")
        .to_string()
}

fn names(ids: &BTreeSet<String>) -> String {
    ids.iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The watched sources of `graph`, as declared: ingest and reference paths, and project-local
/// flakes.
fn declared_paths(root: &Path, graph: &Graph) -> BTreeMap<String, PathBuf> {
    graph
        .nodes
        .iter()
        .filter_map(|(id, n)| {
            let path = match n {
                Node::Ingest { path, .. } | Node::Reference { path, .. } => root.join(path),
                n => root.join(n.local_flake()?),
            };
            Some((id.clone(), path))
        })
        .collect()
}

/// The watched sources of `graph`, their links followed.
fn source_paths(root: &Path, graph: &Graph) -> BTreeMap<String, PathBuf> {
    declared_paths(root, graph)
        .into_iter()
        .map(|(id, path)| (id, fs::canonicalize(&path).unwrap_or(path)))
        .collect()
}

fn fingerprints(root: &Path, graph: &Graph) -> BTreeMap<String, Option<Digest>> {
    source_paths(root, graph)
        .into_iter()
        .map(|(id, p)| (id, xin_store::ingest::fingerprint(&p).ok()))
        .collect()
}

/// The directories to watch for the file `path`: where it is, and where the links on the way
/// to it are.
fn file_dirs(path: &Path, dirs: &mut BTreeSet<PathBuf>) {
    let at = link_dirs(path, dirs);
    dirs.insert(existing_dir(&at));
}

/// Follow the links in `path`, wherever in it they are, adding the directory of each to
/// `dirs`: one that is pointed elsewhere changes there. Gives the path without them.
pub(crate) fn link_dirs(path: &Path, dirs: &mut BTreeSet<PathBuf>) -> PathBuf {
    let mut path = path.to_owned();
    // As many as the kernel follows; more are a loop.
    for _ in 0..40 {
        let mut above: Vec<&Path> = path.ancestors().collect();
        above.reverse();
        let link = above
            .into_iter()
            .find_map(|p| Some((p.to_owned(), fs::read_link(p).ok()?)));
        let Some((link, to)) = link else { break };
        let rest = path.strip_prefix(&link).expect("above it").to_owned();
        dirs.insert(existing_dir(&link));
        path = link.parent().unwrap_or(Path::new("/")).join(to);
        // Joining nothing would add a slash.
        if !rest.as_os_str().is_empty() {
            path.push(rest);
        }
    }
    path
}

/// The directory to watch for `path`: its parent, or the nearest one that exists (a missing
/// source shows up when its parents are created).
pub(crate) fn existing_dir(path: &Path) -> PathBuf {
    let mut d = path.parent().unwrap_or(Path::new("/"));
    while !d.is_dir() {
        match d.parent() {
            Some(p) => d = p,
            None => break,
        }
    }
    let d = if d.as_os_str().is_empty() {
        Path::new(".")
    } else {
        d
    };
    d.to_owned()
}

/// `dir` and the directories below it (symlinks not followed).
pub(crate) fn tree_dirs(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    out.insert(dir.to_owned());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            tree_dirs(&e.path(), out);
        }
    }
}

/// An inotify instance, used as a doorbell: events are read and dropped.
pub(crate) struct Inotify {
    pub(crate) fd: OwnedFd,
}

impl Inotify {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; the fd is owned from here on.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::other(format!(
                "inotify_init1: {}",
                io::Error::last_os_error()
            )));
        }
        // SAFETY: a fresh fd nothing else owns.
        Ok(Inotify {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    pub(crate) fn add(&self, dir: &Path) -> io::Result<()> {
        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MODIFY
            | libc::IN_ATTRIB
            | libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF
            | libc::IN_ONLYDIR;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(io::Error::other)?;
        // SAFETY: valid fd and NUL-terminated path.
        if unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), mask) } < 0 {
            let e = io::Error::last_os_error();
            // Gone in the meantime: the next look finds out what happened.
            if e.kind() == io::ErrorKind::NotFound {
                return Ok(());
            }
            let hint = if e.raw_os_error() == Some(libc::ENOSPC) {
                " (fs.inotify.max_user_watches is too low)"
            } else {
                ""
            };
            return Err(io::Error::new(
                e.kind(),
                format!("inotify_add_watch {}: {e}{hint}", dir.display()),
            ));
        }
        Ok(())
    }

    /// Wait up to `timeout` for events; true if there were any (all of them are read).
    pub(crate) fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut p, 1, timeout.as_millis() as libc::c_int) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(io::Error::other(format!("poll on inotify: {e}")))
            };
        }
        if n == 0 {
            return Ok(false);
        }
        let mut buf = [0u8; 16384];
        loop {
            // SAFETY: reading into a buffer of the given size.
            let r = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if r < 0 {
                let e = io::Error::last_os_error();
                return match e.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(true),
                    _ => Err(io::Error::other(format!("read from inotify: {e}"))),
                };
            }
            if r == 0 {
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins that are gone or different count, new ones don't.
    #[test]
    fn a_lock_change_names_the_jobs_that_used_the_pin() {
        let key = |s: &str| xin_store::Lock::new(Digest::of(s.as_bytes()));
        let pins = |of: &[(&str, &str, &[&str])]| -> Pins {
            of.iter()
                .map(|(k, pin, jobs)| {
                    let jobs = jobs.iter().map(|j| (*j).to_owned()).collect();
                    let key = (String::new(), key(k)); // our own lock
                    (key, (xin_store::Value::str(*pin), jobs))
                })
                .collect()
        };
        let before = pins(&[("a", "1", &["x", "y"]), ("b", "1", &["y", "z"])]);
        let changed = |now: &Pins| lock_changes(&before, now).into_iter().collect::<Vec<_>>();
        assert!(changed(&before).is_empty());
        let other = pins(&[
            ("a", "1", &["x"]),
            ("b", "2", &["y", "z"]),
            ("c", "1", &["w"]),
        ]);
        assert_eq!(changed(&other), ["y", "z"]);
        assert_eq!(changed(&pins(&[("b", "1", &[])])), ["x", "y"]);
    }

    /// Stopping a run signals its children, those that start later too, but none that ended:
    /// its pid may be another process's by then.
    #[test]
    fn a_stopped_run_signals_its_children() {
        let sleeper = || {
            std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .unwrap()
        };
        let (mut running, mut ended, mut late) = (sleeper(), sleeper(), sleeper());
        let s = Stopper::default();
        s.started(running.id(), libc::SIGKILL);
        s.started(ended.id(), libc::SIGKILL);
        s.ended(ended.id());
        assert!(!s.asked() && !s.flag().load(Ordering::SeqCst));
        s.stop();
        assert!(s.asked() && s.flag().load(Ordering::SeqCst));
        running.wait().unwrap();
        let spared = ended.try_wait().unwrap().is_none();
        s.started(late.id(), libc::SIGKILL);
        late.wait().unwrap();
        ended.kill().unwrap();
        ended.wait().unwrap();
        assert!(spared);
    }

    /// Links that lead to links: each one's directory is watched.
    #[test]
    fn each_link_on_the_way_is_watched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        for d in ["a", "b", "c"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        fs::write(root.join("c/f"), "x").unwrap();
        let link = |to: &str, at: &str| {
            fs_err::os::unix::fs::symlink(root.join(to), root.join(at)).unwrap();
        };
        link("b/f", "a/f");
        link("c/f", "b/f");
        link("a", "d");
        let mut dirs = BTreeSet::new();
        let at = link_dirs(&root.join("d/f"), &mut dirs);
        assert_eq!(at.as_os_str(), root.join("c/f").as_os_str());
        let want = [root.clone(), root.join("a"), root.join("b")];
        assert_eq!(dirs, BTreeSet::from(want));
    }
}
