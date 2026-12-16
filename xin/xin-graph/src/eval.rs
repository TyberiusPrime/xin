//! Evaluating a graph (D-36, D-46, D-47): ingest, fetch and resolve the leaves, then for
//! each build node compute its IH and either use an existing realisation (cache hit) or
//! build it. Independent nodes run in parallel within the machine's budget; lookups are
//! batched per wave. A failure stops the node's dependents, not its siblings.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use fs_err as fs;

use xin_remote::{FetchError, Fetched, Remote};
use xin_sandbox::{
    BuildJob, ExprInput, ExprSpec, Hints, How, Input, Limits, NixSpec, Ref, Status as BuildStatus,
    Supervisor,
};
use xin_store::{
    AttachedHit, ClaimOutcome, Forbidden, HashKind, Id, Ingested, LockError, LockFile, NixPath,
    Pass, Passed, Referenced, Report, Store, StoreError, Value, passed, passed_as,
};

use crate::format::{
    BuildNode, Cpus, FormatError, Graph, InputExpr, Needs, Node, RefExpr, topo_order,
};
use crate::hosts::{Candidate, HostEvent, Hosts, Plan};
use crate::sched::{Admission, Budget, pin_thread};
use petgraph::Direction::Incoming;

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error(transparent)]
    Format(#[from] Passed<FormatError>),
    #[error(transparent)]
    Lock(#[from] Passed<LockError>),
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
}

/// What happened to one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ingested {
        oh: Id,
        how: Ingested,
    },
    /// A literal's files (D-85), committed; `new`: the object wasn't in the store yet.
    Written {
        oh: Id,
        new: bool,
    },
    /// Used where it is, its content pinned (D-62).
    Referenced {
        oh: Id,
        how: Referenced,
    },
    Resolved {
        path: NixPath,
        how: How,
    },
    /// `from`: the attached store it was glued in from (D-42).
    Fetched {
        oh: Id,
        ih: Id,
        how: xin_sandbox::fetch::How,
        pin: String,
        from: Option<String>,
    },
    /// A realisation existed and all its outputs are present; `from` names the attached
    /// store it was found in (its outputs are glued into the project store, D-42).
    Cached {
        ih: Id,
        outputs: BTreeMap<String, Id>,
        from: Option<String>,
    },
    /// `into`: the attached store the outputs were placed into (D-43).
    /// `again_for`: an ephemeral job made again (D-115), and one job that needed it.
    Built {
        ih: Id,
        outputs: BTreeMap<String, Id>,
        claim: ClaimOutcome,
        wall: Duration,
        into: Option<String>,
        again_for: Option<String>,
    },
    /// Copied into the store the graph wants it in (`xin store locations makeitso`, D-45):
    /// `from` where the project had it, `into` where it is now (`None`: the project store).
    Placed {
        ih: Id,
        outputs: BTreeMap<String, Id>,
        from: Option<String>,
        into: Option<String>,
    },
    Failed {
        why: String,
        ih: Option<Id>,
        record: Option<String>,
        kept: Option<String>,
    },
    /// The IH has conflicting realisations (D-4); dependents must not run (D-22).
    Blocked {
        ih: Id,
    },
    /// A check (D-93) ran a netbuild or fetch again, and the network gave other content than
    /// its pin: `before` the pin, `now` what came (output names, or `sha256`/`commit`, to an
    /// `oh_…` or a hash). Not a conflict: the pin stays. `record`: the run's execution record.
    Differs {
        ih: Id,
        before: BTreeMap<String, String>,
        now: BTreeMap<String, String>,
        record: Option<String>,
    },
    /// A dependency did not succeed.
    Skipped {
        because: String,
    },
    /// Not finished when a new version of the graph was taken (D-53): cancelled, or
    /// finished into the new version. `ih` if it had one.
    Superseded {
        ih: Option<Id>,
    },
}

impl Status {
    pub fn ok(&self) -> bool {
        matches!(
            self,
            Status::Ingested { .. }
                | Status::Written { .. }
                | Status::Referenced { .. }
                | Status::Fetched { .. }
                | Status::Resolved { .. }
                | Status::Cached { .. }
                | Status::Built { .. }
                | Status::Placed { .. }
        )
    }

    /// The store a successful job's outputs are in: an attached one by name, or `None` for
    /// the project store (D-42, D-43). Recorded in snapshots.
    pub fn store(&self) -> Option<&str> {
        match self {
            Status::Ingested {
                how: xin_store::Ingested::Glued { from },
                ..
            } => Some(from),
            Status::Fetched { from, .. } | Status::Cached { from, .. } => from.as_deref(),
            Status::Built { into, .. } | Status::Placed { into, .. } => into.as_deref(),
            _ => None,
        }
    }

    /// The word recorded in snapshots and shown by `xin snapshot list`.
    pub fn state(&self) -> &'static str {
        match self {
            Status::Ingested { .. } => "ingested",
            Status::Written { .. } => "written",
            Status::Referenced { .. } => "referenced",
            Status::Fetched { .. } => "fetched",
            Status::Resolved { .. } => "resolved",
            Status::Cached { .. } => "cached",
            Status::Built { .. } => "built",
            Status::Placed { .. } => "placed",
            Status::Failed { .. } => "failed",
            Status::Blocked { .. } => "blocked",
            Status::Differs { .. } => "differs",
            Status::Skipped { .. } => "skipped",
            Status::Superseded { .. } => "superseded",
        }
    }
}

#[derive(Default)]
pub struct Evaluation {
    /// In evaluation order.
    pub nodes: Vec<(String, Status)>,
    /// What was downloaded, per remote (D-50).
    pub transfers: BTreeMap<String, Fetched>,
    /// Remotes that were down, and the jobs decided while they were (D-47): built here, or
    /// failed, although that remote might have had them.
    pub soft_misses: BTreeMap<String, SoftMisses>,
    /// A new version was taken before this one was done (D-53).
    pub superseded: bool,
    /// The evaluation was interrupted ([`Context::interrupt`]): what had no status yet is
    /// `superseded`, and recorded as `interrupted`.
    pub interrupted: bool,
    /// The running builds that were cancelled then (superseded or interrupted).
    pub cancelled: Vec<String>,
    /// The lock keys each job used (D-100): recorded in the snapshot result, so a pruned
    /// clone keeps only the pins its jobs need. Over a watch session, a job's keys of every
    /// version so far.
    pub lock_used: BTreeMap<String, BTreeSet<Id>>,
}

/// A remote was down during a lookup: why, and the jobs that missed everywhere else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoftMisses {
    pub why: String,
    pub jobs: Vec<String>,
}

impl Evaluation {
    pub fn ok(&self) -> bool {
        self.nodes.iter().all(|(_, s)| s.ok())
    }
}

pub struct Context<'a> {
    pub store: &'a Store,
    pub sup: &'a Supervisor,
    /// Project root: relative ingest paths and flakes are resolved against it, and it
    /// must not appear in outputs.
    pub root: &'a Path,
    pub lock: &'a Path,
    /// Other stores, by name, in lookup order after `store` (D-12, D-42).
    pub attached: &'a [(String, Store)],
    /// xin servers, in lookup order after `attached` (D-47, D-50).
    pub remotes: &'a [Remote],
    /// Told when a fork host started or can't be used (D-91), from the evaluating thread.
    pub hosts: Option<&'a (dyn Fn(&HostEvent) + Sync)>,
    /// A reproducibility check (D-93): run these jobs again although their result exists.
    pub check: Option<&'a Check>,
    /// Told what the evaluation is doing whenever that may have changed, from the evaluating
    /// thread (for a status line). Called often: it should be cheap.
    pub load: Option<&'a (dyn Fn(&Load) + Sync)>,
    /// Once set (Ctrl-C), stop: running builds are cancelled, nothing new starts, no new
    /// version is taken, and the current version is reported to `done` as interrupted.
    pub interrupt: Option<&'a AtomicBool>,
}

/// What an evaluation is doing at a moment ([`Context::load`]). Counts of the current
/// version's nodes, but for `stopping`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// Nodes of the version.
    pub total: usize,
    /// …with a status (cache hits included).
    pub done: usize,
    /// …of them failed (or were blocked).
    pub failed: usize,
    /// Builds, ingests, fetches and Nix evaluations running.
    pub running: usize,
    /// Waiting for CPUs or memory.
    pub queued: usize,
    /// Ready, being looked up in the stores: is there a result already, or must it run?
    pub deciding: usize,
    /// Waiting for objects to be downloaded from a remote.
    pub downloading: usize,
    /// Running tasks of a superseded version that weren't carried over: cancelled, ending.
    pub stopping: usize,
    /// The `running` jobs, and when each started (longest-running first).
    pub jobs: Vec<(String, std::time::Instant)>,
}

impl Load {
    /// Nodes waiting for their inputs to be done.
    pub fn blocked(&self) -> usize {
        self.total.saturating_sub(
            self.done + self.running + self.queued + self.deciding + self.downloading,
        )
    }
}

/// A reproducibility check (D-93). Its jobs run again, skipping the lookup, and claim their
/// outputs as any rebuild does: [`Status::Built`] with [`ClaimOutcome::Same`] or
/// [`ClaimOutcome::Conflict`]. Nothing new is built: a job whose IH has no claim (its inputs
/// changed since the snapshot checked) is [`Status::Skipped`], and so is a job to check whose
/// IH isn't the one given. A job whose outputs were forgotten is rebuilt (that checks it too).
#[derive(Clone, Debug, Default)]
pub struct Check {
    pub jobs: HashMap<String, CheckJob>,
    /// The session (`refs/checks/…`), in the execution records.
    pub session: String,
    /// Jobs with a prelude run without a fork host (D-91).
    pub cold: bool,
    /// No job to check starts after this; those not started yet keep their result
    /// ([`Status::Cached`]).
    pub deadline: Option<std::time::Instant>,
}

/// A job to check.
#[derive(Clone, Debug)]
pub struct CheckJob {
    /// The IH whose result is checked (the snapshot's).
    pub ih: Id,
    /// The attached store its result is placed in (D-43), whose claim it is checked against.
    pub placed: Option<String>,
    /// The order: lower first, when CPUs are short. A job of a group in which a check found a
    /// difference goes after every job of other groups.
    pub rank: u64,
    /// Run with these CPUs instead of the declared ones (`--vary-cores`).
    pub cpus: Option<Cpus>,
}

/// Why `xin check` started a job with a prelude without a host (D-91).
pub const CHECKED_COLD: &str = "checked cold (xin check --cold)";

/// Fetches running at once. They wait on the network, not on our CPUs, so they don't count
/// against the budget (D-46).
const FETCH_SLOTS: usize = 4;
/// Downloads from one remote at once (D-47, D-50).
const DOWNLOAD_SLOTS: usize = 2;
/// The memory reserved for a build that declares none and has no history (D-46).
const DEFAULT_RESERVATION: u64 = 1 << 30;
/// Ingest hashes and copies on one CPU, streaming.
const INGEST_RESERVATION: u64 = 256 << 20;
/// A Nix evaluation (of nixpkgs, say) easily takes a gigabyte or two.
const NIX_RESERVATION: u64 = 2 << 30;

/// [`evaluate_with`] the resources of this machine.
pub fn evaluate(
    cx: &Context,
    graph: &Graph,
    targets: &[String],
    progress: &mut dyn FnMut(&str, &Status),
) -> Result<Evaluation, Report<EvalError>> {
    evaluate_with(cx, graph, targets, Budget::detect(), progress)
}

/// A build node whose inputs are known: its job and IH.
#[derive(Clone)]
struct Ready {
    id: String,
    job: BuildJob,
    ih: Id,
    /// `meta.trace` (D-57).
    trace: bool,
    /// A netbuild's expected output (D-83): `drv.oh` or the lock's pin. While it is
    /// unknown, `ih` is the recipe hash, and the job runs without a lookup.
    expected: Option<Id>,
    /// The identity of the fork host it may run in (D-91), once it is queued; `None` for a
    /// job without a prelude, or one that runs cold anyway (placed, traced).
    host: Option<Id>,
    /// Its fork host, or why it runs cold, once it is admitted.
    fork: Option<xin_sandbox::ForkHint>,
    /// A job to check (D-93) that runs although it has a result: that result, kept if the
    /// check's deadline passes before it starts.
    checked: Option<Box<Settled>>,
    /// An ephemeral job run again because a job that uses it has to run (D-115): the
    /// outputs it is expected to make, and the first job that needed them.
    remake: Option<(BTreeMap<String, Id>, String)>,
}

