//! Build nodes: a ready build's job and IH, running it, and the netbuild pins (D-83).

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use xin_sandbox::{BuildJob, Hints, Input, JobKind, Limits, Ref, Status as BuildStatus};
use xin_store::{Forbidden, Ih, LockFile, Oh, Snap, StoreError, Value, passed, passed_as};

use super::estimates::Learned;
use super::{Context, ImpureEvent, NodeResult, Settled, Status, check, failed_ih};
use crate::format::{BuildNode, InputExpr, RefExpr};
use crate::speed::{SAME, count};
use crate::worker::WorkerError;
use crate::world::{Need, Site};

/// A build node whose inputs are known: its job and IH.
#[derive(Clone)]
pub(super) struct Ready {
    pub(super) id: String,
    pub(super) job: BuildJob,
    pub(super) ih: Ih,
    /// `meta.trace` (D-57).
    pub(super) trace: bool,
    /// A netbuild's expected output (D-83): `drv.oh` or the lock's pin. While it is
    /// unknown, `ih` is the recipe hash, and the job runs without a lookup.
    pub(super) expected: Option<Oh>,
    /// The identity of the fork host it may run in (D-91), once it is queued; `None` for a
    /// job without a prelude, or one that runs cold anyway (placed, traced).
    pub(super) host: Option<Ih>,
    /// Its fork host, or why it runs cold, once it is admitted.
    pub(super) fork: Option<xin_sandbox::ForkHint>,
    /// A job to check (D-93) that runs although it has a result: that result, kept if the
    /// check's deadline passes before it starts.
    pub(super) checked: Option<Box<Settled>>,
    /// An ephemeral job run again because a job that uses it has to run (D-115): the
    /// outputs it is expected to make, and the first job that needed them.
    pub(super) remake: Option<(BTreeMap<String, Oh>, String)>,
    /// The attached store it is placed in (`meta.store`, D-43): where its outputs go, built,
    /// downloaded or made again (D-146).
    pub(super) store: Option<String>,
}

impl Ready {
    /// What `d/` holds under `ih`: the recipe, or the identity of a job identified by its output
    /// (D-83).
    pub(super) fn identity(&self) -> Value {
        match (self.job.kind.by_output(), self.expected) {
            (true, Some(oh)) => self.job.kind.identity(&oh),
            _ => self.job.recipe(),
        }
    }
}

/// The lock key of a netbuild (D-83) or impure job (D-197): its recipe hash.
pub fn output_key(kind: JobKind, recipe: &Ih) -> Value {
    Value::object([
        ("kind", Value::str(kind.as_str())),
        ("recipe", Value::id(*recipe)),
    ])
}

/// Its pin as the lock holds it: `{oh}` (D-83).
pub fn output_pin_value(oh: &Oh) -> Value {
    Value::object([("oh", Value::id(*oh))])
}

