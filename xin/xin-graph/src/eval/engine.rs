//! The evaluation loop (D-46, D-47, D-53): one thread hands work to tasks and takes their
//! results from a channel. Each turn it queues ready leaves, starts fetches and downloads,
//! looks up a wave of ready builds, admits queued work in priority order as CPUs and memory
//! allow, reports a finished version, then waits for what tasks send back. Reproducibility
//! checks ([`super::check`]) and downloads ([`super::transfers`]) are hooks at those points.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::Scope;
use std::time::{Duration, Instant};

use xin_remote::{FetchError, Fetched};
use xin_sandbox::{JobKind, Ref};
use xin_store::{ClaimOutcome, Forbidden, Ih, Oh, Pass, Report, StoreError, passed};

use super::build::{Built, Place, Ready, before_run, build_task, job_objects, output_pin_value};
use super::check::{self, CHECKED_COLD};
use super::estimates::{Estimates, known_memory, own_wall, reservation};
use super::lookup::{lookup_wave, pin_outputs, put_recipe};
use super::pins::{NodePins, Pins};
use super::place::{Machine, Moves, Share, There, guess, left, travel};
use super::run::{Run, supersede};
use super::transfers::{After, Maker, Transfers, again, remake_failure, remake_of};
use super::twins::{Twin, Twins};
use super::{
    Carried, Context, EvalError, EvalResult, Evaluation, Hit, Load, NodeResult, Status, Task,
    Version, Watch, failed_status,
};
use crate::format::{BuildNode, Cpus, Node};
use crate::hosts::{Candidate, HostEvent, Hosts};
use crate::sched::{Admission, Budget, pin_thread};
use crate::speed::{SAME, count};
use crate::worker::{Workers, left_at, not_left};
use crate::world::{Need, Room};

/// Fetches running at once. They wait on the network, not on our CPUs, so they don't count
/// against the budget (D-46).
const FETCH_SLOTS: usize = 4;
/// Ingest hashes and copies on one CPU, streaming.
const INGEST_RESERVATION: u64 = 256 << 20;
/// A Nix evaluation (of nixpkgs, say) easily takes a gigabyte or two.
const NIX_RESERVATION: u64 = 2 << 30;

/// Jobs a worker is given beyond those that run there (D-211): their inputs travel while its CPUs
/// are busy.
const AHEAD: usize = 8;

/// What waits for CPUs and memory: a build that missed, or an ingest or Nix node.
pub(super) enum Work {
    Build(Box<Ready>),
    Leaf(String),
}

/// What needs an object that isn't here, before the workers said whether they have it (D-211).
enum Unasked {
    /// To be [`Engine::decided`].
    Hit(Box<(Ready, Hit)>),
    /// To be queued.
    Build(Box<Ready>),
}

struct Placed {
    /// Which worker.
    site: usize,
    /// It runs there; before, its inputs travel or it waits for the machine.
    started: bool,
    impure: bool,
    /// What it was given: bytes that go there first, and what it is expected to take.
    up: u64,
    share: Share,
}

/// So much of the queue is looked at for jobs to send to workers (D-211), each time.
const LOOKED_AT: usize = 200;
/// A job waits for the workers' first answer for this part of its time, and no longer than this:
/// one may be faster (D-211).
const HOLD_PART: u64 = 10;
const HOLD_MOST: Duration = Duration::from_secs(10);

pub(super) struct Queued {
    pub(super) work: Work,
    pub(super) cpus: Cpus,
    pub(super) reserve: u64,
    pub(super) priority: u64,
    /// An OOM retry reserving the whole budget (D-51): its reservation is fixed.
    pub(super) alone: bool,
    /// What it needs, once it is asked what it would cost to send it to a worker (D-211).
    pub(super) moves: Option<Moves>,
}

/// What tasks and the watcher send to the evaluating thread.
pub(super) enum Done {
    /// `token`: its admission; `None` for a fetch (a fetch slot). `task`: see [`Run::tasks`].
    Leaf {
        task: u64,
        id: String,
        token: Option<u64>,
        result: NodeResult,
        pins: NodePins,
    },
    /// `token`: its admission; `None` on a worker.
    Build {
        task: u64,
        id: String,
        token: Option<u64>,
        built: Built,
    },
    /// The task, a build on a worker, started to run there.
    Started(u64),
    /// A worker said what it has, or can't.
    Learned,
    /// An object and its closure from remote number `remote`.
    Download {
        oh: Oh,
        remote: usize,
        result: Result<Fetched, Report<FetchError>>,
    },
    /// A new version of the graph (D-53).
    Version(Box<Version>),
    /// The watcher is done.
    NoMore,
}

/// A task: it sends one [`Done`] when it ends.
pub(super) type TaskFn<'a> = Box<dyn FnOnce() + Send + 'a>;

/// How tasks run: on threads (`more`: a watcher may bring new versions), or simulated.
pub(super) enum Mode<'a> {
    Threads { more: bool },
    Sim(Sim<'a>),
}

/// A simulated evaluation (resolution spec, Part V): tasks don't run on threads, they are
/// held, and [`Engine::wait`] runs one at a time, chosen by a seeded generator. New versions
/// arrive after a given number of tasks ended. Nothing waits on the clock.
pub(super) struct Sim<'a> {
    tasks: Vec<TaskFn<'a>>,
    rng: u64,
    /// Tasks that ended so far.
    ended: usize,
    /// The versions to come, each after that many tasks ended.
    versions: VecDeque<(usize, Version)>,
    /// The last version was handed over: say that there are no more.
    last: bool,
}

impl<'a> Sim<'a> {
    pub(super) fn new(seed: u64, versions: Vec<(usize, Version)>) -> Self {
        Sim {
            tasks: vec![],
            rng: seed,
            ended: 0,
            versions: versions.into(),
            last: false,
        }
    }

    /// splitmix64: small, and the same everywhere.
    fn next(&mut self) -> u64 {
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// The next event: a version that is due (or anything left, once no task is left), else
    /// one task, run now. `None`: nothing will ever happen again.
    fn wait(&mut self, rx: &mpsc::Receiver<Done>) -> Option<Option<Done>> {
        if let Ok(m) = rx.try_recv() {
            return Some(Some(m));
        }
        let due = self
            .versions
            .front()
            .is_some_and(|(after, _)| *after <= self.ended || self.tasks.is_empty());
        if due {
            let (_, v) = self.versions.pop_front().expect("due");
            self.last = self.versions.is_empty();
            return Some(Some(Done::Version(Box::new(v))));
        }
        if std::mem::take(&mut self.last) {
            return Some(Some(Done::NoMore));
        }
        if self.tasks.is_empty() {
            return None;
        }
        let i = (self.next() % self.tasks.len() as u64) as usize;
        let task = self.tasks.swap_remove(i);
        task();
        self.ended += 1;
        Some(rx.try_recv().ok())
    }
}

/// The callbacks of [`super::evaluate_versions`].
pub(super) struct Callbacks<'f> {
    pub(super) progress: &'f mut dyn FnMut(&str, &Status),
    pub(super) started: &'f mut dyn FnMut(&Version, &[Carried]),
    pub(super) done: &'f mut dyn FnMut(&Version, Evaluation) -> EvalResult<()>,
}

/// The state of an evaluation, over all its versions.
pub(super) struct Engine<'a, 'f> {
    cx: &'a Context<'a>,
    forbidden: &'a [Forbidden],
    on: Callbacks<'f>,
    pins: Pins,
    estimates: Estimates,
    /// The current version.
    run: Run,
    queue: Vec<Queued>,
    admission: Admission,
    fetches: VecDeque<String>,
    fetches_running: usize,
    /// Running fetches and netbuilds by server (D-121), and the servers each task holds.
    busy_hosts: HashMap<String, usize>,
    held_hosts: HashMap<u64, BTreeSet<String>>,
    /// The memory reserved for the current version's externs (D-208).
    externs: u64,
    /// When each server was last asked: a task to it started or ended (D-121's `delay`).
    host_touched: HashMap<String, Instant>,
    /// Build and leaf tasks running, of any version (fetches included).
    in_flight: usize,
    /// When each running task started (any version).
    task_started: HashMap<u64, Instant>,
    next_task: u64,
    cancels: HashMap<u64, Arc<AtomicBool>>,
    /// Running remakes, jobs and fetches (D-115, D-146): not a version's tasks. Like downloads they serve whoever
    /// waits for their objects, so a new version neither cancels nor takes them over.
    remakes: HashMap<u64, String>,
    /// Stops starting new work; running jobs finish, then it is returned.
    fatal: Option<Report<EvalError>>,
    transfers: Transfers,
    /// Jobs waiting for another one with the same recipe (D-201).
    twins: Twins,
    /// Leaves whose twin succeeded: they find what it made, all at once.
    after_twin: HashSet<String>,
    /// Builds run again alone after an OOM kill (D-51).
    retried: BTreeSet<String>,
    /// The last round ended with work queued and nothing running (see [`Engine::stalled`]).
    stalled_once: bool,
    /// More versions may come (a watcher runs).
    more: bool,
    /// Interrupted (`cx.interrupt`): the builds cancelled then, until the version is reported.
    interrupted: Option<Vec<String>>,
    /// Jobs that failed after the interrupt was asked for, before it was acted on: cancelled
    /// too (they may have died of the same Ctrl-C). One that succeeded keeps its result.
    ended_interrupted: Vec<String>,
    hosts: Hosts,
    /// The builds that are at a worker (D-211), by task. They take nothing of our budget.
    placed: HashMap<u64, Placed>,
    /// What waits for the workers' answers, and threads that do.
    unasked: Vec<Unasked>,
    learning: usize,
    /// When those were asked.
    asked_at: Option<Instant>,
    /// When the first of the jobs that wait for an answer starts here without.
    held: Option<Instant>,
    /// Tells those threads that nobody waits for them any more.
    over: Arc<AtomicBool>,
    /// What runs here, by task.
    here: HashMap<u64, Share>,
    /// Jobs that run here, though xin would rather have sent them to a worker: it was lost.
    home: HashSet<String>,
    tx: mpsc::Sender<Done>,
    /// Simulated: tasks are held and run one at a time ([`Sim`]).
    sim: Option<Sim<'a>>,
}

/// Tell [`Context::hosts`] about fork hosts.
fn host_events<'c>(cx: &'c Context) -> impl FnMut(HostEvent) + 'c {
    move |e| {
        if let Some(f) = cx.hosts {
            f(&e);
        }
    }
}

/// `s`, of a job made again for its `expected` outputs. Other ones are a conflict (D-4), also
/// if only a remote or an attached store claims the expected ones, so that the run's own claim
/// met no other: it is recorded where the run's claim is.
fn differs_from(cx: &Context, s: Status, expected: &BTreeMap<String, Oh>) -> EvalResult<Status> {
    match s {
        Status::Built {
            ih,
            outputs,
            claim: ClaimOutcome::New | ClaimOutcome::Same,
            wall,
            into,
            again_for,
        } if outputs != *expected => {
            let store = match cx.target(into.as_deref()) {
                Ok(s) => s,
                Err(why) => return Err(StoreError::Invalid(why)).pass(),
            };
            store.claimed_elsewhere(&ih, expected).pass()?;
            Ok(Status::Built {
                ih,
                outputs,
                claim: ClaimOutcome::Conflict {
                    canonical: expected.clone(),
                },
                wall,
                into,
                again_for,
            })
        }
        s => Ok(s),
    }
}

