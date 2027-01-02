//! Evaluating a graph (D-36, D-46, D-47): ingest, fetch and resolve the leaves, then for
//! each build node compute its IH and either use an existing realisation (cache hit) or
//! build it. Independent nodes run in parallel within the machine's budget; lookups are
//! batched per wave. A failure stops the node's dependents, not its siblings.
//!
//! - [`engine`]: the loop that schedules and admits work, around
//! - [`deps`]: which nodes of a version wait for which, and [`run`]: one version (D-53);
//! - [`lookup`], [`build`], [`leaf`]: deciding and doing a node's work, [`estimates`]: what
//!   jobs are expected to use;
//! - hooks: [`check`] (reproducibility checks, D-93) and [`transfers`] (downloads from
//!   remotes, D-50, and ephemeral jobs made again, D-115).

mod build;
mod check;
mod deps;
mod engine;
mod estimates;
mod leaf;
mod lookup;
mod pins;
mod place;
mod plan;
mod run;
mod transfers;
mod twins;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use xin_remote::Fetched;
use xin_sandbox::{How, Ref};
use xin_store::{
    ClaimOutcome, Ih, Ingested, Lock, LockError, NixPath, Oh, Passed, Referenced, Report, Snap,
    Store, StoreError,
};

pub use build::{describe_failure, job_with, output_key, output_pin, output_pin_value};
pub use check::{CHECKED_COLD, Check, CheckJob};
pub use plan::{Plan, Source};

use crate::format::{FormatError, Graph};
pub(crate) use place::size;

use crate::hosts::HostEvent;
use crate::sched::Budget;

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
        oh: Oh,
        how: Ingested,
    },
    /// A literal's files (D-85), committed; `new`: the object wasn't in the store yet.
    Written {
        oh: Oh,
        new: bool,
    },
    /// Used where it is, its content pinned (D-62).
    Referenced {
        oh: Oh,
        how: Referenced,
    },
    Resolved {
        path: NixPath,
        how: How,
    },
    /// `from`: the attached store it was glued in from (D-42), or the remote it came from
    /// (D-146). `into`: the attached store its bytes are in (`None`: the project store).
    Fetched {
        oh: Oh,
        ih: Ih,
        how: xin_sandbox::fetch::How,
        pin: String,
        from: Option<String>,
        into: Option<String>,
        /// Downloaded (from upstream or a remote) in this run: how long it took, and how
        /// much came over the wire.
        download: Option<xin_sandbox::fetch::Download>,
    },
    /// A realisation existed and all its outputs are present; `from` names the attached
    /// store or remote it was found in (an attached store's outputs are glued into the
    /// project store, D-42). `into`: the attached store the bytes are in (`None`: the
    /// project store): where they were found, or, downloaded or made again, where the job
    /// is placed (D-43, D-146).
    Cached {
        ih: Ih,
        outputs: BTreeMap<String, Oh>,
        from: Option<String>,
        into: Option<String>,
    },
    /// A realisation existed, and its outputs are not all here at the version's end (D-146,
    /// Q-22): nothing needed their bytes. `from`: the attached store or remote that has the
    /// realisation (`None`: the project store, its outputs collected). `into`: where its
    /// bytes would go, if needed: where the job is placed (D-43). A success.
    Known {
        ih: Ih,
        outputs: BTreeMap<String, Oh>,
        from: Option<String>,
        into: Option<String>,
    },
    /// `into`: the attached store the outputs were placed into (D-43).
    /// `again_for`: an ephemeral job made again (D-115), and one job that needed it.
    Built {
        ih: Ih,
        outputs: BTreeMap<String, Oh>,
        claim: ClaimOutcome,
        wall: Duration,
        into: Option<String>,
        again_for: Option<String>,
    },
    /// Copied into the store the graph wants it in (`xin store locations makeitso`, D-45):
    /// `from` where the project had it, `into` where it is now (`None`: the project store).
    Placed {
        ih: Ih,
        outputs: BTreeMap<String, Oh>,
        from: Option<String>,
        into: Option<String>,
    },
    Failed {
        why: String,
        ih: Option<Ih>,
        record: Option<String>,
        kept: Option<String>,
        wall: Duration,
    },
    /// The IH has conflicting realisations (D-4); dependents must not run (D-22).
    Blocked {
        ih: Ih,
    },
    /// A check (D-93) ran a netbuild or fetch again, and the network gave other content than
    /// its pin: `before` the pin, `now` what came (output names, or `sha256`/`commit`, to an
    /// `oh_…` or a hash). Not a conflict: the pin stays. `record`: the run's execution record.
    Differs {
        ih: Ih,
        before: BTreeMap<String, String>,
        now: BTreeMap<String, String>,
        record: Option<String>,
    },
    /// A dry run (D-147): what would be done for it; what needs it is [`Status::Unknown`].
    /// `ih` if it has one.
    Planned {
        ih: Option<Ih>,
        what: Planned,
    },
    /// A dry run (D-147): unknown until the nodes in `behind` were done ([`Status::Planned`]).
    Unknown {
        behind: BTreeSet<String>,
    },
    /// A dependency did not succeed.
    Skipped {
        because: String,
    },
    /// An impure job without a result (D-197): it runs only where the command line names it. `ih`: its recipe, which
    /// a result is pinned for. `gone`: its pinned output, whose bytes are nowhere. No
    /// success, but nothing went wrong either.
    Waiting {
        ih: Ih,
        gone: Option<Oh>,
    },
    /// Not built: in `xin watch` an extern, the job's own watcher, runs in its place (D-208), or
    /// in that of a job it needs; or it needs an impure job that waits (D-197). `by`: the jobs
    /// with an extern, and those that wait. No success, but nothing went wrong either.
    Held {
        by: BTreeSet<String>,
    },
    /// Not finished when a new version of the graph was taken (D-53): cancelled, or
    /// finished into the new version. `ih` if it had one.
    Superseded {
        ih: Option<Ih>,
    },
}

