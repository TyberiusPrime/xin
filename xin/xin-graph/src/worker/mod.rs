//! Workers (D-211): other machines that run jobs, and own nothing. xin starts `xin worker serve
//! <dir>` there over ssh ([`serve`]), and [`Worker`] is this side of it: it sends a job's inputs,
//! waits while it runs, brings its record, logs and outputs home, and claims the result there.
//!
//! All of a build's jobs on a worker share one connection ([`xin_remote::mux`]), a channel each.
//! On a job's channel (messages as [`xin_remote::wire`] has them):
//! - → of an impure job, `{"holes?": …}` ← `{"open": true}`: the worker has what they ask for;
//! - → the inputs: `{"have?": …}` ← `{"missing": …}`, → the objects and Nix paths;
//! - → `{"run": …}` ([`Run`]) ← `{"arrived": true}`: all it needs is there ← `{"started": [word]}`
//!   once it has its CPUs (the words: what an impure job has of the host) ← `{"ended": …}` ([`Ended`]); meanwhile → `{"cancel": true}` kills it;
//! - ← `{"log": name, "bytes": n}` and the log, for both.
//!
//! A job that started goes on if the connection is lost ([`left`]). → `{"attach": …}` ([`Run`]), before all else,
//! asks for it, or for how it ended: ← `{"started": …}`, and on as above; or ← `{"none": true}`.
//!
//! The outputs stay there. On a channel of their own: → `{"get": [oh]}` ← them with their closure,
//! as the inputs went, ← `{"sent": true}`.
//!
//! The first channel says hello: → `{"hello": 3, "home", "build"}` ← `{"v": 3, "cpus", "memory", "xin",
//! "ends_with_login", "left"}`, ← `{"objects": {oh: bytes}}`, `{"nix": [path]}`: all it has. At the end of a build → `{"forget": [ih]}` ← `{"forgot": true}`:
//! those results are at home. An `{"error": why}` ends a channel.

mod client;
mod gate;
mod left;
mod server;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use xin_remote::wire::PushError;
use xin_sandbox::cgroup::Usage;
use xin_sandbox::exec::{ExecError, Failure};
use xin_sandbox::holes::{Holes, Info};
use xin_sandbox::{Hints, Input, JobKind};
use xin_store::canon::MAX_SAFE_INT;
use xin_store::{
    CanonBytes, Capture, Forbidden, Ih, NixPath, Oh, Passed, Report, Snap, Store, Value,
};
use xin_store::{Log, StoreError};

pub use client::{Link, Totals, Worker};
pub(crate) use client::{left_at, not_left};
pub use server::{Host, clean, open, serve};

use crate::format::Cpus;
use crate::world::{Need, Site};
use crate::{Graph, Node};

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Wire(#[from] Passed<PushError>),
    #[error(transparent)]
    Exec(#[from] Passed<ExecError>),
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Io(#[from] Passed<std::io::Error>),
    /// It asks for more than there is.
    #[error("{0}")]
    NoRoom(String),
    /// An impure job asks for something of the host that isn't there (D-197).
    #[error("{0}")]
    Holes(String),
    /// An input is neither here nor there any more.
    #[error("its input {0} was only there, and the connection was lost since")]
    Gone(Oh),
    #[error("could not connect: {0}")]
    Unreachable(String),
    /// Since it started.
    #[error(
        "the connection was lost ({0}), and isn't there again; the job goes on: the next build gets its result"
    )]
    GoesOn(String),
    #[error("the connection was lost, and its job with it{}", if *.ends_with_login {
        ": processes there end with the last login (\"loginctl enable-linger\" there changes that)"
    } else {
        ": was the worker restarted?"
    })]
    Ended { ends_with_login: bool },
    /// What it said, when the connection was lost.
    #[error("{0}")]
    There(String),
    #[error("not the id of a store: {0:?}")]
    Home(String),
    #[error("it runs another xin ({0}): both sides need the same version")]
    OtherXin(String),
    #[error(
        "{} is not a worker's directory: xin empties those, so it takes a new one, or one it made",
        .0.display()
    )]
    NotAWorkers(std::path::PathBuf),
}

/// The version of what is said on the channels.
const PROTOCOL: i64 = 3;

/// The workers of an evaluation, and which jobs go to which.
#[derive(Default)]
pub struct Workers<'a> {
    pub sites: Vec<&'a dyn Site>,
    /// Job globs, and the site (its place in `sites`) the jobs they match go to. The first match
    /// counts.
    pub on: Vec<(globset::GlobMatcher, usize)>,
    /// The sites that run what else is worth it, as xin sees it.
    pub auto: Vec<usize>,
    /// Where xin chose to run jobs; the others of those run here.
    pub chosen: Mutex<HashMap<String, usize>>,
}

