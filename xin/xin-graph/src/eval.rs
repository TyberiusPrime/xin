//! Evaluating a graph (D-36, D-46, D-47): ingest, fetch and resolve the leaves, then for
//! each build node compute its IH and either use an existing realisation (cache hit) or
//! build it. Independent nodes run in parallel within the machine's budget; lookups are
//! batched per wave. A failure stops the node's dependents, not its siblings.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use xin_remote::{FetchError, Fetched, Remote};
use xin_sandbox::{BuildJob, Hints, How, Input, Limits, NixSpec, Ref, Status as BuildStatus, Supervisor};
use xin_store::{AttachedHit, ClaimOutcome, Forbidden, HashKind, Id, Ingested, LockError, LockFile, NixPath, Store, StoreError, Value};

use crate::format::{BuildNode, Cpus, FormatError, Graph, InputExpr, Node, RefExpr, topo_order};
use crate::sched::{Admission, Budget, pin_thread};

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error(transparent)]
    Format(#[from] FormatError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What happened to one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ingested { oh: Id, how: Ingested },
    Resolved { path: NixPath, how: How },
    /// `from`: the attached store it was glued in from (D-42).
    Fetched { oh: Id, ih: Id, how: xin_sandbox::fetch::How, pin: String, from: Option<String> },
    /// A realisation existed and all its outputs are present; `from` names the attached
    /// store it was found in (its outputs are glued into the project store, D-42).
    Cached { ih: Id, outputs: BTreeMap<String, Id>, from: Option<String> },
    /// `into`: the attached store the outputs were placed into (D-43).
    Built { ih: Id, outputs: BTreeMap<String, Id>, claim: ClaimOutcome, wall: Duration, into: Option<String> },
    /// Copied into the store the graph wants it in (`xin store locations makeitso`, D-45):
    /// `from` where the project had it, `into` where it is now (`None`: the project store).
    Placed { ih: Id, outputs: BTreeMap<String, Id>, from: Option<String>, into: Option<String> },
    Failed { why: String, ih: Option<Id>, record: Option<String>, kept: Option<String> },
    /// The IH has conflicting realisations (D-4); dependents must not run (D-22).
    Blocked { ih: Id },
    /// A dependency did not succeed.
    Skipped { because: String },
}

impl Status {
    pub fn ok(&self) -> bool {
        matches!(
            self,
            Status::Ingested { .. }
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
            Status::Ingested { how: xin_store::Ingested::Glued { from }, .. } => Some(from),
            Status::Fetched { from, .. } | Status::Cached { from, .. } => from.as_deref(),
            Status::Built { into, .. } | Status::Placed { into, .. } => into.as_deref(),
            _ => None,
        }
    }

    /// The word recorded in snapshots and shown by `xin history`.
    pub fn state(&self) -> &'static str {
        match self {
            Status::Ingested { .. } => "ingested",
            Status::Fetched { .. } => "fetched",
            Status::Resolved { .. } => "resolved",
            Status::Cached { .. } => "cached",
            Status::Built { .. } => "built",
            Status::Placed { .. } => "placed",
            Status::Failed { .. } => "failed",
            Status::Blocked { .. } => "blocked",
            Status::Skipped { .. } => "skipped",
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
}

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
) -> Result<Evaluation, EvalError> {
    evaluate_with(cx, graph, targets, Budget::detect(), progress)
}

/// A build node whose inputs are known: its job and IH.
struct Ready {
    id: String,
    job: BuildJob,
    ih: Id,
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
}

