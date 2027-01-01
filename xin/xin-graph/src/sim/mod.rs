//! A simulated world for the evaluator (resolution spec, Parts IV and V): the real engine,
//! the real stores (in a directory of the caller's), a scripted builder and scripted remotes,
//! and the order of events chosen by a seed ([`crate::eval::simulate`]).
//!
//! - [`SimBuilder`] "runs" a build by writing its outputs as files whose bytes follow from
//!   the job (deterministic by default) and committing and claiming them as a build does;
//!   per job it can fail, or give other bytes each run. Outputs may refer to inputs, so
//!   objects have runtime closures (found by the store's own reference scan).
//! - [`SimRemote`] is a store standing in for a xin server: lookups answer its realisations
//!   whose outputs it has, with their closure; downloads copy the closure. Scripted: down
//!   for some lookups, failing downloads.
//! - [`World`] holds a project store, attached stores and remotes, evaluates graphs in it,
//!   and [`check`] tests a run against the properties of the spec (§6).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fs_err as fs;
use xin_remote::{FetchError, Fetched, Hit, Lookup, ObjectInfo};
use xin_sandbox::exec::ExecError;
use xin_sandbox::{
    BuildJob, Failure, Hints, Input, JobKind, Outcome, Ref, Status as BuildStatus, Usage,
};
use xin_store::{Digest, Ih, InitOptions, Log, Oh, Pass, Report, ScanSpec, Store, StoreError};

use crate::eval::{
    Carried, EvalError, Evaluation, Impure, Plan, Planned, Script, Source, Status, Version,
    simulate,
};
use crate::world::{Builder, RemoteTier};
use crate::{Context, Graph};

mod fuzz;
mod scenario;

pub use fuzz::{Generator, generate};
pub use scenario::{Scenario, ScenarioError};

/// What a simulated build does when it runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Behaviour {
    /// Outputs that follow from the IH: the same every run.
    #[default]
    Ok,
    /// Outputs with these bytes (and the references): another IH can give the same outputs,
    /// for early cutoff.
    Fixed(String),
    /// Other bytes every run (a nondeterministic job, D-4).
    Differs,
    /// Exits with an error.
    Fails,
}

/// A job's script: how it behaves, and which inputs its outputs refer to (by input name).
#[derive(Clone, Debug, Default)]
pub struct Job {
    pub behaviour: Behaviour,
    pub refs: Vec<String>,
}

/// A build that ran in the simulator.
#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub ih: Ih,
    /// The objects it bound (base and inputs).
    pub inputs: Vec<Oh>,
    /// Inputs that were not available when it ran (I-1: should be none).
    pub absent: Vec<Oh>,
}

/// Runs builds by writing their outputs ([`Behaviour`]); see the module docs.
#[derive(Default)]
pub struct SimBuilder {
    jobs: Mutex<BTreeMap<String, Job>>,
    runs: Mutex<Vec<Run>>,
    counter: AtomicU64,
}

impl SimBuilder {
    /// Job `id` behaves as `job` from now on (others: [`Behaviour::Ok`], no references).
    pub fn script(&self, id: &str, job: Job) {
        self.jobs.lock().unwrap().insert(id.to_owned(), job);
    }

    /// The builds that ran so far.
    pub fn runs(&self) -> Vec<Run> {
        self.runs.lock().unwrap().clone()
    }

    /// Forget the builds that ran (after filling a remote, say).
    pub fn forget_runs(&self) {
        self.runs.lock().unwrap().clear();
    }
}

fn job_objects(job: &BuildJob) -> Vec<Oh> {
    let refs = job.inputs.values().flat_map(|i| match i {
        Input::One(r) => vec![r],
        Input::List(v) => v.iter().collect(),
        Input::Labelled(m) => m.values().collect(),
    });
    std::iter::once(&job.base)
        .chain(refs)
        .filter_map(Ref::object)
        .collect()
}

fn outcome(ih: Ih, status: BuildStatus) -> Outcome {
    let empty = Log::new(Digest::of(b""));
    Outcome {
        ih,
        status,
        usage: Usage::default(),
        wall: Duration::ZERO,
        record: String::new(),
        stdout: empty,
        stderr: empty,
        failed: None,
        captures: vec![],
        captures_total: 0,
        fork: None,
        info: None,
    }
}

