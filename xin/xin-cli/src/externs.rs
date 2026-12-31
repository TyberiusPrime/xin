//! Externs (D-194): in `xin watch`, the watcher a job declares (`meta.watch`, `typst watch`)
//! runs in place of the job, from the key `e` until `e` again. It is fed by the graph: the
//! project's files it reads are copied to it as they are saved, built inputs as their jobs
//! settle. The process and its files are `xin_sandbox::externs`'; here is which run, and when
//! something is passed on to them.
//!
//! [`Externs`] is shared by the keys' thread (start and end), the watcher's (which version holds
//! which jobs) and the evaluating one (what settled). Each extern has a thread of its own, which
//! starts, feeds and ends the process.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, PipeReader, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_graph::eval::{Carried, Version};
use xin_graph::format::{BuildNode, Cpus, InputExpr, RefExpr};
use xin_graph::results::job_value;
use xin_graph::{Graph, Node, Status};
use xin_sandbox::exec::ExecError;
use xin_sandbox::externs::{Extern, Mirror, Shape, Spec, entry, start};
use xin_sandbox::{Ref, Supervisor};
use xin_store::{Pass, Report, Store};

use crate::style;
use crate::watch::{Inotify, existing_dir, link_dirs, now, tree_dirs};

/// A project's file is passed on once it has been quiet this long: an editor's writes are a
/// burst, but far shorter than those a new version waits for.
const SETTLE: Duration = Duration::from_millis(20);
/// …but no later than this.
const SETTLE_MAX: Duration = Duration::from_millis(500);
/// How often a thread looks for what doesn't wake it.
const TICK: Duration = Duration::from_secs(1);

/// Where externs' outputs are, in the project.
pub const DIR: &str = ".xin/watch";

/// The externs of an `xin watch`; cheap to clone, shared between threads.
#[derive(Clone, Default)]
pub struct Externs(Arc<Inner>);

#[derive(Default)]
struct Inner {
    /// Set once the project's store is open; until then there are no jobs to choose from.
    place: OnceLock<Place>,
    state: Mutex<State>,
}

/// What every extern runs with.
struct Place {
    store: Arc<Store>,
    sup: Arc<Supervisor>,
    root: PathBuf,
    /// The CPUs a job that wants all of them is told it has.
    cores: usize,
    status: crate::statusbar::Status,
}

#[derive(Default)]
struct State {
    /// The jobs of the current version with a watcher; for one that can't be an extern, why.
    jobs: BTreeMap<String, Option<String>>,
    /// The externs that run, or start once their inputs are there.
    running: BTreeMap<String, Handle>,
    /// The threads, also of those that end, by job.
    threads: BTreeMap<String, JoinHandle<()>>,
    /// The directory in [`DIR`] of each job that had an extern, by directory: the same for as
    /// long as xin runs.
    dirs: BTreeMap<String, String>,
    /// Counts the externs started.
    started: u64,
}

/// An extern as the other threads see it.
struct Handle {
    /// Which start of the job's extern it is.
    number: u64,
    messages: mpsc::Sender<Message>,
    bell: Arc<Bell>,
    /// The job in the current version, once that is one that holds it.
    node: Option<BuildNode>,
    /// The project's files among its inputs.
    sources: Vec<(String, PathBuf)>,
    /// What its inputs gave, as last known: one that fails keeps what it gave before.
    values: HashMap<String, BTreeMap<String, Ref>>,
    /// It was given its inputs.
    fed: bool,
}

/// What an extern's thread is told.
enum Message {
    Now(Box<Now>),
    End,
}

/// What an extern should see now.
struct Now {
    spec: Spec,
    /// The inputs that are files of the project: path in the mirror, path in the project.
    sources: Vec<(String, PathBuf)>,
}

/// Wakes a thread that polls (an eventfd).
struct Bell(OwnedFd);

