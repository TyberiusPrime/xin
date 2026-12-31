//! The graph program, `xinfile.py` (D-59, D-74): Python 3.14, embedded with pyo3, run in a
//! sandboxed child that produces the graph (`xin.json`).
//!
//! The parent ([`evaluate`]) starts the child in bwrap: the project and the Nix store
//! read-only, no network, a cleared environment. The child is the `xin` binary itself
//! ([`CHILD_COMMAND`], which calls [`child`]); it embeds Python with an isolated configuration
//! (fixed hash seed, no site, no `PYTHON*` variables) and runs `xin._run.main`. Child and
//! parent talk over the child's stdin and stdout: length-prefixed JSON messages.
//! - `read`: data IFD (D-139): the reads the program asked since it last waited; no answer.
//!   The parent adds the jobs they need to the build for reads, which runs beside the program
//!   ([`Ifd`]), as a new version of its graph.
//! - `wait`: the program can't go on: the answers the parent has (the files' contents), now
//!   or once the next job is done.
//! - `use`: code from a node's output, built in the same build; the answer is the output's path.
//! - `code`, `exists`: the program's code, served from the project (D-75).
//! - `print`, `message`: a line the program printed, an error or warning from xin about the
//!   program (D-77); no answer. The [`Host`] shows them.
//! - `nest`: another project's nodes (D-205): its program runs as ours does, in a sandbox and a
//!   process of its own; the answer is what it sent as `nested`, for the child to unpack.
//! - `done`: the graph, the modules for `.xin/py/`, the stubs if asked for, and the editors'
//!   nodes (D-102), which the parent then builds ([`editor`]).
//!
//! The `xin` package (`py/xin/`) is embedded in the binary, compiled at build time (build.rs).

pub mod editor;
mod elf;
pub mod init;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fs_err as fs;
use pyo3::prelude::*;
use xin_store::{Opts, Pass, Passed, Report, passed, place_atomically_overwrite, sibling_tmp};
use xin_store::{Value, lexical};

include!(concat!(env!("OUT_DIR"), "/xin/modules.rs"));

/// The graph program's file name, in the project root (D-74).
pub const PROGRAM: &str = "xinfile.py";
/// The hidden `xin` subcommand that runs the program's child: `xin py-child <root> <program>
/// [--stubs] [--profile] [--nested <shown as>]`. The CLI dispatches it to [`child`].
pub const CHILD_COMMAND: &str = "py-child";
/// The export the IFD build builds (D-61, D-139), and its view: a view of its own, so the user's views
/// stay as they are, out of their way in `.xin/views/` (D-112, `xin_graph::view_name`).
pub const IFD_EXPORT: &str = "xin-ifd";
pub const IFD_VIEW: &str = ".xin/views/xin-ifd";
/// The graph a child `xin build` of the IFD build builds (`xin eval`, D-139), in the project root (a graph's directory is its root, D-36).
/// Removed when the evaluation ends.
pub const IFD_GRAPH: &str = ".xin-ifd.json";
/// A hash of the embedded library and the interpreter's version; marks the stubs.
pub const LIBRARY_HASH: &str = env!("XIN_PY_LIBRARY_HASH");

#[derive(Debug, thiserror::Error)]
pub enum PyError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error(transparent)]
    Canon(#[from] Passed<xin_store::CanonError>),
    /// The program failed without saying why (the child died).
    #[error("{0}: the graph program failed")]
    Failed(String),
    /// The program raised an error and the host has shown it: callers that end with it may
    /// stay silent, so that the error's own last line (Python's) ends the output.
    #[error("{0}: the graph program failed")]
    Reported(String),
    #[error("can't start the graph program's sandbox (bwrap): {0}")]
    Bwrap(io::Error),
    #[error("the graph program's child: {0}")]
    Protocol(String),
    #[error("{0}")]
    Python(String),
    #[error("{path}: {why}")]
    Toml { path: PathBuf, why: String },
}

pub type Result<T, E = Report<PyError>> = std::result::Result<T, E>;

/// Files the program read (absolute), each with its fingerprint (`ingest::fingerprint`) from
/// before it was read (D-109): a file that differs from it changed since, and the graph may
/// not reflect it. `None`: it couldn't be read.
pub type MadeFrom = BTreeMap<PathBuf, Option<xin_store::Digest>>;

/// The fingerprint of `p` now, to take before reading it (D-109).
pub fn fingerprint(p: &Path) -> Option<xin_store::Digest> {
    xin_store::ingest::fingerprint(p).ok()
}

/// What the program's run depended on of the project's data (D-206). A change of another source
/// gives the same graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Relied {
    /// The jobs it read (`xin.read…`, `xin.ls`, `xin.use`), and those of the editors'
    /// environments: with what they need, their sources.
    pub jobs: BTreeSet<String>,
    /// Each source declared, by its path as declared (absolute): whether it was a file (else a
    /// directory), which the program is told (D-181). `None`: it isn't there.
    pub kinds: BTreeMap<PathBuf, Option<bool>>,
}

impl Relied {
    /// The first source declared that isn't the kind it was (or is gone).
    pub fn changed(&self) -> Option<&Path> {
        self.kinds
            .iter()
            .find(|(p, was)| kind(p) != **was)
            .map(|(p, _)| p.as_path())
    }

    /// The sources as they are now, before the program runs again.
    pub fn refresh(&mut self) {
        for (p, was) in &mut self.kinds {
            *was = kind(p);
        }
    }
}

/// Whether `p` is a file (links followed), if it is there.
fn kind(p: &Path) -> Option<bool> {
    fs::metadata(p).ok().map(|m| m.is_file())
}

/// What an evaluation produced.
pub struct Evaluation {
    /// The graph, as written to `<root>/xin.json`.
    pub text: String,
    /// The files the graph was made from: the program, what it loaded, and the sources it
    /// read (D-117), each fingerprinted before it was read.
    pub made_from: MadeFrom,
    pub relied: Relied,
}

/// Whether a message is an error or a warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
}

/// What an evaluation needs from its caller (the CLI).
pub trait Host {
    /// The program's reads asked for these jobs, not asked for before (D-139).
    fn ifd_asked(&mut self, jobs: &[&str]);
    /// The program ended; it waited `waited` for the answers to its reads (called if it asked
    /// for a build).
    fn ifd_waited(&mut self, _waited: Duration) {}
    /// Build the export [`editor::EDITOR_EXPORT`] of the graph file `graph` (the jobs `jobs`)
    /// into [`editor::EDITOR_VIEW`] (D-102). `Err` says why not.
    fn editor(&mut self, jobs: &[&str], graph: &Path) -> Result<(), String>;
    /// What xin changed for the user, e.g. in `pyproject.toml`.
    fn note(&mut self, text: &str);
    /// A line the program printed (to its stdout, or its stderr).
    fn output(&mut self, line: &str, stderr: bool);
    /// An error or warning from xin about the program; it names the program's lines.
    fn message(&mut self, level: Level, text: &str);
    /// The project files the program read (absolute, the program included), also when it
    /// failed: what to watch for a fix.
    fn loaded(&mut self, _files: &MadeFrom) {}
    /// The program's child (bwrap) runs as `pid` (`running`), or is about to be waited for:
    /// whoever stops the run kills it (D-110).
    fn child(&mut self, _pid: u32, _running: bool) {}
    /// Run the program `program` (canonical) of a project nested in this one (D-205) with
    /// [`evaluate_nested`]. `id`: the prefix of its jobs here; `shown`: its folder, for people.
    fn nest(&mut self, id: &str, program: &Path, shown: &str) -> Nested;
    /// Run the program under Python's profiler (D-131): it then sends [`Host::profiled`].
    fn profile(&self) -> bool {
        false
    }
    /// The program's profile: a report to show, and the statistics in `pstats`' file format.
    fn profiled(&mut self, _report: &str, _pstats: &[u8]) {}
}

/// A job of the IFD build that is done (D-139): its outputs, or why it failed (the build
/// showed more).
pub type Settled = Result<Outputs, String>;

/// A job's outputs, for the program's reads.
#[derive(Clone, Debug, Default)]
pub struct Outputs {
    /// Where each is (a store object or a Nix path), or why it can't be read.
    pub paths: BTreeMap<String, Result<PathBuf, String>>,
    /// `paths` are all the job has (else: those asked for so far).
    pub all: bool,
}

/// Builds what the program's reads need (D-139), in a thread of its own while the program runs.
pub trait Ifd: Sync {
    /// Build the export [`IFD_EXPORT`] of each graph that comes from `versions` (JSON: the
    /// graph so far, with every output asked so far), taking each as it comes, until there are
    /// no more. Tell `settled` about the jobs of the export as they are done (others may be
    /// told too). Once `halt` is set, cancel what runs and end. `Err`: why it couldn't go on.
    fn build(
        &self,
        versions: mpsc::Receiver<String>,
        settled: &dyn Fn(&str, Settled),
        halt: &AtomicBool,
    ) -> Result<(), String>;
}

/// Run the program at `program` (its directory is the project root) and write the graph to
/// `<root>/xin.json`, unless it is unchanged. `xin` is the binary whose [`CHILD_COMMAND`] runs
/// the child. `ifd` builds what its reads need.
pub fn evaluate(
    program: &Path,
    xin: &Path,
    host: &mut dyn Host,
    ifd: &dyn Ifd,
) -> Result<Evaluation> {
    let program = fs::canonicalize(program).pass()?;
    let root = root_of(&program);
    let stubs = stubs_stale(&root);
    let ran = run(&program, xin, host, ifd, stubs, None)?;
    host.loaded(&ran.loaded());
    let done = ran.done?;
    let editors = editor::declared(&done)?;
    let (mut ev, graph) = finish(
        &root,
        &program,
        ran.program_fp,
        ran.served,
        &ran.locks,
        done,
    )?;
    for (f, fp) in ran.read {
        ev.made_from.entry(f).or_insert(fp);
    }
    ev.relied = ran.relied;
    ev.relied.jobs.extend(editors.iter().map(|e| e.job.clone()));
    editor::update(&root, &graph, &editors, host)?;
    Ok(ev)
}