impl Builder for SimBuilder {
    fn run_build_into(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
    ) -> Result<Outcome, Report<ExecError>> {
        if job.kind == JobKind::Netbuild {
            return Err(Report::new(ExecError::Invalid(
                "the simulator runs no netbuilds".into(),
            )));
        }
        let ih = store.put_recipe(&job.recipe()).pass()?;
        if hints
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Ok(outcome(ih, BuildStatus::Failed(Failure::Cancelled)));
        }
        let id = hints.job_id.clone().unwrap_or_default();
        let inputs = job_objects(job);
        let absent = inputs
            .iter()
            .filter(|oh| !store.available(oh))
            .copied()
            .collect();
        self.runs.lock().unwrap().push(Run {
            id: id.clone(),
            ih,
            inputs: inputs.clone(),
            absent,
        });
        let script = self
            .jobs
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let mut tail = String::new();
        let mut refs = vec![];
        for name in &script.refs {
            if let Some(Input::One(Ref::Object(oh))) = job.inputs.get(name) {
                tail.push_str(&format!("ref {}\n", oh.digest.to_hex()));
                refs.push(*oh);
            }
        }
        // Placed (D-43): as the sandbox does, what the outputs refer to goes along.
        let placed = target.header().store_id != store.header().store_id;
        if placed {
            target.copy_closure_from(store, refs).pass()?;
        }
        let candidates = store
            .closure(inputs.iter().copied())
            .pass()?
            .into_iter()
            .map(|oh| oh.digest)
            .collect();
        let scan = ScanSpec {
            candidates,
            nix: Default::default(),
            forbidden: vec![],
        };
        let mut outputs = BTreeMap::new();
        for name in &job.outputs {
            let head = match &script.behaviour {
                Behaviour::Fails => {
                    return Ok(outcome(ih, BuildStatus::Failed(Failure::Exit(1))));
                }
                Behaviour::Ok => format!("{ih} {name}\n"),
                Behaviour::Fixed(text) => format!("{text}\n"),
                Behaviour::Differs => format!(
                    "{ih} {name} run {}\n",
                    self.counter.fetch_add(1, Ordering::Relaxed)
                ),
            };
            let stage = target.stage().pass()?;
            let dir = stage.payload();
            fs::create_dir(&dir).pass()?;
            fs::write(dir.join("data"), format!("{head}{tail}")).pass()?;
            let committed = target.commit(&stage, &scan).pass()?;
            outputs.insert(name.clone(), committed.oh);
        }
        // An impure job is identified by its output (D-197).
        let ih = match job.kind {
            JobKind::Impure => target
                .put_recipe(&job.kind.identity(&outputs["out"]))
                .pass()?,
            _ => ih,
        };
        let claim = target.claim(&ih, &outputs, None).pass()?;
        if placed
            && !store
                .glue_closure(target, &outputs.values().copied().collect::<Vec<_>>())
                .pass()?
        {
            return Err(Report::new(ExecError::Invalid(
                "placed outputs vanished".into(),
            )));
        }
        Ok(outcome(ih, BuildStatus::Built { outputs, claim }))
    }

    fn supervisor(&self) -> Option<&xin_sandbox::Supervisor> {
        None
    }
}

/// When a [`SimRemote`] is down, and which of its downloads fail.
#[derive(Clone, Debug, Default)]
pub struct RemoteScript {
    /// Lookups (counted from 0) for which the remote is down.
    pub down: BTreeSet<usize>,
    /// Down from this lookup on.
    pub down_from: Option<usize>,
    /// Per object: how many of its downloads fail before one succeeds.
    pub failing: BTreeMap<Oh, usize>,
}

/// What a [`SimRemote`] was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEvent {
    /// A lookup, and whether the remote was down for it.
    Lookup {
        ihs: Vec<Ih>,
        down: bool,
    },
    Download {
        oh: Oh,
        ok: bool,
    },
}

/// A store standing in for a xin server (see the module docs).
pub struct SimRemote {
    pub name: String,
    pub store: Store,
    pub script: Mutex<RemoteScript>,
    log: Mutex<Vec<RemoteEvent>>,
}

impl SimRemote {
    pub fn log(&self) -> Vec<RemoteEvent> {
        self.log.lock().unwrap().clone()
    }

    /// Forget what it was asked (after filling it, say).
    pub fn forget_log(&self) {
        self.log.lock().unwrap().clear();
    }