impl Status {
    /// Did it succeed? A build whose outputs conflict with an earlier claim did not: its
    /// dependents don't run (D-22).
    pub fn ok(&self) -> bool {
        match self {
            Status::Built { claim, .. } => !matches!(claim, ClaimOutcome::Conflict { .. }),
            _ => matches!(
                self,
                Status::Ingested { .. }
                    | Status::Written { .. }
                    | Status::Referenced { .. }
                    | Status::Fetched { .. }
                    | Status::Resolved { .. }
                    | Status::Cached { .. }
                    | Status::Known { .. }
                    | Status::Placed { .. }
            ),
        }
    }

    /// Did it go wrong, or was it left out because something else did? Not [`Status::Held`]
    /// or [`Status::Waiting`]: that is as asked.
    pub fn wrong(&self) -> bool {
        !self.ok() && !matches!(self, Status::Held { .. } | Status::Waiting { .. })
    }

    /// The store a successful job's outputs are in: an attached one by name, or `None` for
    /// the project store (D-42, D-43). Recorded in snapshots.
    pub fn store(&self) -> Option<&str> {
        match self {
            Status::Ingested {
                how: xin_store::Ingested::Glued { from },
                ..
            } => Some(from),
            Status::Fetched { into, .. }
            | Status::Cached { into, .. }
            | Status::Known { into, .. }
            | Status::Built { into, .. }
            | Status::Placed { into, .. } => into.as_deref(),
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
            Status::Known { .. } => "known",
            Status::Built { .. } => "built",
            Status::Placed { .. } => "placed",
            Status::Failed { .. } => "failed",
            Status::Blocked { .. } => "blocked",
            Status::Differs { .. } => "differs",
            Status::Skipped { .. } => "skipped",
            Status::Held { .. } => "held",
            Status::Waiting { .. } => "waiting",
            Status::Superseded { .. } => "superseded",
            Status::Planned { what, .. } => what.state(),
            Status::Unknown { .. } => "unknown",
        }
    }
}

/// What a dry run (D-147) says would be done for a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planned {
    /// A build no store has a result for: it would run.
    Run,
    /// A fetch not pinned, or pinned and known nowhere: it would be downloaded.
    Fetch,
    /// A Nix node not pinned (or a local flake that changed): it would be resolved.
    Resolve,
}