/// What a nested project's program gave (D-205).
pub struct Nested {
    /// What the outer program unpacks; `Err`: why there is none.
    pub nodes: Result<Value, String>,
    /// Its code, as [`Evaluation::made_from`] has it.
    pub served: MadeFrom,
    /// The sources it read, and those of what is nested in it.
    pub read: MadeFrom,
    /// What it depended on of its sources (D-206), by its own job ids.
    pub relied: Relied,
    /// The locks of the projects nested in it.
    pub locks: BTreeSet<PathBuf>,
    /// Its own store, if it has one that isn't the outer project's.
    pub store: Option<PathBuf>,
}

impl Nested {
    /// There is nothing, for `why`.
    pub fn failed(why: String) -> Self {
        Nested {
            nodes: Err(why),
            served: MadeFrom::new(),
            read: MadeFrom::new(),
            relied: Relied::default(),
            locks: BTreeSet::new(),
            store: None,
        }
    }
}

/// Run the program of a nested project (D-205), as [`evaluate`] does, but write nothing: its
/// nodes are for the program that nests it. `shown`: its folder, for people.
pub fn evaluate_nested(
    program: &Path,
    xin: &Path,
    host: &mut dyn Host,
    ifd: &dyn Ifd,
    shown: &str,
) -> Nested {
    let ran = match run(program, xin, host, ifd, false, Some(shown)) {
        Ok(r) => r,
        Err(e) => return Nested::failed(e.to_string()),
    };
    let nodes = match &ran.done {
        Ok(done) => match get(done, "nested") {
            Some(nodes) => Ok(nodes.clone()),
            None => Err("its program sent no nodes".into()),
        },
        Err(e) => Err(match e.current_context() {
            PyError::Reported(_) => "its program failed (see above)".into(),
            _ => e.to_string(),
        }),
    };
    let mut served = ran.served;
    served.entry(program.to_owned()).or_insert(ran.program_fp);
    Nested {
        nodes,
        served,
        read: ran.read,
        relied: ran.relied,
        locks: ran.locks,
        store: None,
    }
}

/// The project root of a (canonical) program.
fn root_of(program: &Path) -> PathBuf {
    program.parent().expect("a file has a parent").to_owned()
}

/// A program that ran.
struct Ran {
    program: PathBuf,
    program_fp: Option<xin_store::Digest>,
    /// Its `done` message.
    done: Result<Value>,
    served: MadeFrom,
    read: MadeFrom,
    relied: Relied,
    locks: BTreeSet<PathBuf>,
}

impl Ran {
    /// All it read.
    fn loaded(&self) -> MadeFrom {
        let mut loaded = self.served.clone();
        loaded
            .entry(self.program.clone())
            .or_insert(self.program_fp);
        for (f, fp) in &self.read {
            loaded.entry(f.clone()).or_insert(*fp);
        }
        loaded
    }
}

/// Run the program at `program` (canonical), serving what it asks for. `nested`: for another
/// project (D-205), and what its folder is called there.
fn run(
    program: &Path,
    xin: &Path,
    host: &mut dyn Host,
    ifd: &dyn Ifd,
    stubs: bool,
    nested: Option<&str>,
) -> Result<Ran> {
    // Before the child can read it (D-109).
    let program_fp = fingerprint(program);
    let root = root_of(program);
    let exe = fs::canonicalize(xin).pass()?;
    let s = |p: &Path| p.as_os_str().to_owned();
    // D-75: the interpreter and nothing else. Code comes over the pipe, as data does; the
    // project's path is an empty directory, the working directory.
    let mut cmd = Command::new("bwrap");
    cmd.args(["--unshare-all", "--die-with-parent", "--clearenv"]);
    cmd.args(sandbox_binds(&exe));
    cmd.args([OsString::from("--dir"), s(&root)])
        .args([OsString::from("--ro-bind"), s(&exe), s(&exe)])
        .args(["--proc", "/proc", "--dev", "/dev"])
        .args([OsString::from("--chdir"), s(&root)])
        .arg(&exe)
        .arg(CHILD_COMMAND)
        .args([root.as_path(), program]);
    if let Some(shown) = nested {
        cmd.args(["--nested", shown]);
    }
    if stubs {
        cmd.arg("--stubs");
    }
    if host.profile() {
        cmd.arg("--profile");
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut ch = cmd.spawn().map_err(PyError::Bwrap)?;
    host.child(ch.id(), true);
    // A child that is gone (killed: D-110, or crashed) is an error when we write to it, not a
    // SIGPIPE that ends xin (which takes the default action, for `xin … | head`).
    let _pipe = NoSigpipe::new();
    let mut to = ch.stdin.take().expect("piped");
    let mut from = ch.stdout.take().expect("piped");
    let mut parent = Parent {
        root: &root,
        host,
        served: MadeFrom::new(),
        read: MadeFrom::new(),
        relied: Relied::default(),
        reported: false,
        reads: Reads::default(),
        shown: nested.unwrap_or_default().into(),
        locks: BTreeSet::new(),
        nested: BTreeMap::new(),
    };
    let halt = AtomicBool::new(false);
    // D-139: the child's messages and the IFD build's news come as events, one thread each.
    let served = std::thread::scope(|s| {
        let (tx, rx) = mpsc::channel();
        let (versions_tx, versions) = mpsc::channel();
        let child_tx = tx.clone();
        s.spawn(move || {
            loop {
                let m = recv(&mut from);
                let end = !matches!(m, Ok(Some(_)));
                if child_tx.send(Event::Child(m)).is_err() || end {
                    return;
                }
            }
        });
        let halt = &halt;
        s.spawn(move || {
            let settled = |job: &str, r: Settled| {
                let _ = tx.send(Event::Settled(job.to_owned(), r));
            };
            let r = ifd.build(versions, &settled, halt);
            let _ = tx.send(Event::Ended(r));
        });
        let r = parent.serve(&mut to, &rx, versions_tx, halt);
        // What still builds is for reads never awaited; a child still running (an error here)
        // reads the end of its input and ends.
        halt.store(true, Ordering::SeqCst);
        drop(to);
        r
    });
    if parent.reads.asked {
        parent.host.ifd_waited(parent.reads.waited);
    }
    parent.host.child(ch.id(), false);
    let status = ch.wait().pass()?;
    let _ = fs::remove_file(root.join(IFD_GRAPH));
    let reported = parent.reported;
    let done = served.and_then(|done| {
        if !status.success() {
            let program = program.display().to_string();
            return Err(Report::new(if reported {
                PyError::Reported(program)
            } else {
                PyError::Failed(program)
            }));
        }
        done.ok_or_else(|| Report::new(PyError::Protocol("ended without a graph".into())))
    });
    Ok(Ran {
        program: program.to_owned(),
        program_fp,
        done,
        served: parent.served,
        read: parent.read,
        relied: parent.relied,
        locks: parent.locks,
    })
}

/// SIGPIPE blocked on this thread while it lives: a write to a closed pipe is `EPIPE`. One that
/// came meanwhile is taken off before the old mask is back (else it would be delivered then).
struct NoSigpipe(libc::sigset_t);

impl NoSigpipe {
    fn new() -> Self {
        // SAFETY: plain signal-mask calls on initialised sets.
        unsafe {
            let mut pipe: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut pipe);
            libc::sigaddset(&mut pipe, libc::SIGPIPE);
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &pipe, &mut old);
            NoSigpipe(old)
        }
    }
}

impl Drop for NoSigpipe {
    fn drop(&mut self) {
        // SAFETY: as in `new`; sigtimedwait with a zero timeout doesn't block.
        unsafe {
            let mut pipe: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut pipe);
            libc::sigaddset(&mut pipe, libc::SIGPIPE);
            let zero = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            while libc::sigtimedwait(&pipe, std::ptr::null_mut(), &zero) == libc::SIGPIPE {}
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
        }
    }
}

/// Write the graph, the `.xin/py/` tree and the stubs from the child's `done` message.
/// `served`: the project files the program was given (D-75), what the graph was made from.
/// `locks`: those of nested projects (D-205), which the snapshot keeps with the sources.
/// Returns the graph too, as written.
fn finish(
    root: &Path,
    program: &Path,
    program_fp: Option<xin_store::Digest>,
    served: MadeFrom,
    locks: &BTreeSet<PathBuf>,
    done: Value,
) -> Result<(Evaluation, Value)> {
    let mut sources: Vec<Value> = served
        .keys()
        .chain(locks)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|p| Value::str(p.strip_prefix(root).unwrap_or(p).to_string_lossy()))
        .collect();
    sources.dedup();
    // What the graph was made from: `xin build` keeps these files in the snapshot (D-66).
    let Value::Object(mut done) = done else {
        return Err(Report::new(PyError::Protocol("expected an object".into())));
    };
    let mut graph = done
        .remove("graph")
        .ok_or_else(|| Report::new(PyError::Protocol("graph: missing".into())))?;
    let done = Value::Object(done);
    let Value::Object(g) = &mut graph else {
        return Err(Report::new(PyError::Protocol(
            "the graph is not an object".into(),
        )));
    };
    g.insert("sources".into(), Value::Array(sources));
    let text = String::from_utf8(graph.pretty()).expect("pretty JSON is UTF-8");
    let file = root.join("xin.json");
    // Unchanged: not written, so that `xin watch` doesn't wake itself up.
    if fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
        place_atomically_overwrite(&sibling_tmp(&file), &file, &text, Opts::default()).pass()?;
    }
    let mut modules = BTreeMap::new();
    if let Some(Value::Array(ms)) = obj(&done)?.get("modules") {
        for m in ms {
            modules.insert(
                str_field(m, "name")?.to_owned(),
                PathBuf::from(str_field(m, "path")?),
            );
        }
    }
    let stubs = match obj(&done)?.get("stubs") {
        Some(files @ Value::Object(names)) => {
            let text = |name: &String| Ok((name.clone(), str_field(files, name)?.to_owned()));
            Some(names.keys().map(text).collect::<Result<Stubs>>()?)
        }
        _ => None,
    };
    py_tree(root, &modules, stubs.as_ref()).pass()?;
    let mut made_from = served;
    made_from.entry(program.to_owned()).or_insert(program_fp);
    let relied = Relied::default();
    Ok((
        Evaluation {
            text,
            made_from,
            relied,
        },
        graph,
    ))
}

/// What the child or the IFD build said (D-139).
enum Event {
    /// A message from the child; `None`: it is gone.
    Child(Result<Option<Value>>),
    /// A job of the IFD build is done.
    Settled(String, Settled),
    /// The IFD build ended (it was halted, or couldn't go on).
    Ended(Result<(), String>),
}

/// A read that waits for its job (D-139).
struct Asked {
    id: Value,
    job: String,
    out: String,
    path: String,
    ls: bool,
    real: bool,
}