    /// The objects downloaded from it.
    pub fn downloaded(&self) -> Vec<Oh> {
        self.log()
            .into_iter()
            .filter_map(|e| match e {
                RemoteEvent::Download { oh, ok: true } => Some(oh),
                _ => None,
            })
            .collect()
    }
}

impl SimRemote {
    fn answer(&self, ihs: &[Ih]) -> Result<Lookup, Report<StoreError>> {
        let mut out = Lookup::default();
        for (ih, r) in self.store.lookup_many(ihs)? {
            // A server answers only claims whose outputs it has (D-48).
            if !r.outputs.values().all(|oh| self.store.available(oh)) {
                continue;
            }
            for oh in self.store.closure(r.outputs.values().copied())? {
                let refs = self.store.refs(&oh)?;
                out.objects.insert(
                    oh,
                    ObjectInfo {
                        size: 0,
                        files: 1,
                        refs,
                        nix_refs: vec![],
                    },
                );
            }
            out.hits.insert(
                ih,
                Hit {
                    outputs: r.outputs,
                    conflicted: r.conflicted,
                    key: "sim".into(),
                },
            );
        }
        Ok(out)
    }
}

impl RemoteTier for SimRemote {
    fn name(&self) -> &str {
        &self.name
    }

    fn lookup_many(&self, ihs: &[Ih]) -> Lookup {
        let mut log = self.log.lock().unwrap();
        let n = log
            .iter()
            .filter(|e| matches!(e, RemoteEvent::Lookup { .. }))
            .count();
        let script = self.script.lock().unwrap();
        let down = script.down.contains(&n) || script.down_from.is_some_and(|k| n >= k);
        log.push(RemoteEvent::Lookup {
            ihs: ihs.to_vec(),
            down,
        });
        if down {
            return Lookup {
                down: Some("simulated: down".into()),
                ..Lookup::default()
            };
        }
        // A server whose store fails answers an error: the client takes it as down (D-48).
        self.answer(ihs).unwrap_or_else(|e| Lookup {
            down: Some(format!("simulated: the server's store failed: {e}")),
            ..Lookup::default()
        })
    }

    fn fetch_closure(&self, store: &Store, oh: Oh) -> Result<Fetched, Report<FetchError>> {
        let fail = {
            let mut script = self.script.lock().unwrap();
            match script.failing.get_mut(&oh) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        };
        self.log
            .lock()
            .unwrap()
            .push(RemoteEvent::Download { oh, ok: !fail });
        if fail {
            return Err(Report::new(FetchError::Remote {
                name: self.name.clone(),
                why: "simulated: the download failed".into(),
            }));
        }
        let objects = store.copy_closure_from(&self.store, [oh]).pass()?;
        Ok(Fetched {
            objects,
            ..Fetched::default()
        })
    }
}

/// A project with its stores and remotes, in a directory (see the module docs).
pub struct World {
    pub root: PathBuf,
    pub store: Store,
    pub attached: Vec<(String, Store)>,
    pub remotes: Vec<SimRemote>,
    pub builder: SimBuilder,
    /// The impure jobs that may run (D-197).
    pub impure: BTreeSet<String>,
}

/// What one simulated evaluation gave.
pub struct Outcomes {
    /// Each version as it was reported, in order.
    pub versions: Vec<(Version, Evaluation)>,
    /// Statuses as `progress` saw them, in order.
    pub progress: Vec<(String, Status)>,
    /// The pinned fetches of the first version: job → IH, and whether some tier knew it
    /// before the run (a realisation in the project store or an attached store, or on a
    /// remote with its object). Only those may stay known without being downloaded (I-2);
    /// compared by IH, as a later version may give the same job another URL.
    pub knowable: BTreeMap<String, (Ih, bool)>,
}

fn init(dir: &Path) -> Result<Store, Report<StoreError>> {
    Store::init(dir, InitOptions::default())
}

impl World {
    /// An empty project in `dir` (which must exist and be empty).
    pub fn new(dir: &Path) -> Result<World, Report<StoreError>> {
        let root = dir.join("proj");
        fs::create_dir_all(&root).pass()?;
        Ok(World {
            store: init(&root.join(".xin/store"))?,
            root,
            attached: vec![],
            remotes: vec![],
            builder: SimBuilder::default(),
            impure: BTreeSet::new(),
        })
    }

