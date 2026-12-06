//! Evaluating a graph (D-36, D-46, D-47): ingest, fetch and resolve the leaves, then for
//! each build node compute its IH and either use an existing realisation (cache hit) or
//! build it. Independent nodes run in parallel within the machine's budget; lookups are
//! batched per wave. A failure stops the node's dependents, not its siblings.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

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

pub struct Evaluation {
    /// In evaluation order.
    pub nodes: Vec<(String, Status)>,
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
}

/// Fetches running at once. They wait on the network, not on our CPUs, so they don't count
/// against the budget (D-46).
const FETCH_SLOTS: usize = 4;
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
    Build { id: String, token: u64, result: NodeResult },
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
                if !sched.lookups.is_empty() {
                    let wave = std::mem::take(&mut sched.lookups);
                    match lookup_wave(cx, wave) {
                        Err(e) => fatal = Some(e),
                        Ok(results) => {
                            for (ready, hit) in results {
                                match hit {
                                    Some((s, v)) => sched.finish(ready.id, s, v, progress),
                                    None => {
                                        let Node::Build(b) = &graph.nodes[&ready.id] else { unreachable!() };
                                        queue.push(Queued {
                                            cpus: b.resources.cpus,
                                            reserve: reservation(b, learned.get(&ready.id)),
                                            priority: priority[&ready.id],
                                            work: Work::Build(Box::new(ready)),
                                        });
                                    }
                                }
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
                                let result = run_build_node(cx, forbidden, &r, b, cpus);
                                let _ = tx.send(Done::Build { id: r.id.clone(), token, result });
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
            let idle = fetches_running == 0 && admission.idle();
            let nothing_left = sched.leaves.is_empty() && sched.lookups.is_empty() && queue.is_empty() && fetches.is_empty();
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
                    Done::Build { id, token, result } => {
                        admission.release(token);
                        (id, result)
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
        }),
    }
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
/// attached store once for what the project store lacks. Hits in an attached store are
/// glued into the project store (D-42).
fn lookup_wave(cx: &Context, wave: Vec<Ready>) -> Result<Vec<(Ready, Hit)>, EvalError> {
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
                _ => None,
            };
            Ok((r, hit))
        })
        .collect()
}

/// Run a build that missed, pinned to `cpus`.
fn run_build_node(cx: &Context, forbidden: &[Forbidden], r: &Ready, b: &BuildNode, cpus: Vec<usize>) -> NodeResult {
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
        BuildStatus::Failed(f) => (
            Status::Failed {
                why: describe_failure(&f),
                ih: Some(o.ih),
                record: Some(o.record),
                kept: o.failed,
            },
            None,
        ),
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