enum Done {
    /// `token`: its admission; `None` for a fetch (a fetch slot).
    Leaf { id: String, token: Option<u64>, result: NodeResult, lock: LockFile },
    /// `oom`: killed by the OOM killer without a declared limit; it may run again.
    Build { id: String, token: u64, result: NodeResult, oom: Option<Box<Ready>> },
    /// An object and its closure from remote number `remote`.
    Download { oh: Id, remote: usize, result: Result<Fetched, FetchError> },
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
        }
    }

    fn idle(&self) -> bool {
        self.running.iter().all(|n| *n == 0) && self.queues.iter().all(VecDeque::is_empty)
    }

    /// Job `id` needs `missing` before `after`. Objects no remote announced can't be
    /// downloaded and are left out; if that leaves nothing, `after` is returned to go on now.
    fn need(&mut self, id: String, after: After, missing: BTreeSet<Id>) -> Option<After> {
        let missing: BTreeSet<Id> = missing.into_iter().filter(|o| self.sources.contains_key(o)).collect();
        if missing.is_empty() {
            return Some(after);
        }
        for oh in &missing {
            let w = self.waiters.entry(*oh).or_default();
            if w.is_empty() {
                let i = self.sources[oh][0];
                self.tried.insert(*oh, 0);
                self.queues[i].push_back(*oh);
            }
            w.push(id.clone());
        }
        self.pending.insert(id, (after, missing));
        None
    }

    /// `oh` is here: the jobs that waited for nothing else.
    fn arrived(&mut self, oh: Id) -> Vec<(String, After)> {
        self.tried.remove(&oh);
        let mut out = vec![];
        for id in self.waiters.remove(&oh).unwrap_or_default() {
            let Some((_, missing)) = self.pending.get_mut(&id) else { continue };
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

/// Evaluate `targets` (all nodes if empty) and what they need, in parallel (D-46, D-47):
/// - a node becomes ready when its dependencies are done; a build node then has an IH;
/// - ready builds are looked up in *waves*: each store tier is asked once for all of
///   them (`lookup_many`), the attached stores only for the project store's misses;
/// - misses queue for the machine, by longest remaining path (learned from earlier runs),
///   and start when their CPUs and memory reservation fit [`Budget`] (see [`Admission`]);
/// - ingest and Nix nodes queue the same way (one CPU each; they hash, copy and evaluate),
///   fetches run beside them in [`FETCH_SLOTS`].
///
/// A failure stops the node's dependents, not its siblings. A store error stops starting
/// new work; running jobs finish, then it is returned. The lock file is saved afterwards,
/// also when nodes failed. `progress` is called as each node finishes.
pub fn evaluate_with(
    cx: &Context,
    graph: &Graph,
    targets: &[String],
    budget: Budget,
    progress: &mut dyn FnMut(&str, &Status),
) -> Result<Evaluation, EvalError> {
    let order = topo_order(graph, (!targets.is_empty()).then_some(targets))?;
    let mut lock = LockFile::load(cx.lock)?;
    let forbidden = forbidden(cx.root);
    let learned = learn(cx.store, graph, &order);
    let priority = critical_paths(graph, &order, &learned);
    let mut sched = Sched::new(graph, &order);
    let mut queue: Vec<Queued> = Vec::new();
    let mut admission = Admission::new(budget);
    let mut fetches: VecDeque<String> = VecDeque::new();
    let mut fetches_running = 0usize;
    let mut fatal: Option<EvalError> = None;
    let mut transfers = Transfers::new(cx.remotes.len());
    let mut retried: BTreeSet<String> = BTreeSet::new();
    let wanted = wanted(graph, &order, targets);
    let (tx, rx) = mpsc::channel::<Done>();

    std::thread::scope(|scope| {
        for id in &order {
            if sched.waiting[id.as_str()] == 0
                && let Some(s) = sched.start(id)
            {
                sched.finish(id.clone(), s, None, progress);
            }
        }
        loop {
            if fatal.is_none() {
                while let Some(id) = sched.leaves.pop_front() {
                    let reserve = match &graph.nodes[&id] {
                        Node::Fetch(_) => {
                            fetches.push_back(id);
                            continue;
                        }
                        Node::Nix { .. } => NIX_RESERVATION,
                        _ => INGEST_RESERVATION,
                    };
                    queue.push(Queued {
                        priority: priority[&id],
                        work: Work::Leaf(id),
                        cpus: Cpus::Count(1),
                        reserve,
                    });
                }
                while fetches_running < FETCH_SLOTS
                    && let Some(id) = fetches.pop_front()
                {
                    let (node, mut task_lock, tx) = (&graph.nodes[&id], lock.clone(), tx.clone());
                    fetches_running += 1;
                    scope.spawn(move || {
                        let result = eval_leaf(cx, &mut task_lock, &id, node);
                        let _ = tx.send(Done::Leaf { id, token: None, result, lock: task_lock });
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
                            let _ = tx.send(Done::Download { oh, remote: i, result });
                        });
                    }
                }
                if !sched.lookups.is_empty() {
                    let wave = std::mem::take(&mut sched.lookups);
                    match lookup_wave(cx, wave, &mut transfers) {
                        Err(e) => fatal = Some(e),
                        Ok(results) => {
                            for (ready, hit) in results {
                                let (id, after) = match hit {
                                    Some((s, v)) => {
                                        // A remote hit: its outputs are only fetched for a target.
                                        let absent = match &s {
                                            Status::Cached { outputs, .. } if wanted.contains(ready.id.as_str()) => absent(cx, outputs.values()),
                                            _ => BTreeSet::new(),
                                        };
                                        let id = ready.id;
                                        match transfers.need(id.clone(), After::Finish(s, v), absent) {
                                            Some(after) => (id, after),
                                            None => continue,
                                        }
                                    }
                                    None => {
                                        let Node::Build(b) = &graph.nodes[&ready.id] else { unreachable!() };
                                        let missing = absent(cx, job_objects(&ready.job).iter());
                                        let id = ready.id.clone();
                                        let q = Queued {
                                            cpus: b.resources.cpus,
                                            reserve: reservation(b, learned.get(&ready.id)),
                                            priority: priority[&ready.id],
                                            work: Work::Build(Box::new(ready)),
                                        };
                                        // Its inputs' closure must be here before it is admitted.
                                        match transfers.need(id.clone(), After::Run(q), missing) {
                                            Some(after) => (id, after),
                                            None => continue,
                                        }
                                    }
                                };
                                proceed(&mut sched, &mut queue, id, after, progress);
                            }
                        }
                    }
                    // Finished hits may have readied more nodes: look them up first.
                    continue;
                }
                queue.sort_by_key(|q| std::cmp::Reverse(q.priority));
                while let Some(q) = queue.first() {
                    if !admission.possible(q.cpus) {
                        let q = queue.remove(0);
                        let (Cpus::Count(n), Work::Build(r)) = (q.cpus, q.work) else { unreachable!("leaves take one CPU") };
                        let why = format!("requests {n} cpus, but only {} are available", admission.budget().cpus.len());
                        sched.finish(r.id, failed_status(Some(r.ih), why), None, progress);
                        continue;
                    }
                    // The head waits for room, and nothing overtakes it: a job needing many
                    // CPUs is not starved by a stream of small ones.
                    let Some((token, cpus)) = admission.try_admit(q.cpus, q.reserve) else { break };
                    let tx = tx.clone();
                    match queue.remove(0).work {
                        Work::Build(r) => {
                            let Node::Build(b) = &graph.nodes[&r.id] else { unreachable!() };
                            let forbidden = &forbidden;
                            scope.spawn(move || {
                                let (result, oom) = run_build_node(cx, forbidden, &r, b, cpus);
                                let id = r.id.clone();
                                let oom = oom.then_some(r);
                                let _ = tx.send(Done::Build { id, token, result, oom });
                            });
                        }
                        Work::Leaf(id) => {
                            let (node, mut task_lock) = (&graph.nodes[&id], lock.clone());
                            scope.spawn(move || {
                                // Our own hashing, and the `nix` processes we start, stay
                                // on the granted CPU (affinity is inherited).
                                pin_thread(&cpus);
                                let result = eval_leaf(cx, &mut task_lock, &id, node);
                                let _ = tx.send(Done::Leaf { id, token: Some(token), result, lock: task_lock });
                            });
                        }
                    }
                }
            }
            let idle = fetches_running == 0 && admission.idle() && transfers.running.iter().all(|n| *n == 0);
            let nothing_left =
                sched.leaves.is_empty() && sched.lookups.is_empty() && queue.is_empty() && fetches.is_empty() && transfers.idle();
            if idle && (fatal.is_some() || nothing_left) {
                break;
            }
            let Ok(first) = rx.recv() else { break };
            for done in std::iter::once(first).chain(rx.try_iter()) {
                let (id, result) = match done {
                    Done::Leaf { id, token, result, lock: l } => {
                        match token {
                            Some(t) => admission.release(t),
                            None => fetches_running -= 1,
                        }
                        lock.merge(l);
                        (id, result)
                    }
                    Done::Build { id, token, result, oom } => {
                        admission.release(token);
                        // Undeclared memory is only a reservation: another job's growth
                        // may have caused the kill. Once more, with the whole budget
                        // reserved, i.e. alone (D-51).
                        if let Some(r) = oom
                            && fatal.is_none()
                            && retried.insert(id.clone())
                        {
                            let Node::Build(b) = &graph.nodes[&id] else { unreachable!() };
                            queue.push(Queued {
                                cpus: b.resources.cpus,
                                reserve: admission.budget().memory_bytes,
                                priority: priority[&id],
                                work: Work::Build(r),
                            });
                            continue;
                        }
                        let result = match result {
                            Ok((Status::Failed { why, ih, record, kept }, v)) if retried.contains(&id) => {
                                Ok((Status::Failed { why: format!("{why}; also when run alone"), ih, record, kept }, v))
                            }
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
                            Err(FetchError::Store(e)) => {
                                fatal.get_or_insert(e.into());
                                vec![]
                            }
                            Err(e) => {
                                let why = format!("needs {oh}, which is on remotes only; downloading it from {name} failed: {e}");
                                transfers
                                    .failed(oh)
                                    .into_iter()
                                    .map(|(id, after)| {
                                        let ih = match &after {
                                            After::Run(Queued { work: Work::Build(r), .. }) => Some(r.ih),
                                            After::Finish(Status::Cached { ih, .. }, _) => Some(*ih),
                                            _ => None,
                                        };
                                        (id, After::Finish(failed_status(ih, why.clone()), None))
                                    })
                                    .collect()
                            }
                        };
                        for (id, after) in go_on {
                            proceed(&mut sched, &mut queue, id, after, progress);
                        }
                        continue;
                    }
                };
                match result {
                    Ok((s, v)) => sched.finish(id, s, v, progress),
                    // Store errors are not the job's fault: stop.
                    Err(e) => {
                        fatal.get_or_insert(e);
                    }
                }
            }
        }
    });
    lock.save()?;
    match fatal {
        Some(e) => Err(e),
        None => Ok(Evaluation {
            nodes: order
                .iter()
                .filter_map(|id| sched.statuses.remove(id).map(|s| (id.clone(), s)))
                .collect(),
            transfers: transfers.stats,
            soft_misses: transfers.soft_misses,
        }),
    }
}

/// A job whose downloads are done (or not needed) goes on.
fn proceed(sched: &mut Sched, queue: &mut Vec<Queued>, id: String, after: After, progress: &mut dyn FnMut(&str, &Status)) {
    match after {
        After::Run(q) => queue.push(q),
        After::Finish(s, v) => sched.finish(id, s, v, progress),
    }
}

/// The nodes whose results the user wants on disk (D-50): the targets, or without targets
/// the nodes nothing else in the graph depends on. Remote hits of other nodes stay remote
/// until a local build needs them.
fn wanted<'g>(graph: &'g Graph, order: &'g [String], targets: &'g [String]) -> BTreeSet<&'g str> {
    if !targets.is_empty() {
        return targets.iter().map(String::as_str).collect();
    }
    let used: BTreeSet<&str> = order.iter().flat_map(|id| graph.nodes[id].deps()).collect();
    order.iter().map(String::as_str).filter(|id| !used.contains(id)).collect()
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