impl Workers<'_> {
    /// The site the job `id` of `graph` goes to; `None`: it runs here. A netbuild does: its
    /// secrets stay, and the worker may have no network. An impure job can go: often only the
    /// worker has the GPU (D-197).
    pub fn of(&self, graph: &Graph, id: &str) -> Option<usize> {
        if !matches!(graph.nodes.get(id), Some(Node::Build(b)) if b.kind != JobKind::Netbuild) {
            return None;
        }
        self.named(id).or_else(|| self.choices().get(id).copied())
    }

    fn named(&self, id: &str) -> Option<usize> {
        let on = self.on.iter().find(|(g, _)| g.is_match(id));
        on.map(|(_, i)| *i)
    }

    fn choices(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.chosen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether xin chooses where the job `id` of `graph` runs. Not that of an impure job: what it
    /// asks for may be on one machine only. Nor that of a job with a prelude, which it shares
    /// with others here only.
    pub fn free(&self, graph: &Graph, id: &str) -> bool {
        !self.auto.is_empty()
            && matches!(graph.nodes.get(id), Some(Node::Build(b)) if b.kind == JobKind::Build && b.fork.is_none())
            && self.named(id).is_none()
    }

    /// The job `id` runs at `site`, or here.
    pub(crate) fn choose(&self, id: &str, site: Option<usize>) {
        let mut all = self.choices();
        match site {
            Some(s) => all.insert(id.to_owned(), s),
            None => all.remove(id),
        };
    }
}