/// Its pin in `lock`, if any.
pub fn output_pin(lock: &LockFile, kind: JobKind, recipe: &Ih) -> Option<Oh> {
    match &lock.get(&output_key(kind, recipe))?.pin {
        Value::Object(m) => match m.get("oh") {
            Some(Value::Str(s)) => Oh::parse(s).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// What a build task sends back.
pub(super) struct Built {
    pub(super) result: NodeResult,
    /// Killed by the OOM killer without a declared limit: it may run again (D-51).
    pub(super) oom: Option<Box<Ready>>,
    /// What a successful run used, for estimates (D-53).
    pub(super) used: Option<Learned>,
    /// A netbuild's first result (D-83): its lock key and output, to pin.
    pub(super) pin: Option<(Value, Oh)>,
    /// An ephemeral job run again (D-115): the outputs it was to make, and for whom.
    pub(super) remake: Option<(BTreeMap<String, Oh>, String)>,
    /// An impure job's right to run (D-197), given up once its result is pinned.
    pub(super) alone: Option<xin_store::Alone>,
    /// It ran at a worker, where its outputs still are (D-211).
    pub(super) there: Option<Box<Ready>>,
    /// The worker it was given to can't be reached (any more): it may run here.
    pub(super) lost: Option<Box<Ready>>,
}

impl Built {
    /// A build that ended as `result` without a run.
    pub(super) fn not_run(
        result: NodeResult,
        remake: Option<(BTreeMap<String, Oh>, String)>,
    ) -> Self {
        Built {
            result,
            oom: None,
            used: None,
            pin: None,
            remake,
            alone: None,
            there: None,
            lost: None,
        }
    }
}

/// Before a build runs: of an impure job (D-197), the right to be its recipe's only run in the
/// store, held as long as it runs; or how it ends without one, as another process runs it, or
/// did since it was looked up and pinned the result in `lock`.
pub(super) fn before_run(
    cx: &Context,
    r: &Ready,
    lock: &Path,
) -> Result<Option<xin_store::Alone>, Box<NodeResult>> {
    if r.job.kind != JobKind::Impure {
        return Ok(None);
    }
    let recipe = r.job.recipe().encode_with_id::<Ih>().1;
    let waiting = |gone| Box::new(Ok((Status::Waiting { ih: recipe, gone }, None)));
    let alone = match cx.store.run_alone(&recipe, &r.id) {
        Ok(Ok(a)) => a,
        Ok(Err(_)) => return Err(waiting(None)),
        Err(e) => return Err(Box::new(Err(passed(e)))),
    };
    let pins = LockFile::load(lock).map_err(|e| Box::new(Err(passed(e))))?;
    let Some(oh) = output_pin(&pins, r.job.kind, &recipe) else {
        return Ok(Some(alone));
    };
    if !cx.store.available(&oh) {
        return Err(waiting(Some(oh)));
    }
    let cached = Status::Cached {
        ih: r.job.kind.ih(&oh),
        outputs: [("out".to_owned(), oh)].into(),
        from: None,
        into: None,
    };
    let value = [("out".to_owned(), Ref::Object(oh))].into();
    Err(Box::new(Ok((cached, Some(value)))))
}

/// Where a build runs.
pub(super) enum Place<'a> {
    /// Here, pinned to these CPUs.
    Here(Vec<usize>),
    /// On a worker (D-211), which has CPUs of its own. `started`: to call when it starts.
    There {
        site: &'a dyn Site,
        need: Need,
        started: Box<dyn Fn() + Send + 'a>,
    },
}

/// Run a build that missed (on a task's thread).
pub(super) fn build_task(
    cx: &Context,
    forbidden: &[Forbidden],
    r: Box<Ready>,
    b: &BuildNode,
    place: Place,
    snapshot: Option<Snap>,
    cancel: Arc<AtomicBool>,
) -> Built {
    let stays = matches!(&place, Place::There { need, .. } if !need.bring);
    let lost = Cell::new(false);
    let (result, oom, used) = run_build_node(cx, forbidden, &r, b, place, snapshot, cancel, &lost);
    let pin = match &result {
        Ok((Status::Built { outputs, .. }, _))
            if r.job.kind.by_output() && r.expected.is_none() =>
        {
            let recipe = r.job.recipe().encode_with_id::<Ih>().1;
            Some((output_key(r.job.kind, &recipe), outputs["out"]))
        }
        _ => None,
    };
    let remake = r.remake.clone();
    Built {
        there: (stays && matches!(&result, Ok((Status::Built { .. }, _)))).then(|| r.clone()),
        lost: lost.get().then(|| r.clone()),
        oom: oom.then_some(r),
        used,
        pin,
        remake,
        alone: None,
        result,
    }
}

/// The objects a job binds (its base and inputs).
pub(super) fn job_objects(job: &BuildJob) -> Vec<Oh> {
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

/// A reference's value, once its node is done. A path inside an output (D-181) is inside its
/// object or, of a Nix node (D-188), its store path; a node's value is never a path inside one.
pub(super) fn resolve_ref(r: &RefExpr, values: &HashMap<String, BTreeMap<String, Ref>>) -> Ref {
    match r {
        RefExpr::Node { id, output, sub } => match (&values[id][output], sub) {
            (v, None) => v.clone(),
            (Ref::Object(oh), Some(sub)) => Ref::Inside(*oh, sub.clone()),
            (Ref::Nix(p), Some(sub)) => Ref::InsideNix(p.clone(), sub.clone()),
            (v, Some(_)) => unreachable!("a path inside {v:?}"),
        },
        RefExpr::Object(oh) => Ref::Object(*oh),
        RefExpr::Nix(p) => Ref::Nix(p.clone()),
    }
}

/// The job of a build as it is with the outputs in `values` (by node, then output); `None` if
/// one it needs isn't there. For an extern (D-208), whose inputs come one by one.
pub fn job_with(
    b: &BuildNode,
    values: &HashMap<String, BTreeMap<String, Ref>>,
) -> Option<BuildJob> {
    let here = |r: &RefExpr| match r {
        RefExpr::Node { id, output, .. } => values.get(id).is_some_and(|v| v.contains_key(output)),
        RefExpr::Object(_) | RefExpr::Nix(_) => true,
    };
    let refs = b.inputs.values().flat_map(InputExpr::refs);
    refs.chain([&b.base])
        .all(here)
        .then(|| build_job(b, values))
}

pub(super) fn build_job(
    b: &BuildNode,
    values: &HashMap<String, BTreeMap<String, Ref>>,
) -> BuildJob {
    let resolve = |r: &RefExpr| resolve_ref(r, values);
    let inputs: BTreeMap<String, Input> = b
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
        .collect();
    // D-134: the arguments, with the inputs' paths.
    let mut argv = b.argv.clone();
    argv.extend(b.args.iter().flat_map(|a| a.resolve(&inputs)));
    BuildJob {
        base: resolve(&b.base),
        argv,
        env: b.env.clone(),
        inputs,
        path: b.path.clone(),
        outputs: b.outputs.clone(),
        salt: b.salt.clone(),
        list_env: b.list_env,
        kind: b.kind,
        secrets: b.secrets.clone(),
        cpu: b.cpu,
    }
}

/// Run a build that missed. The flag: it was killed by the OOM killer
/// although it declares no memory limit. Then what a successful run used. `lost`: see
/// [`Built::lost`].
#[allow(clippy::too_many_arguments)]
fn run_build_node(
    cx: &Context,
    forbidden: &[Forbidden],
    r: &Ready,
    b: &BuildNode,
    place: Place,
    snapshot: Option<Snap>,
    cancel: Arc<AtomicBool>,
    lost: &Cell<bool>,
) -> (NodeResult, bool, Option<Learned>) {
    let oom = Cell::new(false);
    let used = Cell::new(None);
    let hints = Hints {
        job_id: Some(r.id.clone()),
        group: Some(b.group(&r.id)),
        limits: Limits {
            cpus: match &place {
                Place::Here(cpus) => cpus.clone(),
                Place::There { .. } => vec![],
            },
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
        },
        timeout: b.resources.timeout,
        forbidden: forbidden.to_vec(),
        snapshot,
        cancel: Some(cancel),
        trace: b.trace,
        deadlock_after: None,
        fork: r.fork.clone(),
        expected: r.expected,
        check: check::session(cx, &r.id),
        cpu: check::cpu(cx, &r.id),
        holes: None,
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
    let result = run_build_inner(cx, r, b, &place, hints, &oom, &used, lost);
    (result, oom.get(), used.get())
}

/// The inputs `gone` of `b`, a line each, with the job whose output lacks the path (D-188):
/// `logs["s1"]: align/s1 has nothing at Log.final.out (oh_…)`.
fn not_inside(b: &BuildNode, gone: &[xin_sandbox::exec::NotInside]) -> String {
    let named: Vec<String> = gone
        .iter()
        .map(|g| {
            let r = b.inputs.get(&g.input).map(InputExpr::refs);
            match r.and_then(|r| r.get(g.nth).copied()) {
                Some(RefExpr::Node { id, output, .. }) => {
                    let of = match output.as_str() {
                        "out" => id.clone(),
                        o => format!("{id}:{o}"),
                    };
                    format!("{}: {of} has nothing at {} ({})", g.place, g.sub, g.of)
                }
                _ => g.to_string(),
            }
        })
        .collect();
    xin_sandbox::exec::lines(&named)
}

#[allow(clippy::too_many_arguments)]
fn run_build_inner(
    cx: &Context,
    r: &Ready,
    b: &BuildNode,
    place: &Place,
    hints: Hints,
    oom: &Cell<bool>,
    used: &Cell<Option<Learned>>,
    lost: &Cell<bool>,
) -> NodeResult {
    let ih = r.ih;
    let mut hints = hints;
    let on = cx.impure.map(|i| i.on);
    let runs = |with, at| {
        if let (JobKind::Impure, Some(on)) = (b.kind, on) {
            on(&r.id, ImpureEvent::Runs { with, on: at });
        }
    };
    if b.kind == JobKind::Impure {
        let opened = match place {
            Place::Here(_) => b.holes.open(),
            Place::There { .. } => Ok(b.holes.unopened()),
        };
        match opened {
            Ok(opened) => hints.holes = Some(Arc::new(opened)),
            Err(why) => return failed_ih(Some(ih), why),
        }
    }
    // Placement (D-43): the outputs go to an attached store.
    let target = match cx.target(b.store.as_deref()) {
        Ok(s) => s,
        Err(why) => return failed_ih(Some(ih), why),
    };
    let hints_check = hints.check.is_some();
    let ran = match place {
        Place::Here(_) => {
            runs(hints.holes.as_ref().map_or(vec![], |o| o.words()), None);
            cx.sup.run_build_into(cx.store, target, &r.job, &hints)
        }
        Place::There {
            site,
            need,
            started,
        } => {
            let started = |with| {
                started();
                runs(with, Some(site.name()));
            };
            site.run(cx.store, target, &r.job, &hints, need, &started)
        }
    };
    let o = match ran {
        Ok(o) => o,
        Err(e) if matches!(e.current_context(), xin_sandbox::exec::ExecError::Store(_)) => {
            return Err(passed_as::<StoreError, _, _>(e));
        }
        Err(e) => {
            lost.set(matches!(
                e.downcast_ref::<WorkerError>(),
                Some(WorkerError::Unreachable(_) | WorkerError::GoesOn(_) | WorkerError::Gone(_))
            ));
            let why = match e.current_context() {
                xin_sandbox::exec::ExecError::NotInside(gone) => not_inside(b, gone),
                _ => e.to_string(),
            };
            return failed_ih(Some(ih), why);
        }
    };
    if let (Some(on), Some(info)) = (on, o.info.as_ref().filter(|i| !i.ok())) {
        on(&r.id, ImpureEvent::InfoFailed(info));
    }
    Ok(match o.status {
        BuildStatus::Built { outputs, claim } => {
            // A forked run used less than a cold one (the prelude is the host's): estimates
            // learn from cold runs only (D-91).
            if o.fork.as_deref() != Some("forked") {
                let size = |oh: &Oh| match place {
                    Place::There { site, .. } => site.size(oh),
                    Place::Here(_) => super::size(target, oh).ok(),
                };
                let (cpus, speed) = match place {
                    Place::There { site, need, .. } => {
                        let room = site.room();
                        let cpus = room.map(|r| count(need.cpus, r.cpus));
                        (cpus, room.map(|r| r.speed))
                    }
                    Place::Here(cpus) => (Some(cpus.len()), Some(SAME)),
                };
                used.set(Some(Learned {
                    cpus,
                    speed,
                    output_bytes: outputs.values().map(size).sum(),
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
                    "out of memory (declare memory=)".into()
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
                    wall: o.wall,
                },
                None,
            )
        }
    })
}

/// A limit as one would write it: `90s`, `2h`, in the largest unit that is exact.
fn unit_words(d: Duration) -> String {
    let s = d.as_secs();
    if d.subsec_nanos() != 0 || s == 0 {
        return format!("{}ms", d.as_millis());
    }
    let (n, unit) = [(86400, 'd'), (3600, 'h'), (60, 'm')]
        .into_iter()
        .find(|(n, _)| s.is_multiple_of(*n))
        .unwrap_or((1, 's'));
    format!("{}{unit}", s / n)
}

/// A failed run, in words.
pub fn describe_failure(f: &xin_sandbox::Failure) -> String {
    use xin_sandbox::Failure::*;
    match f {
        Exit(c) => format!("exit code {c}"),
        Signal(s) => format!("killed by signal {s}"),
        OutOfMemory => "out of memory (raise memory=)".into(),
        Timeout(limit) => format!("timed out after {} (raise timeout=)", unit_words(*limit)),
        Cancelled => "cancelled".into(),
        Deadlock(d) => format!("deadlocked: {d}"),
        Commit(e) | InputChanged(e) => e.clone(),
        Mismatch { expected, got } => {
            format!("its output is not the expected one: expected {expected}, got {got}")
        }
    }
}

/// Strings that must not appear in outputs, beyond what the executor adds (§5.2).
pub(super) fn forbidden(root: &Path) -> Vec<Forbidden> {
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