/// Which nodes wait for which, and what is known so far.
struct Sched<'g> {
    graph: &'g Graph,
    /// Per node: dependencies not finished yet.
    waiting: HashMap<&'g str, usize>,
    dependents: HashMap<&'g str, Vec<&'g str>>,
    values: HashMap<String, BTreeMap<String, Ref>>,
    statuses: HashMap<String, Status>,
    leaves: VecDeque<String>,
    lookups: Vec<Ready>,
}

impl<'g> Sched<'g> {
    fn new(graph: &'g Graph, order: &[String]) -> Self {
        let mut waiting = HashMap::new();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        for id in order {
            let (id, node) = graph.nodes.get_key_value(id).expect("topo_order yields nodes");
            let deps = node.deps();
            waiting.insert(id.as_str(), deps.len());
            for d in deps {
                dependents.entry(d).or_default().push(id.as_str());
            }
        }
        Sched {
            graph,
            waiting,
            dependents,
            values: HashMap::new(),
            statuses: HashMap::new(),
            leaves: VecDeque::new(),
            lookups: Vec::new(),
        }
    }

    /// Every dependency of `id` is done: queue it, or skip it (returned) if one failed.
    fn start(&mut self, id: &str) -> Option<Status> {
        let node = &self.graph.nodes[id];
        if let Some(d) = node.deps().into_iter().find(|d| !self.values.contains_key(*d)) {
            return Some(Status::Skipped {
                because: format!("{d} did not succeed"),
            });
        }
        match node {
            Node::Build(b) => {
                let job = build_job(b, &self.values);
                let ih = job.recipe().encode_with_id(HashKind::Ih).1;
                self.lookups.push(Ready { id: id.to_owned(), job, ih });
            }
            _ => self.leaves.push_back(id.to_owned()),
        }
        None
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
            let dependents = self.dependents.get(id.as_str()).cloned().unwrap_or_default();
            self.statuses.insert(id, status);
            for d in dependents {
                let w = self.waiting.get_mut(d).expect("dependents are in the order");
                *w -= 1;
                if *w == 0
                    && let Some(s) = self.start(d)
                {
                    work.push((d.to_owned(), s, None));
                }
            }
        }
    }
}