    /// Add a remote, asked after the others.
    pub fn remote(&mut self, name: &str) -> Result<&SimRemote, Report<StoreError>> {
        let store = init(&self.root.join("../remotes").join(name))?;
        self.remotes.push(SimRemote {
            name: name.to_owned(),
            store,
            script: Mutex::default(),
            log: Mutex::default(),
        });
        Ok(self.remotes.last().expect("pushed"))
    }

    /// Add an attached store, asked after the others (before the remotes).
    pub fn attach(&mut self, name: &str) -> Result<&Store, Report<StoreError>> {
        let store = init(&self.root.join("../stores").join(name))?;
        self.attached.push((name.to_owned(), store));
        Ok(&self.attached.last().expect("pushed").1)
    }

    /// An attached store we can read but not write to (no lease, as without permission).
    pub fn attach_readonly(&mut self, name: &str) -> Result<&Store, Report<StoreError>> {
        let root = self.root.join("../stores").join(name);
        drop(init(&root)?);
        self.attached
            .push((name.to_owned(), Store::open_unleased(&root, None)?));
        Ok(&self.attached.last().expect("pushed").1)
    }

    /// Evaluate `first` (then the script's versions) with `store` as the project store: the
    /// world's own, or a remote's or attached store's to fill it.
    pub fn run_in(
        &self,
        store: &Store,
        first: Version,
        script: Script,
    ) -> Result<Outcomes, Report<EvalError>> {
        let tiers: Vec<&dyn RemoteTier> = if std::ptr::eq(store, &self.store) {
            self.remotes.iter().map(|r| r as &dyn RemoteTier).collect()
        } else {
            vec![]
        };
        let attached: &[(String, Store)] = if std::ptr::eq(store, &self.store) {
            &self.attached
        } else {
            &[]
        };
        let lock = self.root.join("xin.lock");
        let may = |_: &Graph, id: &str| self.impure.contains(id);
        let impure = Impure {
            may: &may,
            on: &|_, _| {},
        };
        let cx = Context {
            store,
            sup: &self.builder,
            root: &self.root,
            lock: &lock,
            attached,
            remotes: &tiers,
            hosts: None,
            check: None,
            load: None,
            interrupt: None,
            drain: None,
            exit: None,
            plan: None,
            impure: Some(&impure),
            workers: None,
        };
        let knowable = self.knowable(store, &first.graph, &lock, attached, &tiers)?;
        let mut versions = vec![];
        let mut progress = vec![];
        simulate(
            &cx,
            first,
            script,
            &mut |id, s| progress.push((id.to_owned(), s.clone())),
            &mut |_: &Version, _: &[Carried]| {},
            &mut |v, e| {
                versions.push((clone_version(v), e));
                Ok(())
            },
        )?;
        Ok(Outcomes {
            versions,
            progress,
            knowable,
        })
    }

    /// See [`Outcomes::knowable`].
    fn knowable(
        &self,
        store: &Store,
        graph: &Graph,
        lock: &Path,
        attached: &[(String, Store)],
        tiers: &[&dyn RemoteTier],
    ) -> Result<BTreeMap<String, (Ih, bool)>, Report<EvalError>> {
        let lock = xin_store::LockFile::load(lock).pass()?;
        let mut out = BTreeMap::new();
        for (id, node) in &graph.nodes {
            let crate::format::Node::Fetch { spec, .. } = node else {
                continue;
            };
            let Some(pin) = xin_sandbox::fetch::pin_of(&lock, spec).ok().flatten() else {
                continue;
            };
            let ih = xin_sandbox::fetch::ih_of(spec, &pin);
            let mut known = store.lookup(&ih).pass()?.is_some();
            for (_, s) in attached {
                known |= s.lookup(&ih).pass()?.is_some();
            }
            for r in &self.remotes {
                if tiers.iter().any(|t| t.name() == r.name)
                    && let Some(real) = r.store.lookup(&ih).pass()?
                {
                    known |= real.outputs.values().all(|oh| r.store.available(oh));
                }
            }
            out.insert(id.clone(), (ih, known));
        }
        Ok(out)
    }