impl Planned {
    pub fn state(self) -> &'static str {
        match self {
            Planned::Run => "would run",
            Planned::Fetch => "would fetch",
            Planned::Resolve => "would resolve",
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
    /// Stores jobs are placed in that we can't write to (or that aren't open), with those
    /// jobs: their downloaded bytes went to the project store instead (Q-23).
    pub unplaced: BTreeMap<String, BTreeSet<String>>,
    /// A new version was taken before this one was done (D-53).
    pub superseded: bool,
    /// The evaluation was interrupted ([`Context::interrupt`]): what had no status yet is
    /// `superseded`, and recorded as `interrupted`.
    pub interrupted: bool,
    /// …by [`Context::drain`] (`x`, D-122): nothing was cancelled, what ran finished.
    pub drained: bool,
    /// The running builds that were cancelled then (superseded or interrupted).
    pub cancelled: Vec<String>,
    /// The lock keys each job used (D-100): recorded in the snapshot result, so a pruned
    /// clone keeps only the pins its jobs need. Over a watch session, a job's keys of every
    /// version so far.
    pub lock_used: BTreeMap<String, BTreeSet<Lock>>,
    /// The locks of nested projects (D-205) after it, by folder.
    pub nested_locks: BTreeMap<String, Vec<u8>>,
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

    /// The outputs of `graph`'s ephemeral jobs this evaluation is done with (D-151): in the
    /// project store, and every job here that uses them succeeded. A job that failed or
    /// didn't get to run may need them again soon. Whether something else still keeps them
    /// (the view, another snapshot, `refs`) is for GC to say. Job id → its outputs.
    pub fn spent_ephemeral(&self, graph: &Graph) -> BTreeMap<String, BTreeSet<Oh>> {
        let ephemeral: BTreeSet<String> = graph.ephemeral_jobs().into_iter().collect();
        if ephemeral.is_empty() {
            return BTreeMap::new();
        }
        let mut users_ok: BTreeMap<&str, bool> = BTreeMap::new();
        for (id, st) in &self.nodes {
            let Some(node) = graph.nodes.get(id) else {
                continue;
            };
            for dep in node.deps() {
                if ephemeral.contains(dep) {
                    *users_ok.entry(dep).or_insert(true) &= st.ok();
                }
            }
        }
        self.nodes
            .iter()
            .filter(|(id, st)| {
                ephemeral.contains(id)
                    && st.store().is_none()
                    && users_ok.get(id.as_str()).copied().unwrap_or(true)
            })
            .filter_map(|(id, st)| {
                let outputs: BTreeSet<Oh> = match st {
                    Status::Fetched { oh, .. } => [*oh].into(),
                    Status::Built { outputs, claim, .. }
                        if !matches!(claim, ClaimOutcome::Conflict { .. }) =>
                    {
                        outputs.values().copied().collect()
                    }
                    Status::Cached { outputs, .. } | Status::Placed { outputs, .. } => {
                        outputs.values().copied().collect()
                    }
                    _ => return None,
                };
                Some((id.clone(), outputs))
            })
            .collect()
    }
}

impl<'a> Context<'a> {
    /// The store a job's outputs go to (placement, D-43): the project store, or the attached
    /// store `place` names if we can write there. `Err`: why not, for the job's failure.
    pub(super) fn target(&self, place: Option<&str>) -> Result<&'a Store, String> {
        let Some(name) = place else {
            return Ok(self.store);
        };
        match self.attached.iter().find(|(n, _)| n == name) {
            Some((_, s)) if s.writable() => Ok(s),
            Some(_) => Err(format!(
                "store {name} is read-only for us; can't place outputs there"
            )),
            None => Err(format!(
                "store {name} is not open (is it in the graph's `stores`?)"
            )),
        }
    }
}

/// Which impure jobs an evaluation runs (D-197); without, they wait for a result.
pub struct Impure<'a> {
    /// May this impure job of this graph run?
    pub may: &'a (dyn Fn(&Graph, &str) -> bool + Sync),
    /// Told about their runs, from the threads they run on.
    pub on: &'a (dyn Fn(&str, ImpureEvent) + Sync),
}

pub enum ImpureEvent<'a> {
    /// It runs, with this of the host, which is the worker `on`, if it runs on one (D-211).
    Runs {
        with: Vec<String>,
        on: Option<&'a str>,
    },
    /// Its `info` command went wrong; the job runs all the same.
    InfoFailed(&'a xin_sandbox::Info),
}

