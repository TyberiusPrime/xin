//! Reproducibility checks (D-93), as hooks the scheduler calls: a check reruns its jobs
//! although their results exist, in its own order, and builds nothing new. Without a check
//! ([`Context::check`] `None`) every hook leaves things as they are.

use std::collections::HashMap;

use xin_sandbox::Ref;
use xin_store::{ClaimOutcome, Ih, Oh, Pass, Report, SourceKind, StoreError, passed_as};

use super::build::Ready;
use super::engine::{Queued, Work};
use super::leaf::eval_leaf;
use super::pins::NodePins;
use super::run::Run;
use super::{Context, EvalError, Hit, NodeResult, Settled, Status, failed, failed_status, out};
use crate::format::{BuildNode, Cpus, Node};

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
    /// The locks to use for nested projects (D-205), by folder: the snapshot's.
    pub nested_locks: std::collections::BTreeMap<String, std::path::PathBuf>,
}

/// A job to check.
#[derive(Clone, Debug)]
pub struct CheckJob {
    /// The IH whose result is checked (the snapshot's).
    pub ih: Ih,
    /// The attached store its result is placed in (D-43), whose claim it is checked against.
    pub placed: Option<String>,
    /// The order: lower first, when CPUs are short. A job of a group in which a check found a
    /// difference goes after every job of other groups.
    pub rank: u64,
    /// Run with these CPUs instead of the declared ones (`--vary-cores`).
    pub cpus: Option<Cpus>,
    /// Show it this CPU (`--vary-cpu`, D-209).
    pub cpu: Option<xin_sandbox::cpu::Shown>,
    /// An ingest or reference: the content its snapshot read, which its source must still
    /// hold (D-144).
    pub source: Option<Oh>,
}

/// Why `xin check` started a job with a prelude without a host (D-91).
pub const CHECKED_COLD: &str = "checked cold (xin check --cold)";

/// Check priorities: the jobs to check by rank, after what they need (a forgotten input
/// that must be built again unblocks them).
const CHECKED: u64 = 1 << 50;
const NEEDED: u64 = 1 << 52;
/// A job of a group in which a check found a difference: after every other job to check.
const DEMOTED: u64 = 1 << 49;

/// The queue's priorities (longest remaining path), turned into a check's order.
pub(super) fn priorities(cx: &Context, priority: &mut HashMap<String, u64>) {
    let Some(c) = cx.check else { return };
    for (id, p) in priority.iter_mut() {
        *p = match c.jobs.get(id) {
            Some(j) => CHECKED.saturating_sub(j.rank),
            None => NEEDED.saturating_add(*p),
        };
    }
}

/// A group a check found a difference in: its other queued jobs go last.
pub(super) fn demote(cx: &Context, run: &Run, queue: &mut [Queued]) {
    let Some(c) = cx.check else { return };
    if run.demoted.is_empty() {
        return;
    }
    for q in queue {
        if let Work::Build(r) = &q.work
            && let Some(j) = c.jobs.get(&r.id)
            && let Node::Build(b) = &run.graph().nodes[&r.id]
            && run.demoted.contains(&b.group(&r.id))
        {
            q.priority = DEMOTED.saturating_sub(j.rank);
        }
    }
}

/// The CPUs a build runs with: declared, or another count for a check (`--vary-cores`).
pub(super) fn cpus(cx: &Context, id: &str, b: &BuildNode) -> Cpus {
    cx.check
        .and_then(|c| c.jobs.get(id)?.cpus)
        .unwrap_or(b.resources.cpus)
}

/// The CPU a job to check is shown, if not the machine's (`--vary-cpu`).
pub(super) fn cpu(cx: &Context, id: &str) -> Option<xin_sandbox::cpu::Shown> {
    cx.check?.jobs.get(id)?.cpu
}

/// A job to check that runs without a fork host: `xin check --cold`, or it is shown another
/// CPU than the host's prelude would see.
pub(super) fn cold(cx: &Context, id: &str) -> bool {
    cx.check
        .and_then(|c| c.jobs.get(id).map(|j| c.cold || j.cpu.is_some()))
        .unwrap_or(false)
}

/// The check session a job to check runs in, for its execution record.
pub(super) fn session(cx: &Context, id: &str) -> Option<String> {
    cx.check
        .filter(|c| c.jobs.contains_key(id))
        .map(|c| c.session.clone())
}

/// A job to check is admitted after the check's deadline: it doesn't run, and keeps the
/// result it had (unchecked).
pub(super) fn expired(cx: &Context, r: &mut Ready) -> Option<Settled> {
    let deadline = cx.check.and_then(|c| c.deadline)?;
    if std::time::Instant::now() < deadline {
        return None;
    }
    r.checked.take().map(|kept| *kept)
}