impl Asked {
    fn from(r: &Value) -> Result<Asked> {
        Ok(Asked {
            id: field(r, "id")?.clone(),
            job: str_field(r, "job")?.to_owned(),
            out: str_field(r, "output")?.to_owned(),
            path: str_field(r, "path")?.to_owned(),
            ls: matches!(get(r, "ls"), Some(Value::Bool(true))),
            real: matches!(get(r, "real"), Some(Value::Bool(true))),
        })
    }
}

/// The program's reads and the IFD build that answers them (D-139).
#[derive(Default)]
struct Reads {
    /// The graph's top-level fields, as the program last sent them.
    top: BTreeMap<String, Value>,
    /// The nodes the program sent with its reads, merged: a node read, and what it needs,
    /// doesn't change any more (D-67).
    nodes: BTreeMap<String, Value>,
    /// Every output asked for so far: the export of the build's graph.
    export: BTreeMap<String, BTreeSet<String>>,
    /// The jobs of the build that are done, with their outputs.
    done: BTreeMap<String, Outputs>,
    /// Reads waiting for their job.
    waiting: Vec<Asked>,
    /// Answers for the program's next `wait`.
    answers: Vec<Value>,
    /// A `xin.use` waiting for its job: the job and output, since when.
    using: Option<(String, String, Instant)>,
    /// Why no read that needs a build can be answered any more: a job failed, or the build
    /// ended.
    stopped: Option<String>,
    /// Since when the program waits for answers.
    since: Option<Instant>,
    /// How long it waited.
    waited: Duration,
    /// A build was asked for.
    asked: bool,
}

/// Serves the child's requests.
struct Parent<'a> {
    root: &'a Path,
    host: &'a mut dyn Host,
    /// The project files sent to the program (D-75), fingerprinted when first sent (D-109).
    served: MadeFrom,
    /// The sources of the graph as the program read them (D-117): what it was made from too,
    /// but data, not code (not the graph's `sources`, D-66).
    read: MadeFrom,
    /// What the graph depends on of the sources (D-206).
    relied: Relied,
    /// An error message was shown.
    reported: bool,
    reads: Reads,
    /// Our folder in the project that nests ours, if one does (D-205).
    shown: PathBuf,
    /// The locks of nested projects.
    locks: BTreeSet<PathBuf>,
    /// The nested projects that ran, by program, with the jobs they read (their ids there): a
    /// folder nested twice runs once.
    nested: BTreeMap<PathBuf, (Value, BTreeSet<String>)>,
}