impl Ready {
    /// What `d/` holds under `ih`: the recipe, or a netbuild's identity (D-83).
    fn identity(&self) -> Value {
        match (self.job.net, self.expected) {
            (true, Some(oh)) => xin_sandbox::exec::netbuild_identity(&oh),
            _ => self.job.recipe(),
        }
    }
}

/// The lock key of a netbuild (D-83): its recipe hash.
fn netbuild_key(recipe: &Id) -> Value {
    Value::object([
        ("kind", Value::str("netbuild")),
        ("recipe", Value::id(*recipe)),
    ])
}

fn netbuild_pin_value(oh: &Id) -> Value {
    Value::object([("oh", Value::id(*oh))])
}

/// A netbuild's pin in `lock`, if any.
fn netbuild_pin(lock: &LockFile, recipe: &Id) -> Option<Id> {
    match &lock.get(&netbuild_key(recipe))?.pin {
        Value::Object(m) => match m.get("oh") {
            Some(Value::Str(s)) => Id::parse_as(HashKind::Oh, s).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// What waits for CPUs and memory: a build that missed, or an ingest or Nix node.
enum Work {
    Build(Box<Ready>),
    Leaf(String),
}

struct Queued {
    work: Work,
    cpus: Cpus,
    reserve: u64,
    priority: u64,
    /// An OOM retry reserving the whole budget (D-51): its reservation is fixed.
    alone: bool,
}

enum Done {
    /// `token`: its admission; `None` for a fetch (a fetch slot). `task`: see [`Run::tasks`].
    Leaf {
        task: u64,
        id: String,
        token: Option<u64>,
        result: NodeResult,
        lock: LockFile,
    },
    /// `oom`: killed by the OOM killer without a declared limit; it may run again.
    /// `used`: what a successful run used, for estimates (D-53).
    Build {
        task: u64,
        id: String,
        token: u64,
        result: NodeResult,
        oom: Option<Box<Ready>>,
        used: Option<Learned>,
        /// A netbuild's first result (D-83): its lock key and output, to pin.
        pin: Option<(Value, Id)>,
        /// An ephemeral job run again (D-115): the outputs it was to make, and for whom.
        remake: Option<(BTreeMap<String, Id>, String)>,
    },
    /// An object and its closure from remote number `remote`.
    Download {
        oh: Id,
        remote: usize,
        result: Result<Fetched, Report<FetchError>>,
    },
    /// A new version of the graph (D-53).
    Version(Box<Version>),
    /// The watcher is done.
    NoMore,
}

/// What a job does once the objects it waits for are downloaded.
enum After {
    /// A build that missed: queue it for the machine.
    Run(Queued),
    /// A remote hit the user wants (a target): it is done.
    Finish(Status, Option<BTreeMap<String, Ref>>),
}

/// Remote-only objects and their downloads (D-47, D-50). An object is downloaded once
/// (with its closure), however many jobs wait for it, from the first remote that
/// announced it; a failed download tries the next one.
struct Transfers {
    /// Per object announced in a remote's lookup answer: the remotes that have it.
    sources: HashMap<Id, Vec<usize>>,
    /// Per object being downloaded: which of its sources is being tried.
    tried: HashMap<Id, usize>,
    /// Per remote: objects waiting for a slot, and downloads running.
    queues: Vec<VecDeque<Id>>,
    running: Vec<usize>,
    waiters: HashMap<Id, Vec<String>>,
    pending: HashMap<String, (After, BTreeSet<Id>)>,
    stats: BTreeMap<String, Fetched>,
    soft_misses: BTreeMap<String, SoftMisses>,
    /// Objects an ephemeral job made, collected since (D-115): the job that makes them again.
    makers: HashMap<Id, Box<Ready>>,
    /// Ephemeral jobs asked to run again in this version, by job id.
    making: HashSet<String>,
    /// Those of them to queue.
    to_make: Vec<Ready>,
}

impl Transfers {
    fn new(remotes: usize) -> Self {
        Transfers {
            sources: HashMap::new(),
            tried: HashMap::new(),
            queues: vec![VecDeque::new(); remotes],
            running: vec![0; remotes],
            waiters: HashMap::new(),
            pending: HashMap::new(),
            stats: BTreeMap::new(),
            soft_misses: BTreeMap::new(),
            makers: HashMap::new(),
            making: HashSet::new(),
            to_make: Vec::new(),
        }
    }

    fn idle(&self) -> bool {
        self.running.iter().all(|n| *n == 0)
            && self.queues.iter().all(VecDeque::is_empty)
            && self.to_make.is_empty()
    }

    /// An ephemeral job counted as cached without its outputs (D-115): `r` makes them again.
    fn can_make(&mut self, r: &Ready, outputs: &BTreeMap<String, Id>) {
        let maker = Box::new(Ready {
            remake: Some((outputs.clone(), String::new())),
            ..r.clone()
        });
        for oh in outputs.values() {
            self.makers.insert(*oh, maker.clone());
        }
    }

    /// Job `id` needs `missing` before `after`. Objects no remote announced can't be
    /// downloaded and are left out; if that leaves nothing, `after` is returned to go on now.
    fn need(&mut self, id: String, after: After, missing: BTreeSet<Id>) -> Option<After> {
        let missing: BTreeSet<Id> = missing
            .into_iter()
            .filter(|o| self.sources.contains_key(o) || self.makers.contains_key(o))
            .collect();
        if missing.is_empty() {
            return Some(after);
        }
        for oh in &missing {
            if !self.sources.contains_key(oh) {
                // Made again by its ephemeral job, once per version (D-115).
                let maker = &self.makers[oh];
                if self.making.insert(maker.id.clone()) {
                    let mut r = (**maker).clone();
                    if let Some((_, by)) = &mut r.remake {
                        by.clone_from(&id);
                    }
                    self.to_make.push(r);
                }
            } else if !self.tried.contains_key(oh) {
                // Queued or running already (perhaps for a superseded version): wait for it.
                let i = self.sources[oh][0];
                self.tried.insert(*oh, 0);
                self.queues[i].push_back(*oh);
            }
            self.waiters.entry(*oh).or_default().push(id.clone());
        }
        self.pending.insert(id, (after, missing));
        None
    }

    /// A new version was taken (D-53): nobody waits any more; downloads go on.
    fn forget_jobs(&mut self) {
        self.pending.clear();
        self.waiters.clear();
        // Queued runs of ephemeral jobs are dropped with the queue; one that runs still
        // reports what it made.
        self.making.clear();
        self.to_make.clear();
    }

    /// `oh` is here: the jobs that waited for nothing else.
    fn arrived(&mut self, oh: Id) -> Vec<(String, After)> {
        self.tried.remove(&oh);
        let mut out = vec![];
        for id in self.waiters.remove(&oh).unwrap_or_default() {
            let Some((_, missing)) = self.pending.get_mut(&id) else {
                continue;
            };
            missing.remove(&oh);
            if missing.is_empty() {
                let (after, _) = self.pending.remove(&id).expect("pending");
                out.push((id, after));
            }
        }
        out
    }

    /// A download of `oh` failed: try its next source, else give up the jobs waiting for it.
    fn failed(&mut self, oh: Id) -> Vec<(String, After)> {
        let next = self.tried.get(&oh).map_or(usize::MAX, |t| t + 1);
        if let Some(i) = self.sources.get(&oh).and_then(|s| s.get(next)) {
            self.tried.insert(oh, next);
            self.queues[*i].push_back(oh);
            return vec![];
        }
        self.tried.remove(&oh);
        self.waiters
            .remove(&oh)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| self.pending.remove(&id).map(|(after, _)| (id, after)))
            .collect()
    }
}

/// One version of the graph (D-53): `xin build` evaluates one, `xin watch` one per change.
pub struct Version {
    pub graph: Arc<Graph>,
    /// Its snapshot, written when it arrived: execution records name it.
    pub snapshot: Option<Id>,
    /// Ingest nodes (and Nix nodes of project-local flakes) whose sources changed since the
    /// previous version: they are evaluated anew.
    pub changed: BTreeSet<String>,
    /// The job ids to evaluate, with what they need (the jobs of the target export, D-61);
    /// `None`: every node.
    pub targets: Option<Vec<String>>,
    /// The jobs the result view links (D-115): an ephemeral one among them is made even when
    /// no job needs it.
    pub linked: BTreeSet<String>,
}

impl Version {
    pub fn new(graph: Graph, targets: Option<Vec<String>>) -> Self {
        Version {
            graph: Arc::new(graph),
            snapshot: None,
            changed: BTreeSet::new(),
            targets,
            linked: BTreeSet::new(),
        }
    }
}

/// A status a version took over from the previous one, by job id (D-53).
pub type Carried = (String, Status);

/// Where new versions come from (`xin watch`, D-53).
pub trait Watch: Send {
    /// Block until the next version; `None`: there will be none (also once `stop` is set,
    /// which it must check now and then).
    fn next(&mut self, stop: &AtomicBool) -> Option<Version>;
}

/// The state of one version's evaluation.
struct Run {
    version: Version,
    order: Vec<String>,
    sched: Sched,
    priority: HashMap<String, u64>,
    wanted: BTreeSet<String>,
    /// Ephemeral jobs that may stay without their outputs (D-115): only builds use them, and
    /// the view doesn't link them.
    lazy: HashSet<String>,
    /// Running tasks that belong to this version, by task number.
    tasks: HashMap<u64, String>,
    reported: bool,
    /// The jobs of each fork host id (D-91), latest in the order first, and the host's
    /// memory limit.
    host_jobs: HashMap<String, (Vec<String>, Option<u64>)>,
    /// Groups in which a check found a difference (D-93): their other jobs go last.
    demoted: HashSet<String>,
}

impl Run {
    fn new(
        cx: &Context,
        version: Version,
        estimates: &mut Estimates,
    ) -> Result<Run, Report<EvalError>> {
        let graph = version.graph.clone();
        let targets = version.targets.as_deref();
        let order = topo_order(&graph, targets).pass()?;
        let needs = graph.needs(order.iter().map(String::as_str));
        *estimates = learn(cx.store, &graph, &order);
        let mut priority = critical_paths(&graph, &needs, &order, estimates);
        if let Some(c) = cx.check {
            check_priorities(&mut priority, c);
        }
        let wanted = wanted(&needs, &order, targets);
        // Ephemeral builds only builds use: made only when one of those runs (D-115).
        let lazy = order
            .iter()
            .filter(|id| {
                matches!(&graph.nodes[*id], Node::Build(b) if b.ephemeral && !b.net)
                    && !version.linked.contains(*id)
            })
            .filter(|id| {
                let mut users = needs.neighbors_directed(id, Incoming).peekable();
                users.peek().is_some() && users.all(|u| matches!(graph.nodes[u], Node::Build(_)))
            })
            .cloned()
            .collect();
        let mut host_jobs: HashMap<String, (Vec<String>, Option<Option<u64>>)> = HashMap::new();
        for id in order.iter().rev() {
            if let Node::Build(b) = &graph.nodes[id]
                && let Some(f) = &b.fork
            {
                let (jobs, memory) = host_jobs
                    .entry(f.host.clone())
                    .or_insert((vec![], Some(Some(0))));
                jobs.push(id.clone());
                // The largest declared limit; none once one declares none.
                *memory = memory.and_then(|m| Some(Some(m?.max(b.resources.memory_bytes?))));
            }
        }
        let host_jobs = host_jobs
            .into_iter()
            .map(|(k, (j, m))| (k, (j, m.flatten())))
            .collect();
        Ok(Run {
            host_jobs,
            sched: Sched::new(graph.clone(), &needs),
            version,
            order,
            priority,
            wanted,
            lazy,
            tasks: HashMap::new(),
            reported: false,
            demoted: HashSet::new(),
        })
    }

    fn graph(&self) -> &Graph {
        &self.version.graph
    }

    /// Whether a job of fork host id `host` is still to run (queued, waiting for its inputs,
    /// or running).
    fn host_pending(&self, host: &str) -> bool {
        self.host_jobs
            .get(host)
            .is_some_and(|(jobs, _)| jobs.iter().any(|j| !self.sched.statuses.contains_key(j)))
    }

    /// What is known about the jobs of fork host id `host` when job `id` of it is admitted.
    fn host_plan(&self, host: &str, id: &str) -> Plan {
        let Some((jobs, memory_bytes)) = self.host_jobs.get(host) else {
            return Plan {
                another: false,
                memory_bytes: None,
            };
        };
        // Still to run: no status yet (later jobs in the order come first: they are likelier).
        let another = jobs
            .iter()
            .any(|j| j != id && !self.sched.statuses.contains_key(j));
        Plan {
            another,
            memory_bytes: *memory_bytes,
        }
    }

    /// Start every node whose dependencies are done (and that isn't done or running).
    fn start(&mut self, progress: &mut dyn FnMut(&str, &Status)) {
        for id in &self.order {
            if self.sched.waiting[id] == 0
                && !self.sched.begun.contains(id)
                && let Some(s) = self.sched.start(id)
            {
                self.sched.finish(id.clone(), s, None, progress);
            }
        }
    }

    fn done(&self) -> bool {
        self.sched.statuses.len() == self.order.len()
    }

    /// The evaluation so far; nodes without a status are `superseded`.
    fn evaluation(&mut self, transfers: &mut Transfers, superseded: bool) -> Evaluation {
        Evaluation {
            nodes: self
                .order
                .iter()
                .map(|id| {
                    let s = self.sched.statuses.get(id).cloned().unwrap_or_else(|| {
                        Status::Superseded {
                            ih: self.sched.ihs.get(id).copied(),
                        }
                    });
                    (id.clone(), s)
                })
                .collect(),
            transfers: std::mem::take(&mut transfers.stats),
            soft_misses: std::mem::take(&mut transfers.soft_misses),
            superseded,
            interrupted: false,
            cancelled: vec![],
            lock_used: BTreeMap::new(),
        }
    }
}

/// Take a new version while `old` runs (D-53). A node is kept if the old version evaluated a
/// node of that job id with the same recipe, its dependencies are kept and its source didn't
/// change: then a finished, successful status carries over, and a running task finishes into
/// the new version. Other running builds are cancelled; returned: the job ids.
fn supersede(old: &mut Run, new: &mut Run, cancels: &HashMap<u64, Arc<AtomicBool>>) -> Vec<String> {
    let mut kept: HashSet<&str> = HashSet::new();
    let old_order: HashSet<&str> = old.order.iter().map(String::as_str).collect();
    for id in &new.order {
        let node = &new.version.graph.nodes[id];
        let same = old_order.contains(id.as_str())
            && old
                .version
                .graph
                .nodes
                .get(id)
                .is_some_and(|o| o.same_recipe(node))
            && node.deps().iter().all(|d| kept.contains(d))
            && !new.version.changed.contains(id)
            && !trace_turned_on(&old.version.graph.nodes[id], node);
        if same {
            kept.insert(id);
        }
    }
    let mut cancelled = vec![];
    for (task, id) in old.tasks.drain() {
        if kept.contains(id.as_str()) {
            new.sched.begun.insert(id.clone());
            if let Some(ih) = old.sched.ihs.get(&id) {
                new.sched.ihs.insert(id.clone(), *ih);
            }
            new.tasks.insert(task, id);
        } else if let Some(c) = cancels.get(&task) {
            c.store(true, Ordering::Relaxed);
            cancelled.push(id);
        }
    }
    for id in &new.order {
        if !kept.contains(id.as_str()) {
            continue;
        }
        if let Some(s) = old.sched.statuses.get(id).filter(|s| s.ok()) {
            // Nothing was done for it in this version: what it was, it is now from the store.
            let s = match s.clone() {
                Status::Built {
                    ih, outputs, into, ..
                } => Status::Cached {
                    ih,
                    outputs,
                    from: into,
                },
                Status::Ingested {
                    oh,
                    how: Ingested::Copied,
                } => Status::Ingested {
                    oh,
                    how: Ingested::Cached,
                },
                Status::Written { oh, .. } => Status::Written { oh, new: false },
                Status::Referenced { oh, .. } => Status::Referenced {
                    oh,
                    how: Referenced::Unchanged,
                },
                Status::Fetched {
                    oh, ih, pin, from, ..
                } => Status::Fetched {
                    oh,
                    ih,
                    how: xin_sandbox::fetch::How::Cached,
                    pin,
                    from,
                },
                s => s,
            };
            let value = old.sched.values.get(id).cloned();
            new.sched.settle(id, s, value);
        }
    }
    cancelled.sort();
    cancelled
}

/// [`evaluate_versions`] for one graph.
pub fn evaluate_with(
    cx: &Context,
    graph: &Graph,
    targets: &[String],
    budget: Budget,
    progress: &mut dyn FnMut(&str, &Status),
) -> Result<Evaluation, Report<EvalError>> {
    let mut out = None;
    let targets = (!targets.is_empty()).then(|| targets.to_vec());
    evaluate_versions(
        cx,
        Version::new(graph.clone(), targets),
        budget,
        None,
        progress,
        &mut |_, _| {},
        &mut |_, e| {
            out = Some(e);
            Ok(())
        },
    )?;
    Ok(out.expect("one version, evaluated"))
}

/// Evaluate each version's `targets` (all nodes if `None`) and what they need, in parallel (D-46, D-47):
/// - a node becomes ready when its dependencies are done; a build node then has an IH;
/// - ready builds are looked up in *waves*: each store tier is asked once for all of
///   them (`lookup_many`), the attached stores only for the project store's misses;
/// - misses queue for the machine, by longest remaining path (learned from earlier runs),
///   and start when their CPUs and memory reservation fit [`Budget`] (see [`Admission`]);
/// - ingest and Nix nodes queue the same way (one CPU each; they hash, copy and evaluate),
///   fetches run beside them in [`FETCH_SLOTS`].
///
/// With `watch`, new versions of the graph are taken while running (D-53, [`supersede`]),
/// until it has no more and the last one is done.
///
/// A failure stops the node's dependents, not its siblings. A store error stops starting
/// new work; running jobs finish, then it is returned. `progress` is called as each node
/// finishes; `started` when a version starts, with the successful statuses it carried over
/// from the previous one (they are not reported to `progress` again); `done` for each version
/// when it is done or superseded, after the lock file is saved (also when nodes failed).
pub fn evaluate_versions(
    cx: &Context,
    first: Version,
    budget: Budget,
    watch: Option<&mut dyn Watch>,
    progress: &mut dyn FnMut(&str, &Status),
    started: &mut dyn FnMut(&Version, &[Carried]),
    done: &mut dyn FnMut(&Version, Evaluation) -> EvalResult<()>,
) -> EvalResult<()> {
    let mut lock = LockFile::load(cx.lock).pass()?;
    let forbidden = forbidden(cx.root);
    let mut estimates = Estimates::default();
    let mut run = Run::new(cx, first, &mut estimates)?;
    let mut queue: Vec<Queued> = Vec::new();
    let mut admission = Admission::new(budget);
    let mut fetches: VecDeque<String> = VecDeque::new();
    let mut fetches_running = 0usize;
    // Build and leaf tasks running, of any version (fetches included).
    let mut in_flight = 0usize;
    // When each running task started (any version).
    let mut task_started: HashMap<u64, std::time::Instant> = HashMap::new();
    let mut fatal: Option<Report<EvalError>> = None;
    let mut transfers = Transfers::new(cx.remotes.len());
    let mut retried: BTreeSet<String> = BTreeSet::new();
    let mut next_task = 0u64;
    let mut cancels: HashMap<u64, Arc<AtomicBool>> = HashMap::new();
    let mut more = watch.is_some();
    // Interrupted (`cx.interrupt`): the builds cancelled then, until the version is reported.
    let mut interrupted: Option<Vec<String>> = None;
    // Jobs that failed after the interrupt was asked for, before it was acted on: cancelled
    // too (they may have died of the same Ctrl-C). One that succeeded keeps its result.
    let mut ended_interrupted: Vec<String> = Vec::new();
    let asked = || cx.interrupt.is_some_and(|i| i.load(Ordering::Relaxed));
    let stop = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel::<Done>();
    let mut hosts = Hosts::default();
    let mut report_host = |e: HostEvent| {
        if let Some(f) = cx.hosts {
            f(&e);
        }
    };

    std::thread::scope(|scope| {
        if let Some(w) = watch {
            let (tx, stop) = (tx.clone(), &stop);
            scope.spawn(move || {
                while let Some(v) = w.next(stop) {
                    if tx.send(Done::Version(Box::new(v))).is_err() {
                        return;
                    }
                }
                let _ = tx.send(Done::NoMore);
            });
        }
        started(&run.version, &[]);
        run.start(progress);
        loop {
            if interrupted.is_none() && asked() {
                // Like a new version that keeps nothing: what runs is cancelled (leaves and
                // fetches finish), what waits is dropped.
                let mut cancelled = std::mem::take(&mut ended_interrupted);
                for (task, id) in run.tasks.drain() {
                    if let Some(c) = cancels.get(&task) {
                        c.store(true, Ordering::Relaxed);
                        cancelled.push(id);
                    }
                }
                cancelled.sort();
                interrupted = Some(cancelled);
                queue.clear();
                fetches.clear();
                run.sched.leaves.clear();
                run.sched.lookups.clear();
                transfers.forget_jobs();
                for q in &mut transfers.queues {
                    q.clear();
                }
                more = false;
                stop.store(true, Ordering::Relaxed);
            }
            if fatal.is_none() && interrupted.is_none() {
                while let Some(id) = run.sched.leaves.pop_front() {
                    let reserve = match &run.graph().nodes[&id] {
                        Node::Fetch(_) => {
                            fetches.push_back(id);
                            continue;
                        }
                        Node::Nix { .. } | Node::NixExpr { .. } => NIX_RESERVATION,
                        _ => INGEST_RESERVATION,
                    };
                    queue.push(Queued {
                        priority: run.priority[&id],
                        work: Work::Leaf(id),
                        cpus: Cpus::Count(1),
                        reserve,
                        alone: false,
                    });
                }
                while fetches_running < FETCH_SLOTS
                    && let Some(id) = fetches.pop_front()
                {
                    let (node, mut task_lock, tx) =
                        (run.graph().nodes[&id].clone(), lock.fork(), tx.clone());
                    fetches_running += 1;
                    in_flight += 1;
                    let task = next_task;
                    task_started.insert(task, std::time::Instant::now());
                    next_task += 1;
                    run.tasks.insert(task, id.clone());
                    scope.spawn(move || {
                        let result = match cx.check.filter(|c| c.jobs.contains_key(&id)) {
                            Some(c) => check_fetch(cx, c, &mut task_lock, &id, &node),
                            None => eval_leaf(cx, &mut task_lock, &id, &node, None),
                        };
                        let _ = tx.send(Done::Leaf {
                            task,
                            id,
                            token: None,
                            result,
                            lock: task_lock,
                        });
                    });
                }
                for (i, remote) in cx.remotes.iter().enumerate() {
                    while transfers.running[i] < DOWNLOAD_SLOTS
                        && let Some(oh) = transfers.queues[i].pop_front()
                    {
                        transfers.running[i] += 1;
                        let tx = tx.clone();
                        scope.spawn(move || {
                            let result = remote.fetch_closure(cx.store, [oh]);
                            let _ = tx.send(Done::Download {
                                oh,
                                remote: i,
                                result,
                            });
                        });
                    }
                }
                if !run.sched.lookups.is_empty() {
                    let mut wave = std::mem::take(&mut run.sched.lookups);
                    report_load(
                        cx,
                        &run,
                        queue.len() + fetches.len(),
                        wave.len(),
                        &transfers,
                        in_flight,
                        &task_started,
                    );
                    // A netbuild is looked up by its output (D-83): pinned in the lock, or
                    // not known yet, and then it runs.
                    let mut unpinned = Vec::new();
                    for mut r in std::mem::take(&mut wave) {
                        if r.job.net && r.expected.is_none() {
                            match netbuild_pin(&lock, &r.ih) {
                                Some(oh) => {
                                    lock.pin(
                                        &netbuild_key(&r.ih),
                                        netbuild_pin_value(&oh),
                                        Some(&r.id),
                                    );
                                    r.expected = Some(oh);
                                    r.ih = xin_sandbox::exec::netbuild_ih(&oh);
                                    run.sched.ihs.insert(r.id.clone(), r.ih);
                                }
                                None => {
                                    unpinned.push((r, None));
                                    continue;
                                }
                            }
                        }
                        wave.push(r);
                    }
                    match lookup_wave(cx, wave, &run.lazy, &mut transfers) {
                        Err(e) => fatal = Some(e),
                        Ok(results) => {
                            for (ready, hit) in results.into_iter().chain(unpinned) {
                                let (ready, hit) = match check_lookup(cx, ready, hit) {
                                    Ok(Ok(go)) => go,
                                    Ok(Err((id, s))) => {
                                        run.sched.finish(id, s, None, progress);
                                        continue;
                                    }
                                    Err(e) => {
                                        fatal.get_or_insert(e);
                                        continue;
                                    }
                                };
                                let (id, after) = match hit {
                                    Some((s, v)) => {
                                        // A remote hit: its outputs are only fetched for a target.
                                        let absent = match &s {
                                            Status::Cached { outputs, .. }
                                                if run.wanted.contains(&ready.id)
                                                    && !run.lazy.contains(&ready.id) =>
                                            {
                                                absent(cx, outputs.values())
                                            }
                                            _ => BTreeSet::new(),
                                        };
                                        let id = ready.id;
                                        match transfers.need(
                                            id.clone(),
                                            After::Finish(s, v),
                                            absent,
                                        ) {
                                            Some(after) => (id, after),
                                            None => continue,
                                        }
                                    }
                                    None => {
                                        let Node::Build(b) = &run.graph().nodes[&ready.id] else {
                                            unreachable!()
                                        };
                                        let mut ready = ready;
                                        let cpus = job_cpus(cx, &ready.id, b);
                                        if let Some(f) = &b.fork
                                            && b.store.is_none()
                                            && !b.trace
                                            && !checked_cold(cx, &ready.id)
                                        {
                                            let cpus = cpu_count(cpus, admission.budget());
                                            ready.host = Some(
                                                Candidate {
                                                    job: &ready.job,
                                                    fork: f,
                                                    cpus,
                                                }
                                                .identity(),
                                            );
                                        }
                                        let missing = absent(cx, job_objects(&ready.job).iter());
                                        let id = ready.id.clone();
                                        let q = Queued {
                                            cpus,
                                            reserve: reservation(
                                                b,
                                                estimates.get(&ready.id, &b.group(&ready.id)),
                                            ),
                                            priority: run.priority[&ready.id],
                                            alone: false,
                                            work: Work::Build(Box::new(ready)),
                                        };
                                        // Its inputs' closure must be here before it is admitted.
                                        match transfers.need(id.clone(), After::Run(q), missing) {
                                            Some(after) => (id, after),
                                            None => continue,
                                        }
                                    }
                                };
                                proceed(&mut run.sched, &mut queue, id, after, progress);
                            }
                        }
                    }
                    // Finished hits may have readied more nodes: look them up first.
                    continue;
                }
                // Ephemeral jobs a job that has to run needs (D-115): queued like it, after
                // what they need in turn.
                while let Some(r) = transfers.to_make.pop() {
                    let Node::Build(b) = &run.graph().nodes[&r.id] else {
                        unreachable!()
                    };
                    let missing = absent(cx, job_objects(&r.job).iter());
                    let id = r.id.clone();
                    let q = Queued {
                        cpus: job_cpus(cx, &id, b),
                        reserve: reservation(b, estimates.get(&id, &b.group(&id))),
                        priority: run.priority[&id],
                        alone: false,
                        work: Work::Build(Box::new(r)),
                    };
                    if let Some(after) = transfers.need(id.clone(), After::Run(q), missing) {
                        proceed(&mut run.sched, &mut queue, id, after, progress);
                    }
                }
                // Group estimates grow as members finish (D-53).
                for q in &mut queue {
                    if let (Work::Build(r), false) = (&q.work, q.alone)
                        && let Node::Build(b) = &run.graph().nodes[&r.id]
                    {
                        q.reserve = reservation(b, estimates.get(&r.id, &b.group(&r.id)));
                    }
                }
                // A group a check found a difference in: its other jobs go last (D-93).
                if let Some(c) = cx.check
                    && !run.demoted.is_empty()
                {
                    for q in &mut queue {
                        if let Work::Build(r) = &q.work
                            && let Some(j) = c.jobs.get(&r.id)
                            && let Node::Build(b) = &run.graph().nodes[&r.id]
                            && run.demoted.contains(&b.group(&r.id))
                        {
                            q.priority = DEMOTED.saturating_sub(j.rank);
                        }
                    }
                }
                queue.sort_by_key(|q| std::cmp::Reverse(q.priority));
                while let Some(q) = queue.first() {
                    if !admission.possible(q.cpus) {
                        let q = queue.remove(0);
                        let (Cpus::Count(n), Work::Build(r)) = (q.cpus, q.work) else {
                            unreachable!("leaves take one CPU")
                        };
                        let why = format!(
                            "requests {n} cpus, but only {} are available",
                            admission.budget().cpus.len()
                        );
                        run.sched
                            .finish(r.id, failed_status(Some(r.ih), why), None, progress);
                        continue;
                    }
                    // The head waits for room, and nothing overtakes it: a job needing many
                    // CPUs is not starved by a stream of small ones.
                    let Some((token, cpus)) = admission.try_admit(q.cpus, q.reserve) else {
                        // Idle fork hosts no queued job needs give their memory back.
                        let wanted: Vec<Id> = queue
                            .iter()
                            .filter_map(|q| {
                                if let Work::Build(r) = &q.work {
                                    r.host
                                } else {
                                    None
                                }
                            })
                            .collect();
                        match hosts.free(cx.store, &mut admission, &wanted) {
                            Ok(true) => continue,
                            Ok(false) => {}
                            Err(e) => fatal = Some(passed(e)),
                        }
                        break;
                    };
                    let tx = tx.clone();
                    let task = next_task;
                    next_task += 1;
                    in_flight += 1;
                    task_started.insert(task, std::time::Instant::now());
                    match queue.remove(0).work {
                        Work::Build(mut r) => {
                            // The check's time is up: it keeps its result, unchecked (D-93).
                            if cx
                                .check
                                .and_then(|c| c.deadline)
                                .is_some_and(|d| std::time::Instant::now() >= d)
                                && let Some(kept) = r.checked.take()
                            {
                                admission.release(token);
                                in_flight -= 1;
                                task_started.remove(&task);
                                let (s, v) = *kept;
                                run.sched.finish(r.id.clone(), s, v, progress);
                                continue;
                            }
                            let Node::Build(b) = run.graph().nodes[&r.id].clone() else {
                                unreachable!()
                            };
                            if let Some(f) = &b.fork {
                                r.fork = Some(match r.host {
                                    Some(ih) => {
                                        let c = Candidate {
                                            job: &r.job,
                                            fork: f,
                                            cpus: cpus.len(),
                                        };
                                        let plan = run.host_plan(&f.host, &r.id);
                                        hosts.assign(
                                            cx.store,
                                            cx.sup,
                                            &mut admission,
                                            task,
                                            c,
                                            ih,
                                            &cpus,
                                            plan,
                                            &mut report_host,
                                        )
                                    }
                                    // Placed or traced: `run_build_into` says why it runs cold.
                                    None => xin_sandbox::ForkHint {
                                        fork: f.clone(),
                                        host: None,
                                        cold: checked_cold(cx, &r.id)
                                            .then(|| CHECKED_COLD.to_owned()),
                                    },
                                });
                            }
                            let forbidden = &forbidden;
                            let cancel = Arc::new(AtomicBool::new(false));
                            cancels.insert(task, cancel.clone());
                            run.tasks.insert(task, r.id.clone());
                            let snapshot = run.version.snapshot;
                            scope.spawn(move || {
                                let (result, oom, used) =
                                    run_build_node(cx, forbidden, &r, &b, cpus, snapshot, cancel);
                                let id = r.id.clone();
                                let pin = match &result {
                                    Ok((Status::Built { outputs, .. }, _))
                                        if r.job.net && r.expected.is_none() =>
                                    {
                                        let recipe = r.job.recipe().encode_with_id(HashKind::Ih).1;
                                        Some((netbuild_key(&recipe), outputs["out"]))
                                    }
                                    _ => None,
                                };
                                let remake = r.remake.clone();
                                let oom = oom.then_some(r);
                                let _ = tx.send(Done::Build {
                                    task,
                                    id,
                                    token,
                                    result,
                                    oom,
                                    used,
                                    pin,
                                    remake,
                                });
                            });
                        }
                        Work::Leaf(id) => {
                            let (node, mut task_lock) =
                                (run.graph().nodes[&id].clone(), lock.fork());
                            let inputs = run.sched.leaf_inputs.remove(&id);
                            run.tasks.insert(task, id.clone());
                            scope.spawn(move || {
                                // Our own hashing, and the `nix` processes we start, stay
                                // on the granted CPU (affinity is inherited).
                                pin_thread(&cpus);
                                let result = eval_leaf(cx, &mut task_lock, &id, &node, inputs);
                                let _ = tx.send(Done::Leaf {
                                    task,
                                    id,
                                    token: Some(token),
                                    result,
                                    lock: task_lock,
                                });
                            });
                        }
                    }
                }
            }
            if fatal.is_none() && !run.reported && run.done() {
                run.reported = true;
                let mut e = run.evaluation(&mut transfers, false);
                e.lock_used = lock.used().clone();
                if let Err(e) = lock.save().pass().and_then(|()| done(&run.version, e)) {
                    fatal = Some(e);
                }
            }
            report_load(
                cx,
                &run,
                queue.len() + fetches.len(),
                0,
                &transfers,
                in_flight,
                &task_started,
            );
            let idle = fetches_running == 0
                && admission.idle()
                && transfers.running.iter().all(|n| *n == 0);
            if idle
                && fatal.is_none()
                && !run.reported
                && let Some(cancelled) = interrupted.take()
            {
                run.reported = true;
                let mut e = run.evaluation(&mut transfers, false);
                e.interrupted = true;
                e.cancelled = cancelled;
                e.lock_used = lock.used().clone();
                if let Err(e) = lock.save().pass().and_then(|()| done(&run.version, e)) {
                    fatal = Some(e);
                }
                break;
            }
            let nothing_left = run.sched.leaves.is_empty()
                && run.sched.lookups.is_empty()
                && queue.is_empty()
                && fetches.is_empty()
                && transfers.idle();
            // Interrupted after the version was reported (`xin watch` waiting): nothing to say.
            if idle && (fatal.is_some() || (!more && nothing_left) || interrupted.is_some()) {
                break;
            }
            // Hosts are looked at now and then: their preludes finish, they idle.
            // An interrupt is looked for now and then too.
            let first = if hosts.any() || cx.interrupt.is_some() {
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(m) => Some(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                let Ok(m) = rx.recv() else { break };
                Some(m)
            };
            // Before what finished is reported: a host's line comes before its jobs'.
            let queued: HashSet<Id> = queue
                .iter()
                .filter_map(|q| {
                    if let Work::Build(r) = &q.work {
                        r.host
                    } else {
                        None
                    }
                })
                .collect();
            let needed = |ih: &Id, host: &str| queued.contains(ih) || run.host_pending(host);
            if let Err(e) = hosts.poll(cx.store, &mut admission, &needed, &mut report_host) {
                fatal.get_or_insert(passed(e));
            }
            let Some(first) = first else { continue };
            for message in std::iter::once(first).chain(rx.try_iter()) {
                let (id, result) = match message {
                    Done::NoMore => {
                        more = false;
                        continue;
                    }
                    Done::Version(v) => {
                        if fatal.is_some() || interrupted.is_some() || asked() {
                            continue;
                        }
                        let mut new = match Run::new(cx, *v, &mut estimates) {
                            Ok(r) => r,
                            Err(e) => {
                                fatal = Some(e);
                                continue;
                            }
                        };
                        let cancelled = supersede(&mut run, &mut new, &cancels);
                        let mut old = std::mem::replace(&mut run, new);
                        // What waited for the old version's nodes is evaluated anew.
                        queue.clear();
                        fetches.clear();
                        transfers.forget_jobs();
                        retried.clear();
                        if !old.reported {
                            let mut e = old.evaluation(&mut transfers, true);
                            e.cancelled = cancelled;
                            e.lock_used = lock.used().clone();
                            if let Err(e) = lock.save().pass().and_then(|()| done(&old.version, e))
                            {
                                fatal = Some(e);
                                continue;
                            }
                        }
                        // Pins as they are now: `xin lock update`, an IFD round's (D-108).
                        if let Err(e) = lock.reload() {
                            fatal = Some(passed(e));
                            continue;
                        }
                        let mut carried: Vec<Carried> = run
                            .sched
                            .statuses
                            .iter()
                            .map(|(id, s)| (id.clone(), s.clone()))
                            .collect();
                        carried.sort_by(|a, b| a.0.cmp(&b.0));
                        started(&run.version, &carried);
                        run.start(progress);
                        continue;
                    }
                    Done::Leaf {
                        task,
                        id,
                        token,
                        result,
                        lock: l,
                    } => {
                        in_flight -= 1;
                        task_started.remove(&task);
                        match token {
                            Some(t) => admission.release(t),
                            None => fetches_running -= 1,
                        }
                        lock.merge(l);
                        if interrupted.is_none()
                            && asked()
                            && matches!(&result, Ok((s, _)) if !s.ok())
                            && let Some(id) = run.tasks.remove(&task)
                        {
                            ended_interrupted.push(id);
                            continue;
                        }
                        if run.tasks.remove(&task).is_none() {
                            // Of a superseded version, not kept: dropped (its pins are kept).
                            if let Err(e) = result {
                                fatal.get_or_insert(e);
                            }
                            continue;
                        }
                        (id, result)
                    }
                    Done::Build {
                        task,
                        id,
                        token,
                        result,
                        oom,
                        used,
                        pin,
                        remake,
                    } => {
                        in_flight -= 1;
                        task_started.remove(&task);
                        admission.release(token);
                        hosts.finished(task);
                        cancels.remove(&task);
                        // Pinned whether or not this version still wants it (as for leaves).
                        if let Some((key, oh)) = pin {
                            lock.pin(&key, netbuild_pin_value(&oh), Some(&id));
                        }
                        if let Some(l) = used
                            && let Some(Node::Build(b)) = run.graph().nodes.get(&id)
                        {
                            estimates.record(cx.store, &b.group(&id), &id, l);
                        }
                        // An ephemeral job made again (D-115): what waited for its outputs
                        // goes on, or fails. Its own status was settled before.
                        if let Some((expected, by)) = remake {
                            let ours = run.tasks.remove(&task).is_some();
                            let short = |oh: &Id| oh.to_string()[..15].to_owned();
                            let why = match &result {
                                Ok((
                                    Status::Built {
                                        ih,
                                        outputs,
                                        claim,
                                        wall,
                                        into,
                                        ..
                                    },
                                    _,
                                )) => {
                                    if ours {
                                        let s = Status::Built {
                                            ih: *ih,
                                            outputs: outputs.clone(),
                                            claim: claim.clone(),
                                            wall: *wall,
                                            into: into.clone(),
                                            again_for: Some(by),
                                        };
                                        progress(&id, &s);
                                        run.sched.statuses.insert(id.clone(), s);
                                    }
                                    let changed: Vec<String> = expected
                                        .iter()
                                        .filter(|(n, oh)| outputs.get(*n) != Some(*oh))
                                        .map(|(n, oh)| {
                                            format!(
                                                "{n}: {} now, {} before",
                                                outputs.get(n).map_or("none".into(), short),
                                                short(oh)
                                            )
                                        })
                                        .collect();
                                    format!(
                                        "it gave other outputs ({}).\n{id} isn't deterministic, so it can't be ephemeral: make it deterministic, or drop ephemeral=True",
                                        changed.join("; ")
                                    )
                                }
                                Ok((Status::Failed { why, .. }, _)) => format!("it failed: {why}"),
                                Ok((s, _)) => format!("it was {}", s.state()),
                                Err(e) => format!("it failed: {e}"),
                            };
                            if let Err(e) = result {
                                fatal.get_or_insert(e);
                            }
                            let mut go_on = vec![];
                            for oh in expected.into_values() {
                                if cx.store.available(&oh) {
                                    go_on.extend(transfers.arrived(oh));
                                } else {
                                    // Nothing of the waiting job ran: no ih, so no hints at its logs.
                                    let why = format!(
                                        "its input {id} is ephemeral, and its outputs were collected; run again, {why}"
                                    );
                                    go_on.extend(transfers.failed(oh).into_iter().map(
                                        |(wid, _)| {
                                            (
                                                wid,
                                                After::Finish(
                                                    failed_status(None, why.clone()),
                                                    None,
                                                ),
                                            )
                                        },
                                    ));
                                }
                            }
                            for (wid, after) in go_on {
                                proceed(&mut run.sched, &mut queue, wid, after, progress);
                            }
                            continue;
                        }
                        if interrupted.is_none()
                            && asked()
                            && matches!(&result, Ok((s, _)) if !s.ok())
                            && let Some(id) = run.tasks.remove(&task)
                        {
                            ended_interrupted.push(id);
                            continue;
                        }
                        if run.tasks.remove(&task).is_none() {
                            if let Err(e) = result {
                                fatal.get_or_insert(e);
                            }
                            continue;
                        }
                        // Undeclared memory is only a reservation: another job's growth
                        // may have caused the kill. Once more, with the whole budget
                        // reserved, i.e. alone (D-51).
                        if let Some(r) = oom
                            && fatal.is_none()
                            && retried.insert(id.clone())
                        {
                            let Node::Build(b) = &run.graph().nodes[&id] else {
                                unreachable!()
                            };
                            queue.push(Queued {
                                cpus: job_cpus(cx, &id, b),
                                reserve: admission.budget().memory_bytes,
                                priority: run.priority[&id],
                                work: Work::Build(r),
                                alone: true,
                            });
                            continue;
                        }
                        let result = match result {
                            Ok((
                                Status::Failed {
                                    why,
                                    ih,
                                    record,
                                    kept,
                                },
                                v,
                            )) if retried.contains(&id) => Ok((
                                Status::Failed {
                                    why: format!("{why}; also when run alone"),
                                    ih,
                                    record,
                                    kept,
                                },
                                v,
                            )),
                            r => r,
                        };
                        (id, result)
                    }
                    Done::Download { oh, remote, result } => {
                        transfers.running[remote] -= 1;
                        let name = &cx.remotes[remote].name;
                        let go_on = match result {
                            Ok(f) => {
                                let t = transfers.stats.entry(name.clone()).or_default();
                                t.objects += f.objects;
                                t.bytes += f.bytes;
                                t.resumed += f.resumed;
                                t.received += f.received;
                                transfers.arrived(oh)
                            }
                            Err(e) if matches!(e.current_context(), FetchError::Store(_)) => {
                                fatal.get_or_insert(passed_as::<StoreError, _, _>(e));
                                vec![]
                            }
                            Err(e) => {
                                let why = format!(
                                    "needs {oh}, which is on remotes only; downloading it from {name} failed: {e}"
                                );
                                transfers
                                    .failed(oh)
                                    .into_iter()
                                    .map(|(id, after)| {
                                        let ih = match &after {
                                            After::Run(Queued {
                                                work: Work::Build(r),
                                                ..
                                            }) => Some(r.ih),
                                            After::Finish(Status::Cached { ih, .. }, _) => {
                                                Some(*ih)
                                            }
                                            _ => None,
                                        };
                                        (id, After::Finish(failed_status(ih, why.clone()), None))
                                    })
                                    .collect()
                            }
                        };
                        for (id, after) in go_on {
                            proceed(&mut run.sched, &mut queue, id, after, progress);
                        }
                        continue;
                    }
                };
                // A check that differs (D-93): its group's other jobs go last, and the jobs
                // that use it are not checked: fixing it gives them new recipes.
                let result = match result {
                    Ok((
                        s @ (Status::Built {
                            claim: ClaimOutcome::Conflict { .. },
                            ..
                        }
                        | Status::Differs { .. }),
                        _,
                    )) if cx.check.is_some_and(|c| c.jobs.contains_key(&id)) => {
                        run.demoted.insert(run.graph().group_of(&id));
                        Ok((s, None))
                    }
                    r => r,
                };
                match result {
                    Ok((s, v)) => run.sched.finish(id, s, v, progress),
                    // Store errors are not the job's fault: stop.
                    Err(e) => {
                        fatal.get_or_insert(e);
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    if let Err(e) = hosts
        .poll(cx.store, &mut admission, &|_, _| true, &mut report_host)
        .and_then(|()| hosts.stop_all(cx.store, &mut admission))
    {
        fatal.get_or_insert(passed(e));
    }
    if let Some(e) = fatal {
        let _ = lock.save();
        return Err(e);
    }
    Ok(())
}

/// Tell [`Context::load`] what is going on: `queued` jobs wait for room, `deciding` are being
/// looked up, `in_flight` tasks run (of any version), started at `started`.
fn report_load(
    cx: &Context,
    run: &Run,
    queued: usize,
    deciding: usize,
    transfers: &Transfers,
    in_flight: usize,
    started: &HashMap<u64, std::time::Instant>,
) {
    let Some(f) = cx.load else { return };
    let running = run.tasks.len();
    let mut jobs: Vec<(String, std::time::Instant)> = run
        .tasks
        .iter()
        .filter_map(|(task, id)| Some((id.clone(), *started.get(task)?)))
        .collect();
    jobs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    f(&Load {
        total: run.order.len(),
        done: run.sched.statuses.len(),
        failed: run.sched.statuses.values().filter(|s| !s.ok()).count(),
        running,
        queued,
        deciding,
        downloading: transfers.pending.len(),
        stopping: in_flight.saturating_sub(running),
        jobs,
    });
}

/// A job whose downloads are done (or not needed) goes on.
fn proceed(
    sched: &mut Sched,
    queue: &mut Vec<Queued>,
    id: String,
    after: After,
    progress: &mut dyn FnMut(&str, &Status),
) {
    match after {
        After::Run(q) => queue.push(q),
        After::Finish(s, v) => sched.finish(id, s, v, progress),
    }
}

/// The nodes whose results the user wants on disk (D-50): the targets, or without targets
/// the nodes nothing else in the graph depends on. Remote hits of other nodes stay remote
/// until a local build needs them.
fn wanted(needs: &Needs, order: &[String], targets: Option<&[String]>) -> BTreeSet<String> {
    if let Some(targets) = targets {
        return targets.iter().cloned().collect();
    }
    order
        .iter()
        .filter(|id| needs.neighbors_directed(id, Incoming).next().is_none())
        .cloned()
        .collect()
}

/// The objects a job binds (its base and inputs).
fn job_objects(job: &BuildJob) -> Vec<Id> {
    let refs = job.inputs.values().flat_map(|i| match i {
        Input::One(r) => vec![r],
        Input::List(v) => v.iter().collect(),
        Input::Labelled(m) => m.values().collect(),
    });
    std::iter::once(&job.base)
        .chain(refs)
        .filter_map(|r| match r {
            Ref::Object(oh) => Some(*oh),
            Ref::Nix(_) => None,
        })
        .collect()
}

/// Which of `ohs` the project store can't give a job.
fn absent<'a>(cx: &Context, ohs: impl Iterator<Item = &'a Id>) -> BTreeSet<Id> {
    ohs.filter(|oh| !cx.store.available(oh)).copied().collect()
}

/// Which nodes wait for which, and what is known so far, for one version of the graph.
struct Sched {
    graph: Arc<Graph>,
    /// Per node: dependencies not finished yet.
    waiting: HashMap<String, usize>,
    dependents: HashMap<String, Vec<String>>,
    values: HashMap<String, BTreeMap<String, Ref>>,
    statuses: HashMap<String, Status>,
    /// Started (or taken over from the previous version, D-53).
    begun: HashSet<String>,
    /// The IHs of builds that got one.
    ihs: HashMap<String, Id>,
    leaves: VecDeque<String>,
    lookups: Vec<Ready>,
    /// The inputs of ready `nix` expression nodes (D-84), until they run.
    leaf_inputs: HashMap<String, BTreeMap<String, ExprInput>>,
}

impl Sched {
    fn new(graph: Arc<Graph>, needs: &Needs) -> Self {
        let waiting = needs
            .nodes()
            .map(|id| (id.to_owned(), needs.neighbors(id).count()))
            .collect();
        let dependents = needs
            .nodes()
            .map(|id| {
                (
                    id.to_owned(),
                    needs
                        .neighbors_directed(id, Incoming)
                        .map(str::to_owned)
                        .collect(),
                )
            })
            .collect();
        Sched {
            graph,
            waiting,
            dependents,
            values: HashMap::new(),
            statuses: HashMap::new(),
            begun: HashSet::new(),
            ihs: HashMap::new(),
            leaves: VecDeque::new(),
            lookups: Vec::new(),
            leaf_inputs: HashMap::new(),
        }
    }

    /// Why a job is skipped: its inputs that did not succeed, grouped by what happened to
    /// them: "its inputs a and b failed, c was skipped", "its inputs a, b and 3 more failed".
    fn why_skipped(&self, missing: &[&str]) -> String {
        let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
        for d in missing {
            let state = self
                .statuses
                .get(*d)
                .map_or("did not succeed", |s| match s {
                    Status::Failed { .. } => "failed",
                    Status::Built {
                        claim: ClaimOutcome::Conflict { .. },
                        ..
                    }
                    | Status::Differs { .. } => "differs",
                    Status::Blocked { .. } => "blocked",
                    Status::Skipped { .. } => "skipped",
                    _ => "did not succeed",
                });
            match groups.iter_mut().find(|(s, _)| *s == state) {
                Some((_, ds)) => ds.push(d),
                None => groups.push((state, vec![d])),
            }
        }
        let parts: Vec<String> = groups
            .iter()
            .map(|(state, ds)| {
                // Two names at most: a job with many failed inputs stays one line.
                let names = match ds.as_slice() {
                    [one] => (*one).to_owned(),
                    [a, b] => format!("{a} and {b}"),
                    [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
                    [] => unreachable!(),
                };
                let verb = match (*state, ds.len()) {
                    ("blocked", 1) => "is blocked",
                    ("blocked", _) => "are blocked",
                    ("skipped", 1) => "was skipped",
                    ("differs", 1) => "differs",
                    ("differs", _) => "differ",
                    ("skipped", _) => "were skipped",
                    (s, _) => s,
                };
                format!("{names} {verb}")
            })
            .collect();
        format!(
            "{} {}",
            if missing.len() == 1 {
                "its input"
            } else {
                "its inputs"
            },
            parts.join(", ")
        )
    }

    /// Every dependency of `id` is done: queue it, or skip it (returned) if any did not succeed.
    fn start(&mut self, id: &str) -> Option<Status> {
        self.begun.insert(id.to_owned());
        let node = &self.graph.nodes[id];
        let missing: Vec<&str> = node
            .deps()
            .into_iter()
            .filter(|d| !self.values.contains_key(*d))
            .collect();
        if !missing.is_empty() {
            return Some(Status::Skipped {
                because: self.why_skipped(&missing),
            });
        }
        match node {
            Node::Build(b) => {
                let job = build_job(b, &self.values);
                let ih = match b.expect {
                    Some(oh) => xin_sandbox::exec::netbuild_ih(&oh),
                    None => job.recipe().encode_with_id(HashKind::Ih).1,
                };
                self.ihs.insert(id.to_owned(), ih);
                self.lookups.push(Ready {
                    id: id.to_owned(),
                    job,
                    ih,
                    trace: b.trace,
                    expected: b.expect,
                    host: None,
                    fork: None,
                    checked: None,
                    remake: None,
                });
            }
            Node::NixExpr { inputs, .. } | Node::Nix { inputs, .. } => {
                let resolved = inputs
                    .iter()
                    .map(|(name, r)| {
                        let input = match resolve_ref(r, &self.values) {
                            Ref::Object(oh) => ExprInput::Object(oh),
                            Ref::Nix(p) => ExprInput::Nix(p),
                        };
                        (name.clone(), input)
                    })
                    .collect();
                self.leaf_inputs.insert(id.to_owned(), resolved);
                self.leaves.push_back(id.to_owned());
            }
            _ => self.leaves.push_back(id.to_owned()),
        }
        None
    }

    /// A status carried over from the previous version (D-53): recorded, its dependents'
    /// counts lowered, nothing started (see [`Run::start`]).
    fn settle(&mut self, id: &str, status: Status, value: Option<BTreeMap<String, Ref>>) {
        self.begun.insert(id.to_owned());
        if let Some(v) = value {
            self.values.insert(id.to_owned(), v);
        }
        self.statuses.insert(id.to_owned(), status);
        for d in self.dependents.get(id).into_iter().flatten() {
            *self
                .waiting
                .get_mut(d)
                .expect("dependents are in the order") -= 1;
        }
    }

    /// Record a finished node and start what waited for it.
    fn finish(
        &mut self,
        id: String,
        status: Status,
        value: Option<BTreeMap<String, Ref>>,
        progress: &mut dyn FnMut(&str, &Status),
    ) {
        let mut work = vec![(id, status, value)];
        while let Some((id, status, value)) = work.pop() {
            progress(&id, &status);
            if let Some(v) = value {
                self.values.insert(id.clone(), v);
            }
            let dependents = self.dependents.get(&id).cloned().unwrap_or_default();
            self.statuses.insert(id, status);
            for d in dependents {
                let w = self
                    .waiting
                    .get_mut(&d)
                    .expect("dependents are in the order");
                *w -= 1;
                if *w == 0
                    && !self.begun.contains(&d)
                    && let Some(s) = self.start(&d)
                {
                    work.push((d, s, None));
                }
            }
        }
    }
}

type EvalResult<T> = Result<T, Report<EvalError>>;

type NodeResult = Result<(Status, Option<BTreeMap<String, Ref>>), Report<EvalError>>;
/// A node's status and value (its outputs), once it is settled.
type Settled = (Status, Option<BTreeMap<String, Ref>>);
/// A lookup's answer for one build: its status and value if it needs no run.
type Hit = Option<Settled>;

fn out(r: Ref) -> Option<BTreeMap<String, Ref>> {
    Some([("out".to_owned(), r)].into())
}

fn failed_status(ih: Option<Id>, why: impl Into<String>) -> Status {
    Status::Failed {
        why: why.into(),
        ih,
        record: None,
        kept: None,
    }
}

fn failed(why: impl Into<String>) -> NodeResult {
    failed_ih(None, why)
}

fn failed_ih(ih: Option<Id>, why: impl Into<String>) -> NodeResult {
    Ok((failed_status(ih, why), None))
}

/// The error for a `nix` node that selects several outputs of one package (`perl` gives
/// `out` and `man`): name them and show how to pick one. The pin has only paths, so the names
/// come from Nix's naming rule: `out` is `<name>`, any other output `<name>-<output>`.
fn several_outputs(select: &xin_sandbox::Select, paths: &[NixPath]) -> String {
    let names: Vec<&str> = paths.iter().map(NixPath::name).collect();
    let base = names.iter().copied().min_by_key(|n| n.len()).unwrap_or("");
    let outputs: Vec<&str> = names
        .iter()
        .map(|n| match n.strip_prefix(base) {
            Some("") => "out",
            Some(o) => o.strip_prefix('-').unwrap_or(n),
            None => n,
        })
        .collect();
    let pick = outputs.iter().find(|o| **o == "out").unwrap_or(&outputs[0]);
    let how = match select {
        xin_sandbox::Select::Attr(a) => {
            let a = a
                .as_deref()
                .map_or("default", |a| a.split_once('^').map_or(a, |(a, _)| a));
            format!("pick one with `attr: \"{a}^{pick}\"`")
        }
        xin_sandbox::Select::Expr(_) => format!("pick one in the expression, e.g. `(…).{pick}`"),
    };
    let list: String = outputs
        .iter()
        .zip(paths)
        .map(|(o, p)| format!("\n  {o:<8} {p}"))
        .collect();
    format!("selects {} outputs of {base}; {how}:{list}", paths.len())
}

/// Evaluate a node that is no build: `inputs` are those of a `nix` expression node (D-84).
fn eval_leaf(
    cx: &Context,
    lock: &mut LockFile,
    id: &str,
    node: &Node,
    inputs: Option<BTreeMap<String, ExprInput>>,
) -> NodeResult {
    match node {
        Node::Ingest { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            let (oh, how) = cx.store.ingest_from(&p, cx.attached).pass()?;
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Literal { files } => {
            let (oh, new) = write_literal(cx.store, files)?;
            Ok((Status::Written { oh, new }, out(Ref::Object(oh))))
        }
        Node::Reference { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            // Keyed by the path as written: relative to the project root where it is (D-62).
            let spec = Value::object([
                ("kind", Value::str("reference")),
                ("path", Value::bytes(path.as_os_str().as_encoded_bytes())),
            ]);
            let pin = lock.get(&spec).and_then(|e| match &e.pin {
                Value::Object(m) => match m.get("oh") {
                    Some(Value::Str(s)) => Id::parse_as(HashKind::Oh, s).ok(),
                    _ => None,
                },
                _ => None,
            });
            match cx.store.reference(&p, pin.as_ref()).pass()? {
                Ok((oh, how)) => {
                    lock.pin(&spec, Value::object([("oh", Value::id(oh))]), Some(id));
                    Ok((Status::Referenced { oh, how }, out(Ref::Object(oh))))
                }
                Err(c) => failed(format!(
                    "reference {id} changed: {}; `xin lock update {}` accepts the new content\n{}",
                    c.describe(),
                    crate::shell_word(id),
                    c.details().join("\n")
                )),
            }
        }
        Node::Nix { flake, select, .. } => {
            let spec = NixSpec {
                flake: flake.clone(),
                select: select.clone(),
                dir: Some(cx.root.to_owned()),
                inputs: inputs.unwrap_or_default(),
            };
            match xin_sandbox::resolve(cx.store, lock, &spec, Some(id)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((
                        Status::Resolved {
                            path: path.clone(),
                            how: r.how,
                        },
                        out(Ref::Nix(path)),
                    )),
                    Err(paths) => failed(several_outputs(select, &paths)),
                },
                Err(e) if matches!(e.current_context(), xin_sandbox::NixError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::NixExpr { expr, .. } => {
            let spec = ExprSpec {
                expr: expr.clone(),
                inputs: inputs.unwrap_or_default(),
            };
            match xin_sandbox::resolve_expr(cx.store, lock, &spec, Some(id)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((
                        Status::Resolved {
                            path: path.clone(),
                            how: r.how,
                        },
                        out(Ref::Nix(path)),
                    )),
                    Err(paths) => failed(format!(
                        "the expression gives {} store paths ({}); a nix node is one: select one output",
                        paths.len(),
                        paths
                            .iter()
                            .map(NixPath::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                },
                Err(e) if matches!(e.current_context(), xin_sandbox::NixError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Fetch(spec) => {
            match xin_sandbox::fetch_from(cx.store, cx.attached, lock, spec, Some(id)) {
                Ok(f) => Ok((
                    Status::Fetched {
                        oh: f.oh,
                        ih: f.ih,
                        how: f.how,
                        pin: f.pin,
                        from: f.from,
                    },
                    out(Ref::Object(f.oh)),
                )),
                Err(e) if matches!(e.current_context(), xin_sandbox::FetchError::Store(_)) => {
                    Err(passed_as::<StoreError, _, _>(e))
                }
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Build(_) => unreachable!("builds are not leaves"),
    }
}

/// Write a literal's files (D-85) into a stage and commit them: the object and whether it is new.
fn write_literal(
    store: &Store,
    files: &BTreeMap<String, (String, bool)>,
) -> Result<(Id, bool), Report<EvalError>> {
    use std::os::unix::fs::PermissionsExt;
    let st = store.stage().pass()?;
    let root = st.payload();
    fs::create_dir(&root)
        .pass::<xin_store::StoreError>()
        .pass()?;
    for (path, (text, exec)) in files {
        let p = root.join(path);
        fs::create_dir_all(p.parent().expect("below the root"))
            .pass::<xin_store::StoreError>()
            .pass()?;
        fs::write(&p, text).pass::<xin_store::StoreError>().pass()?;
        let mode = if *exec { 0o755 } else { 0o644 };
        fs::set_permissions(&p, std::fs::Permissions::from_mode(mode))
            .pass::<xin_store::StoreError>()
            .pass()?;
    }
    let c = store.commit(&st, &xin_store::ScanSpec::default()).pass()?;
    Ok((c.oh, !c.already_present))
}

/// A reference's value, once its node is done.
fn resolve_ref(r: &RefExpr, values: &HashMap<String, BTreeMap<String, Ref>>) -> Ref {
    match r {
        RefExpr::Node { id, output } => values[id][output].clone(),
        RefExpr::Object(oh) => Ref::Object(*oh),
        RefExpr::Nix(p) => Ref::Nix(p.clone()),
    }
}

fn build_job(b: &BuildNode, values: &HashMap<String, BTreeMap<String, Ref>>) -> BuildJob {
    let resolve = |r: &RefExpr| resolve_ref(r, values);
    BuildJob {
        base: resolve(&b.base),
        argv: b.argv.clone(),
        env: b.env.clone(),
        inputs: b
            .inputs
            .iter()
            .map(|(name, i)| {
                let input = match i {
                    InputExpr::One(r) => Input::One(resolve(r)),
                    InputExpr::List(v) => Input::List(v.iter().map(resolve).collect()),
                    InputExpr::Labelled(m) => {
                        Input::Labelled(m.iter().map(|(k, r)| (k.clone(), resolve(r))).collect())
                    }
                };
                (name.clone(), input)
            })
            .collect(),
        path: b.path.clone(),
        outputs: b.outputs.clone(),
        salt: b.salt.clone(),
        list_env: b.list_env,
        net: b.net,
    }
}

/// Look up one wave of ready builds (D-47): the project store for all of them, then each
/// attached store once for what the project store lacks, then each remote for what is still
/// missing. Hits in an attached store are glued into the project store (D-42); remote hits
/// are not downloaded here: the closure the remote announced is noted in `transfers`
/// (D-50). A remote that is down answers soft misses, noted there too.
fn lookup_wave(
    cx: &Context,
    wave: Vec<Ready>,
    lazy: &HashSet<String>,
    transfers: &mut Transfers,
) -> Result<Vec<(Ready, Hit)>, Report<EvalError>> {
    let ihs: Vec<Id> = wave.iter().map(|r| r.ih).collect();
    let local = cx.store.lookup_many(&ihs).pass()?;
    let usable = |r: &Ready| {
        local.get(&r.ih).is_some_and(|real| {
            real.conflicted
                || (real.outputs.keys().eq(r.job.outputs.iter())
                    && real.outputs.values().all(|oh| cx.store.available(oh)))
        })
    };
    let mut rest: Vec<Id> = wave.iter().filter(|r| !usable(r)).map(|r| r.ih).collect();
    let mut elsewhere = BTreeSet::new();
    for (_, s) in cx.attached {
        if rest.is_empty() {
            break;
        }
        let found = s.lookup_many(&rest).pass()?;
        rest.retain(|ih| !found.contains_key(ih));
        elsewhere.extend(found.into_keys());
    }
    let mut remote_hits: HashMap<Id, (usize, xin_remote::Hit)> = HashMap::new();
    let mut down = vec![];
    for (i, remote) in cx.remotes.iter().enumerate() {
        if rest.is_empty() {
            break;
        }
        let answer = remote.lookup_many(&rest);
        if let Some(why) = answer.down {
            down.push((remote.name.clone(), why));
            continue;
        }
        for oh in answer.objects.into_keys() {
            let s = transfers.sources.entry(oh).or_default();
            if !s.contains(&i) {
                s.push(i);
            }
        }
        rest.retain(|ih| !answer.hits.contains_key(ih));
        remote_hits.extend(answer.hits.into_iter().map(|(ih, h)| (ih, (i, h))));
    }
    if !down.is_empty() {
        let rest: BTreeSet<Id> = rest.into_iter().collect();
        let jobs: Vec<String> = wave
            .iter()
            .filter(|r| rest.contains(&r.ih))
            .map(|r| r.id.clone())
            .collect();
        for (name, why) in down {
            let m = transfers.soft_misses.entry(name).or_default();
            m.why = why;
            m.jobs.extend(jobs.iter().cloned());
        }
    }
    wave.into_iter()
        .map(|r| {
            let hit = match local.get(&r.ih) {
                Some(real) if real.conflicted => Some((Status::Blocked { ih: r.ih }, None)),
                // A trace is wanted and there is none yet: run it again (D-57).
                _ if r.trace && !traced(cx.store, &r.ih)? => None,
                Some(_) if usable(&r) => {
                    let outputs = local[&r.ih].outputs.clone();
                    let value = outputs
                        .iter()
                        .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
                        .collect();
                    Some((
                        Status::Cached {
                            ih: r.ih,
                            outputs,
                            from: None,
                        },
                        Some(value),
                    ))
                }
                _ if elsewhere.contains(&r.ih) => {
                    match cx
                        .store
                        .lookup_attached(cx.attached, &r.ih, |o| o.keys().eq(r.job.outputs.iter()))
                        .pass()?
                    {
                        AttachedHit::Glued { from, outputs } => {
                            cx.store.put_recipe(&r.identity()).pass()?;
                            let value = outputs
                                .iter()
                                .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
                                .collect();
                            Some((
                                Status::Cached {
                                    ih: r.ih,
                                    outputs,
                                    from: Some(from),
                                },
                                Some(value),
                            ))
                        }
                        AttachedHit::Blocked => Some((Status::Blocked { ih: r.ih }, None)),
                        AttachedHit::Miss => None,
                    }
                }
                _ => match remote_hits.get(&r.ih) {
                    Some((_, h)) if h.conflicted => Some((Status::Blocked { ih: r.ih }, None)),
                    Some((i, h)) if h.outputs.keys().eq(r.job.outputs.iter()) => {
                        cx.store.put_recipe(&r.identity()).pass()?;
                        let outputs = h.outputs.clone();
                        let value = outputs
                            .iter()
                            .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
                            .collect();
                        let from = Some(cx.remotes[*i].name.clone());
                        Some((
                            Status::Cached {
                                ih: r.ih,
                                outputs,
                                from,
                            },
                            Some(value),
                        ))
                    }
                    // Ephemeral, its outputs collected (D-115): known, made again if needed.
                    _ => match local.get(&r.ih) {
                        Some(real)
                            if lazy.contains(&r.id)
                                && real.outputs.keys().eq(r.job.outputs.iter()) =>
                        {
                            transfers.can_make(&r, &real.outputs);
                            let outputs = real.outputs.clone();
                            let value = outputs
                                .iter()
                                .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
                                .collect();
                            Some((
                                Status::Cached {
                                    ih: r.ih,
                                    outputs,
                                    from: None,
                                },
                                Some(value),
                            ))
                        }
                        _ => None,
                    },
                },
            };
            Ok((r, hit))
        })
        .collect()
}

/// `meta.trace` was switched on (D-57): the node is not kept, so it gets its traced run.
fn trace_turned_on(old: &Node, new: &Node) -> bool {
    matches!((old, new), (Node::Build(o), Node::Build(n)) if n.trace && !o.trace)
}

/// Whether `ih` has a successful traced run in `store` (D-57).
fn traced(store: &Store, ih: &Id) -> Result<bool, Report<EvalError>> {
    Ok(store.exec_records(ih).pass()?.iter().any(|(_, rec)| {
        matches!(rec, Value::Object(m) if m.get("status") == Some(&Value::str("ok"))
            && matches!(m.get("accessed"), Some(Value::Object(_))))
    }))
}

/// Run a build that missed, pinned to `cpus`. The flag: it was killed by the OOM killer
/// although it declares no memory limit. Then what a successful run used.
fn run_build_node(
    cx: &Context,
    forbidden: &[Forbidden],
    r: &Ready,
    b: &BuildNode,
    cpus: Vec<usize>,
    snapshot: Option<Id>,
    cancel: Arc<AtomicBool>,
) -> (NodeResult, bool, Option<Learned>) {
    let oom = std::cell::Cell::new(false);
    let used = std::cell::Cell::new(None);
    let hints = Hints {
        job_id: Some(r.id.clone()),
        group: Some(b.group(&r.id)),
        limits: Limits {
            cpus,
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
        },
        walltime: b.resources.walltime,
        forbidden: forbidden.to_vec(),
        snapshot,
        cancel: Some(cancel),
        trace: b.trace,
        deadlock_after: None,
        fork: r.fork.clone(),
        expected: r.expected,
        check: cx
            .check
            .filter(|c| c.jobs.contains_key(&r.id))
            .map(|c| c.session.clone()),
    };
    // A host still running its prelude: wait for it (or run cold if the job is cancelled).
    if let Some(h) = r.fork.as_ref().and_then(|f| f.host.as_ref()) {
        while h.wait_ready(Duration::from_millis(200)) == xin_sandbox::host::Phase::Starting
            && !hints
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
        {}
    }
    let result = run_build_inner(cx, r, b, hints, &oom, &used);
    (result, oom.get(), used.get())
}

fn run_build_inner(
    cx: &Context,
    r: &Ready,
    b: &BuildNode,
    hints: Hints,
    oom: &std::cell::Cell<bool>,
    used: &std::cell::Cell<Option<Learned>>,
) -> NodeResult {
    let ih = r.ih;
    // Placement (D-43): the outputs go to an attached store.
    let target = match &b.store {
        None => cx.store,
        Some(name) => match cx.attached.iter().find(|(n, _)| n == name) {
            Some((_, s)) if s.writable() => s,
            Some(_) => {
                return failed_ih(
                    Some(ih),
                    format!("store {name} is read-only for us; can't place outputs there"),
                );
            }
            None => {
                return failed_ih(
                    Some(ih),
                    format!("store {name} is not open (is it in the graph's `stores`?)"),
                );
            }
        },
    };
    let hints_check = hints.check.is_some();
    let o = match xin_sandbox::run_build_into(cx.store, target, cx.sup, &r.job, &hints) {
        Ok(o) => o,
        Err(e) if matches!(e.current_context(), xin_sandbox::exec::ExecError::Store(_)) => {
            return Err(passed_as::<StoreError, _, _>(e));
        }
        Err(e) => return failed_ih(Some(ih), e.to_string()),
    };
    Ok(match o.status {
        BuildStatus::Built { outputs, claim } => {
            // A forked run used less than a cold one (the prelude is the host's): estimates
            // learn from cold runs only (D-91).
            if o.fork.as_deref() != Some("forked") {
                used.set(Some(Learned {
                    memory_peak: Some(o.usage.memory_peak_bytes),
                    wall_ms: Some(o.wall.as_millis() as u64),
                }));
            }
            let value = outputs
                .iter()
                .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
                .collect();
            (
                Status::Built {
                    ih: o.ih,
                    outputs,
                    claim,
                    wall: o.wall,
                    into: b.store.clone(),
                    again_for: None,
                },
                Some(value),
            )
        }
        BuildStatus::Failed(xin_sandbox::Failure::Mismatch { expected, got }) if hints_check => (
            Status::Differs {
                ih: o.ih,
                before: [("out".to_owned(), expected.to_string())].into(),
                now: [("out".to_owned(), got.to_string())].into(),
                record: Some(o.record),
            },
            None,
        ),
        BuildStatus::Failed(f) => {
            oom.set(
                matches!(f, xin_sandbox::Failure::OutOfMemory)
                    && b.resources.memory_bytes.is_none(),
            );
            let why = match f {
                xin_sandbox::Failure::OutOfMemory if b.resources.memory_bytes.is_none() => {
                    "out of memory (declare resources.memory)".into()
                }
                xin_sandbox::Failure::Mismatch { expected, got } => {
                    let whence = match b.expect {
                        Some(_) => "the graph's `oh`".to_owned(),
                        None => format!(
                            "pinned in xin.lock; if upstream changed, `xin lock update {}` accepts the new result",
                            crate::shell_word(&r.id)
                        ),
                    };
                    format!(
                        "its output is not the expected one: expected {expected} ({whence}), got {got} ({}); \
                         the network answered differently, or the job is not reproducible",
                        cx.store.object_path(&got).display()
                    )
                }
                f => describe_failure(&f),
            };
            (
                Status::Failed {
                    why,
                    ih: Some(o.ih),
                    record: Some(o.record),
                    kept: o.failed,
                },
                None,
            )
        }
    })
}

/// How many CPUs a job with `req` gets from `budget`.
/// Check priorities (D-93): the jobs to check by rank, after what they need (a forgotten input
/// that must be built again unblocks them).
const CHECKED: u64 = 1 << 50;
const NEEDED: u64 = 1 << 52;
/// A job of a group in which a check found a difference: after every other job to check.
const DEMOTED: u64 = 1 << 49;

fn check_priorities(priority: &mut HashMap<String, u64>, c: &Check) {
    for (id, p) in priority.iter_mut() {
        *p = match c.jobs.get(id) {
            Some(j) => CHECKED.saturating_sub(j.rank),
            None => NEEDED.saturating_add(*p),
        };
    }
}

/// The CPUs a build runs with: declared, or another count for a check (`--vary-cores`, D-93).
fn job_cpus(cx: &Context, id: &str, b: &BuildNode) -> Cpus {
    cx.check
        .and_then(|c| c.jobs.get(id)?.cpus)
        .unwrap_or(b.resources.cpus)
}

/// A job `xin check --cold` checks: it runs without a fork host.
fn checked_cold(cx: &Context, id: &str) -> bool {
    cx.check.is_some_and(|c| c.cold && c.jobs.contains_key(id))
}

/// A lookup's answer in a check (D-93): `Ok` to go on as usual (a job to check that has its
/// result now misses, keeping that result in `checked`), or `Err` with the job's final status.
#[allow(clippy::type_complexity)]
fn check_lookup(
    cx: &Context,
    mut ready: Ready,
    hit: Hit,
) -> Result<Result<(Ready, Hit), (String, Status)>, Report<EvalError>> {
    let Some(c) = cx.check else {
        return Ok(Ok((ready, hit)));
    };
    match (c.jobs.get(&ready.id), hit) {
        (Some(j), _) if j.ih != ready.ih => {
            let because = "not checked: its recipe isn't the one checked (its inputs changed since that build?)".to_owned();
            Ok(Err((ready.id, Status::Skipped { because })))
        }
        // Its result, here or in the store it is placed in: it runs again.
        (Some(j), Some((s @ Status::Cached { .. }, v))) if matches!(&s, Status::Cached { from, .. } if *from == j.placed) =>
        {
            ready.checked = Some(Box::new((s, v)));
            Ok(Ok((ready, None)))
        }
        // A known conflict (blocked), a result found in another store: as it is. Forgotten
        // outputs: it runs.
        (Some(_), hit) => Ok(Ok((ready, hit))),
        (None, None) if !has_claim(cx, &ready.ih)? => {
            let because = "not built: nothing was built from its recipe (changed since that build?), and a check builds nothing new".to_owned();
            Ok(Err((ready.id, Status::Skipped { because })))
        }
        (None, hit) => Ok(Ok((ready, hit))),
    }
}

/// A fetch a check (D-93) downloads again, its pin from the snapshot's lock. Past the check's
/// deadline it is answered as usual (from the store).
fn check_fetch(cx: &Context, c: &Check, lock: &mut LockFile, id: &str, node: &Node) -> NodeResult {
    let Node::Fetch(spec) = node else {
        return eval_leaf(cx, lock, id, node, None);
    };
    if c.deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return eval_leaf(cx, lock, id, node, None);
    }
    let skipped = |because: &str| {
        Ok((
            Status::Skipped {
                because: because.to_owned(),
            },
            None,
        ))
    };
    let pin = match xin_sandbox::fetch::pin_of(lock, spec) {
        Ok(Some(p)) => p,
        Ok(None) => return skipped("not checked: it isn't pinned (was it ever fetched?)"),
        Err(e) => return failed(e.to_string()),
    };
    if xin_sandbox::fetch::ih_of(spec, &pin) != c.jobs[id].ih {
        return skipped("not checked: its pin isn't the one checked (changed since that build?)");
    }
    match xin_sandbox::fetch::refetch(cx.store, spec, &pin, Some(id), &c.session) {
        Ok(f) => {
            let value = match f.claim {
                ClaimOutcome::Conflict { .. } => None,
                _ => out(Ref::Object(f.oh)),
            };
            Ok((
                Status::Built {
                    ih: f.ih,
                    outputs: [("out".to_owned(), f.oh)].into(),
                    claim: f.claim,
                    wall: f.wall,
                    into: None,
                    again_for: None,
                },
                value,
            ))
        }
        Err(xin_sandbox::fetch::RefetchError { error, record }) => match error.current_context() {
            xin_sandbox::FetchError::Store(_) => Err(passed_as::<StoreError, _, _>(error)),
            xin_sandbox::FetchError::Mismatch {
                what,
                expected,
                got,
                ..
            } => {
                let key = what.split_once(' ').map_or("pin", |(k, _)| k).to_owned();
                Ok((
                    Status::Differs {
                        ih: xin_sandbox::fetch::ih_of(spec, &pin),
                        before: [(key.clone(), expected.clone())].into(),
                        now: [(key, got.clone())].into(),
                        record,
                    },
                    None,
                ))
            }
            _ => Ok((
                failed_status(
                    Some(xin_sandbox::fetch::ih_of(spec, &pin)),
                    error.to_string(),
                ),
                None,
            )),
        },
    }
}

/// Whether some store has a claim for `ih` (its outputs may be gone).
fn has_claim(cx: &Context, ih: &Id) -> Result<bool, Report<EvalError>> {
    if cx.store.lookup(ih).pass()?.is_some() {
        return Ok(true);
    }
    for (_, s) in cx.attached {
        if s.lookup(ih).pass()?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn cpu_count(req: Cpus, budget: &Budget) -> usize {
    match req {
        Cpus::Count(n) => n,
        Cpus::All | Cpus::Exclusive => budget.cpus.len(),
    }
}

/// What earlier runs of a job used (H-3), from the execution record of its latest result.
#[derive(Clone, Copy, Debug, Default)]
struct Learned {
    memory_peak: Option<u64>,
    wall_ms: Option<u64>,
}

/// Runs kept per group in `cache/estimates/` (D-53).
const GROUP_RUNS: usize = 32;

/// What jobs are expected to use (D-53): a job's own last run, else its group's runs (the
/// graph's other members with history, and `cache/estimates/`), which grow as members finish.
#[derive(Default)]
struct Estimates {
    jobs: HashMap<String, Learned>,
    groups: HashMap<String, VecDeque<Learned>>,
}

impl Estimates {
    fn get(&self, id: &str, group: &str) -> Option<Learned> {
        if let Some(l) = self.jobs.get(id) {
            return Some(*l);
        }
        let runs = self.groups.get(group).filter(|r| !r.is_empty())?;
        let mut walls: Vec<u64> = runs.iter().filter_map(|l| l.wall_ms).collect();
        walls.sort_unstable();
        Some(Learned {
            // An OOM costs a run: the biggest; time: the median.
            memory_peak: runs.iter().filter_map(|l| l.memory_peak).max(),
            wall_ms: walls.get(walls.len() / 2).copied(),
        })
    }

    fn add(&mut self, group: &str, l: Learned) {
        let runs = self.groups.entry(group.to_owned()).or_default();
        runs.push_back(l);
        while runs.len() > GROUP_RUNS {
            runs.pop_front();
        }
    }

    /// A member of `group` finished: remember it, here and in the store's cache.
    fn record(&mut self, store: &Store, group: &str, job: &str, l: Learned) {
        self.add(group, l);
        let path = estimates_path(store, group);
        let mut runs = read_group_runs(&path);
        runs.push(Value::object([
            ("job", Value::str(job)),
            (
                "memory_peak_bytes",
                l.memory_peak.map_or(Value::Null, |n| Value::Int(n as i64)),
            ),
            (
                "wall_ms",
                l.wall_ms.map_or(Value::Null, |n| Value::Int(n as i64)),
            ),
        ]));
        let skip = runs.len().saturating_sub(GROUP_RUNS);
        let v = Value::object([
            ("group", Value::str(group)),
            ("runs", Value::Array(runs.into_iter().skip(skip).collect())),
        ]);
        // A cache: losing it costs estimates, nothing else.
        let _ = store.write_cache_entry(&path, &v.pretty());
    }
}

fn estimates_path(store: &Store, group: &str) -> PathBuf {
    store.root().join("cache/estimates").join(format!(
        "{}.json",
        xin_store::Digest::of(group.as_bytes()).to_hex()
    ))
}

fn read_group_runs(path: &Path) -> Vec<Value> {
    let Some(Value::Object(m)) = fs::read(path)
        .ok()
        .and_then(|b| Value::decode_lenient(&b).ok())
    else {
        return vec![];
    };
    match m.get("runs") {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    }
}

fn num(v: &Value, path: &[&str]) -> Option<u64> {
    let mut v = v;
    for k in path {
        let Value::Object(m) = v else { return None };
        v = m.get(*k)?;
    }
    match v {
        Value::Int(n) if *n >= 0 => Some(*n as u64),
        _ => None,
    }
}

fn learn(store: &Store, graph: &Graph, order: &[String]) -> Estimates {
    let mut out = Estimates::default();
    let latest = crate::locations::latest_results(store).unwrap_or_default();
    let mut groups = BTreeSet::new();
    for id in order {
        let Node::Build(b) = &graph.nodes[id] else {
            continue;
        };
        let group = b.group(id);
        groups.insert(group.clone());
        let Some((ih, _)) = latest.get(id) else {
            continue;
        };
        let Ok(records) = store.exec_records(ih) else {
            continue;
        };
        // The newest record of a run (copies, D-45, have no usage).
        let Some(rec) = records
            .iter()
            .rev()
            .map(|(_, r)| r)
            .find(|r| num(r, &["resources", "used", "memory_peak_bytes"]).is_some())
        else {
            continue;
        };
        let l = Learned {
            memory_peak: num(rec, &["resources", "used", "memory_peak_bytes"]),
            wall_ms: num(rec, &["wall_ms"]),
        };
        out.jobs.insert(id.clone(), l);
        out.add(&group, l);
    }
    for group in groups {
        for run in read_group_runs(&estimates_path(store, &group)) {
            out.add(
                &group,
                Learned {
                    memory_peak: num(&run, &["memory_peak_bytes"]),
                    wall_ms: num(&run, &["wall_ms"]),
                },
            );
        }
    }
    out
}

/// The memory to reserve for a build (D-46): what it declares, else its (or its group's,
/// D-53) last peak plus a quarter, else [`DEFAULT_RESERVATION`]. Only a declared amount is
/// also a limit.
fn reservation(b: &BuildNode, learned: Option<Learned>) -> u64 {
    b.resources
        .memory_bytes
        .or_else(|| learned?.memory_peak.map(|p| p + p / 4))
        .unwrap_or(DEFAULT_RESERVATION)
}

/// Per node: the expected time from its start to the end of the longest chain of
/// dependents (each build counts its last wall time, at least 1 ms).
fn critical_paths(
    graph: &Graph,
    needs: &Needs,
    order: &[String],
    learned: &Estimates,
) -> HashMap<String, u64> {
    let mut out: HashMap<String, u64> = HashMap::new();
    for id in order.iter().rev() {
        let own = match &graph.nodes[id] {
            Node::Build(b) => learned.get(id, &b.group(id)).and_then(|l| l.wall_ms),
            _ => None,
        };
        let own = own.unwrap_or(0).max(1);
        let after = needs
            .neighbors_directed(id, Incoming)
            .map(|d| out[d])
            .max()
            .unwrap_or(0);
        out.insert(id.clone(), own + after);
    }
    out
}

/// A failed run, in words.
pub fn describe_failure(f: &xin_sandbox::Failure) -> String {
    use xin_sandbox::Failure::*;
    match f {
        Exit(c) => format!("exit code {c}"),
        Signal(s) => format!("killed by signal {s}"),
        OutOfMemory => "out of memory (raise resources.memory)".into(),
        Timeout => "walltime exceeded".into(),
        Cancelled => "cancelled".into(),
        Deadlock(d) => format!("deadlocked: {d}"),
        Commit(e) | InputChanged(e) => e.clone(),
        Mismatch { expected, got } => {
            format!("its output is not the expected one: expected {expected}, got {got}")
        }
    }
}

/// Strings that must not appear in outputs, beyond what the executor adds (§5.2).
fn forbidden(root: &Path) -> Vec<Forbidden> {
    let mut f = vec![];
    let root: PathBuf = fs_err::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    if root.as_os_str().len() > 1 {
        f.push(Forbidden::new(
            "project root",
            root.as_os_str().as_encoded_bytes().to_vec(),
        ));
    }
    if let Some(home) = std::env::var_os("HOME")
        && home.len() > 1
    {
        f.push(Forbidden::new("$HOME", home.as_encoded_bytes().to_vec()));
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_fall_back_to_the_group() {
        let mut e = Estimates::default();
        let l = |m: u64, w: u64| Learned {
            memory_peak: Some(m),
            wall_ms: Some(w),
        };
        assert!(e.get("a/1", "a/*").is_none());
        e.add("a/*", l(100, 10));
        e.add("a/*", l(300, 30));
        e.add("a/*", l(200, 1000));
        // The biggest peak, the median time.
        let g = e.get("a/9", "a/*").unwrap();
        assert_eq!((g.memory_peak, g.wall_ms), (Some(300), Some(30)));
        // A job's own history comes first.
        e.jobs.insert("a/1".into(), l(5, 5));
        assert_eq!(e.get("a/1", "a/*").unwrap().memory_peak, Some(5));
        for i in 0..GROUP_RUNS {
            e.add("a/*", l(1, i as u64));
        }
        assert_eq!(
            e.get("a/9", "a/*").unwrap().memory_peak,
            Some(1),
            "only the last runs count"
        );
    }
}