    /// A dry run of `first` (D-147) in the world's project store: what it says per node, and
    /// where the objects it would bring come from. Nothing in the world changes but the
    /// remotes' logs.
    pub fn plan(
        &self,
        first: Version,
        seed: u64,
    ) -> Result<(Evaluation, BTreeMap<Oh, Source>), Report<EvalError>> {
        let tiers: Vec<&dyn RemoteTier> =
            self.remotes.iter().map(|r| r as &dyn RemoteTier).collect();
        let lock = self.root.join("xin.lock");
        let plan = Plan::new();
        let may = |_: &Graph, id: &str| self.impure.contains(id);
        let impure = Impure {
            may: &may,
            on: &|_, _| {},
        };
        let cx = Context {
            store: &self.store,
            sup: &crate::world::Dry,
            root: &self.root,
            lock: &lock,
            attached: &self.attached,
            remotes: &tiers,
            hosts: None,
            check: None,
            load: None,
            interrupt: None,
            drain: None,
            exit: None,
            plan: Some(&plan),
            impure: Some(&impure),
            workers: None,
        };
        let mut eval = None;
        simulate(
            &cx,
            first,
            Script {
                seed,
                versions: vec![],
            },
            &mut |_, _| {},
            &mut |_: &Version, _: &[Carried]| {},
            &mut |_, e| {
                eval = Some(e);
                Ok(())
            },
        )?;
        Ok((eval.expect("one version, evaluated"), plan.sources()))
    }

    /// Evaluate `graph` (its `targets`, or all) in the world's project store.
    pub fn run(
        &self,
        graph: &Graph,
        targets: Option<Vec<String>>,
        seed: u64,
    ) -> Result<Outcomes, Report<EvalError>> {
        let script = Script {
            seed,
            versions: vec![],
        };
        self.run_in(&self.store, Version::new(graph.clone(), targets), script)
    }
}

fn clone_version(v: &Version) -> Version {
    Version {
        graph: v.graph.clone(),
        snapshot: v.snapshot,
        changed: v.changed.clone(),
        targets: v.targets.clone(),
        linked: v.linked.clone(),
        held: v.held.clone(),
        starts_nothing: v.starts_nothing,
    }
}