impl Parent<'_> {
    /// Answer requests until the child is done (its `done` message) or gone (`None`). The
    /// graphs of the IFD build go to `versions`; `halt` stops it.
    fn serve(
        &mut self,
        to: &mut impl Write,
        events: &mpsc::Receiver<Event>,
        versions: mpsc::Sender<String>,
        halt: &AtomicBool,
    ) -> Result<Option<Value>> {
        loop {
            let Ok(event) = events.recv() else {
                return Ok(None);
            };
            match event {
                Event::Child(m) => {
                    let Some(msg) = m? else {
                        return Ok(None);
                    };
                    if let Some(done) = self.message(to, msg, &versions)? {
                        return Ok(Some(done));
                    }
                }
                Event::Settled(job, r) => self.settled(job, r, halt),
                Event::Ended(r) => {
                    let why = match r {
                        Ok(()) => "the build for reads ended".to_owned(),
                        Err(why) => format!("the build for reads stopped: {why}"),
                    };
                    self.stop(why, None);
                }
            }
            self.reply(to)?;
        }
    }

    /// Handle a message from the child; `Some`: its `done` message.
    fn message(
        &mut self,
        to: &mut impl Write,
        msg: Value,
        versions: &mpsc::Sender<String>,
    ) -> Result<Option<Value>> {
        match str_field(&msg, "t")? {
            "read" => self.asked(&msg, versions)?,
            "wait" => self.reads.since = Some(Instant::now()),
            "use" => {
                if let Some(reply) = self.use_(&msg, versions)? {
                    send(to, &reply).pass()?;
                }
            }
            "profile" => {
                use base64::Engine as _;
                let pstats = base64::engine::general_purpose::STANDARD
                    .decode(str_field(&msg, "pstats")?)
                    .map_err(|e| Report::new(PyError::Protocol(format!("pstats: {e}"))))?;
                self.host.profiled(str_field(&msg, "report")?, &pstats);
            }
            "print" => {
                let stderr = matches!(get(&msg, "stream"), Some(Value::Str(s)) if s == "stderr");
                self.host.output(str_field(&msg, "text")?, stderr);
            }
            "message" => {
                let level = match str_field(&msg, "level")? {
                    "warning" => Level::Warning,
                    _ => Level::Error,
                };
                self.reported |= level == Level::Error;
                self.host.message(level, str_field(&msg, "text")?);
            }
            "code" => {
                let reply = self.code(str_field(&msg, "path")?);
                send(to, &reply).pass()?;
            }
            "source" => {
                let reply = self.source(str_field(&msg, "path")?);
                send(to, &reply).pass()?;
            }
            "nest" => {
                let reply = self.nest(str_field(&msg, "id")?, str_field(&msg, "folder")?);
                send(to, &reply).pass()?;
            }
            "exists" => {
                let exists = strings(&msg, "paths")?
                    .iter()
                    .map(|p| Value::Bool(self.in_project(p).is_some_and(|p| p.exists())))
                    .collect();
                send(to, &Value::object([("exists", Value::Array(exists))])).pass()?;
            }
            "done" => return Ok(Some(msg)),
            other => {
                return Err(Report::new(PyError::Protocol(format!(
                    "unknown message {other:?}"
                ))));
            }
        }
        Ok(None)
    }

    /// Send what the child waits for, if it is there: the answers it has (it waits for them),
    /// or its `xin.use`'s reply.
    fn reply(&mut self, to: &mut impl Write) -> Result<()> {
        if let Some((job, out, since)) = &self.reads.using {
            let reply = if let Some(p) = self.reads.done.get(job).and_then(|o| o.paths.get(out)) {
                Some(match p.clone() {
                    Ok(p) => use_reply(&p),
                    Err(why) => err(format!("xin.use {job}:{out}: {why}")),
                })
            } else {
                self.reads
                    .stopped
                    .as_ref()
                    .map(|why| err(format!("building {job} for xin.use stopped: {why}")))
            };
            if let Some(reply) = reply {
                self.reads.waited += since.elapsed();
                self.reads.using = None;
                send(to, &reply).pass()?;
            }
        }
        if let Some(since) = self.reads.since
            && !self.reads.answers.is_empty()
        {
            self.reads.waited += since.elapsed();
            self.reads.since = None;
            let answers = std::mem::take(&mut self.reads.answers);
            send(to, &Value::object([("answers", Value::Array(answers))])).pass()?;
        }
        Ok(())
    }

    /// A job of the build is done: answer its reads. The first that failed stops the build.
    fn settled(&mut self, job: String, r: Settled, halt: &AtomicBool) {
        match r {
            Ok(outputs) => {
                self.reads.done.insert(job.clone(), outputs);
                let waiting = std::mem::take(&mut self.reads.waiting);
                for a in waiting {
                    match self.built(&a) {
                        Some(v) => self.reads.answers.push(with_id(&a.id, v)),
                        None => self.reads.waiting.push(a),
                    }
                }
            }
            Err(why) => {
                if self.reads.stopped.is_some() {
                    return;
                }
                halt.store(true, Ordering::SeqCst);
                self.stop(format!("{job} {why}"), Some(&job));
            }
        }
    }

    /// No read that needs a build can be answered any more, for `why`: answer those waiting.
    /// `failed`: the job that failed; its reads are answered first (the program sees that
    /// one), the others say what stopped them.
    fn stop(&mut self, why: String, failed: Option<&str>) {
        if self.reads.stopped.is_some() {
            return;
        }
        let (own, others): (Vec<Asked>, Vec<Asked>) = std::mem::take(&mut self.reads.waiting)
            .into_iter()
            .partition(|a| Some(a.job.as_str()) == failed);
        for a in own {
            let v = err(format!("building {} for xin.read failed: {why}", a.job));
            self.reads.answers.push(with_id(&a.id, v));
        }
        for a in others {
            let v = err(format!("building {} for xin.read stopped: {why}", a.job));
            self.reads.answers.push(with_id(&a.id, v));
        }
        self.reads.stopped = Some(why);
    }

    /// The answer to `a` if its job is done (with `a`'s output, or all its outputs).
    fn built(&self, a: &Asked) -> Option<Value> {
        let o = self.reads.done.get(&a.job)?;
        match o.paths.get(&a.out) {
            Some(Ok(p)) => Some(answer(a, p)),
            Some(Err(why)) => Some(err(format!("xin.read {}:{}: {why}", a.job, a.out))),
            None if o.all => Some(err(format!("{} has no output {:?}", a.job, a.out))),
            None => None,
        }
    }

    /// Take the nodes of `graph` into the build's graph, and ask for `wanted` (job, output):
    /// a new version of the build if something is new.
    fn ask(
        &mut self,
        graph: &Value,
        wanted: &[(&str, &str)],
        versions: &mpsc::Sender<String>,
    ) -> Result<()> {
        let Value::Object(g) = graph else {
            return Err(Report::new(PyError::Protocol(
                "graph: expected an object".into(),
            )));
        };
        for (k, v) in g {
            match (k.as_str(), v) {
                ("nodes", Value::Object(nodes)) => {
                    for (id, n) in nodes {
                        self.reads.nodes.insert(id.clone(), n.clone());
                    }
                }
                ("nodes" | "exports", _) => {}
                _ => {
                    self.reads.top.insert(k.clone(), v.clone());
                }
            }
        }
        let mut new = Vec::new();
        let mut grew = false;
        for &(job, out) in wanted {
            let outs = self.reads.export.entry(job.to_owned()).or_default();
            if outs.is_empty() {
                new.push(job);
            }
            grew |= outs.insert(out.to_owned());
        }
        if !grew {
            return Ok(());
        }
        self.reads.asked = true;
        new.dedup();
        if !new.is_empty() {
            self.host.ifd_asked(&new);
        }
        let mut version = self.reads.top.clone();
        version.insert(
            "nodes".into(),
            Value::Object(self.reads.nodes.clone().into_iter().collect()),
        );
        let entries = self.reads.export.iter().map(|(j, outs)| {
            (
                j.as_str(),
                Value::Array(outs.iter().map(Value::str).collect()),
            )
        });
        version.insert(
            "exports".into(),
            Value::object([(IFD_EXPORT, Value::object(entries))]),
        );
        let text = String::from_utf8(Value::Object(version.into_iter().collect()).pretty())
            .expect("pretty JSON is UTF-8");
        // The build is gone only after it said so (`Ended`): then nothing is asked any more.
        let _ = versions.send(text);
        Ok(())
    }

    /// Where an ingest or reference node's data is: read where it is, no build needed. Its
    /// content is the file at its path now, which is what the build then ingests (or checks
    /// against the pin). `None` for other nodes.
    fn leaf<'g>(&self, graph: &'g Value, job: &str) -> Option<(&'g str, &'g str, PathBuf)> {
        let node = get(get(graph, "nodes")?, job)?;
        match get(node, "kind") {
            Some(Value::Str(k)) if k == "ingest" || k == "reference" => {
                match get(get(node, "drv")?, "path") {
                    Some(Value::Str(p)) => Some((k, p, self.root.join(p))),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The sources of `graph` (the graph so far, as a request sends it) are what the program
    /// is made from from now on (D-117): fingerprinted the first time, before anything reads
    /// them, here or in the build for reads.
    fn sources(&mut self, graph: &Value) {
        let Some(Value::Object(nodes)) = get(graph, "nodes") else {
            return;
        };
        for node in nodes.values() {
            let leaf = matches!(get(node, "kind"), Some(Value::Str(k)) if k == "ingest" || k == "reference");
            if let (true, Some(Value::Str(p))) =
                (leaf, get(node, "drv").and_then(|d| get(d, "path")))
            {
                let p = self.root.join(p);
                let p = fs::canonicalize(&p).unwrap_or(p);
                if let std::collections::btree_map::Entry::Vacant(e) = self.read.entry(p) {
                    let fp = fingerprint(e.key());
                    e.insert(fp);
                }
            }
        }
    }

    /// Reads the program asked (D-139): those of an ingest or reference, or of a job that is
    /// done, are answered at once; the others wait for the build, which is asked for them.
    fn asked(&mut self, msg: &Value, versions: &mpsc::Sender<String>) -> Result<()> {
        let graph = field(msg, "graph")?;
        self.sources(graph);
        let Value::Array(reqs) = field(msg, "reqs")? else {
            return Err(Report::new(PyError::Protocol(
                "reqs: expected an array".into(),
            )));
        };
        let mut wanted = Vec::new();
        for r in reqs {
            let a = Asked::from(r)?;
            self.relied.jobs.insert(a.job.clone());
            if let Some((_, _, src)) = self.leaf(graph, &a.job) {
                let v = answer(&a, &src);
                self.reads.answers.push(with_id(&a.id, v));
            } else if let Some(v) = self.built(&a) {
                self.reads.answers.push(with_id(&a.id, v));
            } else if let Some(why) = &self.reads.stopped {
                let v = err(format!("building {} for xin.read stopped: {why}", a.job));
                self.reads.answers.push(with_id(&a.id, v));
            } else {
                wanted.push((a.job.clone(), a.out.clone()));
                self.reads.waiting.push(a);
            }
        }
        if !wanted.is_empty() {
            let wanted: Vec<(&str, &str)> = wanted
                .iter()
                .map(|(j, o)| (j.as_str(), o.as_str()))
                .collect();
            self.ask(graph, &wanted, versions)?;
        }
        Ok(())
    }

    /// `p` if it is a path inside the project.
    fn in_project(&self, p: &str) -> Option<PathBuf> {
        let p = Path::new(p);
        let inside = p.is_absolute()
            && p.starts_with(self.root)
            && p.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            });
        inside.then(|| p.to_owned())
    }

    /// The program's code at `path`, a file or package directory of the project (D-75).
    fn code(&mut self, path: &str) -> Value {
        let Some(p) = self.in_project(path) else {
            return err(format!(
                "{path} is outside the project: code comes from the project or from nodes"
            ));
        };
        match code_at(&p) {
            Ok((reply, files)) => {
                for (f, fp) in files {
                    self.served.entry(f).or_insert(fp);
                }
                reply
            }
            Err(why) => err(why),
        }
    }

    /// Run the program of the project in `folder` for ours, which nests it below `id` (D-205).
    fn nest(&mut self, id: &str, folder: &str) -> Value {
        let at = lexical(&self.root.join(folder));
        let program = at.join(PROGRAM);
        let canonical = match fs::canonicalize(&program) {
            Ok(p) => p,
            Err(_) => {
                self.read.entry(program).or_insert(None); // `xin watch` waits for it
                return err(if at.is_dir() {
                    format!("{} has no {PROGRAM}: it is no project", at.display())
                } else {
                    format!("{} is no folder", at.display())
                });
            }
        };
        // What it read is in our graph too, below `id`.
        let ours = |jobs: &BTreeSet<String>| -> Vec<String> {
            jobs.iter().map(|job| format!("{id}/{job}")).collect()
        };
        if let Some((known, jobs)) = self.nested.get(&canonical) {
            self.relied.jobs.extend(ours(jobs));
            return known.clone();
        }
        let root = root_of(&canonical);
        let shown = lexical(&self.shown.join(folder));
        let n = self.host.nest(id, &canonical, &shown.to_string_lossy());
        // Under the path our program gave, which a snapshot can keep: it may be a link.
        let here = |p: &Path| {
            p.strip_prefix(&root)
                .map_or(p.to_owned(), |rel| at.join(rel))
        };
        for (f, fp) in &n.served {
            self.served.entry(here(f)).or_insert(*fp);
        }
        for (f, fp) in &n.read {
            self.read.entry(here(f)).or_insert(*fp);
        }
        self.relied.jobs.extend(ours(&n.relied.jobs));
        for (p, was) in &n.relied.kinds {
            self.relied.kinds.insert(here(p), *was);
        }
        self.locks.extend(n.locks.iter().map(|p| here(p)));
        self.locks.insert(at.join("xin.lock"));
        let nodes = match n.nodes {
            Ok(nodes) => nodes,
            Err(why) => return err(why),
        };
        let store = n.store.map_or(Value::Null, |p| {
            Value::str(
                here(&p)
                    .strip_prefix(self.root)
                    .unwrap_or(&here(&p))
                    .to_string_lossy(),
            )
        });
        let reply = Value::object([
            ("nested", nodes),
            ("root", Value::str(root.to_string_lossy())),
            ("store", store),
        ]);
        self.nested
            .insert(canonical, (reply.clone(), n.relied.jobs));
        reply
    }

    /// An ingest's or reference's path, as it is declared (D-137): `{"file": …}` if it is there
    /// (whether it is a file), else why not.
    /// A missing one is a source too (fingerprinted as missing, D-117), so that `xin watch`
    /// runs the program again once it appears. Building and `xin.use` look again: it may go.
    fn source(&mut self, path: &str) -> Value {
        let p = lexical(&self.root.join(path));
        match fs::metadata(&p) {
            // A file is ingested under its name (D-181).
            Ok(m) => {
                self.relied.kinds.insert(p, Some(m.is_file()));
                Value::object([("file", Value::Bool(m.is_file()))])
            }
            Err(e) => {
                self.read.entry(p.clone()).or_insert(None);
                err(if e.kind() == io::ErrorKind::NotFound {
                    if fs::symlink_metadata(&p).is_ok() {
                        format!("{} is a link to nothing", p.display())
                    } else {
                        format!("{} doesn't exist", p.display())
                    }
                } else {
                    e.to_string()
                })
            }
        }
    }

    /// `xin.use` of a node: its reply now (an ingest or reference, a job that is done, a
    /// build that stopped), or `None`: it waits for its job in the build (D-139).
    fn use_(&mut self, msg: &Value, versions: &mpsc::Sender<String>) -> Result<Option<Value>> {
        let (job, out) = (str_field(msg, "job")?, str_field(msg, "output")?);
        self.relied.jobs.insert(job.to_owned());
        let graph = field(msg, "graph")?;
        self.sources(graph);
        // An ingest or reference is the project's file: served from there, as `xin.use("lib/x.py")`
        // is, without a build (its content is what the build then ingests).
        if let Some((kind, path, p)) = self.leaf(graph, job) {
            if fs::symlink_metadata(&p).is_err() {
                return Ok(Some(err(format!(
                    "xin.use: nothing to import from {job}: it is xin.{kind}({path:?}), and {} \
                     doesn't exist",
                    lexical(&p).display()
                ))));
            }
            let p = fs::canonicalize(&p).unwrap_or(p);
            return Ok(Some(match code_at(&p) {
                Ok((Value::Object(mut reply), files)) => {
                    for (f, fp) in files {
                        self.served.entry(f).or_insert(fp);
                    }
                    reply.insert("path".into(), Value::str(p.to_string_lossy()));
                    Value::Object(reply)
                }
                Ok(_) => unreachable!("code_at answers with an object"),
                Err(why) => err(why),
            }));
        }
        self.reads.using = Some((job.to_owned(), out.to_owned(), Instant::now()));
        if self.reads.stopped.is_none() {
            self.ask(graph, &[(job, out)], versions)?;
        }
        Ok(None)
    }
}

/// `xin.use`'s reply for the code at `p`, a job's output in a store: the code is sent along
/// (D-75), under the path it has there (for tracebacks and `.xin/py/`).
fn use_reply(p: &Path) -> Value {
    match code_at(p) {
        Ok((Value::Object(mut reply), _)) => {
            reply.insert("path".into(), Value::str(p.to_string_lossy()));
            Value::Object(reply)
        }
        Ok(_) => unreachable!("code_at answers with an object"),
        Err(why) => err(why),
    }
}

/// `v` (`{"ok": …}` or `{"err": …}`) for the read `id`.
fn with_id(id: &Value, v: Value) -> Value {
    let Value::Object(mut o) = v else {
        unreachable!("answers are objects")
    };
    o.insert("id".into(), id.clone());
    Value::Object(o)
}

/// The answer to `a`, whose output is at `base`.
fn answer(a: &Asked, base: &Path) -> Value {
    let (job, out, path) = (&a.job, &a.out, a.path.as_str());
    let p = if path.is_empty() {
        base.to_owned()
    } else {
        base.join(path)
    };
    if a.real {
        // Where it really is (`node.version`): a Nix node's output is in /nix/store.
        match fs::canonicalize(&p) {
            Ok(t) => ok(Value::Str(t.to_string_lossy().into_owned())),
            Err(e) => err(format!("locating {job}:{out}: {e}")),
        }
    } else if a.ls {
        // A listing (D-67): the names, sorted.
        match fs::read_dir(&p) {
            Ok(it) => {
                let mut names: Vec<String> = it
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                ok(Value::Array(names.into_iter().map(Value::Str).collect()))
            }
            Err(e) => err(format!(
                "xin.read_dir {job}:{out} {path:?}: {}",
                why_not(base, path, &e)
            )),
        }
    } else {
        // No path and a directory holding exactly one file (D-149): that file.
        let p = if path.is_empty() && p.is_dir() {
            match sole_file(&p) {
                Ok(f) => f,
                Err(why) => return err(format!("xin.read {job}:{out}: {why}")),
            }
        } else {
            p
        };
        match fs::read_to_string(&p) {
            Ok(s) => ok(Value::Str(s)),
            Err(e) => err(format!(
                "xin.read {job}:{out} {path:?}: {}",
                why_not(base, path, &e)
            )),
        }
    }
}

/// The one file in the directory `dir`, or why there isn't one: a read without a path of an
/// output that is a directory (D-149).
fn sole_file(dir: &Path) -> Result<PathBuf, String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if let [e] = entries.as_slice()
        && e.path().is_file()
    {
        return Ok(e.path());
    }
    entries.sort_by_key(|e| e.file_name());
    let mut names: Vec<String> = entries
        .iter()
        .map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() { n + "/" } else { n }
        })
        .collect();
    if names.is_empty() {
        return Err("the output is an empty directory, so there is no file to read".into());
    }
    const SHOWN: usize = 10;
    let more = names.len().saturating_sub(SHOWN);
    names.truncate(SHOWN);
    let more = if more > 0 {
        format!(", … ({more} more)")
    } else {
        String::new()
    };
    Err(format!(
        "the output is a directory, not a single file; name the file to read: it has {}{more}",
        names.join(", ")
    ))
}