type NodeResult = Result<(Status, Option<BTreeMap<String, Ref>>), EvalError>;
/// A lookup's answer for one build: its status and value if it needs no run.
type Hit = Option<(Status, Option<BTreeMap<String, Ref>>)>;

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

fn eval_leaf(cx: &Context, lock: &mut LockFile, id: &str, node: &Node) -> NodeResult {
    match node {
        Node::Ingest { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            let (oh, how) = cx.store.ingest_from(&p, cx.attached)?;
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Nix { flake, select } => {
            let spec = NixSpec {
                flake: flake.clone(),
                select: select.clone(),
                dir: Some(cx.root.to_owned()),
            };
            match xin_sandbox::resolve(cx.store, lock, &spec, Some(id)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((Status::Resolved { path: path.clone(), how: r.how }, out(Ref::Nix(path)))),
                    Err(paths) => failed(format!(
                        "selects {} store paths; pick one output (e.g. `attr: \"pkg^bin\"`): {}",
                        paths.len(),
                        paths.iter().map(NixPath::as_str).collect::<Vec<_>>().join(" ")
                    )),
                },
                Err(xin_sandbox::NixError::Store(e)) => Err(e.into()),
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Fetch(spec) => match xin_sandbox::fetch_from(cx.store, cx.attached, lock, spec, Some(id)) {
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
            Err(xin_sandbox::FetchError::Store(e)) => Err(e.into()),
            Err(e) => failed(e.to_string()),
        },
        Node::Build(_) => unreachable!("builds are not leaves"),
    }
}

fn build_job(b: &BuildNode, values: &HashMap<String, BTreeMap<String, Ref>>) -> BuildJob {
    let resolve = |r: &RefExpr| match r {
        RefExpr::Node { id, output } => values[id][output].clone(),
        RefExpr::Object(oh) => Ref::Object(*oh),
        RefExpr::Nix(p) => Ref::Nix(p.clone()),
    };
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
                    InputExpr::Labelled(m) => Input::Labelled(m.iter().map(|(k, r)| (k.clone(), resolve(r))).collect()),
                };
                (name.clone(), input)
            })
            .collect(),
        path: b.path.clone(),
        outputs: b.outputs.clone(),
        salt: b.salt.clone(),
    }
}