/// A job to run.
#[serde_as]
#[derive(Serialize, Deserialize)]
struct Run {
    /// What its recipe must hash to: a worker with another sandbox would make another job of it.
    ih: Ih,
    recipe: Value,
    job_id: Option<String>,
    group: Option<String>,
    snapshot: Option<Snap>,
    check: Option<String>,
    cpus: CpusMsg,
    memory_bytes: Option<u64>,
    pids: Option<u64>,
    timeout_ms: Option<u64>,
    trace: bool,
    /// The memory it is expected to use (D-46).
    reserve: u64,
    /// It is run with nothing beside it (an OOM retry, D-51).
    alone: bool,
    /// Of the jobs waiting there, the highest starts first.
    priority: u64,
    forbidden: Vec<ForbiddenMsg>,
    /// An impure job's, as declared (D-197).
    holes: Option<Holes>,
    /// The last run there whose result is here: another one is wanted.
    had: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CpusMsg {
    Count(usize),
    All,
    Exclusive,
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct ForbiddenMsg {
    label: String,
    #[serde_as(as = "CanonBytes")]
    bytes: Vec<u8>,
}

/// A number as a message can hold it.
fn safe(n: u64) -> u64 {
    n.min(MAX_SAFE_INT as u64)
}

impl Run {
    fn new(ih: Ih, recipe: Value, hints: &Hints, need: &Need, had: Option<String>) -> Run {
        Run {
            ih,
            recipe,
            job_id: hints.job_id.clone(),
            group: hints.group.clone(),
            snapshot: hints.snapshot,
            check: hints.check.clone(),
            cpus: match need.cpus {
                Cpus::Count(n) => CpusMsg::Count(n),
                Cpus::All => CpusMsg::All,
                Cpus::Exclusive => CpusMsg::Exclusive,
            },
            memory_bytes: hints.limits.memory_bytes.map(safe),
            pids: hints.limits.pids.map(safe),
            timeout_ms: hints.timeout.map(|t| safe(t.as_millis() as u64)),
            trace: hints.trace,
            reserve: safe(need.reserve),
            alone: need.alone,
            priority: safe(need.priority),
            // No secrets: only netbuilds have those, and they stay at home.
            forbidden: hints
                .forbidden
                .iter()
                .filter(|f| !f.secret)
                .map(|f| ForbiddenMsg {
                    label: f.label.clone(),
                    bytes: f.bytes.clone(),
                })
                .collect(),
            holes: hints.holes.as_ref().map(|h| h.holes.clone()),
            had,
        }
    }

    fn ask(&self) -> left::Ask {
        left::Ask {
            ih: self.ih,
            trace: self.trace,
            limits: left::Limits {
                memory_bytes: self.memory_bytes,
                timeout_ms: self.timeout_ms,
                pids: self.pids,
                alone: self.alone,
            },
            had: self.had.clone(),
        }
    }

    fn cpus(&self) -> Cpus {
        match self.cpus {
            CpusMsg::Count(n) => Cpus::Count(n),
            CpusMsg::All => Cpus::All,
            CpusMsg::Exclusive => Cpus::Exclusive,
        }
    }

    fn forbidden(&self) -> Vec<Forbidden> {
        self.forbidden
            .iter()
            .map(|f| Forbidden::new(&f.label, f.bytes.clone()))
            .collect()
    }
}

/// How a job ended.
#[serde_as]
#[derive(Serialize, Deserialize)]
struct Ended {
    /// Of a job that succeeded.
    outputs: BTreeMap<String, Oh>,
    /// How big those are, in bytes.
    sizes: BTreeMap<Oh, u64>,
    failure: Option<FailureMsg>,
    wall_ms: u64,
    usage: UsageMsg,
    stdout: Log,
    stderr: Log,
    record: Value,
    captures: Vec<CaptureMsg>,
    captures_total: u64,
    info: Option<Info>,
}

/// The failures of a build; a netbuild's (a mismatch) can't come from a worker.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FailureMsg {
    Exit(i32),
    Signal(i32),
    OutOfMemory,
    TimeoutMs(u64),
    Cancelled,
    Deadlock(String),
    Commit(String),
    InputChanged(String),
}

impl From<&Failure> for FailureMsg {
    fn from(f: &Failure) -> FailureMsg {
        match f {
            Failure::Exit(c) => FailureMsg::Exit(*c),
            Failure::Signal(s) => FailureMsg::Signal(*s),
            Failure::OutOfMemory => FailureMsg::OutOfMemory,
            Failure::Timeout(t) => FailureMsg::TimeoutMs(safe(t.as_millis() as u64)),
            Failure::Cancelled => FailureMsg::Cancelled,
            Failure::Deadlock(s) => FailureMsg::Deadlock(s.clone()),
            Failure::Commit(s) => FailureMsg::Commit(s.clone()),
            Failure::InputChanged(s) => FailureMsg::InputChanged(s.clone()),
            Failure::Mismatch { expected, got } => {
                FailureMsg::Commit(format!("expected {expected}, got {got}"))
            }
        }
    }
}

impl From<FailureMsg> for Failure {
    fn from(f: FailureMsg) -> Failure {
        match f {
            FailureMsg::Exit(c) => Failure::Exit(c),
            FailureMsg::Signal(s) => Failure::Signal(s),
            FailureMsg::OutOfMemory => Failure::OutOfMemory,
            FailureMsg::TimeoutMs(ms) => Failure::Timeout(std::time::Duration::from_millis(ms)),
            FailureMsg::Cancelled => Failure::Cancelled,
            FailureMsg::Deadlock(s) => Failure::Deadlock(s),
            FailureMsg::Commit(s) => Failure::Commit(s),
            FailureMsg::InputChanged(s) => Failure::InputChanged(s),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct UsageMsg {
    cpu_user_us: u64,
    cpu_system_us: u64,
    memory_peak_bytes: u64,
    read_bytes: u64,
    write_bytes: u64,
    pids_peak: u64,
    oom_kills: u64,
}

impl From<&Usage> for UsageMsg {
    fn from(u: &Usage) -> UsageMsg {
        UsageMsg {
            cpu_user_us: safe(u.cpu_user_usec),
            cpu_system_us: safe(u.cpu_system_usec),
            memory_peak_bytes: safe(u.memory_peak_bytes),
            read_bytes: safe(u.read_bytes),
            write_bytes: safe(u.write_bytes),
            pids_peak: safe(u.pids_peak),
            oom_kills: safe(u.oom_kills),
        }
    }
}

impl From<UsageMsg> for Usage {
    fn from(u: UsageMsg) -> Usage {
        Usage {
            cpu_user_usec: u.cpu_user_us,
            cpu_system_usec: u.cpu_system_us,
            memory_peak_bytes: u.memory_peak_bytes,
            read_bytes: u.read_bytes,
            write_bytes: u.write_bytes,
            pids_peak: u.pids_peak,
            oom_kills: u.oom_kills,
        }
    }
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct CaptureMsg {
    #[serde_as(as = "CanonBytes")]
    path: Vec<u8>,
    offset: u64,
    pattern: String,
    excerpt: String,
}

impl From<&Capture> for CaptureMsg {
    fn from(c: &Capture) -> CaptureMsg {
        CaptureMsg {
            path: c.path.as_os_str().as_encoded_bytes().to_vec(),
            offset: safe(c.offset),
            pattern: c.pattern.clone(),
            excerpt: c.excerpt.clone(),
        }
    }
}

impl From<CaptureMsg> for Capture {
    fn from(c: CaptureMsg) -> Capture {
        use std::os::unix::ffi::OsStringExt;
        Capture {
            path: std::ffi::OsString::from_vec(c.path).into(),
            offset: c.offset,
            pattern: c.pattern,
            excerpt: c.excerpt,
        }
    }
}

pub(crate) type Objects = std::collections::BTreeSet<Oh>;
pub(crate) type NixPaths = std::collections::BTreeSet<NixPath>;

/// `roots` and `nix` with all they need at run time.
fn closure(
    store: &Store,
    roots: impl IntoIterator<Item = Oh>,
    mut nix: NixPaths,
) -> Result<(Objects, NixPaths), Report<StoreError>> {
    let objects = store.closure(roots)?;
    for oh in &objects {
        nix.extend(store.nix_refs(oh)?);
    }
    Ok((objects, store.nix_closure(nix)?))
}

/// What a job binds: its inputs and base, with all they need; without the objects `but`.
pub(crate) fn needs(
    store: &Store,
    job: &xin_sandbox::BuildJob,
    but: &Objects,
) -> Result<(Objects, NixPaths), Report<StoreError>> {
    let refs = job.inputs.values().flat_map(Input::refs);
    let refs: Vec<_> = refs.chain([job.base.clone()]).collect();
    closure(
        store,
        refs.iter()
            .filter_map(|r| r.object())
            .filter(|oh| !but.contains(oh)),
        refs.iter().filter_map(|r| r.nix().cloned()).collect(),
    )
}