impl Bell {
    fn new() -> io::Result<Bell> {
        // SAFETY: plain syscall; the fd is owned from here on.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::other(format!(
                "eventfd: {}",
                io::Error::last_os_error()
            )));
        }
        // SAFETY: a fresh fd nothing else owns.
        Ok(Bell(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn ring(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: eight valid bytes, as an eventfd takes them. It fails only if it rings already.
        unsafe { libc::write(self.0.as_raw_fd(), one.as_ptr().cast(), one.len()) };
    }

    /// Wait until it rings, `files` has events, or `timeout`: whether the files changed.
    fn wait(&self, files: &Inotify, timeout: Duration) -> io::Result<bool> {
        let of = |fd: &OwnedFd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut p = [of(&self.0), of(&files.fd)];
        // SAFETY: two valid pollfds.
        unsafe { libc::poll(p.as_mut_ptr(), 2, timeout.as_millis() as libc::c_int) };
        let mut rung = [0u8; 8];
        // SAFETY: reading into eight valid bytes; nothing to read is fine.
        unsafe { libc::read(self.0.as_raw_fd(), rung.as_mut_ptr().cast(), rung.len()) };
        files.wait(Duration::ZERO)
    }
}

/// What a key said to the externs: lines to print.
pub type Said = Vec<String>;

/// The keys that choose from a list, in order.
const CHOICES: &[u8] = b"123456789abcdefghijklmnopqrstuvwxyz";

impl Externs {
    /// The project is open: externs can run in it.
    pub fn open(
        &self,
        store: &Arc<Store>,
        sup: &Arc<Supervisor>,
        root: &Path,
        cores: usize,
        status: &crate::statusbar::Status,
    ) {
        let _ = self.0.place.set(Place {
            store: store.clone(),
            sup: sup.clone(),
            root: root.to_owned(),
            cores,
            status: status.clone(),
        });
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The jobs an extern runs in place of, or will.
    pub fn held(&self) -> BTreeSet<String> {
        self.state().running.keys().cloned().collect()
    }

    /// A new version of the graph, which builds `targets`; the graph program read the jobs in
    /// `read`. Externs whose job is gone from it, or is a job as any other now, end. Returned:
    /// the jobs it holds.
    pub fn offer(
        &self,
        graph: &Graph,
        targets: &[String],
        read: Option<&BTreeSet<String>>,
    ) -> BTreeSet<String> {
        let order = xin_graph::topo_order(graph, Some(targets)).unwrap_or_default();
        let read: Vec<String> = read.into_iter().flatten().cloned().collect();
        // What the program reads is built for it as it runs, with what that needs.
        let needed: HashSet<String> = match read.as_slice() {
            [] => HashSet::new(),
            r => xin_graph::topo_order(graph, Some(r))
                .unwrap_or_default()
                .into_iter()
                .collect(),
        };
        let jobs: BTreeMap<String, Option<String>> = order
            .into_iter()
            .filter(|id| matches!(&graph.nodes[id], Node::Build(b) if b.watch.is_some()))
            .map(|id| {
                let why = needed
                    .contains(&id)
                    .then(|| "the graph program reads it, or what is made from it".to_owned());
                (id, why)
            })
            .collect();
        let mut s = self.state();
        let gone: Vec<(String, String)> = s
            .running
            .keys()
            .filter_map(|id| match jobs.get(id) {
                Some(None) => None,
                Some(Some(why)) => Some((id.clone(), why.clone())),
                None => Some((id.clone(), "its job has no watch= any more".to_owned())),
            })
            .collect();
        s.jobs = jobs;
        for (id, why) in gone {
            self.end(&mut s, &id);
            println!(
                "{}",
                style::header(&format!("--- {} extern {id}: {why}: ending it", now()))
            );
        }
        s.running.keys().cloned().collect()
    }

    /// The evaluation of a version starts, with what it took over from the one before.
    pub fn version(&self, version: &Version, carried: &[Carried]) {
        let Some(place) = self.0.place.get() else {
            return;
        };
        let mut s = self.state();
        for (id, h) in &mut s.running {
            // Asked for since this version was made: the next one holds its job.
            let node = version.graph.nodes.get(id);
            let (true, Some(Node::Build(b))) = (version.held.contains(id), node) else {
                continue;
            };
            h.node = Some((**b).clone());
            h.sources = sources(&place.root, &version.graph, b);
            for (dep, status) in carried {
                h.settled(dep, status);
            }
            h.feed(place);
        }
    }

    /// A job settled: what it gave goes to the externs that need it.
    pub fn settled(&self, id: &str, status: &Status) {
        let Some(place) = self.0.place.get() else {
            return;
        };
        let mut s = self.state();
        for (of, h) in &mut s.running {
            let needs = |b: &BuildNode| {
                let refs = b.inputs.values().flat_map(InputExpr::refs);
                refs.chain([&b.base])
                    .any(|r| matches!(r, RefExpr::Node { id: dep, .. } if dep == id))
            };
            if !h.node.as_ref().is_some_and(needs) {
                continue;
            }
            if h.settled(id, status) {
                h.feed(place);
                continue;
            }
            let what = match status {
                Status::Superseded { .. } => continue,
                Status::Held { .. } => format!("its input {id} is held"),
                s => format!("its input {id}: {}", s.state()),
            };
            let then = if h.fed {
                "it keeps the last good one"
            } else {
                "it starts once that is there"
            };
            println!("{}", style::quiet(&format!("extern {of}: {what}; {then}")));
        }
    }

    /// `e`: with one job to choose from, start or end its extern; with several, the list, and the
    /// jobs in the order of [`CHOICES`] for the next key.
    pub fn key(&self) -> (Said, Vec<String>) {
        let jobs: Vec<(String, Option<String>, bool)> = {
            let s = self.state();
            s.jobs
                .iter()
                .map(|(id, why)| (id.clone(), why.clone(), s.running.contains_key(id)))
                .collect()
        };
        match jobs.as_slice() {
            [] => (
                vec![
                    "--- e: no job of this version declares a watcher".to_owned(),
                    "    declare one with watch=: sh.build(\"paper\", script=t\"typst compile …\", \
                     watch=t\"typst watch …\")"
                        .to_owned(),
                ],
                vec![],
            ),
            [(id, ..)] => (self.toggle(id), vec![]),
            jobs => {
                let mut said = vec![
                    "--- e: start or end which job's watcher? (any other key: none)".to_owned(),
                ];
                said.extend(jobs.iter().zip(CHOICES).map(|((id, why, runs), key)| {
                    let note = match (why, runs) {
                        (Some(why), _) => format!("  (can't: {why})"),
                        (None, true) => "  (runs)".to_owned(),
                        (None, false) => String::new(),
                    };
                    format!("    {}  {id}{note}", *key as char)
                }));
                if jobs.len() > CHOICES.len() {
                    said.push(format!("    … and {} more", jobs.len() - CHOICES.len()));
                }
                (said, jobs.iter().map(|(id, ..)| id.clone()).collect())
            }
        }
    }

    /// The key after a list: which of `choices` it means.
    pub fn choose(&self, choices: &[String], key: u8) -> Said {
        let at = CHOICES.iter().position(|k| *k == key);
        match at.and_then(|i| choices.get(i)) {
            Some(id) => self.toggle(id),
            None => vec!["--- e: none".to_owned()],
        }
    }

    /// Start the extern of `id`, or end it.
    fn toggle(&self, id: &str) -> Said {
        let mut s = self.state();
        if s.running.contains_key(id) {
            self.end(&mut s, id);
            return vec![format!(
                "--- e: ending the extern {id}, then building the job"
            )];
        }
        match s.jobs.get(id) {
            Some(None) => {}
            Some(Some(why)) => return vec![format!("--- e: {id} can't be an extern: {why}")],
            None => return vec![format!("--- e: this version has no {id}")],
        }
        let line = match self.begin(&mut s, id) {
            Ok(()) => format!(
                "--- e: starting the extern {id} once its inputs are there (e again: end it and \
                 build the job)"
            ),
            Err(e) => format!("--- e: can't start the extern {id}: {e}"),
        };
        vec![line]
    }

    /// `q`: end them all; which.
    pub fn end_all(&self) -> Vec<String> {
        let mut s = self.state();
        let ids: Vec<String> = s.running.keys().cloned().collect();
        for id in &ids {
            self.end(&mut s, id);
        }
        ids
    }

    /// xin ends: so do they, before this returns.
    pub fn finish(&self) {
        self.end_all();
        let threads = std::mem::take(&mut self.state().threads);
        for t in threads.into_values() {
            let _ = t.join();
        }
    }

    fn begin(&self, s: &mut State, id: &str) -> io::Result<()> {
        let bell = Arc::new(Bell::new()?);
        let (messages, inbox) = mpsc::channel();
        s.started += 1;
        let number = s.started;
        let before = s.threads.remove(id);
        let (dir, fresh) = directory(&mut s.dirs, id);
        let me = Thread {
            externs: self.clone(),
            id: id.to_owned(),
            number,
            dir,
            fresh,
            inbox,
            bell: bell.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("xin-extern".into())
            .spawn(move || {
                // The one before writes to the same directory until it has ended.
                if let Some(b) = before {
                    let _ = b.join();
                }
                me.run();
            })?;
        s.threads.insert(id.to_owned(), thread);
        s.running.insert(
            id.to_owned(),
            Handle {
                number,
                messages,
                bell,
                node: None,
                sources: vec![],
                values: HashMap::new(),
                fed: false,
            },
        );
        self.tell_status(s);
        Ok(())
    }

    fn end(&self, s: &mut State, id: &str) {
        if let Some(h) = s.running.remove(id) {
            let _ = h.messages.send(Message::End);
            h.bell.ring();
        }
        self.tell_status(s);
    }

    fn tell_status(&self, s: &State) {
        if let Some(p) = self.0.place.get() {
            p.status.externs(s.running.keys().cloned().collect());
        }
    }
}

/// Ends the externs when `xin watch` ends, however it does.
pub struct EndWith<'a>(pub &'a Externs);

impl Drop for EndWith<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// The directory of `id` in [`DIR`], and whether it is the first time in this run.
fn directory(dirs: &mut BTreeMap<String, String>, id: &str) -> (String, bool) {
    let mut dir = id.replace('/', "-");
    loop {
        match dirs.get(&dir) {
            Some(of) if of == id => return (dir, false),
            // `a/b` and `a-b`.
            Some(_) => dir.push('_'),
            None => {
                dirs.insert(dir.clone(), id.to_owned());
                return (dir, true);
            }
        }
    }
}

/// The inputs of `b` that are files of the project: where each is in the mirror, and in the
/// project.
fn sources(root: &Path, graph: &Graph, b: &BuildNode) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for (name, input) in &b.inputs {
        let refs: Vec<(Option<String>, &RefExpr)> = match input {
            InputExpr::One(r) => vec![(None, r)],
            InputExpr::List(v) => (0..).map(|i: usize| Some(i.to_string())).zip(v).collect(),
            InputExpr::Labelled(m) => m.iter().map(|(k, r)| (Some(k.clone()), r)).collect(),
        };
        for (place, r) in refs {
            if let RefExpr::Node { id, .. } = r
                && let Some(Node::Ingest { path, name: file }) = graph.nodes.get(id)
            {
                let mut at = entry(name, place.as_deref());
                // The object is a directory with the file in it (D-181).
                if let Some(f) = file {
                    at = format!("{at}/{f}");
                }
                found.push((at, root.join(path)));
            }
        }
    }
    found
}

impl Handle {
    /// Job `id` settled: whether it gave something.
    fn settled(&mut self, id: &str, status: &Status) -> bool {
        match job_value(status) {
            Some(v) => {
                self.values.insert(id.to_owned(), v.refs());
                true
            }
            None => false,
        }
    }

    /// Tell the thread what the extern should see now, if all of it is known.
    fn feed(&mut self, place: &Place) {
        let Some(b) = &self.node else { return };
        let (Some(job), Some(watch)) = (xin_graph::eval::job_with(b, &self.values), &b.watch)
        else {
            return;
        };
        let spec = Spec {
            job,
            watch: watch.clone(),
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
            cores: match b.resources.cpus {
                Cpus::Count(n) => n,
                Cpus::All | Cpus::Exclusive => place.cores,
            },
        };
        self.fed = true;
        let _ = self.messages.send(Message::Now(Box::new(Now {
            spec,
            sources: self.sources.clone(),
        })));
        self.bell.ring();
    }
}

/// The thread of one extern.
struct Thread {
    externs: Externs,
    id: String,
    number: u64,
    /// Its directory in [`DIR`].
    dir: String,
    /// The first extern of the job in this run of xin: what an earlier xin left there goes.
    fresh: bool,
    inbox: mpsc::Receiver<Message>,
    bell: Arc<Bell>,
}

/// The process, and what it was started with.
struct Process {
    process: Extern,
    shape: Shape,
    mirror: Mirror,
    /// Prints what it says.
    speaker: JoinHandle<()>,
}

/// Why a thread is done.
enum Over {
    /// It was told to.
    Told,
    /// The process ended by itself.
    Ended(ExitStatus),
}

type Res<T> = Result<T, Report<ExecError>>;

impl Thread {
    fn run(mut self) {
        let mut process = None;
        let over = self.serve(&mut process);
        // Its own last words first. Told to end, nobody waits for how it went.
        if let Some(Process {
            process, speaker, ..
        }) = process
        {
            if let Err(e) = process.end() {
                self.warn(&e);
            }
            let _ = speaker.join();
        }
        if crate::interrupt::interrupted() {
            return;
        }
        let how = match over {
            Ok(Over::Told) => return,
            Ok(Over::Ended(status)) => format!("ended by itself ({})", describe(status)),
            Err(e) => {
                self.warn(&e);
                "can't run".to_owned()
            }
        };
        let mut s = self.externs.state();
        if s.running
            .get(&self.id)
            .is_some_and(|h| h.number == self.number)
        {
            println!(
                "{}",
                style::header(&format!(
                    "--- {} extern {} {how}: building the job",
                    now(),
                    self.id
                ))
            );
            self.externs.end(&mut s, &self.id);
        }
    }

    fn warn(&self, e: &Report<ExecError>) {
        eprintln!("{} extern {}: {e}", style::xin_error(), self.id);
    }

    /// Start the process once its inputs are there, and keep them as they should be until it
    /// ends or is to.
    fn serve(&mut self, process: &mut Option<Process>) -> Res<Over> {
        let files = Inotify::new().pass()?;
        let mut now: Option<Box<Now>> = None;
        loop {
            let mut saved = self.bell.wait(&files, TICK).pass()?;
            let mut news = false;
            loop {
                match self.inbox.try_recv() {
                    Ok(Message::Now(n)) => {
                        now = Some(n);
                        news = true;
                    }
                    Ok(Message::End) | Err(mpsc::TryRecvError::Disconnected) => {
                        return Ok(Over::Told);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if let Some(p) = process
                && let Some(status) = p.exit()?
            {
                return Ok(Over::Ended(status));
            }
            let Some(now) = &now else { continue };
            if saved {
                let start = Instant::now();
                while start.elapsed() < SETTLE_MAX && files.wait(SETTLE).pass()? {}
            }
            if news {
                // Watched before they are read, so that no change is missed.
                watch(&files, &now.sources).pass()?;
                self.update(now, process)?;
                saved = true;
            }
            if saved && let Some(p) = process {
                watch(&files, &now.sources).pass()?;
                for (at, from) in &now.sources {
                    self.sync(&p.mirror, at, from);
                }
            }
        }
    }

    /// Give the process the inputs of `now`; start it, or start it again if they are something
    /// that can't change while it runs.
    fn update(&self, now: &Now, process: &mut Option<Process>) -> Res<()> {
        let place = self.externs.0.place.get().expect("set before any starts");
        let shape = now.spec.shape(&place.store)?;
        let again = match process.take() {
            Some(p) if p.shape == shape => {
                let p = process.insert(p);
                for (at, from) in self.built(place, now, &shape)? {
                    self.sync(&p.mirror, &at, &from);
                }
                return Ok(());
            }
            Some(p) => {
                p.process.end()?;
                let _ = p.speaker.join();
                true
            }
            None => false,
        };
        let mirror = Mirror::new(&place.store)?;
        for (at, oh) in now.spec.mirrored(&shape) {
            mirror.sync(&at, &place.store.mount_source(&oh).pass()?)?;
        }
        for (at, from) in &now.sources {
            if shape.mirrored.contains(input_of(at)) {
                self.sync(&mirror, at, from);
            }
        }
        let (at, dirs) = self.outputs(place, &now.spec.job.outputs, again)?;
        let (running, said) = start(&place.store, &place.sup, &now.spec, &shape, &mirror, dirs)?;
        let (id, bell) = (self.id.clone(), self.bell.clone());
        let speaker = std::thread::spawn(move || {
            speak(&id, said);
            bell.ring();
        });
        println!(
            "{}",
            style::header(&format!(
                "--- {} extern {} {}: its outputs are in {}",
                crate::watch::now(),
                self.id,
                if again { "started again" } else { "runs" },
                style::file_link(&place.root.join(&at), &at)
            ))
        );
        *process = Some(Process {
            process: running,
            shape,
            mirror,
            speaker,
        });
        Ok(())
    }

    /// The mirrored inputs that jobs made: the project's files are copied from the project,
    /// where they may be newer than what this version ingested.
    fn built(&self, place: &Place, now: &Now, shape: &Shape) -> Res<Vec<(String, PathBuf)>> {
        now.spec
            .mirrored(shape)
            .into_iter()
            .filter(|(at, _)| !now.sources.iter().any(|(s, _)| entry_of(s) == at))
            .map(|(at, oh)| Ok((at, place.store.mount_source(&oh).pass()?)))
            .collect()
    }

    /// An input that can't be read now stays as it is: a file being replaced is there again in
    /// a moment, and an unreadable one fails its ingest, which says so.
    fn sync(&self, mirror: &Mirror, at: &str, from: &Path) {
        let from = fs::canonicalize(from).unwrap_or_else(|_| from.to_owned());
        if from.exists()
            && let Err(e) = mirror.sync(at, &from)
        {
            self.warn(&e);
        }
    }

    /// The outputs' directories, there, and the one to show. What an earlier process of this xin
    /// wrote stays: someone may be looking at it.
    fn outputs(
        &self,
        place: &Place,
        names: &[String],
        again: bool,
    ) -> Res<(String, Vec<(String, PathBuf)>)> {
        let at = format!("{DIR}/{}", self.dir);
        let dir = place.root.join(&at);
        if self.fresh && !again && dir.exists() {
            fs::remove_dir_all(&dir).pass()?;
        }
        let mut dirs = Vec::new();
        for n in names {
            fs::create_dir_all(dir.join(n)).pass()?;
            dirs.push((n.clone(), dir.join(n)));
        }
        let at = match names {
            [one] => format!("{at}/{one}/"),
            _ => format!("{at}/"),
        };
        Ok((at, dirs))
    }
}

impl Process {
    /// How it ended, if it did. Its output ends just before it does.
    fn exit(&mut self) -> Res<Option<ExitStatus>> {
        let start = Instant::now();
        loop {
            let status = self.process.ended()?;
            if status.is_some()
                || !self.speaker.is_finished()
                || start.elapsed() > Duration::from_secs(1)
            {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The entry of the mirror that a path in it is in.
fn entry_of(at: &str) -> &str {
    at.split_once('/').map_or(at, |(e, _)| e)
}

/// The input that a path in the mirror belongs to.
fn input_of(at: &str) -> &str {
    entry_of(at)
        .split_once('.')
        .map_or(entry_of(at), |(n, _)| n)
}

/// Watch the project's files (all directories of a tree). Again after each change: there may be
/// new directories.
fn watch(files: &Inotify, sources: &[(String, PathBuf)]) -> io::Result<()> {
    let mut dirs = BTreeSet::new();
    for (_, path) in sources {
        let path = link_dirs(path, &mut dirs);
        if path.is_dir() {
            tree_dirs(&path, &mut dirs);
        } else {
            dirs.insert(existing_dir(&path));
        }
    }
    dirs.iter().try_for_each(|d| files.add(d))
}

fn describe(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(c), _) => format!("exit code {c}"),
        (None, Some(s)) => format!("signal {s}"),
        (None, None) => status.to_string(),
    }
}

/// Print what an extern says, line by line, until it ends.
fn speak(id: &str, mut said: PipeReader) {
    let mut line = Vec::new();
    let mut buf = [0u8; 4096];
    let say = |line: &mut Vec<u8>| {
        let text = plain(line);
        if !text.trim().is_empty() {
            println!("{} {}", style::quiet(&format!("{id} │")), text.trim_end());
        }
        line.clear();
    };
    while let Ok(n @ 1..) = said.read(&mut buf) {
        for b in &buf[..n] {
            // A progress bar's `\r` starts a line too.
            if matches!(b, b'\n' | b'\r') || line.len() >= 64 << 10 {
                say(&mut line);
            }
            if !matches!(b, b'\n' | b'\r') {
                line.push(*b);
            }
        }
    }
    say(&mut line);
}

/// A line without the control characters and sequences meant for a terminal of its own: they
/// would clear xin's.
fn plain(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: up to a final byte from `@` to `~`.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC and the other strings: up to BEL or ST (`ESC \`).
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                // A character set: one more. Others are done.
                Some('(' | ')' | '#' | '%') => {
                    chars.next();
                }
                _ => {}
            },
            '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_sequences_are_left_out() {
        for (said, text) in [
            ("plain\ttext", "plain\ttext"),
            (
                "\x1b[2J\x1b[1;1Hwatching \x1b[1mmain.typ\x1b[0m",
                "watching main.typ",
            ),
            ("\x1b]8;;file:///x\x1b\\x\x1b]8;;\x07 y", "x y"),
            ("\x1b(Ba\x07b\x1b", "ab"),
            ("cut \x1b[3", "cut "),
        ] {
            assert_eq!(plain(said.as_bytes()), text, "{said:?}");
        }
    }

    #[test]
    fn each_job_has_a_directory_of_its_own() {
        let mut dirs = BTreeMap::new();
        let mut of = |id: &str| directory(&mut dirs, id);
        assert_eq!(of("a/b"), ("a-b".into(), true));
        assert_eq!(of("a-b"), ("a-b_".into(), true));
        assert_eq!(of("a/b"), ("a-b".into(), false));
        assert_eq!(of("a-b"), ("a-b_".into(), false));
    }

    #[test]
    fn the_projects_files_have_their_place_in_the_mirror() {
        let graph = xin_graph::parse(
            r#"{"xin":1,"nodes":{
            "dir":{"kind":"ingest","drv":{"path":"text"}},
            "file":{"kind":"ingest","drv":{"path":"/abs/a.bib","name":"a.bib"}},
            "made":{"kind":"build","drv":{"base":"dir","script":"true"}},
            "x":{"kind":"build","drv":{"base":"dir","script":"true","inputs":{
                "doc":"dir:out/main.typ","refs":["file","made"],"by":{"k.1":"dir"}}}}
        }}"#,
        )
        .unwrap();
        let Node::Build(b) = &graph.nodes["x"] else {
            unreachable!()
        };
        let found = sources(Path::new("/p"), &graph, b);
        let want = [
            ("by.k.1", "/p/text"),
            ("doc", "/p/text"),
            ("refs.0/a.bib", "/abs/a.bib"),
        ];
        assert_eq!(found, want.map(|(a, p)| (a.to_owned(), PathBuf::from(p))));
        assert_eq!(
            found.iter().map(|(a, _)| input_of(a)).collect::<Vec<_>>(),
            ["by", "doc", "refs"]
        );
        assert_eq!(entry_of(&found[2].0), "refs.0");
    }
}