/// D-147: a dry run (`plan`, with the objects it would bring, `sources`) against the build
/// that followed it in the same world (`out`), the remotes answering as they did: what is
/// wrong, in words. Every job it says would run, or run again, runs; every object it would
/// download from a remote comes from that remote, every one it would glue from an attached
/// store is glued from there; a fetch it would fetch is fetched; a node it knows settles with
/// the same outputs (or fails: a job run again may), one it says fails fails. What runs that
/// it didn't say would is unknown to it, or known without its bytes: they may be needed by
/// what turned out to run.
pub fn check_plan(
    world: &World,
    plan: &Evaluation,
    sources: &BTreeMap<Oh, Source>,
    out: &Outcomes,
) -> Vec<String> {
    let mut wrong = vec![];
    let Some((_, e)) = out.versions.last() else {
        return vec!["D-147: the build reported no version".into()];
    };
    let real: BTreeMap<&str, &Status> = e.nodes.iter().map(|(i, s)| (i.as_str(), s)).collect();
    let ran: BTreeSet<String> = world.builder.runs().into_iter().map(|r| r.id).collect();
    let fetched_again = |id: &str| {
        matches!(real.get(id), Some(Status::Fetched { how, from, .. })
            if *how != xin_sandbox::fetch::How::Cached && from.is_none())
            || matches!(real.get(id), Some(s) if !s.ok())
    };
    let mut said_runs = BTreeSet::new();
    for (oh, source) in sources {
        match source {
            Source::Glue(name) => {
                let there = world
                    .attached
                    .iter()
                    .any(|(n, s)| n == name && s.has_object(oh));
                if !there || !world.store.available(oh) {
                    wrong.push(format!(
                        "D-147: {oh} would be glued from {name}, but isn't here from there"
                    ));
                }
            }
            Source::Download { remote, .. } => {
                let Some(r) = world.remotes.iter().find(|r| r.name == *remote) else {
                    continue;
                };
                let closure = r.store.closure(r.downloaded()).unwrap_or_default();
                if !closure.contains(oh) {
                    wrong.push(format!(
                        "D-147: {oh} would be downloaded from {remote}, but wasn't"
                    ));
                }
            }
            Source::Again(job) => {
                said_runs.insert(job.clone());
            }
        }
    }
    for (id, s) in &plan.nodes {
        let r = real.get(id.as_str()).copied();
        match s {
            Status::Planned {
                what: Planned::Run, ..
            } => {
                said_runs.insert(id.clone());
            }
            Status::Planned {
                what: Planned::Fetch,
                ..
            } => {
                if !fetched_again(id) {
                    wrong.push(format!(
                        "D-147: {id} would be fetched, but the build had it as {}",
                        r.map_or("nothing", Status::state)
                    ));
                }
            }
            Status::Unknown { .. } | Status::Planned { .. } => {}
            s if !s.ok() => {
                if r.is_some_and(Status::ok) {
                    wrong.push(format!(
                        "D-147: {id} would be {}, but the build had it {}",
                        s.state(),
                        r.map_or("nothing", Status::state)
                    ));
                }
            }
            s => {
                let same = match (outputs_of(s), r.and_then(outputs_of)) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if r.is_some_and(Status::ok) && !same {
                    wrong.push(format!(
                        "D-147: {id} is known to the plan, but the build gave it other outputs"
                    ));
                }
            }
        }
    }
    for id in &said_runs {
        let fetch = matches!(
            plan.nodes.iter().find(|(i, _)| i == id),
            Some((_, Status::Fetched { .. } | Status::Cached { .. }))
        ) && real
            .get(id.as_str())
            .is_some_and(|s| matches!(s, Status::Fetched { .. }));
        // What it couldn't foresee: upstream changed or went, a job failed (its own status
        // says so, or that of a job that needed it).
        let failed_for = !real.get(id.as_str()).is_none_or(|s| s.ok())
            || real.values().any(|s| {
                matches!(s, Status::Failed { why, .. } | Status::Skipped { because: why }
                    if why.split(|c: char| c.is_whitespace() || c == ',').any(|w| w == id))
            });
        if !ran.contains(id) && !(fetch && fetched_again(id)) && !failed_for {
            wrong.push(format!("D-147: {id} would run, but didn't"));
        }
    }
    let plan_states: BTreeMap<&str, &Status> =
        plan.nodes.iter().map(|(i, s)| (i.as_str(), s)).collect();
    for id in &ran {
        let fine = said_runs.contains(id)
            || matches!(
                plan_states.get(id.as_str()),
                Some(Status::Unknown { .. } | Status::Known { .. })
            );
        if !fine {
            wrong.push(format!(
                "D-147: {id} ran, but the plan had it as {}",
                plan_states
                    .get(id.as_str())
                    .map_or("nothing", |s| s.state())
            ));
        }
    }
    wrong
}

/// A settled node's outputs, by name.
fn outputs_of(s: &Status) -> Option<BTreeMap<String, Oh>> {
    match s {
        Status::Cached { outputs, .. }
        | Status::Known { outputs, .. }
        | Status::Built { outputs, .. } => Some(outputs.clone()),
        Status::Fetched { oh, .. } => Some([("out".to_owned(), *oh)].into()),
        _ => None,
    }
}