/// Look up one wave of ready builds (D-47): the project store for all of them, then each
/// attached store once for what the project store lacks, then each remote for what is still
/// missing. Hits in an attached store are glued into the project store (D-42); remote hits
/// are not downloaded here: the closure the remote announced is noted in `transfers`
/// (D-50). A remote that is down answers soft misses, noted there too.
fn lookup_wave(cx: &Context, wave: Vec<Ready>, transfers: &mut Transfers) -> Result<Vec<(Ready, Hit)>, EvalError> {
    let ihs: Vec<Id> = wave.iter().map(|r| r.ih).collect();
    let local = cx.store.lookup_many(&ihs)?;
    let usable = |r: &Ready| {
        local.get(&r.ih).is_some_and(|real| {
            real.conflicted
                || (real.outputs.keys().eq(r.job.outputs.iter()) && real.outputs.values().all(|oh| cx.store.available(oh)))
        })
    };
    let mut rest: Vec<Id> = wave.iter().filter(|r| !usable(r)).map(|r| r.ih).collect();
    let mut elsewhere = BTreeSet::new();
    for (_, s) in cx.attached {
        if rest.is_empty() {
            break;
        }
        let found = s.lookup_many(&rest)?;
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
        let jobs: Vec<String> = wave.iter().filter(|r| rest.contains(&r.ih)).map(|r| r.id.clone()).collect();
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
                Some(_) if usable(&r) => {
                    let outputs = local[&r.ih].outputs.clone();
                    let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
                    Some((Status::Cached { ih: r.ih, outputs, from: None }, Some(value)))
                }
                _ if elsewhere.contains(&r.ih) => {
                    match cx.store.lookup_attached(cx.attached, &r.ih, |o| o.keys().eq(r.job.outputs.iter()))? {
                        AttachedHit::Glued { from, outputs } => {
                            cx.store.put_recipe(&r.job.recipe())?;
                            let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
                            Some((Status::Cached { ih: r.ih, outputs, from: Some(from) }, Some(value)))
                        }
                        AttachedHit::Blocked => Some((Status::Blocked { ih: r.ih }, None)),
                        AttachedHit::Miss => None,
                    }
                }
                _ => match remote_hits.get(&r.ih) {
                    Some((_, h)) if h.conflicted => Some((Status::Blocked { ih: r.ih }, None)),
                    Some((i, h)) if h.outputs.keys().eq(r.job.outputs.iter()) => {
                        cx.store.put_recipe(&r.job.recipe())?;
                        let outputs = h.outputs.clone();
                        let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
                        let from = Some(cx.remotes[*i].name.clone());
                        Some((Status::Cached { ih: r.ih, outputs, from }, Some(value)))
                    }
                    _ => None,
                },
            };
            Ok((r, hit))
        })
        .collect()
}