/// The code at `p`: `{"file": text}`, `{"package": {relative path: text}}` (its `.py` files,
/// without hidden ones and `__pycache__`), or `{"missing": true}`; and the files it holds,
/// each fingerprinted before it was read (D-109).
fn code_at(p: &Path) -> Result<(Value, MadeFrom), String> {
    fn walk(
        dir: &Path,
        rel: &Path,
        out: &mut BTreeMap<String, Value>,
        files: &mut MadeFrom,
    ) -> Result<(), String> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "__pycache__" {
                continue;
            }
            let path = e.path();
            let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
            if meta.is_dir() {
                walk(&path, &rel.join(&name), out, files)?;
            } else if name.ends_with(".py") {
                let fp = fingerprint(&path);
                let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                out.insert(
                    rel.join(&name).to_string_lossy().into_owned(),
                    Value::Str(text),
                );
                files.insert(path, fp);
            }
        }
        Ok(())
    }
    match fs::metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((
            Value::object([("missing", Value::Bool(true))]),
            MadeFrom::new(),
        )),
        Err(e) => Err(e.to_string()),
        Ok(m) if m.is_dir() => {
            let (mut out, mut files) = (BTreeMap::new(), MadeFrom::new());
            walk(p, Path::new(""), &mut out, &mut files)?;
            Ok((Value::object([("package", Value::Object(out))]), files))
        }
        Ok(_) => {
            let fp = fingerprint(p);
            let text = fs::read_to_string(p).map_err(|e| e.to_string())?;
            Ok((
                Value::object([("file", Value::Str(text))]),
                MadeFrom::from([(p.to_owned(), fp)]),
            ))
        }
    }
}

/// The extension modules the program may load (D-76); the rest of `lib-dynload` is missing.
const EXTENSIONS: &[&str] = &[
    // cProfile, for `xin build --profile` (D-131)
    "_lsprof",
    // asyncio doesn't import without these
    "_asyncio",
    "_socket",
    "select",
    "_posixsubprocess",
    // the xin library, its readers, struct, base64
    "_json",
    "_csv",
    "_struct",
    "binascii",
    "_heapq",
    "math",
    // hashlib without openssl
    "_sha2",
    "_blake2",
    "_md5",
    "_sha1",
    "_sha3",
    "_hmac",
    // harmless and plausible in a program; random is seeded
    "_bisect",
    "unicodedata",
    "array",
    "cmath",
    "_statistics",
    "_random",
];

/// The program's sandbox, besides the `xin` binary (D-75, D-76): bwrap arguments that bind
/// the store paths of the binary's and the allowed modules' libraries (from their ELF
/// headers), the interpreter's prefix, and over its `lib-dynload` only the allowed modules.
/// All of `/nix/store` if the headers can't be read.
fn sandbox_binds(exe: &Path) -> Vec<OsString> {
    let home = Path::new(env!("XIN_PY_HOME"));
    let dynload = home.join("lib/python3.14/lib-dynload");
    let allowed: Vec<PathBuf> = match fs::read_dir(&dynload) {
        Ok(it) => {
            let mut v: Vec<PathBuf> = it
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    EXTENSIONS.contains(&name.split('.').next().unwrap_or(""))
                })
                .collect();
            v.sort();
            v
        }
        Err(e) => {
            eprintln!("xin: the program's sandbox: {e}");
            Vec::new()
        }
    };
    let mut roots = vec![exe.to_owned()];
    roots.extend(allowed.iter().cloned());
    let mut binds: BTreeSet<PathBuf> = BTreeSet::from([top(home)]);
    match elf::closure(&roots) {
        Ok(files) => binds.extend(files.iter().filter(|f| *f != exe).map(|f| top(f))),
        Err(e) => {
            eprintln!("xin: the program's sandbox: {e}: it sees all of /nix/store");
            binds = BTreeSet::from([PathBuf::from("/nix/store")]);
        }
    }
    let mut args: Vec<OsString> = Vec::new();
    for b in &binds {
        args.extend([
            OsString::from("--ro-bind"),
            b.as_os_str().to_owned(),
            b.as_os_str().to_owned(),
        ]);
    }
    args.extend([OsString::from("--tmpfs"), dynload.as_os_str().to_owned()]);
    for m in &allowed {
        args.extend([
            OsString::from("--ro-bind"),
            m.as_os_str().to_owned(),
            m.as_os_str().to_owned(),
        ]);
    }
    args
}

/// What to bind for a file: its store path (`/nix/store/<name>`), or the file itself.
fn top(f: &Path) -> PathBuf {
    if f.starts_with("/nix/store") {
        f.components().take(4).collect()
    } else {
        f.to_owned()
    }
}

fn ok(v: Value) -> Value {
    Value::object([("ok", v)])
}

fn err(why: String) -> Value {
    Value::object([("err", Value::Str(why))])
}

/// Why `path` in the output at `base` couldn't be read: for a missing file, what is there
/// instead, so an output the job never wrote shows as such.
fn why_not(base: &Path, path: &str, e: &io::Error) -> String {
    if path.is_empty() {
        return e.to_string();
    }
    if base.is_file() {
        return "not there: the output is a single file, not a directory (read it without a path)"
            .into();
    }
    if e.kind() != io::ErrorKind::NotFound {
        return e.to_string();
    }
    // The deepest directory of `path` that exists.
    let mut at = Path::new(path).parent().map(Path::to_owned);
    while let Some(a) = &at {
        if base.join(a).is_dir() {
            break;
        }
        at = a.parent().map(Path::to_owned);
    }
    let rel = at.unwrap_or_default();
    let dir = base.join(&rel);
    let in_ = if rel.as_os_str().is_empty() {
        "the output".to_owned()
    } else {
        format!("{:?}", rel.to_string_lossy())
    };
    let mut names: Vec<String> = match fs::read_dir(&dir) {
        Ok(it) => it
            .flatten()
            .map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                if e.path().is_dir() { n + "/" } else { n }
            })
            .collect(),
        Err(e) => return e.to_string(),
    };
    if names.is_empty() {
        return format!("not there: {in_} is empty (did the job write {path:?}?)");
    }
    names.sort();
    const SHOWN: usize = 10;
    let more = names.len().saturating_sub(SHOWN);
    names.truncate(SHOWN);
    let more = if more > 0 {
        format!(", … ({more} more)")
    } else {
        String::new()
    };
    format!("not there: {in_} has {}{more}", names.join(", "))
}

// ---------------------------------------------------------------- messages

fn send(w: &mut impl Write, v: &Value) -> io::Result<()> {
    send_bytes(w, &v.encode())
}

/// A message that is JSON already (the child's, as Python wrote it): sent as it is, the
/// receiver decodes it.
fn send_bytes(w: &mut impl Write, b: &[u8]) -> io::Result<()> {
    let n = u32::try_from(b.len()).map_err(|_| io::Error::other("message too large"))?;
    w.write_all(&n.to_le_bytes())?;
    w.write_all(b)?;
    w.flush()
}

fn recv(r: &mut impl Read) -> Result<Option<Value>> {
    match recv_bytes(r)? {
        Some(b) => Ok(Some(Value::decode_lenient(&b).pass()?)),
        None => Ok(None),
    }
}

fn recv_bytes(r: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut n = [0u8; 4];
    match r.read_exact(&mut n) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(passed(e)),
    }
    let mut b = vec![0u8; u32::from_le_bytes(n) as usize];
    r.read_exact(&mut b).pass()?;
    Ok(Some(b))
}

fn obj(v: &Value) -> Result<&BTreeMap<String, Value>> {
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(Report::new(PyError::Protocol("expected an object".into()))),
    }
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    get(v, key).ok_or_else(|| Report::new(PyError::Protocol(format!("missing {key:?}"))))
}

fn str_field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    match field(v, key)? {
        Value::Str(s) => Ok(s),
        _ => Err(Report::new(PyError::Protocol(format!(
            "{key:?}: expected a string"
        )))),
    }
}

fn strings(v: &Value, key: &str) -> Result<Vec<String>> {
    match field(v, key)? {
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Str(s) => Ok(s.clone()),
                _ => Err(Report::new(PyError::Protocol(format!(
                    "{key:?}: expected strings"
                )))),
            })
            .collect(),
        _ => Err(Report::new(PyError::Protocol(format!(
            "{key:?}: expected an array"
        )))),
    }
}