pub struct Context<'a> {
    pub store: &'a Store,
    /// Runs builds: the sandbox's [`xin_sandbox::Supervisor`], or a simulator's.
    pub sup: &'a dyn crate::world::Builder,
    /// Project root: relative ingest paths and flakes are resolved against it, and it
    /// must not appear in outputs.
    pub root: &'a Path,
    pub lock: &'a Path,
    /// Other stores, by name, in lookup order after `store` (D-12, D-42).
    pub attached: &'a [(String, Store)],
    /// xin servers, in lookup order after `attached` (D-47, D-50).
    pub remotes: &'a [&'a dyn crate::world::RemoteTier],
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
    /// Once set (`x`, D-122), start nothing new: what runs finishes and settles, then the
    /// current version is reported to `done` as interrupted and `drained`. With a watcher,
    /// the evaluation then waits for the next version, which clears it; else it ends. Cleared
    /// before that (`x` again, D-169), work starts again; once the version was reported
    /// drained, it stays stopped until the next version.
    pub drain: Option<&'a AtomicBool>,
    /// While set (`q` in `xin watch`, D-169), the evaluation ends once the current version is
    /// reported (done, or drained), instead of waiting for the next one. Newer versions that
    /// come before that are taken as usual.
    pub exit: Option<&'a AtomicBool>,
    /// A dry run (D-147): nothing runs and nothing is written; what would be brought is noted
    /// here.
    pub plan: Option<&'a Plan>,
    /// The impure jobs that run (D-197).
    pub impure: Option<&'a Impure<'a>>,
    /// Other machines, and the jobs that run there (D-211).
    pub workers: Option<&'a crate::worker::Workers<'a>>,
}

/// What an evaluation is doing at a moment ([`Context::load`]). Counts of the current
/// version's nodes, but for `stopping`. A job or fetch done again for its collected outputs
/// counts as running or fetching, also if its node is done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// Nodes of the version.
    pub total: usize,
    /// …with a status (cache hits included).
    pub done: usize,
    /// …of them failed (or were blocked, or differ from their pin).
    pub failed: usize,
    /// …of them skipped because an input went wrong.
    pub skipped: usize,
    /// …of them held or waiting: an extern runs in place of the job or of one it needs (D-208), or
    /// it is an impure job without a result, or needs one (D-197).
    pub held: usize,
    /// Builds, ingests and Nix evaluations running: tasks that don't use the network.
    pub running: usize,
    /// Waiting for CPUs or memory (netbuilds too, until they start).
    pub queued: usize,
    /// Ready, being looked up in the stores: is there a result already, or must it run?
    pub deciding: usize,
    /// Waiting for objects to be downloaded from a remote.
    pub downloading: usize,
    /// Fetches waiting for their server (D-121) or running.
    pub fetching: usize,
    /// Netbuilds running.
    pub netbuilding: usize,
    /// Running tasks of a superseded version that weren't carried over: cancelled, ending.
    pub stopping: usize,
    /// Nothing new starts ([`Context::drain`]): `running` jobs finish, the rest waits.
    pub draining: bool,
    /// The running tasks (fetches and netbuilds too), longest-running first (D-136).
    pub jobs: Vec<Task>,
}

/// A running task of [`Load::jobs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub started: std::time::Instant,
    /// A fetch or a netbuild: it waits on the network.
    pub network: bool,
    /// How long it is expected to run (D-175): its own last run's wall time, else the median
    /// of its group's (D-53); `None` without either.
    pub expected: Option<std::time::Duration>,
}

impl Load {
    /// Nodes busy with the network (D-136): looked up, downloaded, fetched, netbuilt.
    pub fn network(&self) -> usize {
        self.deciding + self.downloading + self.fetching + self.netbuilding
    }

    /// Nodes waiting for their inputs to be done.
    pub fn blocked(&self) -> usize {
        self.total
            .saturating_sub(self.done + self.running + self.queued + self.network())
    }
}

/// One version of the graph (D-53): `xin build` evaluates one, `xin watch` one per change.
pub struct Version {
    pub graph: Arc<Graph>,
    /// Its snapshot, written when it arrived: execution records name it.
    pub snapshot: Option<Snap>,
    /// Ingest nodes (and Nix nodes of project-local flakes) whose sources changed since the
    /// previous version: they are evaluated anew.
    pub changed: BTreeSet<String>,
    /// The job ids to evaluate, with what they need (the jobs of the target export, D-61);
    /// `None`: every node.
    pub targets: Option<Vec<String>>,
    /// The jobs the result view links (D-115): an ephemeral one among them is made even when
    /// no job needs it.
    pub linked: BTreeSet<String>,
    /// Builds an extern runs in place of (D-208): they, and what needs them, are
    /// [`Status::Held`]. What they need is made, with its bytes here.
    pub held: BTreeSet<String>,
    /// Start nothing for this version: the running jobs it keeps finish (the others are
    /// cancelled, as by any version), then the evaluation ends, unless a newer version comes
    /// first. It isn't reported to `done`. For a graph that needs another [`Context`]: other
    /// stores or remotes (`xin watch` then starts again, D-53).
    pub starts_nothing: bool,
}