/// Which of `ohs` the project store can't give a job, after gluing in what an attached
/// store has (D-42): those must come from a remote or be made again.
fn absent<'a>(cx: &Context, ohs: impl Iterator<Item = &'a Oh>) -> EvalResult<BTreeSet<Oh>> {
    let mut out = BTreeSet::new();
    for oh in ohs {
        if cx.available(oh) {
            continue;
        }
        // A dry run notes the glue instead (D-147).
        let glued = match cx.plan {
            Some(plan) => super::plan::glue_from_attached(cx, plan, oh)?,
            None => cx.store.glue_from_attached(cx.attached, oh).pass()?,
        };
        if glued.is_none() {
            out.insert(*oh);
        }
    }
    Ok(out)
}

/// How many CPUs a job with `req` gets from `budget`.
fn cpu_count(req: Cpus, budget: &Budget) -> usize {
    match req {
        Cpus::Count(n) => n,
        Cpus::All | Cpus::Exclusive => budget.cpus.len(),
    }
}

/// What the externs of a version may use (D-208): the memory limits of their jobs.
fn externs_memory(run: &Run) -> u64 {
    run.version
        .held
        .iter()
        .filter_map(|id| match run.graph().nodes.get(id)? {
            Node::Build(b) => b.resources.memory_bytes,
            _ => None,
        })
        .sum()
}

/// Hand a version's evaluation to `done`, after saving the lock file (not in a dry run,
/// D-147), with the lock keys its jobs used (D-100).
fn deliver(
    cx: &Context,
    pins: &mut Pins,
    done: &mut dyn FnMut(&Version, Evaluation) -> EvalResult<()>,
    version: &Version,
    mut e: Evaluation,
) -> EvalResult<()> {
    e.lock_used = pins.used();
    if cx.plan.is_none() {
        e.nested_locks = pins.save()?;
    }
    done(version, e)
}

impl<'a, 'f> Engine<'a, 'f> {
    pub(super) fn new(
        cx: &'a Context<'a>,
        forbidden: &'a [Forbidden],
        first: Version,
        budget: Budget,
        on: Callbacks<'f>,
        tx: mpsc::Sender<Done>,
        mode: Mode<'a>,
    ) -> EvalResult<Self> {
        let (more, sim) = match mode {
            Mode::Threads { more } => (more, None),
            Mode::Sim(sim) => (!sim.versions.is_empty(), Some(sim)),
        };
        let pins = Pins::load(cx, &first.graph)?;
        let mut estimates = Estimates::new(budget.cpus.len());
        let run = Run::new(cx, first, &mut estimates)?;
        let mut admission = Admission::new(budget);
        let externs = admission.hold();
        admission.set_held(externs, externs_memory(&run));
        Ok(Engine {
            cx,
            forbidden,
            on,
            pins,
            estimates,
            run,
            queue: Vec::new(),
            admission,
            externs,
            fetches: VecDeque::new(),
            fetches_running: 0,
            busy_hosts: HashMap::new(),
            held_hosts: HashMap::new(),
            host_touched: HashMap::new(),
            in_flight: 0,
            task_started: HashMap::new(),
            next_task: 0,
            cancels: HashMap::new(),
            remakes: HashMap::new(),
            fatal: None,
            transfers: Transfers::new(cx.remotes.len(), cx.workers.map_or(0, |w| w.sites.len())),
            twins: Twins::default(),
            after_twin: HashSet::new(),
            retried: BTreeSet::new(),
            over: Arc::default(),
            here: HashMap::new(),
            home: HashSet::new(),
            stalled_once: false,
            more,
            interrupted: None,
            ended_interrupted: Vec::new(),
            hosts: Hosts::default(),
            placed: HashMap::new(),
            unasked: Vec::new(),
            learning: 0,
            asked_at: None,
            held: None,
            tx,
            sim,
        })
    }