// ---------------------------------------------------------------- .xin/py

/// `.xin/` holds the store and generated files: keep it out of git and jj, whose working-copy
/// snapshots (D-66) would otherwise take the store's files in. Written once, if not there.
pub fn ignore_xin_dir(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root.join(".xin"))?;
    let p = root.join(".xin/.gitignore");
    if !p.exists() {
        fs::write(&p, "# Written by xin: everything here is generated.\n*\n")?;
    }
    Ok(())
}

/// The stubs' first line: which library they describe.
fn stubs_mark() -> String {
    format!("# xin library {LIBRARY_HASH}\n")
}

fn stubs_path(root: &Path) -> PathBuf {
    root.join(".xin/py/xin/__init__.pyi")
}

/// Stubs are rewritten when they describe another library (or interpreter).
fn stubs_stale(root: &Path) -> bool {
    let mut first = [0u8; 128];
    let mark = stubs_mark();
    match File::open(stubs_path(root)) {
        Ok(mut f) => {
            let n = f.read(&mut first).unwrap_or(0);
            !first[..n].starts_with(mark.as_bytes())
        }
        Err(_) => true,
    }
}

/// The stubs by module: `__init__` for `xin`, and one per public submodule (`project`).
type Stubs = BTreeMap<String, String>;

/// Whether the child may have this stub written: it runs the program, so a name it sends must
/// not lead out of `.xin/py/xin/`.
fn is_stub_name(name: &str) -> bool {
    let ok = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    !name.is_empty() && name.bytes().all(ok)
}

/// Write the stubs into `.xin/py/xin/`, with `py.typed`: `__init__.pyi` last, as its mark says
/// that all are there. A submodule is a package, `project/__init__.pyi`: pyright reports an
/// `import xin.project` that finds only a `project.pyi` (it has no source).
fn write_stubs(root: &Path, stubs: &Stubs) -> io::Result<()> {
    let init = stubs_path(root);
    let dir = init.parent().expect("has a parent");
    fs::create_dir_all(dir)?;
    fs::write(dir.join("py.typed"), "")?;
    let write = |path: &Path, text: &str| {
        place_atomically_overwrite(&sibling_tmp(path), path, text, Opts::default())
    };
    for (name, text) in stubs.iter().filter(|(name, _)| *name != "__init__") {
        if !is_stub_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the graph program sent a stub named {name:?}"),
            ));
        }
        let package = dir.join(name);
        fs::create_dir_all(&package)?;
        write(&package.join("__init__.pyi"), text)?;
    }
    if let Some(text) = stubs.get("__init__") {
        write(&init, &format!("{}{text}", stubs_mark()))?;
    }
    Ok(())
}