/// Run a build that missed, pinned to `cpus`. The flag: it was killed by the OOM killer
/// although it declares no memory limit.
fn run_build_node(cx: &Context, forbidden: &[Forbidden], r: &Ready, b: &BuildNode, cpus: Vec<usize>) -> (NodeResult, bool) {
    let oom = std::cell::Cell::new(false);
    let result = run_build_inner(cx, forbidden, r, b, cpus, &oom);
    (result, oom.get())
}

fn run_build_inner(
    cx: &Context,
    forbidden: &[Forbidden],
    r: &Ready,
    b: &BuildNode,
    cpus: Vec<usize>,
    oom: &std::cell::Cell<bool>,
) -> NodeResult {
    let ih = r.ih;
    // Placement (D-43): the outputs go to an attached store.
    let target = match &b.store {
        None => cx.store,
        Some(name) => match cx.attached.iter().find(|(n, _)| n == name) {
            Some((_, s)) if s.writable() => s,
            Some(_) => return failed_ih(Some(ih), format!("store {name} is read-only for us; can't place outputs there")),
            None => return failed_ih(Some(ih), format!("store {name} is not open (is it in the graph's `stores`?)")),
        },
    };
    let hints = Hints {
        job_id: Some(r.id.clone()),
        limits: Limits {
            cpus,
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
        },
        walltime: b.resources.walltime,
        forbidden: forbidden.to_vec(),
    };
    let o = match xin_sandbox::run_build_into(cx.store, target, cx.sup, &r.job, &hints) {
        Ok(o) => o,
        Err(xin_sandbox::exec::ExecError::Store(e)) => return Err(e.into()),
        Err(e) => return failed_ih(Some(ih), e.to_string()),
    };
    Ok(match o.status {
        BuildStatus::Built { outputs, claim } => {
            let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
            (
                Status::Built {
                    ih: o.ih,
                    outputs,
                    claim,
                    wall: o.wall,
                    into: b.store.clone(),
                },
                Some(value),
            )
        }
        BuildStatus::Failed(f) => {
            oom.set(matches!(f, xin_sandbox::Failure::OutOfMemory) && b.resources.memory_bytes.is_none());
            let why = match f {
                xin_sandbox::Failure::OutOfMemory if b.resources.memory_bytes.is_none() => "out of memory (declare resources.memory)".into(),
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

/// What earlier runs of a job used (H-3), from the execution record of its latest result.
#[derive(Clone, Copy, Debug, Default)]
struct Learned {
    memory_peak: Option<u64>,
    wall_ms: Option<u64>,
}

fn learn(store: &Store, graph: &Graph, order: &[String]) -> HashMap<String, Learned> {
    let Ok(latest) = crate::locations::latest_results(store) else { return HashMap::new() };
    let num = |v: &Value, path: &[&str]| {
        let mut v = v;
        for k in path {
            let Value::Object(m) = v else { return None };
            v = m.get(*k)?;
        }
        match v {
            Value::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    };
    let mut out = HashMap::new();
    for id in order {
        if !matches!(graph.nodes[id], Node::Build(_)) {
            continue;
        }
        let Some((ih, _)) = latest.get(id) else { continue };
        let Ok(records) = store.exec_records(ih) else { continue };
        // The newest record of a run (copies, D-45, have no usage).
        let Some(rec) = records.iter().rev().map(|(_, r)| r).find(|r| num(r, &["resources", "used", "memory_peak_bytes"]).is_some())
        else {
            continue;
        };
        out.insert(
            id.clone(),
            Learned {
                memory_peak: num(rec, &["resources", "used", "memory_peak_bytes"]),
                wall_ms: num(rec, &["wall_ms"]),
            },
        );
    }
    out
}

/// The memory to reserve for a build (D-46): what it declares, else its last peak plus a
/// quarter, else [`DEFAULT_RESERVATION`]. Only a declared amount is also a limit.
fn reservation(b: &BuildNode, learned: Option<&Learned>) -> u64 {
    b.resources
        .memory_bytes
        .or_else(|| learned?.memory_peak.map(|p| p + p / 4))
        .unwrap_or(DEFAULT_RESERVATION)
}

/// Per node: the expected time from its start to the end of the longest chain of
/// dependents (each build counts its last wall time, at least 1 ms).
fn critical_paths(graph: &Graph, order: &[String], learned: &HashMap<String, Learned>) -> HashMap<String, u64> {
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for id in order {
        for d in graph.nodes[id].deps() {
            dependents.entry(d).or_default().push(id);
        }
    }
    let mut out: HashMap<String, u64> = HashMap::new();
    for id in order.iter().rev() {
        let own = learned.get(id).and_then(|l| l.wall_ms).unwrap_or(0).max(1);
        let after = dependents.get(id.as_str()).into_iter().flatten().map(|d| out[*d]).max().unwrap_or(0);
        out.insert(id.clone(), own + after);
    }
    out
}

fn describe_failure(f: &xin_sandbox::Failure) -> String {
    use xin_sandbox::Failure::*;
    match f {
        Exit(c) => format!("exit code {c}"),
        Signal(s) => format!("killed by signal {s}"),
        OutOfMemory => "out of memory (raise resources.memory)".into(),
        Timeout => "walltime exceeded".into(),
        Commit(e) => e.clone(),
    }
}

/// Strings that must not appear in outputs, beyond what the executor adds (§5.2).
fn forbidden(root: &Path) -> Vec<Forbidden> {
    let mut f = vec![];
    let root: PathBuf = fs_err::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    if root.as_os_str().len() > 1 {
        f.push(Forbidden::new("project root", root.as_os_str().as_encoded_bytes().to_vec()));
    }
    if let Some(home) = std::env::var_os("HOME")
        && home.len() > 1
    {
        f.push(Forbidden::new("$HOME", home.as_encoded_bytes().to_vec()));
    }
    f
}