    /// Evaluate until every version is done (see [`super::evaluate_versions`]).
    pub(super) fn run(
        mut self,
        watch: Option<&mut dyn Watch>,
        rx: mpsc::Receiver<Done>,
    ) -> EvalResult<()> {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            if let Some(w) = watch {
                let (tx, stop) = (self.tx.clone(), &stop);
                scope.spawn(move || {
                    while let Some(v) = w.next(stop) {
                        if tx.send(Done::Version(Box::new(v))).is_err() {
                            return;
                        }
                    }
                    let _ = tx.send(Done::NoMore);
                });
            }
            (self.on.started)(&self.run.version, &[]);
            self.run.start(self.on.progress);
            loop {
                self.interrupt(&stop);
                if self.fatal.is_none() && self.interrupted.is_none() && !self.draining() {
                    self.queue_leaves();
                    if !self.run.sched.lookups.is_empty() {
                        self.look_up();
                        // Finished hits may have readied more nodes: look them up first.
                        continue;
                    }
                    if self.transfers.probing() {
                        self.probe();
                        continue;
                    }
                    self.queue_remakes();
                    // Their inputs may need the remotes asked.
                    if self.transfers.probing() {
                        continue;
                    }
                    self.learn(scope);
                    // What they have may be of use, or has to be made again after all.
                    if self.transfers.probing()
                        || self.transfers.to_remake()
                        || !self.run.sched.lookups.is_empty()
                    {
                        continue;
                    }
                    // Fetches and downloads last: lookups, probes and remakes queue them.
                    self.spawn_fetches(scope);
                    for task in self.transfers.spawn(self.cx, &self.tx, true) {
                        self.spawn(scope, task);
                    }
                    self.reprioritize();
                    self.admit(scope);
                } else if self.fatal.is_none() && self.interrupted.is_none() {
                    // Draining: a job that ran at a worker has to bring its outputs (D-211).
                    for task in self.transfers.spawn(self.cx, &self.tx, false) {
                        self.spawn(scope, task);
                    }
                }
                let idle = self.idle();
                if idle
                    && self.fatal.is_none()
                    && self.interrupted.is_none()
                    && !self.draining()
                    && self.nothing_left()
                    && self.transfers.waiting() > 0
                {
                    for (id, after) in self.transfers.abandon() {
                        self.proceed(id, after);
                    }
                    continue;
                }
                // Work queued, nothing running: nothing would ever wake us. One more round
                // starts what was queued late in this one; if even that starts nothing, it is
                // a bug, and what waits fails so the version still ends (resolution spec, L-1).
                // The simulator gets no second round: a late start is a bug it should report.
                if self.stalled() {
                    if self.sim.is_none() && !std::mem::replace(&mut self.stalled_once, true) {
                        continue;
                    }
                    self.fail_stalled();
                    continue;
                }
                self.stalled_once = false;
                self.report_if_done();
                self.report_load(0);
                if idle && self.report_interrupted() {
                    break;
                }
                if idle {
                    self.report_drained();
                }
                // Interrupted after the version was reported (`xin watch` waiting): nothing
                // to say.
                if idle
                    && (self.fatal.is_some()
                        || (!self.more && (self.nothing_left() || self.drained()))
                        || (self.run.reported && self.exiting())
                        || self.run.version.starts_nothing
                        || self.interrupted.is_some())
                {
                    break;
                }
                let Some(first) = self.wait(&rx) else { break };
                // Before what finished is reported: a host's line comes before its jobs'.
                self.poll_hosts();
                let Some(first) = first else { continue };
                for message in std::iter::once(first).chain(rx.try_iter()) {
                    self.on_message(message);
                }
            }
            stop.store(true, Ordering::Relaxed);
            self.over.store(true, Ordering::Relaxed);
        });
        let cx = self.cx;
        if let Err(e) = self
            .hosts
            .poll(
                cx.store,
                &mut self.admission,
                &|_, _| true,
                &mut host_events(cx),
            )
            .and_then(|()| self.hosts.stop_all(cx.store, &mut self.admission))
        {
            self.fatal.get_or_insert(passed(e));
        }
        if let Some(e) = self.fatal {
            if self.cx.plan.is_none() {
                let _ = self.pins.save();
            }
            return Err(e);
        }
        // Not reported, so not saved yet: the pins of what finished for it.
        if self.run.version.starts_nothing && cx.plan.is_none() {
            self.pins.save()?;
        }
        Ok(())
    }

    /// Start a task: on a thread of `scope`, or held for the simulator.
    fn spawn<'s>(&mut self, scope: &'s Scope<'s, '_>, task: impl FnOnce() + Send + 'a)
    where
        'a: 's,
    {
        match &mut self.sim {
            Some(sim) => sim.tasks.push(Box::new(task)),
            None => {
                scope.spawn(task);
            }
        }
    }

    fn asked(&self) -> bool {
        self.cx.interrupt.is_some_and(|i| i.load(Ordering::Relaxed))
    }

    /// Nothing new starts (D-122): what runs finishes. A version reported drained stays so.
    fn draining(&self) -> bool {
        self.run.drained || self.cx.drain.is_some_and(|d| d.load(Ordering::Relaxed))
    }

    /// End once the current version is reported (`q`, D-169). With externs, `q` ends them, and
    /// the version that builds their jobs is still to come (D-208), unless nothing new starts.
    fn exiting(&self) -> bool {
        self.cx.exit.is_some_and(|x| x.load(Ordering::Relaxed))
            && (self.run.version.held.is_empty() || self.draining())
    }

    /// Act on an interrupt once: like a new version that keeps nothing, what runs is
    /// cancelled (leaves and fetches finish), what waits is dropped.
    fn interrupt(&mut self, stop: &AtomicBool) {
        if self.interrupted.is_some() || !self.asked() {
            return;
        }
        let mut cancelled = std::mem::take(&mut self.ended_interrupted);
        for (task, id) in self.run.tasks.drain().chain(self.remakes.drain()) {
            if let Some(c) = self.cancels.get(&task) {
                c.store(true, Ordering::Relaxed);
                cancelled.push(id);
            }
        }
        cancelled.extend(self.transfers.coming());
        cancelled.sort();
        self.interrupted = Some(cancelled);
        self.queue.clear();
        self.unasked.clear();
        self.fetches.clear();
        self.run.sched.leaves.clear();
        self.run.sched.lookups.clear();
        self.twins.forget(|_| false);
        self.transfers.stop();
        self.more = false;
        stop.store(true, Ordering::Relaxed);
    }

    /// A task number for a task that starts now.
    fn new_task(&mut self) -> u64 {
        let task = self.next_task;
        self.next_task += 1;
        self.in_flight += 1;
        self.task_started.insert(task, Instant::now());
        task
    }

    /// The servers a queued fetch or netbuild asks (D-121). Impure jobs run one at a time, as if
    /// they all asked one: what they share of the host (a GPU) isn't accounted for (D-197).
    fn hosts_of(&self, id: &str) -> BTreeSet<String> {
        match &self.run.graph().nodes[id] {
            Node::Fetch { spec, .. } => spec.hosts(),
            // No server's name.
            Node::Build(b) if b.kind == JobKind::Impure => [" impure".to_owned()].into(),
            Node::Build(b) => b.hosts.clone(),
            _ => BTreeSet::new(),
        }
    }

    /// Every one of `hosts` is below its limit, and its delay is over (D-121).
    fn hosts_free(&self, hosts: &BTreeSet<String>) -> bool {
        // A dry run asks no server (D-147).
        if self.cx.plan.is_some() {
            return true;
        }
        let limits = &self.run.graph().fetch_hosts;
        hosts.iter().all(|h| {
            let limit = limits.get(h).copied().unwrap_or_default();
            self.busy_hosts.get(h).copied().unwrap_or(0) < limit.concurrent
                && self
                    .host_touched
                    .get(h)
                    .is_none_or(|t| t.elapsed() >= limit.delay)
        })
    }

    /// When the next server's delay is over, if work waits for one (D-121): the loop wakes
    /// then, as nothing else may.
    fn delay_over(&self) -> Option<Instant> {
        if self.fetches.is_empty() && self.queue.is_empty() {
            return None;
        }
        let limits = &self.run.graph().fetch_hosts;
        let now = Instant::now();
        self.host_touched
            .iter()
            .filter_map(|(h, t)| Some(*t + limits.get(h)?.delay))
            .filter(|due| *due > now)
            .min()
    }

    /// `task` asks `hosts` until it ends.
    fn hold_hosts(&mut self, task: u64, hosts: BTreeSet<String>) {
        if hosts.is_empty() || self.cx.plan.is_some() {
            return;
        }
        let now = Instant::now();
        for h in &hosts {
            *self.busy_hosts.entry(h.clone()).or_default() += 1;
            self.host_touched.insert(h.clone(), now);
        }
        self.held_hosts.insert(task, hosts);
    }

    fn task_ended(&mut self, task: u64) {
        self.in_flight -= 1;
        self.task_started.remove(&task);
        self.here.remove(&task);
        for h in self.held_hosts.remove(&task).unwrap_or_default() {
            self.host_touched.insert(h.clone(), Instant::now());
            if let Some(n) = self.busy_hosts.get_mut(&h) {
                *n -= 1;
                if *n == 0 {
                    self.busy_hosts.remove(&h);
                }
            }
        }
    }

    fn finish(&mut self, id: String, s: Status, v: Option<BTreeMap<String, Ref>>) {
        let unnamed = matches!(s, Status::Waiting { .. }) && !self.may_run(&id);
        for twin in self.twins.done(&id) {
            match twin {
                // Its result is found, or its pin. With other resources, a job that failed is
                // tried again: more memory may be all it lacked.
                // An impure job may run under one name and not under the other (D-197).
                Twin::Build(r)
                    if s.ok()
                        || self.other_resources(&id, &r.id)
                        || (unnamed && self.may_run(&r.id)) =>
                {
                    self.run.sched.lookups.push(*r);
                }
                Twin::Leaf(id) if s.ok() => {
                    self.after_twin.insert(id.clone());
                    self.run.sched.leaves.push_back(id);
                }
                twin => {
                    let id = twin.id().to_owned();
                    self.run
                        .sched
                        .finish(id, s.clone(), v.clone(), self.on.progress);
                }
            }
        }
        if let Status::Held { by } = &s {
            self.results_gone(by);
        }
        self.run.sched.finish(id, s, v, self.on.progress);
    }

    /// Something needed the bytes of the pinned results of impure jobs, and they are nowhere
    /// (D-197): those of `by` that counted as known wait after all.
    fn results_gone(&mut self, by: &BTreeSet<String>) {
        for id in by {
            if let Some(Status::Cached { .. }) = self.run.sched.statuses.get(id)
                && let Some(s) = self.transfers.gone(id)
            {
                (self.on.progress)(id, &s);
                self.run.sched.statuses.insert(id.clone(), s);
            }
        }
    }

    fn other_resources(&self, a: &str, b: &str) -> bool {
        let nodes = &self.run.graph().nodes;
        match (&nodes[a], &nodes[b]) {
            (Node::Build(a), Node::Build(b)) => a.resources != b.resources || a.holes != b.holes,
            _ => false,
        }
    }

    /// Does the command line name the impure job `id` (D-197)?
    fn may_run(&self, id: &str) -> bool {
        let graph = self.run.graph();
        self.cx.impure.is_some_and(|i| (i.may)(graph, id))
    }

    /// Whether the ready leaf `id` starts now: not while another one like it is under way (D-201).
    fn leaf_starts(&mut self, id: &str) -> bool {
        // A literal is written as fast as it is found.
        let node = &self.run.graph().nodes[id];
        if self.cx.check.is_some()
            || matches!(node, Node::Literal { .. })
            || self.after_twin.remove(id)
        {
            return true;
        }
        let key = format!("{node:?} {:?}", self.run.sched.leaf_inputs.get(id));
        self.twins.ready(key, Twin::Leaf(id.to_owned())).is_some()
    }

    /// A job whose downloads are done (or not needed) goes on.
    fn proceed(&mut self, id: String, after: After) {
        if let Some(job) = remake_of(&id) {
            match after {
                After::Run(q) => self.queue.push(q),
                // Its inputs can't be had: what waited for its outputs fails.
                After::Finish(Status::Failed { why, .. }, _) => {
                    let job = job.to_owned();
                    for (w, a) in self.transfers.unmake(self.cx, &job, &why) {
                        self.proceed(w, a);
                    }
                }
                // An impure job's result it needs is gone (D-197): so are its outputs.
                After::Finish(Status::Held { by }, _) => {
                    self.results_gone(&by);
                    let job = job.to_owned();
                    for (w, a) in self.transfers.hold(&job, &by) {
                        self.proceed(w, a);
                    }
                }
                After::Finish(..) => {}
            }
            return;
        }
        match after {
            After::Run(q) => self.queue.push(q),
            After::Finish(s, v) => self.finish(id, s, v),
        }
    }

    /// Ready leaves wait for the machine (fetches for a fetch slot).
    fn queue_leaves(&mut self) {
        while let Some(id) = self.run.sched.leaves.pop_front() {
            if !self.leaf_starts(&id) {
                continue;
            }
            let reserve = match &self.run.graph().nodes[&id] {
                Node::Fetch { spec, .. } => {
                    let spec = spec.clone();
                    match self.known_fetch(&id, &spec) {
                        Ok(Some((s, v))) => self.finish(id, s, v),
                        Ok(None) => self.fetches.push_back(id),
                        Err(e) => {
                            self.fatal.get_or_insert(e);
                        }
                    }
                    continue;
                }
                Node::Nix { .. } | Node::NixExpr { .. } => NIX_RESERVATION,
                _ => INGEST_RESERVATION,
            };
            self.queue.push(Queued {
                priority: self.run.priority[&id],
                work: Work::Leaf(id),
                cpus: Cpus::Count(1),
                reserve,
                alone: false,
                moves: None,
            });
        }
    }

    /// A lazy pinned fetch (D-146) whose content isn't here: known from a realisation in the
    /// project store, an attached store or on a remote (asked by its IH), without its bytes.
    /// They come, if a job that runs needs them, from a remote or downloaded again. `None`:
    /// it is fetched now (not lazy, not pinned, here already, or known nowhere).
    fn known_fetch(
        &mut self,
        id: &str,
        spec: &xin_sandbox::fetch::FetchSpec,
    ) -> EvalResult<Option<super::Settled>> {
        let cx = self.cx;
        if !self.run.lazy.contains(id) || cx.check.is_some_and(|c| c.jobs.contains_key(id)) {
            return Ok(None);
        }
        let Some(pin) = xin_sandbox::fetch::pin_of(self.pins.of(self.run.graph(), id), spec)
            .ok()
            .flatten()
        else {
            return Ok(None);
        };
        let ih = xin_sandbox::fetch::ih_of(spec, &pin);
        let out_of = |r: Option<xin_store::Realisation>| {
            r.filter(|r| !r.conflicted)
                .and_then(|r| r.outputs.get("out").copied())
        };
        let mut found = None;
        if let Some(oh) = out_of(cx.store.lookup(&ih).pass()?) {
            if cx.available(&oh) {
                return Ok(None);
            }
            found = Some((oh, None));
        }
        if found.is_none() {
            for (name, s) in cx.attached {
                if let Some(oh) = out_of(s.lookup(&ih).pass()?) {
                    if s.has_object(&oh) {
                        return Ok(None);
                    }
                    found = Some((oh, Some(name.clone())));
                    break;
                }
            }
        }
        let mut down = vec![];
        let ours = found.is_some();
        if !ours {
            for (i, remote) in cx.remotes.iter().enumerate() {
                let answer = remote.lookup_many(&[ih]);
                if let Some(why) = answer.down {
                    down.push((remote.name().to_owned(), why));
                    continue;
                }
                self.transfers.answered(i, &[ih], &answer);
                if let Some(h) = answer.hits.get(&ih).filter(|h| !h.conflicted)
                    && let Some(oh) = h.outputs.get("out")
                {
                    found = Some((*oh, Some(remote.name().to_owned())));
                    break;
                }
            }
        }
        let Some((oh, from)) = found else {
            // Downloaded, though a remote that was down might have known it: as a build that
            // runs for that reason, a soft miss.
            for (name, why) in down {
                self.transfers.soft_miss(name, why, &[id.to_owned()]);
            }
            return Ok(None);
        };
        if cx.plan.is_none() {
            cx.store.put_recipe(&spec.identity(&pin)).pass()?;
        }
        let place = self.run.graph().nodes[id].placed().map(str::to_owned);
        self.transfers.can_fetch(id, ih, oh, place.as_deref());
        let outputs: BTreeMap<String, Oh> = [("out".to_owned(), oh)].into();
        // Known here from when its bytes are, as a build's remote hit is.
        if !ours {
            self.transfers
                .remote_hit(cx, ih, outputs.clone(), place.clone())?;
        }
        Ok(Some((
            // Downloaded (again), its bytes go where it is placed (D-43).
            Status::Cached {
                ih,
                outputs,
                from,
                into: place,
            },
            Some([("out".to_owned(), Ref::Object(oh))].into()),
        )))
    }

    /// Start queued fetches, in order, while slots are free: each one whose servers are all
    /// below their limit (D-121); the others wait for a fetch from the same server to end.
    fn spawn_fetches<'s>(&mut self, scope: &'s Scope<'s, '_>)
    where
        'a: 's,
    {
        let cx = self.cx;
        if let Some(plan) = cx.plan {
            self.plan_refetches(plan);
        }
        let mut i = 0;
        while self.fetches_running < FETCH_SLOTS && i < self.fetches.len() {
            // A fetch downloaded again (D-146) is queued under its remake key.
            let job = remake_of(&self.fetches[i])
                .unwrap_or(&self.fetches[i])
                .to_owned();
            let hosts = self.hosts_of(&job);
            if !self.hosts_free(&hosts) {
                i += 1;
                continue;
            }
            let id = self.fetches.remove(i).expect("i is in range");
            let node = self.run.graph().nodes[&job].clone();
            let mut pins = self.pins.fork(self.run.graph(), &job);
            let tx = self.tx.clone();
            self.fetches_running += 1;
            let task = self.new_task();
            self.hold_hosts(task, hosts);
            // Not the version's: like a remake, it reports to whoever waits then.
            if remake_of(&id).is_some() {
                self.remakes.insert(task, job.clone());
            } else {
                self.run.tasks.insert(task, id.clone());
            }
            self.spawn(scope, move || {
                let result = check::fetch(cx, &mut pins, &job, &node);
                let _ = tx.send(Done::Leaf {
                    task,
                    id,
                    token: None,
                    result,
                    pins,
                });
            });
        }
    }

    /// A dry run (D-147): pinned fetches to download again aren't; their content counts as
    /// here, made again by the fetch, and what waited for it goes on.
    fn plan_refetches(&mut self, plan: &super::Plan) {
        let (again, rest): (VecDeque<String>, VecDeque<String>) = std::mem::take(&mut self.fetches)
            .into_iter()
            .partition(|id| remake_of(id).is_some());
        self.fetches = rest;
        for key in again {
            let job = remake_of(&key).expect("partitioned").to_owned();
            let expected = self.transfers.expected_of(&job);
            plan.bring(
                expected.values().copied(),
                &super::Source::Again(job.clone()),
            );
            for (w, a) in self.transfers.remade(self.cx, &job, expected, "") {
                self.proceed(w, a);
            }
        }
    }

    /// Look up the ready builds, one wave, and go on with each: done, waiting for downloads,
    /// or queued to run.
    fn look_up(&mut self) {
        let mut wave = std::mem::take(&mut self.run.sched.lookups);
        if self.cx.check.is_none() {
            wave = wave
                .into_iter()
                .filter_map(|r| {
                    // Before pinning: a netbuild's recipe hash.
                    let key = r.ih.to_string();
                    match self.twins.ready(key, Twin::Build(Box::new(r)))? {
                        Twin::Build(r) => Some(*r),
                        Twin::Leaf(_) => unreachable!("a build went in"),
                    }
                })
                .collect();
        }
        self.report_load(wave.len());
        let unpinned = pin_outputs(
            &mut self.pins,
            &self.run.version.graph,
            &mut wave,
            &mut self.run.sched.ihs,
        );
        // After pinning: a pinned netbuild's IH names its identity, not its recipe (D-83).
        let put = wave
            .iter()
            .chain(unpinned.iter().map(|(r, _)| r))
            .try_for_each(|r| put_recipe(self.cx, r));
        if let Err(e) = put {
            self.fatal = Some(e);
            return;
        }
        let results = match lookup_wave(self.cx, wave, &mut self.transfers) {
            Ok(r) => r,
            Err(e) => {
                self.fatal = Some(e);
                return;
            }
        };
        for (ready, hit) in results.into_iter().chain(unpinned) {
            match check::lookup(self.cx, ready, hit) {
                Ok(Ok((ready, hit))) => self.decided(ready, hit),
                Ok(Err((id, s))) => self.finish(id, s, None),
                Err(e) => {
                    self.fatal.get_or_insert(e);
                }
            }
        }
    }

    /// Ask the remotes not asked yet for the producers of missing objects (D-146; after a
    /// failed download, resolution spec O-7): one lookup per remote for all of them.
    fn probe(&mut self) {
        let asks = self.transfers.probes();
        let mut found: BTreeSet<Ih> = BTreeSet::new();
        for (i, remote) in self.cx.remotes.iter().enumerate() {
            let ihs: Vec<Ih> = asks
                .iter()
                .filter(|(ih, asked)| *asked <= i && !found.contains(ih))
                .map(|(ih, _)| *ih)
                .collect();
            if ihs.is_empty() {
                continue;
            }
            let mut answer = remote.lookup_many(&ihs);
            if answer.down.is_some() {
                // Down: asked, with nothing in the answer.
                answer = xin_remote::Lookup::default();
            }
            self.transfers.answered(i, &ihs, &answer);
            found.extend(answer.hits.keys().copied());
        }
        for (id, after) in self.transfers.probed() {
            self.proceed(id, after);
        }
    }

    /// A looked-up build: a hit is done (once the bytes of one that isn't lazy are here,
    /// D-50, D-146), a miss is queued.
    fn decided(&mut self, mut ready: Ready, hit: Hit) {
        let cx = self.cx;
        let Some((s, v)) = hit else {
            // An impure job runs only where it is named (D-197), and never in place of a pinned
            // result that is gone: another run would give another.
            if ready.job.kind == JobKind::Impure
                && (ready.expected.is_some() || !self.may_run(&ready.id))
            {
                let ih = ready.job.recipe().encode_with_id::<Ih>().1;
                let gone = ready.expected;
                self.finish(ready.id, Status::Waiting { ih, gone }, None);
                return;
            }
            let graph = self.run.version.graph.clone();
            if let Node::Build(b) = &graph.nodes[&ready.id]
                && let Some(f) = &b.fork
                && b.store.is_none()
                && !b.trace
                && self.site_of(&ready.id).is_none()
                && !check::cold(cx, &ready.id)
            {
                let cpus = cpu_count(check::cpus(cx, &ready.id, b), self.admission.budget());
                ready.host = Some(
                    Candidate {
                        job: &ready.job,
                        fork: f,
                        cpus,
                    }
                    .identity(),
                );
            }
            self.queue_build(ready);
            return;
        };
        // A hit: its outputs' bytes come now only if it isn't lazy (D-146).
        let absent = match &s {
            Status::Cached { outputs, .. } if !self.run.lazy.contains(&ready.id) => {
                match absent(cx, outputs.values()) {
                    Ok(a) => a,
                    Err(e) => {
                        self.fatal.get_or_insert(e);
                        return;
                    }
                }
            }
            _ => BTreeSet::new(),
        };
        if !self.ask_workers(&absent) {
            self.unasked
                .push(Unasked::Hit(Box::new((ready, Some((s, v))))));
            return;
        }
        let id = ready.id;
        if let Some(after) = self.transfers.need(id.clone(), After::Finish(s, v), absent) {
            self.proceed(id, after);
        }
    }

    /// Queue a build to run, once its inputs' closure is here.
    fn queue_build(&mut self, ready: Ready) {
        let cx = self.cx;
        let graph = self.run.version.graph.clone();
        let Node::Build(b) = &graph.nodes[&ready.id] else {
            unreachable!()
        };
        // Chosen anew (D-211).
        if let Some(w) = cx.workers.filter(|w| w.free(&graph, &ready.id)) {
            // It may still run where an earlier build left it.
            let left = match cx.plan {
                None if !self.home.contains(&ready.id) => left_at(cx.store, &ready.ih),
                _ => None,
            };
            let site = |name: String| w.auto.iter().find(|s| w.sites[**s].name() == name);
            w.choose(&ready.id, left.and_then(site).copied());
        }
        let mut missing = match absent(cx, job_objects(&ready.job).iter()) {
            Ok(m) => m,
            Err(e) => {
                self.fatal.get_or_insert(e);
                return;
            }
        };
        if !self.ask_workers(&missing) {
            self.unasked.push(Unasked::Build(Box::new(ready)));
            return;
        }
        let id = ready.id.clone();
        // Its own last run, read only now that it runs (D-171).
        self.estimates.load_job(cx.store, &id);
        // A job made again waits apart from the job itself (which may wait for its outputs).
        let key = if ready.remake.is_some() {
            again(&id)
        } else {
            id.clone()
        };
        let mut q = Queued {
            cpus: check::cpus(cx, &id, b),
            reserve: reservation(b, self.estimates.get(&id, &b.group(&id))),
            priority: self.build_priority(&id, b),
            alone: false,
            moves: None,
            work: Work::Build(Box::new(ready)),
        };
        if !missing.is_empty() && self.site_of(&id).is_none() {
            self.follow(&mut q, &missing);
        }
        // What its worker has needn't come here for it (D-211).
        if let Some(s) = self.site_of(&id) {
            missing.retain(|oh| !cx.workers.is_some_and(|w| w.sites[s].has(oh)));
        }
        if let Some(after) = self.transfers.need(key.clone(), After::Run(q), missing) {
            self.proceed(key, after);
        }
    }

    /// A queued build's priority: its critical path, with its own estimated wall time now in
    /// place of the one the path was computed with (its own run is read once it is queued,
    /// D-171). A check's ranks stay as they are.
    fn build_priority(&self, id: &str, b: &BuildNode) -> u64 {
        let p = self.run.priority[id];
        match (self.cx.check, self.run.own_wall.get(id)) {
            (None, Some(&then)) => {
                (p - then.min(p)).saturating_add(own_wall(self.estimates.wall_here(id, b)))
            }
            _ => p,
        }
    }

    /// Ephemeral jobs a job that has to run needs (D-115): queued like it, after what they
    /// need in turn.
    fn queue_remakes(&mut self) {
        while let Some(m) = self.transfers.next_remake() {
            match m {
                Maker::Build(r) => self.queue_build(*r),
                Maker::Fetch { id, .. } => self.fetches.push_back(again(&id)),
            }
        }
    }

    /// Group estimates grow as members finish (D-53); a check reorders its jobs.
    fn reprioritize(&mut self) {
        for q in &mut self.queue {
            if let (Work::Build(r), false) = (&q.work, q.alone)
                && let Node::Build(b) = &self.run.graph().nodes[&r.id]
            {
                q.reserve = reservation(b, self.estimates.get(&r.id, &b.group(&r.id)));
            }
        }
        check::demote(self.cx, &self.run, &mut self.queue);
    }

    /// Start queued work by priority while it fits. The first that doesn't is the head: it
    /// waits for room, and what is behind it starts only if that can't delay it (D-198). So a
    /// job needing many CPUs is not starved by a stream of small ones.
    fn admit<'s>(&mut self, scope: &'s Scope<'s, '_>)
    where
        'a: 's,
    {
        self.queue.sort_by_key(|q| std::cmp::Reverse(q.priority));
        loop {
            let answered = self.answered();
            self.send_to_workers(scope);
            // What a faster machine ends sooner, though here is room.
            if self.fatal.is_none() {
                self.offload(scope, true);
            }
            self.admit_here(scope);
            // One that went may have been in the way of others. If a worker that was asked elsewhere
            // answered meanwhile, no message says so, and jobs may wait for it.
            let went = self.fatal.is_none() && self.offload(scope, false);
            if self.fatal.is_some() || !went && self.answered() == answered {
                return;
            }
        }
    }

    fn admit_here<'s>(&mut self, scope: &'s Scope<'s, '_>)
    where
        'a: 's,
    {
        self.held = None;
        // A netbuild whose server is busy waits (D-121); the queue goes on past it.
        let mut i = 0;
        let mut head: Option<((Cpus, u64), BTreeSet<String>)> = None;
        while let Some(q) = self.queue.get(i) {
            let hosts = match &q.work {
                Work::Build(r) => self.hosts_of(&r.id),
                Work::Leaf(_) => BTreeSet::new(),
            };
            // One that waits for its worker takes no room here either.
            if self.goes_away(q) || !self.hosts_free(&hosts) {
                i += 1;
                continue;
            }
            if !self.admission.possible(q.cpus) {
                let q = self.queue.remove(i);
                let (Cpus::Count(n), Work::Build(r)) = (q.cpus, q.work) else {
                    unreachable!("leaves take one CPU")
                };
                let free = |w: &&Workers| w.free(self.run.graph(), &r.id);
                let why = format!(
                    "requests {n} cpus, but only {} are available{}",
                    self.admission.budget().cpus.len(),
                    match self.cx.workers.filter(free) {
                        Some(_) => " here, and no worker has them",
                        None => "",
                    }
                );
                self.finish(r.id, failed_status(Some(r.ih), why), None);
                continue;
            }
            let need = (q.cpus, q.reserve);
            let share = self.share(q, &self.room_here());
            if let Some(until) = self.holds(q, &share) {
                self.held = Some(self.held.map_or(until, |h| h.min(until)));
                i += 1;
                continue;
            }
            let admitted = match &head {
                None => self.admission.try_admit(need.0, need.1),
                // Nor may it take a server the head needs.
                Some((_, servers)) if !hosts.is_disjoint(servers) => None,
                Some((head, _)) => self.admission.try_overtake(need.0, need.1, *head),
            };
            let Some((token, cpus)) = admitted else {
                if head.is_none() {
                    if self.free_hosts() {
                        continue;
                    }
                    if self.fatal.is_some() || !self.admission.may_overtake(need) {
                        break;
                    }
                    head = Some((need, hosts));
                }
                i += 1;
                continue;
            };
            let task = self.new_task();
            self.hold_hosts(task, hosts);
            self.here.insert(task, share);
            match self.queue.remove(i).work {
                Work::Build(r) => {
                    self.start_build(scope, task, Some(token), Place::Here(cpus), r);
                }
                Work::Leaf(id) => self.start_leaf(scope, task, token, cpus, id),
            }
            if head
                .as_ref()
                .is_some_and(|(h, _)| !self.admission.may_overtake(*h))
            {
                break;
            }
        }
    }

    /// The worker the build `id` goes to (D-211), if it doesn't run here.
    fn site_of(&self, id: &str) -> Option<usize> {
        self.cx.workers?.of(self.run.graph(), id)
    }

    /// Hand workers their queued builds, by priority: each worker says itself when one starts
    /// (D-211), and gets a few more than it has room for.
    fn send_to_workers<'s>(&mut self, scope: &'s Scope<'s, '_>)
    where
        'a: 's,
    {
        let Some(workers) = self.cx.workers else {
            return;
        };
        let mut i = 0;
        while let Some(q) = self.queue.get(i) {
            let site = match &q.work {
                Work::Build(r) => self.site_of(&r.id).or_else(|| self.bigger(q)),
                Work::Leaf(_) => None,
            };
            let impure = matches!(&q.work, Work::Build(r) if r.job.kind == JobKind::Impure);
            // One impure job at a time, per machine (D-197).
            let taken = |s| impure && self.placed.values().any(|p| p.site == s && p.impure);
            let Some(s) = site.filter(|s| self.waiting(*s) < AHEAD && !taken(*s)) else {
                i += 1;
                continue;
            };
            let q = self.queue.remove(i);
            self.send(scope, q, s, workers);
        }
    }

    /// Give `q` to worker `s`.
    fn send<'s>(
        &mut self,
        scope: &'s Scope<'s, '_>,
        mut q: Queued,
        s: usize,
        workers: &'a Workers<'a>,
    ) where
        'a: 's,
    {
        let room = workers.sites[s].room().unwrap_or_else(|| self.room_here());
        let share = self.share(&q, &room);
        let free = matches!(&q.work, Work::Build(r) if workers.free(self.run.graph(), &r.id));
        let up = match free {
            true => self.moves(&mut q).map_or(0, |m| m.to(workers.sites[s])),
            false => 0,
        };
        let either = free && self.fits_here(&q);
        let Work::Build(r) = q.work else {
            unreachable!("leaves stay here")
        };
        if free {
            workers.choose(&r.id, Some(s));
        }
        let impure = r.job.kind == JobKind::Impure;
        // An impure job can't be made again, others are made again to have the outputs here,
        // and placed ones go to a store the worker doesn't know.
        let bring = impure || r.remake.is_some() || r.store.is_some();
        let task = self.new_task();
        let started = false;
        self.placed.insert(
            task,
            Placed {
                site: s,
                started,
                impure,
                up,
                share,
            },
        );
        let tx = self.tx.clone();
        let place = Place::There {
            site: workers.sites[s],
            need: Need {
                cpus: q.cpus,
                reserve: q.reserve,
                alone: q.alone,
                priority: q.priority,
                bring,
                stays: !bring && self.stays(&r.id),
                either,
            },
            started: Box::new(move || {
                let _ = tx.send(Done::Started(task));
            }),
        };
        self.start_build(scope, task, None, place, r);
    }

    /// The jobs worker `s` has that don't run yet.
    fn waiting(&self, s: usize) -> usize {
        let waits = |p: &&Placed| p.site == s && !p.started;
        self.placed.values().filter(waits).count()
    }

    /// Whether xin chooses where `q` runs (D-211), and can: it may run at one of these workers.
    fn sites_for(&self, q: &Queued) -> Option<(&'a Workers<'a>, Vec<(usize, Room)>)> {
        let Work::Build(r) = &q.work else { return None };
        let workers = self.cx.workers?;
        if !workers.free(self.run.graph(), &r.id) || self.home.contains(&r.id) {
            return None;
        }
        let here = self.admission.budget().memory_bytes;
        let memory = self.memory_of(q);
        let fits = |room: &Room| {
            let cpus = match q.cpus {
                Cpus::Count(n) => n <= room.cpus,
                Cpus::All | Cpus::Exclusive => true,
            };
            // One that ran out of memory needs more than it had.
            cpus && memory <= room.memory_bytes && !(q.alone && room.memory_bytes <= here)
        };
        let sites = workers.auto.iter();
        let sites = sites.filter_map(|s| Some((*s, workers.sites[*s].room().filter(fits)?)));
        Some((workers, sites.collect()))
    }

    /// The memory `q` declares or used before; 0: nobody knows, which makes it too big for nothing.
    fn memory_of(&self, q: &Queued) -> u64 {
        let Work::Build(r) = &q.work else {
            return q.reserve;
        };
        match &self.run.graph().nodes[&r.id] {
            Node::Build(b) => {
                known_memory(b, self.estimates.get(&r.id, &b.group(&r.id))).unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// Whether `q` can run here, as far as is known.
    fn fits_here(&self, q: &Queued) -> bool {
        self.admission.possible(q.cpus) && self.memory_of(q) <= self.admission.budget().memory_bytes
    }

    /// The worker with the fewest jobs waiting that `q`, which is too big for this machine, can
    /// run at, if xin may choose (D-211).
    fn bigger(&self, q: &Queued) -> Option<usize> {
        if self.fits_here(q) && !q.alone {
            return None;
        }
        // A dry run asks nobody.
        if self.cx.plan.is_some() {
            let Work::Build(r) = &q.work else { return None };
            let workers = self.cx.workers?;
            let free = workers.free(self.run.graph(), &r.id) && !self.admission.possible(q.cpus);
            return workers.auto.first().copied().filter(|_| free);
        }
        let sites = self.sites_for(q)?.1;
        // Of two with as many, the one that ends it sooner.
        let first = |(s, room): &&(usize, Room)| (self.waiting(*s), self.share(q, room).wall);
        sites.iter().min_by_key(first).map(|(s, _)| *s)
    }

    /// The workers that said what they have.
    fn answered(&self) -> usize {
        let sites = self.cx.workers.iter().flat_map(|w| &w.sites);
        sites.filter(|s| s.learned()).count()
    }

    /// Whether `q` waits for a worker, and not for room here.
    fn goes_away(&self, q: &Queued) -> bool {
        let Work::Build(r) = &q.work else {
            return false;
        };
        if self.site_of(&r.id).is_some() {
            return true;
        }
        if self.fits_here(q) && !q.alone {
            return false;
        }
        // One that didn't say yet what it has may be big enough. Asked first: it may answer before
        // the next line.
        let unknown = self.cx.plan.is_none()
            && self.sites_for(q).is_some_and(|(w, _)| {
                let mut sites = w.auto.iter().map(|s| w.sites[*s]);
                sites.any(|s| !s.learned())
            });
        unknown || self.bigger(q).is_some()
    }

    /// Until when `q`, which takes `share` here, waits for what workers say they have: only if it
    /// is known to take long, and a worker didn't answer yet.
    fn holds(&self, q: &Queued, share: &Share) -> Option<Instant> {
        let Work::Build(r) = &q.work else { return None };
        let workers = self.cx.workers.filter(|_| self.cx.plan.is_none())?;
        let asked = self.asked_at.filter(|_| self.learning > 0)?;
        if share.guess
            || self.home.contains(&r.id)
            || !workers.free(self.run.graph(), &r.id)
            || workers.auto.iter().all(|s| workers.sites[*s].learned())
        {
            return None;
        }
        let until = asked + HOLD_MOST.min(Duration::from_millis(share.wall / HOLD_PART));
        (until > Instant::now()).then_some(until)
    }

    /// What `q` takes of a machine with `room`.
    fn share(&self, q: &Queued, room: &Room) -> Share {
        let wall = match &q.work {
            Work::Build(r) => match &self.run.graph().nodes[&r.id] {
                Node::Build(b) => {
                    let cpus = count(q.cpus, room.cpus);
                    self.estimates.wall(&r.id, b, cpus, room.speed)
                }
                _ => None,
            },
            // Most are short.
            Work::Leaf(_) => Some(1000),
        };
        let here = self.admission.budget().cpus.len();
        Share {
            need: (q.cpus, q.reserve),
            wall: wall.unwrap_or_else(|| guess(q.cpus, room, here)),
            guess: wall.is_none(),
        }
    }

    fn room_here(&self) -> Room {
        let budget = self.admission.budget();
        Room {
            cpus: budget.cpus.len(),
            memory_bytes: budget.memory_bytes,
            speed: SAME,
        }
    }

    /// What `q` needs, with the sizes; `None`: a store error, which its run will meet again.
    fn moves<'q>(&self, q: &'q mut Queued) -> Option<&'q Moves> {
        if q.moves.is_none()
            && let Work::Build(r) = &q.work
        {
            let sites = &self.cx.workers?.sites;
            q.moves = Moves::of(self.cx.store, &r.job, sites).ok();
        }
        q.moves.as_ref()
    }

    /// The bytes of `q`'s outputs that would come here from a worker, as far as is known.
    fn back(&self, q: &Queued) -> u64 {
        let Work::Build(r) = &q.work else { return 0 };
        let Node::Build(b) = &self.run.graph().nodes[&r.id] else {
            return 0;
        };
        if r.remake.is_none() && self.stays(&r.id) {
            return 0;
        }
        let known = self.estimates.get(&r.id, &b.group(&r.id));
        known.and_then(|l| l.output_bytes).unwrap_or(0)
    }

    /// This machine, with what runs on it.
    fn machine_here(&self) -> Machine {
        let mut m = Machine::new(self.room_here());
        for (task, s) in &self.here {
            let elapsed = self.task_started.get(task).map(Instant::elapsed);
            m.runs(s.need, left(s, elapsed.unwrap_or_default()));
        }
        m
    }

    /// Worker `s`, with what it was given and is about to be.
    fn there(&self, workers: &Workers<'a>, s: usize, room: Room) -> There<'a> {
        let mut out = There {
            site: workers.sites[s],
            machine: Machine::new(room),
            going: 0,
        };
        let (run, wait): (Vec<_>, Vec<_>) = self
            .placed
            .iter()
            .filter(|(_, p)| p.site == s)
            .partition(|(_, p)| p.started);
        for (task, p) in run {
            let elapsed = self.task_started.get(task).map(Instant::elapsed);
            let left = left(&p.share, elapsed.unwrap_or_default());
            out.machine.runs(p.share.need, left);
        }
        for (_, p) in wait {
            out.going += p.up;
            out.machine.queue(p.share.need, p.share.wall);
        }
        for q in self.queue.iter().take(LOOKED_AT) {
            if matches!(&q.work, Work::Build(r) if self.site_of(&r.id) == Some(s)) {
                let share = self.share(q, &room);
                out.machine.queue(share.need, share.wall);
            }
        }
        out
    }

    /// `q` needs `missing`, which is made, but not here: it runs at the worker that has all of it,
    /// if it ends sooner so than once that is here (D-211).
    fn follow(&mut self, q: &mut Queued, missing: &BTreeSet<Oh>) {
        if self.cx.plan.is_some() {
            return;
        }
        let Some((workers, mut sites)) = self.sites_for(q) else {
            return;
        };
        sites.retain(|(s, _)| missing.iter().all(|oh| workers.sites[*s].has(oh)));
        if sites.is_empty() || self.moves(q).is_none() {
            return;
        }
        let back = self.back(q);
        let room_here = self.room_here();
        let job = self.share(q, &room_here);
        let mut here = self.machine_here();
        for q in self.queue.iter().take(LOOKED_AT) {
            if !self.goes_away(q) {
                let share = self.share(q, &room_here);
                here.queue(share.need, share.wall);
            }
        }
        let fits = self.fits_here(q);
        let Some(moves) = &q.moves else { return };
        let best = sites
            .into_iter()
            .map(|(s, room)| {
                let site = workers.sites[s];
                let bytes = missing.iter().filter_map(|oh| site.size(oh)).sum();
                let here = here.start(job.need).max(travel(site, bytes)) + job.wall;
                let there = self.there(workers, s, room);
                let job = self.share(q, &room);
                (there.end(&job, moves.to(site), back), here, s)
            })
            .min();
        if let (Some((there, here, s)), Work::Build(r)) = (best, &q.work)
            && (there < here || !fits)
        {
            workers.choose(&r.id, Some(s));
        }
    }

    /// Give workers the jobs that are expected to end sooner there (D-211): whether any went. Of
    /// those that could start here now if `early`, else of those that have to wait, which may still
    /// go either way after this.
    fn offload<'s>(&mut self, scope: &'s Scope<'s, '_>, early: bool) -> bool
    where
        'a: 's,
    {
        let cx = self.cx;
        let Some(workers) = cx
            .workers
            .filter(|w| !w.auto.is_empty() && cx.plan.is_none())
        else {
            return false;
        };
        let free =
            |q: &Queued| matches!(&q.work, Work::Build(r) if workers.free(self.run.graph(), &r.id));
        if !self.queue.iter().any(free) {
            return false;
        }
        self.ask(scope, workers);
        let mut sites: BTreeMap<usize, (There<'a>, usize)> = BTreeMap::new();
        for &s in &workers.auto {
            let waiting = self.waiting(s);
            if let Some(room) = workers.sites[s].room().filter(|_| waiting < AHEAD) {
                sites.insert(s, (self.there(workers, s, room), waiting));
            }
        }
        let (mut here, room_here) = (self.machine_here(), self.room_here());
        let (mut i, mut went) = (0, false);
        while i < self.queue.len().min(LOOKED_AT) && !sites.is_empty() {
            let q = &self.queue[i];
            if self.goes_away(q) {
                i += 1;
                continue;
            }
            let share = self.share(q, &room_here);
            let (starts, back) = (here.start(share.need), self.back(q));
            // If it needn't wait, a little isn't worth it: how fast machines are is roughly known.
            let before = match early {
                true => share.wall - share.wall / 10,
                false => starts + share.wall,
            };
            let may: Vec<(usize, Share)> = match self.sites_for(q) {
                // Nothing could be quicker than without a transfer.
                Some((_, may)) if (starts == 0) == early => may
                    .into_iter()
                    .map(|(s, room)| (s, self.share(q, &room)))
                    .filter(|(s, job)| {
                        let there = sites.get(s);
                        there.is_some_and(|(t, _)| t.end(job, 0, back) < before)
                    })
                    .collect(),
                _ => vec![],
            };
            let best = match may.is_empty() {
                true => None,
                false => {
                    let mut q = self.queue.remove(i);
                    let best = self.moves(&mut q).and_then(|moves| {
                        let end = |s: usize, job: &Share| {
                            let t = &sites[&s].0;
                            t.end(job, moves.to(t.site), back)
                        };
                        let ends = may.iter().map(|(s, job)| (end(*s, job), *s, job.wall));
                        ends.min()
                    });
                    self.queue.insert(i, q);
                    best.filter(|(there, ..)| *there < before)
                }
            };
            let Some((_, s, wall_there)) = best else {
                here.queue(share.need, share.wall);
                i += 1;
                continue;
            };
            let q = self.queue.remove(i);
            let (there, waiting) = sites.get_mut(&s).expect("one of them");
            there.going += q.moves.as_ref().map_or(0, |m| m.to(there.site));
            there.machine.queue(share.need, wall_there);
            *waiting += 1;
            if *waiting >= AHEAD {
                sites.remove(&s);
            }
            self.send(scope, q, s, workers);
            went = true;
        }
        went
    }

    /// Idle fork hosts no queued job needs give their memory back: whether one did.
    fn free_hosts(&mut self) -> bool {
        let wanted: Vec<Ih> = self.queued_hosts().collect();
        match self.hosts.free(self.cx.store, &mut self.admission, &wanted) {
            Ok(freed) => freed,
            Err(e) => {
                self.fatal = Some(passed(e));
                false
            }
        }
    }

    /// The fork host identities of the queued builds.
    fn queued_hosts(&self) -> impl Iterator<Item = Ih> + '_ {
        self.queue.iter().filter_map(|q| match &q.work {
            Work::Build(r) => r.host,
            Work::Leaf(_) => None,
        })
    }

    fn start_build<'s>(
        &mut self,
        scope: &'s Scope<'s, '_>,
        task: u64,
        token: Option<u64>,
        place: Place<'a>,
        mut r: Box<Ready>,
    ) where
        'a: 's,
    {
        let cx = self.cx;
        if let Some(plan) = cx.plan {
            self.released(task, token);
            self.task_ended(task);
            return self.plan_build(plan, *r);
        }
        // The check's time is up: it keeps its result, unchecked (D-93).
        if let Some((s, v)) = check::expired(cx, &mut r) {
            self.released(task, token);
            self.task_ended(task);
            self.finish(r.id.clone(), s, v);
            return;
        }
        let Node::Build(b) = self.run.graph().nodes[&r.id].clone() else {
            unreachable!()
        };
        if let Some(f) = &b.fork {
            // Fork hosts need the sandbox; a simulated builder runs every job cold.
            r.fork = Some(match (r.host, cx.sup.supervisor(), &place) {
                (Some(ih), Some(sup), Place::Here(cpus)) => {
                    let c = Candidate {
                        job: &r.job,
                        fork: f,
                        cpus: cpus.len(),
                    };
                    let plan = self.run.host_plan(&f.host, &r.id);
                    self.hosts.assign(
                        cx.store,
                        sup,
                        &mut self.admission,
                        task,
                        c,
                        ih,
                        cpus,
                        plan,
                        &mut host_events(cx),
                    )
                }
                // Placed or traced: `run_build_into` says why it runs cold.
                _ => xin_sandbox::ForkHint {
                    fork: f.clone(),
                    host: None,
                    cold: check::cold(cx, &r.id).then(|| CHECKED_COLD.to_owned()),
                },
            });
        }
        let forbidden = self.forbidden;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancels.insert(task, cancel.clone());
        if r.remake.is_some() {
            self.remakes.insert(task, r.id.clone());
        } else {
            self.run.tasks.insert(task, r.id.clone());
        }
        let snapshot = self.run.version.snapshot;
        let lock = super::pins::path_of(cx, self.run.graph(), &r.id);
        let tx = self.tx.clone();
        self.spawn(scope, move || {
            let id = r.id.clone();
            let built = match before_run(cx, &r, &lock) {
                Ok(alone) => Built {
                    alone,
                    ..build_task(cx, forbidden, r, &b, place, snapshot, cancel)
                },
                Err(result) => Built::not_run(*result, r.remake.clone()),
            };
            let _ = tx.send(Done::Build {
                task,
                id,
                token,
                built,
            });
        });
    }

    /// A dry run (D-147): a build that missed would run, and what needs it is unknown; one made
    /// again gives its known outputs (D-93: jobs are deterministic), which count as here.
    fn plan_build(&mut self, plan: &super::Plan, r: Ready) {
        let Some((expected, _)) = r.remake else {
            let s = Status::Planned {
                ih: Some(r.ih),
                what: super::Planned::Run,
            };
            return self.finish(r.id, s, None);
        };
        plan.bring(
            expected.values().copied(),
            &super::Source::Again(r.id.clone()),
        );
        for (w, a) in self.transfers.remade(self.cx, &r.id, expected, "") {
            self.proceed(w, a);
        }
    }

    fn start_leaf<'s>(
        &mut self,
        scope: &'s Scope<'s, '_>,
        task: u64,
        token: u64,
        cpus: Vec<usize>,
        id: String,
    ) where
        'a: 's,
    {
        let cx = self.cx;
        let node = self.run.graph().nodes[&id].clone();
        let mut pins = self.pins.fork(self.run.graph(), &id);
        let inputs = self.run.sched.leaf_inputs.remove(&id);
        self.run.tasks.insert(task, id.clone());
        let tx = self.tx.clone();
        // Simulated, the task runs on the evaluating thread: that stays where it is.
        let pin = self.sim.is_none();
        self.spawn(scope, move || {
            // Our own hashing, and the `nix` processes we start, stay on the granted CPU
            // (affinity is inherited).
            if pin {
                pin_thread(&cpus);
            }
            let result = check::leaf(cx, &mut pins, &id, &node, inputs);
            let _ = tx.send(Done::Leaf {
                task,
                id,
                token: Some(token),
                result,
                pins,
            });
        });
    }

    /// The current version is done: report it (once).
    fn report_if_done(&mut self) {
        if self.fatal.is_some() || self.run.reported || !self.run.done() {
            return;
        }
        self.run.reported = true;
        let e = self.run.evaluation(self.cx, &mut self.transfers, false);
        if let Err(e) = deliver(self.cx, &mut self.pins, self.on.done, &self.run.version, e) {
            self.fatal = Some(e);
        }
    }

    /// Interrupted, and everything stopped: report the current version as interrupted. Whether
    /// it was.
    fn report_interrupted(&mut self) -> bool {
        if self.fatal.is_some() || self.run.reported {
            return false;
        }
        let Some(cancelled) = self.interrupted.take() else {
            return false;
        };
        self.run.reported = true;
        let mut e = self.run.evaluation(self.cx, &mut self.transfers, false);
        e.interrupted = true;
        e.cancelled = cancelled;
        if let Err(e) = deliver(self.cx, &mut self.pins, self.on.done, &self.run.version, e) {
            self.fatal = Some(e);
        }
        true
    }

    /// Drained and reported (D-122).
    fn drained(&self) -> bool {
        self.draining() && self.run.reported
    }

    /// Drained (D-122), and nothing runs any more: report the current version as
    /// interrupted, nothing cancelled. Once.
    fn report_drained(&mut self) {
        if self.fatal.is_some() || self.run.reported || !self.draining() {
            return;
        }
        self.run.reported = true;
        self.run.drained = true;
        let mut e = self.run.evaluation(self.cx, &mut self.transfers, false);
        e.interrupted = true;
        e.drained = true;
        if let Err(e) = deliver(self.cx, &mut self.pins, self.on.done, &self.run.version, e) {
            self.fatal = Some(e);
        }
    }

    /// No task, fetch or download runs.
    fn idle(&self) -> bool {
        self.fetches_running == 0
            && self.admission.idle()
            && self.placed.is_empty()
            && (self.learning == 0 || self.unasked.is_empty() && self.queue.is_empty())
            && !self.transfers.downloading()
    }

    /// Nothing runs, yet work waits to start, and no delay will end: no message would come.
    fn stalled(&self) -> bool {
        self.idle()
            && self.fatal.is_none()
            && self.interrupted.is_none()
            && !self.draining()
            && !self.nothing_left()
            && self.delay_over().is_none()
    }

    /// The work that waits to start fails, as does what waits for it: nothing would start it.
    fn fail_stalled(&mut self) {
        let why =
            "waited to start, but nothing would start it: this is a bug in xin, please report it";
        let failed = || failed_status(None, why);
        let mut jobs: Vec<String> = std::mem::take(&mut self.fetches).into();
        jobs.extend(
            std::mem::take(&mut self.queue)
                .into_iter()
                .map(|q| match q.work {
                    Work::Build(r) if r.remake.is_some() => again(&r.id),
                    Work::Build(r) => r.id,
                    Work::Leaf(id) => id,
                }),
        );
        jobs.extend(std::mem::take(&mut self.run.sched.leaves));
        for key in jobs {
            match remake_of(&key) {
                Some(job) => {
                    let job = job.to_owned();
                    for (w, a) in self.transfers.unmake(self.cx, &job, why) {
                        self.proceed(w, a);
                    }
                }
                None => self.finish(key, failed(), None),
            }
        }
        // What waits for downloads queued and never started (then those go).
        for (id, after) in self.transfers.abandon() {
            self.proceed(id, after);
        }
        self.transfers.stop();
    }

    /// Nothing waits to start.
    fn nothing_left(&self) -> bool {
        self.run.sched.leaves.is_empty()
            && self.run.sched.lookups.is_empty()
            && self.queue.is_empty()
            && self.fetches.is_empty()
            && self.unasked.is_empty()
            && self.transfers.idle()
    }

    /// The next message; `Some(None)` after a while without one, `None`: no sender is left.
    /// Hosts are looked at now and then (their preludes finish, they idle), and so is the
    /// interrupt.
    fn wait(&mut self, rx: &mpsc::Receiver<Done>) -> Option<Option<Done>> {
        if let Some(sim) = &mut self.sim {
            return sim.wait(rx);
        }
        let poll = (self.hosts.any()
            || self.cx.interrupt.is_some()
            || self.cx.drain.is_some()
            || self.cx.exit.is_some())
        .then_some(250);
        // Once: what still waits after that says so again.
        let held = self.held.take();
        let first = [self.delay_over(), held].into_iter().flatten().min();
        let delay =
            first.map(|t| t.saturating_duration_since(Instant::now()).as_millis() as u64 + 1);
        if let Some(ms) = [poll, delay].into_iter().flatten().min() {
            match rx.recv_timeout(Duration::from_millis(ms)) {
                Ok(m) => Some(Some(m)),
                Err(mpsc::RecvTimeoutError::Timeout) => Some(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        } else {
            rx.recv().ok().map(Some)
        }
    }

    fn poll_hosts(&mut self) {
        let cx = self.cx;
        let queued: HashSet<Ih> = self.queued_hosts().collect();
        let run = &self.run;
        let needed = |ih: &Ih, host: &str| queued.contains(ih) || run.host_pending(host);
        if let Err(e) =
            self.hosts
                .poll(cx.store, &mut self.admission, &needed, &mut host_events(cx))
        {
            self.fatal.get_or_insert(passed(e));
        }
    }

    fn on_message(&mut self, message: Done) {
        let (id, result) = match message {
            Done::NoMore => {
                self.more = false;
                return;
            }
            Done::Started(task) => {
                if let Some(p) = self.placed.get_mut(&task) {
                    p.started = true;
                    self.task_started.insert(task, std::time::Instant::now());
                }
                return;
            }
            Done::Learned => {
                self.learning -= 1;
                return;
            }
            Done::Version(v) => return self.next_version(*v),
            Done::Leaf {
                task,
                id,
                token,
                result,
                pins,
            } => {
                self.task_ended(task);
                match token {
                    Some(t) => self.admission.release(t),
                    None => self.fetches_running -= 1,
                }
                self.pins.merge(pins);
                if let Some(job) = remake_of(&id) {
                    let job = job.to_owned();
                    self.remakes.remove(&task);
                    return self.refetched(&job, result);
                }
                let Some(result) = self.ours(task, result) else {
                    return;
                };
                (id, result)
            }
            Done::Build {
                task,
                id,
                token,
                mut built,
            } => {
                let site = self.placed.get(&task).map(|p| p.site);
                let there = built.there.take().zip(site);
                if let (Some((_, site)), Ok((Status::Built { outputs, .. }, _))) =
                    (&there, &built.result)
                {
                    self.transfers.made_at(*site, outputs);
                }
                let Some(result) = self.build_ended(task, &id, token, built) else {
                    return;
                };
                match there {
                    Some((ready, site)) => return self.made_there(id, result, &ready, site),
                    None => (id, result),
                }
            }
            Done::Download { oh, remote, result } => {
                match self.transfers.downloaded(self.cx, oh, remote, result) {
                    Ok(go_on) => {
                        for (id, after) in go_on {
                            self.proceed(id, after);
                        }
                    }
                    Err(e) => {
                        self.fatal.get_or_insert(e);
                    }
                }
                return;
            }
        };
        self.settle(id, result);
    }

    /// `id` was evaluated: its status and what it gives.
    fn settle(&mut self, id: String, result: NodeResult) {
        let result = check::result(self.cx, &mut self.run, &id, result);
        match result {
            Ok((s, v)) => self.finish(id, s, v),
            // Store errors are not the job's fault: stop.
            Err(e) => {
                self.fatal.get_or_insert(e);
            }
        }
    }

    /// Build `id` ran at worker `site`, and its outputs are still there (D-211). It is done once
    /// they are here; jobs that go to the same worker needn't wait for that. Those of an ephemeral
    /// job that only builds need stay there, until one that runs here needs them.
    fn made_there(&mut self, id: String, result: NodeResult, ready: &Ready, site: usize) {
        let (s, v) = match result {
            Ok((s, Some(v))) if s.ok() => (s, v),
            // Another result than before: nothing may use it (D-22).
            r => return self.settle(id, r),
        };
        let Status::Built { outputs, .. } = &s else {
            return self.settle(id, Ok((s, Some(v))));
        };
        // If the worker is lost before they are needed.
        self.transfers.can_make(ready, outputs);
        if self.stays(&id) {
            return self.settle(id, Ok((s, Some(v))));
        }
        let coming = match absent(self.cx, outputs.values()) {
            Ok(a) => a,
            Err(e) => {
                self.fatal.get_or_insert(e);
                return;
            }
        };
        let after = After::Finish(s, Some(v.clone()));
        if let Some(after) = self.transfers.need(id.clone(), after, coming) {
            return self.proceed(id, after);
        }
        if let Some(workers) = self.cx.workers {
            let graph = self.run.version.graph.clone();
            // One that may go there too is looked at once more.
            let same = |d: &str| match workers.free(&graph, d) {
                true => workers.auto.contains(&site) && !self.home.contains(d),
                false => workers.of(&graph, d) == Some(site),
            };
            self.run.sched.known(&id, v, same);
        }
    }

    /// The outputs of `id`, which ran at a worker, needn't come here: only builds need them.
    fn stays(&self, id: &str) -> bool {
        matches!(&self.run.graph().nodes[id], Node::Build(b) if b.ephemeral)
            && self.run.lazy.contains(id)
    }

    /// Which of `missing` the workers have: those can be brought from there. Each is asked once, as
    /// the first object is missing (D-211): then it isn't made again there for nothing.
    /// `false`: not all of them answered yet.
    fn ask_workers(&mut self, missing: &BTreeSet<Oh>) -> bool {
        let Some(workers) = self.cx.workers.filter(|_| self.cx.plan.is_none()) else {
            return true;
        };
        if missing.is_empty() {
            return true;
        }
        if !workers.sites.iter().all(|s| s.learned()) {
            return false;
        }
        for (i, site) in workers.sites.iter().enumerate() {
            for oh in missing.iter().filter(|oh| site.has(oh)) {
                self.transfers.at_worker(i, *oh);
            }
        }
        true
    }

    /// Wait, on threads, for the workers' answers that builds wait for; once all are there, those
    /// builds go on.
    fn learn<'s>(&mut self, scope: &'s Scope<'s, '_>)
    where
        'a: 's,
    {
        let cx = self.cx;
        let Some(workers) = cx.workers.filter(|_| !self.unasked.is_empty()) else {
            return;
        };
        self.ask(scope, workers);
        if self.learning == 0 {
            for u in std::mem::take(&mut self.unasked) {
                match u {
                    Unasked::Hit(h) => self.decided(h.0, h.1),
                    Unasked::Build(r) => self.queue_build(*r),
                }
            }
        }
    }

    /// Wait, on threads, for what workers say that didn't yet.
    fn ask<'s>(&mut self, scope: &'s Scope<'s, '_>, workers: &Workers<'a>)
    where
        'a: 's,
    {
        let cx = self.cx;
        if self.learning > 0 {
            return;
        }
        self.asked_at = Some(Instant::now());
        for site in workers.sites.iter().copied().filter(|s| !s.learned()) {
            self.learning += 1;
            let (tx, over) = (self.tx.clone(), self.over.clone());
            self.spawn(scope, move || {
                let stop = || {
                    over.load(Ordering::Relaxed)
                        || cx.interrupt.is_some_and(|i| i.load(Ordering::Relaxed))
                };
                site.learn(cx.store, &stop);
                let _ = tx.send(Done::Learned);
            });
        }
    }

    /// A finished task's result, if it is the current version's to settle: of a superseded
    /// version it is dropped (its pins are kept), and one that failed after an interrupt was
    /// asked for counts as cancelled.
    fn ours(&mut self, task: u64, result: NodeResult) -> Option<NodeResult> {
        if self.interrupted.is_none()
            && self.asked()
            && matches!(&result, Ok((s, _)) if !s.ok())
            && let Some(id) = self.run.tasks.remove(&task)
        {
            self.ended_interrupted.push(id);
            return None;
        }
        if self.run.tasks.remove(&task).is_none() {
            if let Err(e) = result {
                self.fatal.get_or_insert(e);
            }
            return None;
        }
        Some(result)
    }

    /// What a build held is free again: our CPUs and memory, or a place at a worker.
    fn released(&mut self, task: u64, token: Option<u64>) {
        if let Some(t) = token {
            self.admission.release(t);
        }
        self.placed.remove(&task);
    }

    /// Build `id` can't run at the worker xin chose for it, which was lost: whether it runs here
    /// instead.
    fn comes_home(&mut self, id: &str) -> bool {
        let graph = self.run.version.graph.clone();
        let Some(workers) = self.cx.workers.filter(|w| w.free(&graph, id)) else {
            return false;
        };
        let Node::Build(b) = &graph.nodes[id] else {
            return false;
        };
        let memory = known_memory(b, self.estimates.get(id, &b.group(id)));
        let fits = self.admission.possible(check::cpus(self.cx, id, b))
            && memory.unwrap_or(0) <= self.admission.budget().memory_bytes
            && !self.retried.contains(id);
        if fits {
            self.home.insert(id.to_owned());
            workers.choose(id, None);
        }
        fits
    }

    /// A build task ended: its result to settle, if any.
    fn build_ended(
        &mut self,
        task: u64,
        id: &str,
        token: Option<u64>,
        built: Built,
    ) -> Option<NodeResult> {
        let cx = self.cx;
        self.task_ended(task);
        self.released(task, token);
        self.hosts.finished(task);
        self.cancels.remove(&task);
        let Built {
            result,
            oom,
            used,
            pin,
            remake,
            alone,
            there: _,
            lost,
        } = built;
        // Pinned whether or not this version still wants it (as for leaves).
        if let Some((key, oh)) = pin {
            self.pins
                .pin(&self.run.version.graph, id, &key, output_pin_value(&oh));
            // An impure job's run may have taken a day (D-197): written now, and before
            // another process may run it.
            if alone.is_some()
                && let Err(e) = self.pins.save()
            {
                self.fatal.get_or_insert(e);
            }
        }
        if let Some(l) = used
            && let Some(Node::Build(b)) = self.run.graph().nodes.get(id)
        {
            self.estimates.record(cx.store, &b.group(id), id, l);
        }
        if let Some(r) = lost
            && self.fatal.is_none()
            && !self.asked()
            && self.comes_home(id)
        {
            let wanted = match r.remake {
                Some(_) => self.remakes.remove(&task).is_some(),
                None => self.ours(task, result).is_some(),
            };
            if wanted {
                not_left(self.cx.store, &r.ih);
                self.queue_build(*r);
            }
            return None;
        }
        if let Some((expected, by)) = remake {
            self.remade(task, id, result, expected, by);
            return None;
        }
        let result = self.ours(task, result)?;
        // Undeclared memory is only a reservation: another job's growth may have caused the
        // kill. Once more, with the whole budget reserved, i.e. alone (D-51).
        if let Some(r) = oom
            && self.fatal.is_none()
            && self.retried.insert(id.to_owned())
        {
            let Node::Build(b) = &self.run.graph().nodes[id] else {
                unreachable!()
            };
            // Where there is more, if xin chooses.
            if let Some(w) = cx.workers.filter(|w| w.free(self.run.graph(), id)) {
                w.choose(id, None);
            }
            self.queue.push(Queued {
                cpus: check::cpus(cx, id, b),
                reserve: self.admission.budget().memory_bytes,
                priority: self.build_priority(id, b),
                work: Work::Build(r),
                alone: true,
                moves: None,
            });
            return None;
        }
        Some(match result {
            Ok((
                Status::Failed {
                    why,
                    ih,
                    record,
                    kept,
                    wall,
                },
                v,
            )) if self.retried.contains(id) => Ok((
                Status::Failed {
                    why: format!("{why}; also when run alone"),
                    ih,
                    record,
                    kept,
                    wall,
                },
                v,
            )),
            r => r,
        })
    }

    /// An ephemeral job made again (D-115): what waited for its outputs goes on, or fails.
    /// Its own status was settled before; `by` the first job that needed it.
    fn remade(
        &mut self,
        task: u64,
        id: &str,
        result: NodeResult,
        expected: BTreeMap<String, Oh>,
        by: String,
    ) {
        self.remakes.remove(&task);
        let result = result.and_then(|(s, v)| Ok((differs_from(self.cx, s, &expected)?, v)));
        // The job of this version, if it has the remake's IH (as it was evaluated, or as a new
        // version took its status over): the remake was its.
        let ours = |ih: &Ih| {
            self.run.sched.ihs.get(id) == Some(ih)
                || matches!(
                    self.run.sched.statuses.get(id),
                    Some(Status::Cached { ih: i, .. } | Status::Known { ih: i, .. }) if i == ih
                )
        };
        let built = match &result {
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
            )) if ours(ih) => Some(Status::Built {
                ih: *ih,
                outputs: outputs.clone(),
                claim: claim.clone(),
                wall: *wall,
                into: into.clone(),
                again_for: Some(by),
            }),
            _ => None,
        };
        let why = remake_failure(id, &expected, &result);
        if let Err(e) = result {
            self.fatal.get_or_insert(e);
        }
        let mut settled = false;
        for (wid, after) in self.transfers.remade(self.cx, id, expected, &why) {
            // The job itself waited for its outputs (it is wanted): it settles as made again.
            if let (true, Some(s), After::Finish(_, v)) = (wid == id, &built, &after) {
                let v = v.clone();
                self.finish(wid, s.clone(), v);
                settled = true;
                continue;
            }
            self.proceed(wid, after);
        }
        // Settled before, as a hit: now it was made again. (Not settled yet: it settles from
        // its lookup, its outputs now here.)
        if let (false, Some(s)) = (settled, built)
            && self.run.sched.statuses.contains_key(id)
        {
            (self.on.progress)(id, &s);
            self.run.sched.statuses.insert(id.to_owned(), s);
        }
    }

    /// A pinned fetch was downloaded again (D-146): what waited for its content goes on, or
    /// fails.
    fn refetched(&mut self, id: &str, result: NodeResult) {
        let expected = self.transfers.expected_of(id);
        let why = match &result {
            Ok((s @ Status::Fetched { oh, .. }, _)) if expected.values().any(|e| e == oh) => {
                // Settled as known before: now it is fetched (in this version, if still its).
                if self.run.sched.statuses.contains_key(id) {
                    (self.on.progress)(id, s);
                    self.run.sched.statuses.insert(id.to_owned(), s.clone());
                }
                String::new()
            }
            Ok((Status::Failed { why, .. }, _)) => format!("downloading it again failed: {why}"),
            Ok((s, _)) => format!("downloading it again gave {}", s.state()),
            Err(e) => format!("downloading it again failed: {e}"),
        };
        if let Err(e) = result {
            self.fatal.get_or_insert(e);
        }
        for (w, a) in self.transfers.remade(self.cx, id, expected, &why) {
            self.proceed(w, a);
        }
    }

    /// A new version of the graph (D-53): it takes over what the current one keeps, and the
    /// current one is reported as superseded.
    fn next_version(&mut self, v: Version) {
        if self.fatal.is_some() || self.interrupted.is_some() || self.asked() {
            return;
        }
        let mut new = match Run::new(self.cx, v, &mut self.estimates) {
            Ok(r) => r,
            Err(e) => {
                self.fatal = Some(e);
                return;
            }
        };
        // A new version starts again (D-122).
        if let Some(d) = self.cx.drain {
            d.store(false, Ordering::Relaxed);
        }
        let cancelled = supersede(self.cx.store, &mut self.run, &mut new, &self.cancels);
        if new.version.starts_nothing {
            new.reported = true;
            new.drained = true;
        }
        self.admission.set_held(self.externs, externs_memory(&new));
        let old = std::mem::replace(&mut self.run, new);
        // What waited for the old version's nodes is evaluated anew.
        self.queue.clear();
        self.unasked.clear();
        self.fetches.clear();
        self.after_twin.clear();
        let run = &self.run;
        self.twins.forget(|id| run.tasks.values().any(|t| t == id));
        self.transfers.forget_jobs();
        // A job's run again belongs to its version: it is kept only for a job the new version
        // took over as it was (resolution spec, O-5).
        let statuses = &self.run.sched.statuses;
        self.transfers.keep_makers(|id| statuses.contains_key(id));
        self.retried.clear();
        self.home.clear();
        if !old.reported {
            let mut e = old.evaluation(self.cx, &mut self.transfers, true);
            e.cancelled = cancelled;
            if let Err(e) = deliver(self.cx, &mut self.pins, self.on.done, &old.version, e) {
                self.fatal = Some(e);
                return;
            }
        }
        // Pins as they are now: `xin lock update`, an IFD round's (D-108).
        if let Err(e) = self.pins.reload(self.cx, &self.run.version.graph) {
            self.fatal = Some(e);
            return;
        }
        let mut carried: Vec<Carried> = self
            .run
            .sched
            .statuses
            .iter()
            .map(|(id, s)| (id.clone(), s.clone()))
            .collect();
        carried.sort_by(|a, b| a.0.cmp(&b.0));
        (self.on.started)(&self.run.version, &carried);
        self.run.start(self.on.progress);
    }

    /// Tell [`Context::load`] what is going on: `deciding` builds are being looked up.
    fn report_load(&self, deciding: usize) {
        let Some(f) = self.cx.load else { return };
        let run = &self.run;
        let graph = run.graph();
        let is_fetch = |id: &String| matches!(graph.nodes.get(id), Some(Node::Fetch { .. }));
        let is_netbuild = |id: &String| matches!(graph.nodes.get(id), Some(Node::Build(b)) if b.kind == JobKind::Netbuild);
        // Remakes too: they work for this version, or for whoever needs their outputs next.
        let tasks = || run.tasks.iter().chain(&self.remakes);
        let fetching = tasks().filter(|(_, id)| is_fetch(id)).count();
        let netbuilding = tasks().filter(|(_, id)| is_netbuild(id)).count();
        let live = tasks().count();
        // At a worker, but not running yet (D-211).
        let waits = |task: &u64| self.placed.get(task).is_some_and(|p| !p.started);
        let waiting = tasks().filter(|(task, _)| waits(task)).count();
        let running = live - fetching - netbuilding - waiting;
        let mut jobs: Vec<Task> = tasks()
            .filter(|(task, _)| !waits(task))
            .filter_map(|(task, id)| {
                Some(Task {
                    id: id.clone(),
                    started: *self.task_started.get(task)?,
                    network: is_fetch(id) || is_netbuild(id),
                    expected: match graph.nodes.get(id) {
                        Some(Node::Build(_)) => {
                            let placed = self.placed.get(task).map(|p| &p.share);
                            let share = self.here.get(task).or(placed);
                            share
                                .filter(|s| !s.guess)
                                .map(|s| std::time::Duration::from_millis(s.wall))
                        }
                        _ => None,
                    },
                })
            })
            .collect();
        jobs.sort_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)));
        f(&Load {
            total: run.order.len(),
            done: run.sched.statuses.len(),
            failed: run
                .sched
                .statuses
                .values()
                .filter(|s| s.wrong() && !matches!(s, Status::Skipped { .. }))
                .count(),
            held: run
                .sched
                .statuses
                .values()
                .filter(|s| matches!(s, Status::Held { .. } | Status::Waiting { .. }))
                .count(),
            skipped: run
                .sched
                .statuses
                .values()
                .filter(|s| matches!(s, Status::Skipped { .. }))
                .count(),
            running,
            queued: self.queue.len() + self.twins.waiting() + waiting,
            deciding,
            downloading: self.transfers.waiting(),
            fetching: fetching + self.fetches.len(),
            netbuilding,
            stopping: self.in_flight.saturating_sub(live),
            draining: self.draining() && !self.run.version.starts_nothing,
            jobs,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_cpus_are_the_budgets() {
        let budget = Budget {
            cpus: vec![2, 3, 7],
            memory_bytes: 0,
        };
        let got = [Cpus::Count(2), Cpus::All, Cpus::Exclusive].map(|c| cpu_count(c, &budget));
        assert_eq!(got, [2, 3, 3]);
    }

    /// The published first numbers of splitmix64 from 0: a seed that found a bug finds it again.
    #[test]
    fn the_simulators_numbers_stay_the_same() {
        let mut sim = Sim::new(0, vec![]);
        assert_eq!(
            [sim.next(), sim.next(), sim.next()],
            [
                0xe220_a839_7b1d_cdaf,
                0x6e78_9e6a_a1b9_65f4,
                0x06c4_5d18_8009_454f
            ]
        );
    }
}