/// `.xin/py/`: what language servers need to resolve `import` after `xin.use` (D-59): stubs
/// of the `xin` package (its public API, not its source) and every module the evaluation used,
/// as symlinks.
fn py_tree(
    root: &Path,
    modules: &BTreeMap<String, PathBuf>,
    stubs: Option<&Stubs>,
) -> io::Result<()> {
    ignore_xin_dir(root)?;
    let tree = root.join(".xin/py");
    fs::create_dir_all(&tree)?;
    for e in fs::read_dir(&tree)? {
        let e = e?;
        let p = e.path();
        // A real directory is `xin`'s stubs, or not ours: Python's `__pycache__`.
        if p.is_symlink() || !p.is_dir() {
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    if let Some(stubs) = stubs {
        write_stubs(root, stubs)?;
    }
    for (name, path) in modules {
        let link = if path.is_dir() {
            tree.join(name)
        } else {
            tree.join(format!("{name}.py"))
        };
        fs_err::os::unix::fs::symlink(path, link)?;
    }
    Ok(())
}

/// Write the stubs for the project at `root` if they are missing or stale (`xin init`).
/// Starts the interpreter in this process: call it at most once per process.
pub fn ensure_stubs(root: &Path) -> Result<bool> {
    if !stubs_stale(root) {
        return Ok(false);
    }
    pyo3::append_to_inittab!(_xin);
    init_python();
    let stubs = Python::attach(|py| -> PyResult<Stubs> {
        install_library(py)?;
        py.import("xin._stubs")?.call_method0("render")?.extract()
    })
    .map_err(|e| PyError::Python(Python::attach(|py| format_err(py, &e))))?;
    ignore_xin_dir(root).pass()?;
    write_stubs(root, &stubs).pass()?;
    Ok(true)
}

fn format_err(py: Python<'_>, e: &PyErr) -> String {
    let tb = e
        .traceback(py)
        .and_then(|t| t.format().ok())
        .unwrap_or_default();
    format!("{tb}{e}")
}

// ---------------------------------------------------------------- the child

/// The protocol pipe: the child's original stdin and stdout. Python's own stdout goes to stderr.
static PROTO: Mutex<Option<(File, File)>> = Mutex::new(None);

/// The child: run the program at `program` in the project `project`, talking to the parent
/// over stdin and stdout. `stubs`: also render the stubs. `nested`: for a program that nests
/// this project (D-205), which has its folder under that name.
pub fn child(
    project: &Path,
    program: &Path,
    stubs: bool,
    profile: bool,
    nested: Option<&str>,
) -> ! {
    // SAFETY: plain fd juggling before any other thread exists.
    unsafe {
        let pin = libc::dup(0);
        let pout = libc::dup(1);
        libc::dup2(2, 1);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
        libc::dup2(null, 0);
        *PROTO.lock().expect("not poisoned") =
            Some((File::from_raw_fd(pin), File::from_raw_fd(pout)));
    }
    pyo3::append_to_inittab!(_xin);
    init_python();
    let code = Python::attach(|py| -> PyResult<i32> {
        install_library(py)?;
        let run = py.import("xin._run")?;
        let (project, program) = (project.to_string_lossy(), program.to_string_lossy());
        let args = (project.as_ref(), program.as_ref(), stubs, profile, nested);
        run.call_method1("main", args)?.extract()
    });
    let code = code.unwrap_or_else(|e| {
        // A bug of xin's, not the program's output (D-77): to the real stderr.
        Python::attach(|py| {
            if let Ok(sys) = py.import("sys")
                && let Ok(real) = sys.getattr("__stderr__")
            {
                let _ = sys.setattr("stderr", real);
            }
            e.print(py)
        });
        1
    });
    // What the program printed: the process exits without finalizing Python.
    let _ = Python::attach(|py| {
        py.run(
            c"import sys; sys.stdout.flush(); sys.stderr.flush()",
            None,
            None,
        )
    });
    std::process::exit(code);
}

/// Initialise CPython from an isolated configuration: nothing from the environment, a fixed hash
/// seed, no site packages, no bytecode written (D-59, the determinism table).
fn init_python() {
    use pyo3::ffi;
    // SAFETY: the documented initialisation sequence, once per process, before any other use.
    unsafe {
        let mut pre: ffi::PyPreConfig = std::mem::zeroed();
        ffi::PyPreConfig_InitIsolatedConfig(&mut pre);
        pre.utf8_mode = 1;
        check(ffi::Py_PreInitialize(&pre));
        let mut cfg: ffi::PyConfig = std::mem::zeroed();
        ffi::PyConfig_InitIsolatedConfig(&mut cfg);
        cfg.use_hash_seed = 1;
        cfg.hash_seed = 0;
        cfg.site_import = 0;
        cfg.user_site_directory = 0;
        cfg.write_bytecode = 0;
        cfg.install_signal_handlers = 1;
        let home = std::ffi::CString::new(env!("XIN_PY_HOME")).expect("no NUL");
        check(ffi::PyConfig_SetBytesString(
            &mut cfg,
            &mut cfg.home,
            home.as_ptr(),
        ));
        check(ffi::Py_InitializeFromConfig(&cfg));
        ffi::PyConfig_Clear(&mut cfg);
    }
}

unsafe fn check(st: pyo3::ffi::PyStatus) {
    // SAFETY: `st` comes straight from a CPython initialisation call.
    if unsafe { pyo3::ffi::PyStatus_Exception(st) } != 0 {
        let msg = if st.err_msg.is_null() {
            "?".into()
        } else {
            // SAFETY: CPython's error message, a static C string.
            unsafe { std::ffi::CStr::from_ptr(st.err_msg) }
                .to_string_lossy()
                .into_owned()
        };
        eprintln!(
            "xin: can't initialise Python ({}): {msg}",
            env!("XIN_PY_HOME")
        );
        std::process::exit(1);
    }
}

/// Makes the embedded `xin` package importable: a finder and loader on `sys.meta_path` that
/// serve its compiled code, and its source to tracebacks, `inspect` and the stubs.
const LIBRARY_FINDER: &std::ffi::CStr = cr#"
import marshal, sys, _xin
from importlib.machinery import ModuleSpec

class _Library:
    @classmethod
    def find_spec(cls, name, path=None, target=None):
        info = _xin.lib_module(name)
        if info is None:
            return None
        is_pkg, filename = info
        spec = ModuleSpec(name, cls, origin=filename, is_package=is_pkg)
        spec.has_location = True
        return spec

    @staticmethod
    def create_module(spec):
        return None

    @staticmethod
    def exec_module(module):
        exec(marshal.loads(_xin.lib_code(module.__spec__.name)), module.__dict__)

    @staticmethod
    def get_source(name):
        return _xin.lib_source(name)

sys.meta_path.insert(0, _Library)
"#;

fn install_library(py: Python<'_>) -> PyResult<()> {
    py.run(LIBRARY_FINDER, None, None)
}

fn module(
    name: &str,
) -> Option<&'static (
    &'static str,
    bool,
    &'static str,
    &'static str,
    &'static [u8],
)> {
    MODULES.iter().find(|m| m.0 == name)
}

/// The host functions (D-59). The graph logic that is easier in Python is in `py/xin/`.
#[pymodule]
mod _xin {
    use super::*;
    use pyo3::exceptions::{PyRuntimeError, PyValueError};
    use pyo3::types::PyBytes;

    /// Send a message to the parent and wait for its answer (JSON text both ways). Releases the
    /// interpreter while waiting.
    #[pyfunction]
    fn request(py: Python<'_>, msg: &str) -> PyResult<String> {
        py.detach(|| {
            let mut g = PROTO.lock().expect("not poisoned");
            let (r, w) = g
                .as_mut()
                .ok_or_else(|| PyRuntimeError::new_err("no parent"))?;
            super::send_bytes(w, msg.as_bytes())
                .map_err(|e| PyRuntimeError::new_err(format!("parent: {e}")))?;
            match recv_bytes(r) {
                Ok(Some(a)) => String::from_utf8(a)
                    .map_err(|e| PyRuntimeError::new_err(format!("parent: {e}"))),
                Ok(None) => Err(PyRuntimeError::new_err("the parent went away")),
                Err(e) => Err(PyRuntimeError::new_err(format!("parent: {e}"))),
            }
        })
    }

    /// Send a message that has no answer.
    #[pyfunction]
    fn send(msg: &str) -> PyResult<()> {
        let mut g = PROTO.lock().expect("not poisoned");
        let (_, w) = g
            .as_mut()
            .ok_or_else(|| PyRuntimeError::new_err("no parent"))?;
        super::send_bytes(w, msg.as_bytes())
            .map_err(|e| PyRuntimeError::new_err(format!("parent: {e}")))
    }

    /// Validate one node of the graph format (`docs/content/reference/graph-format.md`), as
    /// the graph's parser does, without the rest of the graph (`xin_graph::format::check_node`).
    /// Raises ValueError with a message naming the field.
    #[pyfunction]
    fn check_node(id: &str, node: &str) -> PyResult<()> {
        use xin_graph::format::{FormatError, check_node};
        check_node(id, node).map_err(|e| {
            PyValueError::new_err(match e {
                // The program puts the id in front: `<id>: drv.inputs.x: …`.
                FormatError::Invalid { at, why } => match at.strip_prefix(id) {
                    Some("") => why,
                    Some(rest) => format!("{}: {why}", rest.trim_start_matches('.')),
                    None => format!("{at}: {why}"),
                },
                e => e.to_string(),
            })
        })
    }

    /// Whether the graph format takes `host` as the name of a server (`xin_graph::format::host_ok`).
    #[pyfunction]
    fn host_ok(host: &str) -> bool {
        xin_graph::format::host_ok(host)
    }

    /// The fields of each kind of node, as the graph format reads them (JSON):
    /// `{"kinds": {kind: {"drv": [...], "meta": [...]}}, "resources": [...]}`. The program's
    /// tables come from here, so a field is added once, in `xin_graph::format`.
    #[pyfunction]
    fn node_fields() -> String {
        use std::collections::BTreeMap;
        use xin_graph::format::{KINDS, KindFields, kind_fields, resource_fields};
        #[derive(serde::Serialize)]
        struct Tables {
            kinds: BTreeMap<&'static str, KindFields>,
            resources: Vec<&'static str>,
        }
        let kinds = KINDS
            .iter()
            .map(|k| (*k, kind_fields(k).expect("a known kind")))
            .collect();
        let t = Tables {
            kinds,
            resources: resource_fields(),
        };
        let v = xin_store::to_value(&t).expect("lists of names");
        String::from_utf8(v.pretty()).expect("JSON is UTF-8")
    }

    /// `(is a package, file name)` of a module of the embedded library, or None.
    #[pyfunction]
    fn lib_module(name: &str) -> Option<(bool, &'static str)> {
        module(name).map(|m| (m.1, m.2))
    }

    #[pyfunction]
    fn lib_code<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyBytes>> {
        let m = module(name).ok_or_else(|| PyValueError::new_err(format!("no module {name}")))?;
        Ok(PyBytes::new(py, m.4))
    }

    /// The script of a job with a prelude (D-91), from its parts: `(kind, value)` with kind
    /// `text` (code) or `file` (a shell expression for its path); `args`: the body takes the
    /// job's arguments (D-134). Rendered by the executor's code, so that it can check what
    /// `meta.fork` says.
    #[pyfunction]
    fn fork_script(
        interpreter: String,
        prelude: Vec<(String, String)>,
        body: (String, String),
        args: bool,
    ) -> PyResult<String> {
        use xin_sandbox::fork::{Fork, Part};
        let part = |(k, v): (String, String)| match k.as_str() {
            "text" => Ok(Part::Text(v)),
            "file" => Ok(Part::File(v)),
            _ => Err(PyValueError::new_err(format!("unknown part kind {k:?}"))),
        };
        let f = Fork {
            host: String::new(),
            lang: "python".into(),
            interpreter,
            prelude: prelude.into_iter().map(part).collect::<PyResult<_>>()?,
            body: part(body)?,
            args,
            inputs: vec![],
            env: vec![],
        };
        Ok(f.script(true))
    }

    #[pyfunction]
    fn lib_source(name: &str) -> Option<&'static str> {
        module(name).map(|m| m.3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The child's names for stubs can't lead out of `.xin/py/xin/`.
    #[test]
    fn a_stub_stays_in_its_folder() {
        for good in ["__init__", "project", "types"] {
            assert!(is_stub_name(good), "{good}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "/x", "a.b", "a\0"] {
            assert!(!is_stub_name(bad), "{bad:?}");
        }
    }

    /// What an output's directory has instead of the file that was read: at most ten names.
    #[test]
    fn what_is_there_instead() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        let missing = io::Error::from(io::ErrorKind::NotFound);
        let why = |path: &str| why_not(d, path, &missing);
        assert_eq!(
            why("a"),
            "not there: the output is empty (did the job write \"a\"?)"
        );
        assert_eq!(
            sole_file(d).unwrap_err(),
            "the output is an empty directory, so there is no file to read"
        );
        fs::write(d.join("f0"), "x").unwrap();
        assert_eq!(sole_file(d).unwrap(), d.join("f0"));
        fs::create_dir_all(d.join("sub/deep")).unwrap();
        for i in 1..9 {
            fs::write(d.join(format!("f{i}")), "x").unwrap();
        }
        let ten = "f0, f1, f2, f3, f4, f5, f6, f7, f8, sub/";
        let not_one = "the output is a directory, not a single file; name the file to read: it has";
        assert_eq!(why("a"), format!("not there: the output has {ten}"));
        assert_eq!(sole_file(d).unwrap_err(), format!("{not_one} {ten}"));
        fs::write(d.join("z"), "x").unwrap();
        assert_eq!(
            why("no/such/file"),
            format!("not there: the output has {ten}, … (1 more)")
        );
        assert_eq!(
            sole_file(d).unwrap_err(),
            format!("{not_one} {ten}, … (1 more)")
        );
        assert_eq!(why("sub/x/y"), "not there: \"sub\" has deep/");
        assert_eq!(
            why("sub/deep/x"),
            "not there: \"sub/deep\" is empty (did the job write \"sub/deep/x\"?)"
        );
        assert_eq!(why(""), missing.to_string());
        let other = io::Error::other("else");
        assert_eq!(why_not(d, "a", &other), "else");
        let file =
            "not there: the output is a single file, not a directory (read it without a path)";
        assert_eq!(why_not(&d.join("z"), "a", &missing), file);
        // One directory is no file.
        assert_eq!(
            sole_file(&d.join("sub")).unwrap_err(),
            format!("{not_one} deep/")
        );
    }

    /// Code is the `.py` files of a file or package, without hidden ones and `__pycache__`.
    #[test]
    fn code_of_a_package() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        for f in [
            "p/__init__.py",
            "p/sub/a.py",
            "p/data.txt",
            "p/.hidden.py",
            "p/.git/b.py",
            "p/__pycache__/c.py",
        ] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), f).unwrap();
        }
        let code = |p: &str| {
            let (v, files) = code_at(&d.join(p)).unwrap();
            let files: Vec<String> = files
                .iter()
                .map(|(f, fp)| {
                    assert_eq!(*fp, fingerprint(f));
                    f.strip_prefix(d).unwrap().to_string_lossy().into_owned()
                })
                .collect();
            (String::from_utf8(v.encode()).unwrap(), files.join(" "))
        };
        assert_eq!(
            code("p"),
            (
                r#"{"package":{"__init__.py":"p/__init__.py","sub/a.py":"p/sub/a.py"}}"#.into(),
                "p/__init__.py p/sub/a.py".into()
            )
        );
        assert_eq!(
            code("p/data.txt"),
            (r#"{"file":"p/data.txt"}"#.into(), "p/data.txt".into())
        );
        assert_eq!(code("nope"), (r#"{"missing":true}"#.into(), "".into()));
        // Below a file there is nothing, for another reason than a missing file's.
        assert!(code_at(&d.join("p/data.txt/x")).is_err());
    }

    #[derive(Default)]
    struct Said(Vec<String>);

    impl Host for Said {
        fn nest(&mut self, _: &str, _: &Path, _: &str) -> Nested {
            unreachable!()
        }
        fn ifd_asked(&mut self, jobs: &[&str]) {
            self.0.push(format!("asked {}", jobs.join(" ")));
        }
        fn editor(&mut self, _: &[&str], _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn note(&mut self, _: &str) {
            unreachable!()
        }
        fn output(&mut self, line: &str, stderr: bool) {
            self.0.push(format!("{line} {stderr}"));
        }
        fn message(&mut self, level: Level, text: &str) {
            self.0.push(format!("{level:?} {text}"));
        }
    }

    /// The parent of a program in `root`, given `messages` (JSON) and news of jobs; what it
    /// answered, the graphs it asked to build, and what the host was told.
    struct Asker<'a> {
        parent: Parent<'a>,
        versions: mpsc::Sender<String>,
        asked: mpsc::Receiver<String>,
        halt: AtomicBool,
        to: Vec<u8>,
    }

    impl<'a> Asker<'a> {
        fn new(root: &'a Path, host: &'a mut Said) -> Self {
            let (versions, asked) = mpsc::channel();
            let parent = Parent {
                root,
                host,
                served: MadeFrom::new(),
                read: MadeFrom::new(),
                relied: Relied::default(),
                reported: false,
                reads: Reads::default(),
                shown: PathBuf::new(),
                locks: BTreeSet::new(),
                nested: BTreeMap::new(),
            };
            let (halt, to) = (AtomicBool::new(false), Vec::new());
            Asker {
                parent,
                versions,
                asked,
                halt,
                to,
            }
        }

        /// The program sends `msg`: the answers.
        fn send(&mut self, msg: &str) -> String {
            let msg = Value::decode_lenient(msg.as_bytes()).unwrap();
            self.parent
                .message(&mut self.to, msg, &self.versions)
                .unwrap();
            self.answers()
        }

        fn settled(&mut self, job: &str, r: Settled) -> String {
            self.parent.settled(job.into(), r, &self.halt);
            self.answers()
        }

        fn answers(&mut self) -> String {
            self.parent.reply(&mut self.to).unwrap();
            let to = std::mem::take(&mut self.to);
            let mut from = to.as_slice();
            let mut out = Vec::new();
            while let Some(b) = recv_bytes(&mut from).unwrap() {
                out.push(String::from_utf8(b).unwrap());
            }
            out.join("\n")
        }

        /// The graph it asked to build since, on one line.
        fn version(&mut self) -> Option<String> {
            let v = self.asked.try_recv().ok()?;
            assert!(self.asked.try_recv().is_err(), "one at a time");
            let v = Value::decode_lenient(v.as_bytes()).unwrap();
            Some(String::from_utf8(v.encode()).unwrap())
        }
    }

    fn outputs(paths: &[(&str, &Path)], all: bool) -> Settled {
        let paths = paths
            .iter()
            .map(|(o, p)| ((*o).to_owned(), Ok((*p).to_owned())))
            .collect();
        Ok(Outputs { paths, all })
    }

    /// Reads (D-139): of a source at once, of a job when it is done, each output asked for once.
    #[test]
    fn reads_ask_for_what_they_need() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        fs::write(d.join("a.txt"), "A").unwrap();
        fs::write(d.join("o"), "O").unwrap();
        let mut said = Said::default();
        let mut p = Asker::new(d, &mut said);
        let graph = r#""graph":{"xin":1,"exports":{"no":{}},"nodes":{"s":{"kind":"ingest","drv":{"path":"a.txt"}},"r":{"kind":"reference","drv":{"path":"a.txt"}},"j":{"kind":"build","drv":{"path":["a.txt"]}},"f":{"kind":"fetch","drv":{"path":"a.txt"}}}}"#;
        let read = |id: u32, job: &str, out: &str| {
            format!(
                r#"{{"t":"read",{graph},"reqs":[{{"id":{id},"job":"{job}","output":"{out}","path":""}}]}}"#
            )
        };
        let wait = r#"{"t":"wait"}"#;
        assert_eq!(p.send(&read(1, "s", "out")), "", "no answer before a wait");
        assert_eq!(p.send(&read(2, "r", "out")), "");
        assert_eq!(
            p.send(wait),
            r#"{"answers":[{"id":1,"ok":"A"},{"id":2,"ok":"A"}]}"#
        );
        assert_eq!(p.version(), None, "a source needs no build");
        assert!(!p.parent.reads.asked);

        assert_eq!(p.send(&read(3, "j", "out")), "");
        let v = p.version().unwrap();
        assert!(
            v.starts_with(r#"{"exports":{"xin-ifd":{"j":["out"]}},"nodes":{"f":{"#)
                && v.ends_with(r#","xin":1}"#),
            "{v}"
        );
        assert_eq!(p.send(&read(4, "j", "out")), "");
        assert_eq!(p.version(), None, "asked for already");
        p.send(&read(5, "j", "log"));
        assert!(p.version().unwrap().contains(r#"{"j":["log","out"]}"#));
        p.send(&read(6, "f", "out"));
        let v = p.version().unwrap();
        assert!(v.contains(r#"{"f":["out"],"j":["log","out"]}"#), "{v}");
        assert_eq!(p.send(wait), "");
        assert_eq!(
            p.settled("j", outputs(&[("out", &d.join("o"))], false)),
            r#"{"answers":[{"id":3,"ok":"O"},{"id":4,"ok":"O"}]}"#
        );
        // Not all its outputs yet: the read of another one waits on.
        assert_eq!(p.send(wait), "");
        assert_eq!(
            p.settled("j", outputs(&[("out", &d.join("o"))], true)),
            r#"{"answers":[{"err":"j has no output \"log\"","id":5}]}"#
        );
        // Done: answered at once.
        p.send(&read(7, "j", "out"));
        assert_eq!(p.version(), None);
        assert_eq!(p.send(wait), r#"{"answers":[{"id":7,"ok":"O"}]}"#);
        // A failure stops the build; what still waits, and what is asked later, says so.
        assert_eq!(p.send(wait), "");
        assert_eq!(
            p.settled("x", Err("failed".into())),
            r#"{"answers":[{"err":"building f for xin.read stopped: x failed","id":6}]}"#
        );
        assert!(p.halt.load(Ordering::SeqCst));
        p.send(&read(8, "f", "out"));
        assert_eq!(p.version(), None);
        assert_eq!(
            p.send(wait),
            r#"{"answers":[{"err":"building f for xin.read stopped: x failed","id":8}]}"#
        );
        // The first failure counts.
        p.settled("f", Err("failed too".into()));
        assert_eq!(p.parent.reads.stopped.as_deref(), Some("x failed"));
        assert_eq!(said.0, ["asked j", "asked f"]);
    }

    /// D-206: what the program depended on: the jobs it read or used, and whether each source
    /// it declared was a file.
    #[test]
    fn what_the_program_relied_on() {
        let d = tempfile::tempdir().unwrap();
        let d = d.path();
        fs::write(d.join("f"), "x").unwrap();
        fs::create_dir(d.join("d")).unwrap();
        let mut said = Said::default();
        let mut p = Asker::new(d, &mut said);
        for path in ["f", "d", "none"] {
            p.send(&format!(r#"{{"t":"source","path":"{path}"}}"#));
        }
        p.send(
            r#"{"t":"read","graph":{"nodes":{"unread":{"kind":"build"}}},"reqs":[{"id":1,"job":"a","output":"out","path":"","ls":false,"real":false}]}"#,
        );
        p.send(r#"{"t":"use","graph":{"nodes":{}},"job":"lib","output":"out"}"#);
        let mut relied = p.parent.relied;
        assert_eq!(relied.jobs, ["a", "lib"].map(String::from).into());
        // The missing one is among the files it was made from (D-137).
        assert_eq!(
            relied.kinds,
            [(d.join("f"), Some(true)), (d.join("d"), Some(false))].into()
        );
        assert_eq!(relied.changed(), None);
        fs::write(d.join("f"), "y").unwrap();
        assert_eq!(relied.changed(), None, "its content isn't its kind");
        fs::remove_file(d.join("f")).unwrap();
        assert_eq!(relied.changed(), Some(d.join("f").as_path()));
        fs::create_dir(d.join("f")).unwrap();
        assert_eq!(relied.changed(), Some(d.join("f").as_path()));
        relied.refresh();
        assert_eq!(relied.changed(), None);
    }

    /// The job that failed is named to its own readers as such.
    #[test]
    fn a_failed_job_is_named_to_its_readers() {
        let d = tempfile::tempdir().unwrap();
        let mut said = Said::default();
        let mut p = Asker::new(d.path(), &mut said);
        let req = |id, job| {
            format!(
                r#"{{"id":{id},"job":"{job}","output":"out","path":"","ls":false,"real":false}}"#
            )
        };
        p.send(&format!(
            r#"{{"t":"read","graph":{{"nodes":{{}}}},"reqs":[{},{}]}}"#,
            req(1, "a"),
            req(2, "b")
        ));
        assert_eq!(p.send(r#"{"t":"wait"}"#), "");
        assert_eq!(
            p.settled("b", Err("broke".into())),
            r#"{"answers":[{"err":"building b for xin.read failed: b broke","id":2},{"err":"building a for xin.read stopped: b broke","id":1}]}"#
        );
        assert_eq!(said.0, ["asked a b"]);
    }

    /// The program gets the project's files only, by plain paths (D-75).
    #[test]
    fn the_program_sees_only_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.py"), "A").unwrap();
        fs::write(tmp.path().join("b.py"), "B").unwrap();
        fs::write(tmp.path().join("p.py"), "B").unwrap();
        let mut said = Said::default();
        let mut p = Asker::new(&root, &mut said);
        let r = root.display();
        assert_eq!(
            p.send(&format!(
                r#"{{"t":"exists","paths":["{r}/a.py","{r}/no.py","a.py","{r}/../b.py","{r}.py","/etc/passwd"]}}"#
            )),
            r#"{"exists":[true,false,false,false,false,false]}"#
        );
        let mut code = |path: String| p.send(&format!(r#"{{"t":"code","path":"{path}"}}"#));
        assert_eq!(code(format!("{r}/a.py")), r#"{"file":"A"}"#);
        for bad in [format!("{r}/../b.py"), format!("{r}.py"), "a.py".into()] {
            assert_eq!(
                code(bad.clone()),
                format!(
                    r#"{{"err":"{bad} is outside the project: code comes from the project or from nodes"}}"#
                )
            );
        }
        let served: Vec<&PathBuf> = p.parent.served.keys().collect();
        assert_eq!(served, [&root.join("a.py")]);

        p.send(r#"{"t":"print","stream":"stdout","text":"x"}"#);
        p.send(r#"{"t":"print","stream":"stderr","text":"y"}"#);
        p.send(r#"{"t":"message","level":"warning","text":"w"}"#);
        assert!(!p.parent.reported);
        p.send(r#"{"t":"message","level":"error","text":"e"}"#);
        assert!(p.parent.reported);
        assert_eq!(said.0, ["x false", "y true", "Warning w", "Error e"]);
    }

    /// The end between two messages is the end; any other failure is one.
    #[test]
    fn the_end_of_the_messages() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("broken"))
            }
        }
        let mut b = Vec::new();
        send_bytes(&mut b, b"ab").unwrap();
        let mut r = b.as_slice();
        assert_eq!(recv_bytes(&mut r).unwrap().unwrap(), b"ab");
        assert!(recv_bytes(&mut r).unwrap().is_none());
        assert!(recv_bytes(&mut &b[..5]).is_err(), "cut short");
        assert!(recv_bytes(&mut Broken).is_err());
    }

    /// SIGPIPE is held back only while the program runs, and the profiler isn't on by itself.
    #[test]
    fn sigpipe_is_blocked_for_the_run_only() {
        fn blocked() -> bool {
            // SAFETY: reads this thread's signal mask into a zeroed set.
            unsafe {
                let mut now: libc::sigset_t = std::mem::zeroed();
                libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut now);
                libc::sigismember(&now, libc::SIGPIPE) == 1
            }
        }
        assert!(!blocked());
        let held = NoSigpipe::new();
        assert!(blocked());
        // SAFETY: this thread's own signal, blocked: it stays pending until `held` takes it.
        unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGPIPE) };
        drop(held);
        assert!(!blocked());
        assert!(!Said::default().profile());
    }
}