impl Version {
    pub fn new(graph: Graph, targets: Option<Vec<String>>) -> Self {
        Version {
            graph: Arc::new(graph),
            snapshot: None,
            changed: BTreeSet::new(),
            targets,
            linked: BTreeSet::new(),
            held: BTreeSet::new(),
            starts_nothing: false,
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

/// How long each build of `ids` took the last time it (or a job of its group, D-53) ran, in
/// milliseconds, where known: what a dry run (D-147) says a job that would run takes.
pub fn expected_walls(store: &Store, graph: &Graph, ids: &[String]) -> BTreeMap<String, u64> {
    let cpus = Budget::detect().cpus.len();
    let learned = estimates::learn(store, graph, ids, cpus);
    ids.iter()
        .filter_map(|id| match graph.nodes.get(id) {
            Some(crate::format::Node::Build(b)) => Some((id.clone(), learned.wall_here(id, b)?)),
            _ => None,
        })
        .collect()
}

/// [`evaluate_with`] the resources of this machine.
pub fn evaluate(
    cx: &Context,
    graph: &Graph,
    targets: &[String],
    progress: &mut dyn FnMut(&str, &Status),
) -> Result<Evaluation, Report<EvalError>> {
    evaluate_with(cx, graph, targets, Budget::detect(), progress)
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
///   and start when their CPUs and memory reservation fit [`Budget`] (see [`crate::sched::Admission`]);
/// - ingest and Nix nodes queue the same way (one CPU each; they hash, copy and evaluate),
///   fetches run beside them in a few slots of their own.
///
/// With `watch`, new versions of the graph are taken while running (D-53, [`run::supersede`]),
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
    let forbidden = build::forbidden(cx.root);
    let (tx, rx) = mpsc::channel();
    let on = engine::Callbacks {
        progress,
        started,
        done,
    };
    let more = watch.is_some();
    engine::Engine::new(
        cx,
        &forbidden,
        first,
        budget,
        on,
        tx,
        engine::Mode::Threads { more },
    )?
    .run(watch, rx)
}

/// What a simulated evaluation ([`simulate`]) is given beyond the first version.
#[derive(Default)]
pub struct Script {
    /// Chooses the order in which tasks end.
    pub seed: u64,
    /// New versions of the graph, each arriving once that many tasks have ended (D-53).
    pub versions: Vec<(usize, Version)>,
}

/// [`evaluate_versions`], simulated (resolution spec, Part V): no task runs on a thread of
/// its own; each is held until the engine waits, then one of them runs, chosen by
/// `script.seed`. The same seed gives the same order, so a failure can be replayed. Builds
/// and remotes are `cx.sup` and `cx.remotes`, the simulator's ([`crate::sim`]); the budget
/// is fixed (8 CPUs, 64 GiB), so the order doesn't depend on the machine.
pub fn simulate(
    cx: &Context,
    first: Version,
    script: Script,
    progress: &mut dyn FnMut(&str, &Status),
    started: &mut dyn FnMut(&Version, &[Carried]),
    done: &mut dyn FnMut(&Version, Evaluation) -> EvalResult<()>,
) -> EvalResult<()> {
    let forbidden = build::forbidden(cx.root);
    let (tx, rx) = mpsc::channel();
    let on = engine::Callbacks {
        progress,
        started,
        done,
    };
    let budget = Budget {
        cpus: (0..8).collect(),
        memory_bytes: 64 << 30,
    };
    let sim = engine::Sim::new(script.seed, script.versions);
    engine::Engine::new(
        cx,
        &forbidden,
        first,
        budget,
        on,
        tx,
        engine::Mode::Sim(sim),
    )?
    .run(None, rx)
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

fn failed_status(ih: Option<Ih>, why: impl Into<String>) -> Status {
    Status::Failed {
        why: why.into(),
        ih,
        record: None,
        kept: None,
        wall: Duration::from_secs(0),
    }
}

fn failed(why: impl Into<String>) -> NodeResult {
    failed_ih(None, why)
}

fn failed_ih(ih: Option<Ih>, why: impl Into<String>) -> NodeResult {
    Ok((failed_status(ih, why), None))
}