/// The properties of the resolution spec (§6) that one run must have: what is wrong, in
/// words (empty: none). `expected_versions`: how many versions the run was given.
pub fn check(world: &World, out: &Outcomes, expected_versions: usize) -> Vec<String> {
    let mut wrong = vec![];
    // L-1, L-2: every version is reported, once.
    if out.versions.len() != expected_versions {
        wrong.push(format!(
            "L-2: {} versions reported, {expected_versions} given",
            out.versions.len()
        ));
    }
    for (v, e) in &out.versions {
        for (id, s) in &e.nodes {
            if let Status::Failed { why, .. } = s
                && why.contains("a bug in xin")
            {
                wrong.push(format!("L-1: {id}: {why}"));
            }
            // I-4: a skipped node has an input that didn't succeed.
            if let Status::Skipped { .. } = s {
                let node = &v.graph.nodes[id];
                let bad = node.deps().into_iter().any(|d| {
                    e.nodes
                        .iter()
                        .find(|(i, _)| i == d)
                        .is_none_or(|(_, s)| !s.ok())
                });
                if !bad && !e.superseded {
                    wrong.push(format!("I-4: {id} was skipped, but its inputs succeeded"));
                }
            }
            // D-157: every IH a snapshot would name has its recipe in `d/`, also that of a job
            // superseded before it ran.
            let ih = match s {
                Status::Cached { ih, .. }
                | Status::Known { ih, .. }
                | Status::Built { ih, .. }
                | Status::Placed { ih, .. }
                | Status::Fetched { ih, .. }
                | Status::Blocked { ih }
                | Status::Waiting { ih, .. }
                | Status::Differs { ih, .. } => Some(ih),
                Status::Failed { ih, .. } | Status::Superseded { ih } => ih.as_ref(),
                _ => None,
            };
            if let Some(ih) = ih
                && world.store.recipe(ih).ok().flatten().is_none()
            {
                wrong.push(format!(
                    "D-157: {id} ({}) names {ih}, whose recipe is not in d/",
                    s.state()
                ));
            }
        }
    }
    // P-1 (Q-23): the bytes of a job placed in an attached store are there, whether built,
    // downloaded or made again.
    if let Some((_, e)) = out.versions.last() {
        for (id, s) in &e.nodes {
            let (Status::Cached {
                into: Some(name),
                outputs,
                ..
            }
            | Status::Built {
                into: Some(name),
                outputs,
                ..
            }) = s
            else {
                continue;
            };
            let Some((_, st)) = world.attached.iter().find(|(n, _)| n == name) else {
                continue;
            };
            for oh in outputs.values() {
                if world.store.available(oh) && !st.has_object(oh) {
                    wrong.push(format!(
                        "P-1: {id} is placed in {name}, but its {oh} isn't there"
                    ));
                }
            }
        }
    }
    // I-1: a build ran only with its inputs here.
    for r in world.builder.runs() {
        if !r.absent.is_empty() {
            wrong.push(format!(
                "I-1: {} ran without its inputs {:?}",
                r.id, r.absent
            ));
        }
    }
    // I-3: an object is downloaded (successfully) once.
    let mut seen = BTreeMap::new();
    for r in &world.remotes {
        for oh in r.downloaded() {
            if seen.insert(oh, r.name.as_str()).is_some() {
                wrong.push(format!("I-3: {oh} was downloaded twice"));
            }
        }
    }
    // I-2: what was downloaded is in the closure of the wanted outputs or of the inputs of
    // the builds that ran.
    let mut needed: BTreeSet<Oh> = BTreeSet::new();
    for r in world.builder.runs() {
        needed.extend(r.inputs);
    }
    for (v, e) in &out.versions {
        // D-146: the jobs the view links, and those nothing evaluated depends on.
        let evaluated: BTreeSet<&str> = e.nodes.iter().map(|(id, _)| id.as_str()).collect();
        let used: BTreeSet<&str> = evaluated
            .iter()
            .flat_map(|id| v.graph.nodes[*id].deps())
            .collect();
        let wanted: BTreeSet<&str> = evaluated
            .iter()
            .copied()
            .filter(|id| !used.contains(id) || v.linked.contains(*id))
            .collect();
        let outputs_of = |id: &str| {
            e.nodes
                .iter()
                .find(|(i, _)| i == id)
                .and_then(|(_, s)| match s {
                    Status::Cached { outputs, .. }
                    | Status::Known { outputs, .. }
                    | Status::Built { outputs, .. } => {
                        Some(outputs.values().copied().collect::<Vec<_>>())
                    }
                    Status::Fetched { oh, .. } => Some(vec![*oh]),
                    _ => None,
                })
                .unwrap_or_default()
        };
        for (id, s) in &e.nodes {
            if wanted.contains(id.as_str()) {
                needed.extend(outputs_of(id));
            }
            // A wanted remote hit of a superseded version may have been downloading: its
            // outputs are those of its IH, where the remotes have it.
            // A fetch has no IH in its status: a pinned one's is known.
            let ih = match s {
                Status::Superseded { ih: Some(ih) } => Some(*ih),
                Status::Superseded { ih: None } => out.knowable.get(id).map(|(ih, _)| *ih),
                _ => None,
            };
            if let Some(ih) = &ih
                && wanted.contains(id.as_str())
            {
                for r in &world.remotes {
                    if let Ok(Some(real)) = r.store.lookup(ih) {
                        needed.extend(real.outputs.values().copied());
                    }
                }
            }
            // An extern reads its inputs (D-208).
            if v.held.contains(id) {
                for d in v.graph.nodes[id].deps() {
                    needed.extend(outputs_of(d));
                }
            }
            // A job of a superseded version that didn't finish may have missed: its inputs
            // were demanded, and their downloads go on (D-53). So were a failed job's: it
            // ran, or failed waiting for one of them while the others came.
            // An input that was known only had to be made again for it, which demanded its
            // own inputs, and so on (D-146).
            if matches!(s, Status::Superseded { .. } | Status::Failed { .. }) {
                let mut todo: Vec<&str> = v.graph.nodes[id].deps().into_iter().collect();
                let mut done = BTreeSet::new();
                while let Some(d) = todo.pop() {
                    if !done.insert(d) {
                        continue;
                    }
                    needed.extend(outputs_of(d));
                    let known = e
                        .nodes
                        .iter()
                        .any(|(i, s)| i == d && matches!(s, Status::Known { .. }));
                    if known {
                        todo.extend(v.graph.nodes[d].deps());
                    }
                }
            }
        }
    }
    // A fetch that missed because a remote was down is fetched, as a build in its place
    // runs: from our remotes first (resolution spec O-6), so what that downloads is needed.
    let soft: BTreeSet<&str> = out
        .versions
        .iter()
        .flat_map(|(_, e)| e.soft_misses.values().flat_map(|m| &m.jobs))
        .map(String::as_str)
        .collect();
    for (id, s) in &out.progress {
        if soft.contains(id.as_str())
            && let Status::Fetched { oh, .. } = s
        {
            needed.insert(*oh);
        }
    }
    // The closure of what is here (an object that never came has no manifest here).
    let present = needed
        .iter()
        .filter(|oh| world.store.available(oh))
        .copied();
    let mut closure = match world.store.closure(present) {
        Ok(c) => c,
        Err(e) => {
            wrong.push(format!("the project store's closures can't be read: {e}"));
            BTreeSet::new()
        }
    };
    closure.extend(needed.iter().copied());
    for (oh, remote) in &seen {
        if !closure.contains(oh) {
            // Whose output it is, as the run reported it.
            let whose: BTreeSet<String> = out
                .progress
                .iter()
                .filter(|(_, s)| outputs(s).values().any(|o| o == oh))
                .map(|(id, s)| format!("{id} ({})", s.state()))
                .collect();
            wrong.push(format!(
                "I-2: {oh} was downloaded from {remote}, but nothing needed it (an output of {whose:?})"
            ));
        }
    }
    // …and so was what came from upstream: a pinned fetch some tier knew is downloaded only
    // when needed (D-146).
    let knowable: BTreeSet<Ih> = out
        .knowable
        .values()
        .filter(|(_, known)| *known)
        .map(|(ih, _)| *ih)
        .collect();
    for (id, ih, oh) in upstream_downloads(out) {
        if knowable.contains(&ih) && !closure.contains(&oh) {
            wrong.push(format!(
                "I-2: {id} was downloaded from upstream, but nothing needed it"
            ));
        }
    }
    wrong
}