/// A lookup's answer in a check: `Ok` to go on as usual (a job to check that has its result
/// now misses, keeping that result in `checked`), or `Err` with the job's final status.
#[allow(clippy::type_complexity)]
pub(super) fn lookup(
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
        // Its result, here or in the store it is placed in: it runs again. A placed job can have
        // a claim here too, from before it was moved (D-45); the run is compared with the one
        // where it is placed.
        (Some(j), Some((s @ Status::Cached { .. }, v))) if matches!(&s, Status::Cached { from, .. } if from.is_none() || *from == j.placed) =>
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

/// A finished job's result. A build that conflicts gives the jobs that use it no value, in
/// a build as in a check (D-22): they'd run on outputs that aren't its result. In a check,
/// one that differs also makes its group's other jobs go last, and the jobs that use it are
/// not checked: fixing it gives them new recipes.
pub(super) fn result(cx: &Context, run: &mut Run, id: &str, result: NodeResult) -> NodeResult {
    match result {
        Ok((
            s @ (Status::Built {
                claim: ClaimOutcome::Conflict { .. },
                ..
            }
            | Status::Differs { .. }),
            v,
        )) => {
            if cx.check.is_some_and(|c| c.jobs.contains_key(id)) {
                run.demoted.insert(run.graph().group_of(id));
                Ok((s, None))
            } else if matches!(s, Status::Built { .. }) {
                Ok((s, None))
            } else {
                Ok((s, v))
            }
        }
        r => r,
    }
}

/// Evaluate a fetch node: one to check is downloaded again.
pub(super) fn fetch(cx: &Context, lock: &mut NodePins, id: &str, node: &Node) -> NodeResult {
    match cx.check.filter(|c| c.jobs.contains_key(id)) {
        Some(c) => refetch(cx, c, lock, id, node),
        None => eval_leaf(cx, lock, id, node, None),
    }
}

/// Evaluate a leaf that isn't a fetch: an ingest or reference to check has its source hashed
/// again (D-144).
pub(super) fn leaf(
    cx: &Context,
    lock: &mut NodePins,
    id: &str,
    node: &Node,
    inputs: Option<std::collections::BTreeMap<String, xin_sandbox::ExprInput>>,
) -> NodeResult {
    let (kind, path, name) = match node {
        Node::Ingest { path, name } => (SourceKind::Ingest, path, name.as_deref()),
        Node::Reference { path, name } => (SourceKind::Reference, path, name.as_deref()),
        _ => return eval_leaf(cx, lock, id, node, inputs),
    };
    let Some((c, expected)) = cx
        .check
        .and_then(|c| Some((c, c.jobs.get(id)?.source?)))
        .filter(|(c, _)| c.deadline.is_none_or(|d| std::time::Instant::now() < d))
    else {
        return eval_leaf(cx, lock, id, node, inputs);
    };
    let p = cx.root.join(path);
    if !p.exists() {
        return failed(format!("{} does not exist", p.display()));
    }
    let t0 = std::time::Instant::now();
    let checked = cx
        .store
        .check_source(kind, &p, name, &expected, id, &c.session)
        .pass()?;
    if checked.got != expected {
        return Ok((
            Status::Differs {
                ih: checked.ih,
                before: [("out".to_owned(), expected.to_string())].into(),
                now: [("out".to_owned(), checked.got.to_string())].into(),
                record: Some(checked.record),
            },
            None,
        ));
    }
    // The content it had: taken in as a build would (it may have been left out, D-144).
    match eval_leaf(cx, lock, id, node, inputs)? {
        (Status::Ingested { oh, .. } | Status::Referenced { oh, .. }, v) if oh == expected => Ok((
            Status::Built {
                ih: checked.ih,
                outputs: [("out".to_owned(), oh)].into(),
                claim: ClaimOutcome::Same,
                wall: t0.elapsed(),
                into: None,
                again_for: None,
            },
            v,
        )),
        r => Ok(r),
    }
}

/// A fetch a check (D-93) downloads again, its pin from the snapshot's lock. Past the check's
/// deadline it is answered as usual (from the store).
fn refetch(cx: &Context, c: &Check, lock: &mut NodePins, id: &str, node: &Node) -> NodeResult {
    let Node::Fetch { spec, .. } = node else {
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
    let pin = match xin_sandbox::fetch::pin_of(&lock.lock, spec) {
        Ok(Some(p)) => p,
        Ok(None) => return skipped("not checked: it isn't pinned (was it ever fetched?)"),
        Err(e) => return failed(e.to_string()),
    };
    if xin_sandbox::fetch::ih_of(spec, &pin) != c.jobs[id].ih {
        return skipped("not checked: its pin isn't the one checked (changed since that build?)");
    }
    // A placed fetch (D-43) is downloaded and claimed where its result is.
    let target = match cx.target(c.jobs[id].placed.as_deref()) {
        Ok(s) => s,
        Err(why) => return failed(why),
    };
    match xin_sandbox::fetch::refetch_into(cx.store, target, spec, &pin, Some(id), &c.session) {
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
fn has_claim(cx: &Context, ih: &Ih) -> Result<bool, Report<EvalError>> {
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