/// The fetches a run downloaded from their URLs (pinned or not): job, IH, what they gave.
pub fn upstream_downloads(out: &Outcomes) -> BTreeSet<(String, Ih, Oh)> {
    out.progress
        .iter()
        .filter_map(|(id, s)| match s {
            Status::Fetched {
                oh,
                ih,
                how: xin_sandbox::fetch::How::Downloaded | xin_sandbox::fetch::How::Pinned,
                ..
            } => Some((id.clone(), *ih, *oh)),
            _ => None,
        })
        .collect()
}

/// The result of a run, to compare runs (C-1): per job of the last version, whether it
/// succeeded and its outputs.
pub fn results(out: &Outcomes) -> BTreeMap<String, (bool, BTreeMap<String, Oh>)> {
    let Some((_, e)) = out.versions.last() else {
        return BTreeMap::new();
    };
    e.nodes
        .iter()
        .map(|(id, s)| (id.clone(), (s.ok(), outputs(s))))
        .collect()
}

/// A status's outputs.
fn outputs(s: &Status) -> BTreeMap<String, Oh> {
    match s {
        Status::Cached { outputs, .. }
        | Status::Known { outputs, .. }
        | Status::Built { outputs, .. }
        | Status::Placed { outputs, .. } => outputs.clone(),
        Status::Ingested { oh, .. }
        | Status::Written { oh, .. }
        | Status::Referenced { oh, .. }
        | Status::Fetched { oh, .. } => [("out".to_owned(), *oh)].into(),
        _ => BTreeMap::new(),
    }
}
