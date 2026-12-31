//! Looking up ready builds in waves (D-47): is there a result already, or must it run?

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::format::Graph;
use xin_sandbox::{JobKind, Ref};
use xin_store::{AttachedHit, Ih, Pass, Report, Store, Value};

use super::build::{Ready, output_key, output_pin, output_pin_value};
use super::pins::Pins;
use super::transfers::Transfers;
use super::{Context, EvalError, Hit, Status};

/// A netbuild or impure job (D-197) is looked up by its output (D-83): pinned in the lock, it gets the
/// IH of that output (recorded in `ihs`); not pinned yet, it is taken out of `wave` and returned: a
/// netbuild runs without a lookup.
pub(super) fn pin_outputs(
    pins: &mut Pins,
    graph: &Graph,
    wave: &mut Vec<Ready>,
    ihs: &mut HashMap<String, Ih>,
) -> Vec<(Ready, Hit)> {
    let mut unpinned = Vec::new();
    for mut r in std::mem::take(wave) {
        let kind = r.job.kind;
        if kind.by_output() && r.expected.is_none() {
            match output_pin(pins.of(graph, &r.id), kind, &r.ih) {
                Some(oh) => {
                    let key = output_key(kind, &r.ih);
                    pins.pin(graph, &r.id, &key, output_pin_value(&oh));
                    r.expected = Some(oh);
                    r.ih = kind.ih(&oh);
                    ihs.insert(r.id.clone(), r.ih);
                }
                None => {
                    unpinned.push((r, None));
                    continue;
                }
            }
        }
        wave.push(r);
    }
    unpinned
}

/// Look up one wave of ready builds (D-47): the project store for all of them, then each
/// attached store once for what the project store lacks, then each remote for what is still
/// missing. A realisation counts whether or not its outputs are here (D-146): a hit gives the
/// job's outputs, and their bytes come only when something demands them ([`Transfers`]). Hits
/// in an attached store are glued into the project store if it has their outputs (D-42);
/// remote hits are not downloaded here: the closure the remote announced is noted in
/// `transfers` (D-50). A remote that is down answers soft misses, noted there too.
pub(super) fn lookup_wave(
    cx: &Context,
    wave: Vec<Ready>,
    transfers: &mut Transfers,
) -> Result<Vec<(Ready, Hit)>, Report<EvalError>> {
    let ihs: Vec<Ih> = wave.iter().map(|r| r.ih).collect();
    let names: HashMap<Ih, Vec<String>> =
        wave.iter().map(|r| (r.ih, r.job.outputs.clone())).collect();
    let fits = |ih: &Ih, outputs: &BTreeMap<String, xin_store::Oh>| {
        names.get(ih).is_some_and(|n| outputs.keys().eq(n.iter()))
    };
    let local = cx.store.lookup_many(&ihs).pass()?;
    let local_hit = |ih: &Ih| {
        local
            .get(ih)
            .is_some_and(|real| real.conflicted || fits(ih, &real.outputs))
    };
    let mut rest: Vec<Ih> = ihs.iter().filter(|ih| !local_hit(ih)).copied().collect();
    rest.dedup();
    let mut elsewhere = BTreeSet::new();
    for (_, s) in cx.attached {
        if rest.is_empty() {
            break;
        }
        let found = s.lookup_many(&rest).pass()?;
        let hits: Vec<Ih> = found
            .iter()
            .filter(|(ih, real)| real.conflicted || fits(ih, &real.outputs))
            .map(|(ih, _)| *ih)
            .collect();
        rest.retain(|ih| !hits.contains(ih));
        elsewhere.extend(hits);
    }
    let mut remote_hits: HashMap<Ih, (usize, xin_remote::Hit)> = HashMap::new();
    let mut down = vec![];
    for (i, remote) in cx.remotes.iter().enumerate() {
        if rest.is_empty() {
            break;
        }
        let answer = remote.lookup_many(&rest);
        if let Some(why) = answer.down {
            down.push((remote.name().to_owned(), why));
            continue;
        }
        transfers.answered(i, &rest, &answer);
        rest.retain(|ih| !answer.hits.contains_key(ih));
        remote_hits.extend(answer.hits.into_iter().map(|(ih, h)| (ih, (i, h))));
    }
    if !down.is_empty() {
        let rest: BTreeSet<Ih> = rest.into_iter().collect();
        let jobs: Vec<String> = wave
            .iter()
            .filter(|r| rest.contains(&r.ih))
            .map(|r| r.id.clone())
            .collect();
        for (name, why) in down {
            transfers.soft_miss(name, why, &jobs);
        }
    }
    // A hit: its outputs, from where; the job can make them again if they aren't here.
    // `into`: where its bytes are (`None`: the project store); without them here, they go
    // where the job is placed (D-43, D-146).
    let mut hit = |r: &Ready,
                   outputs: BTreeMap<String, xin_store::Oh>,
                   from: Option<String>,
                   into: Option<String>|
     -> Hit {
        let into = if outputs.values().all(|oh| cx.available(oh)) {
            // Glued in from where it is placed (downloaded there before, Q-23).
            into.or_else(|| {
                let name = r.store.as_ref()?;
                let (_, s) = cx.attached.iter().find(|(n, _)| n == name)?;
                outputs
                    .values()
                    .all(|oh| s.has_object(oh))
                    .then(|| name.clone())
            })
        } else {
            match r.job.kind {
                JobKind::Impure => transfers.by_hand(r, &outputs),
                _ => transfers.can_make(r, &outputs),
            }
            r.store.clone()
        };
        let value = outputs
            .iter()
            .map(|(k, oh)| (k.clone(), Ref::Object(*oh)))
            .collect();
        Some((
            Status::Cached {
                ih: r.ih,
                outputs,
                from,
                into,
            },
            Some(value),
        ))
    };
    // Remote hits used: claimed here once their outputs are (D-50).
    let mut used = vec![];
    let out = wave
        .into_iter()
        .map(|r| {
            let found = match local.get(&r.ih) {
                Some(real) if real.conflicted => Some((Status::Blocked { ih: r.ih }, None)),
                // A trace is wanted and there is none yet: run it again (D-57).
                _ if r.trace && !traced(cx.store, &r.ih)? => None,
                Some(real) if local_hit(&r.ih) => hit(&r, real.outputs.clone(), None, None),
                _ if elsewhere.contains(&r.ih) => {
                    let fit =
                        |o: &BTreeMap<String, xin_store::Oh>| o.keys().eq(r.job.outputs.iter());
                    let found = match cx.plan {
                        Some(plan) => super::plan::lookup_attached(cx, plan, &r.ih, fit)?,
                        None => cx.store.lookup_attached(cx.attached, &r.ih, fit).pass()?,
                    };
                    match found {
                        AttachedHit::Glued { from, outputs } => {
                            hit(&r, outputs, Some(from.clone()), Some(from))
                        }
                        // The attached store's GC took the bytes, not the realisation (D-146).
                        AttachedHit::Known { from, outputs } => hit(&r, outputs, Some(from), None),
                        AttachedHit::Blocked => Some((Status::Blocked { ih: r.ih }, None)),
                        AttachedHit::Miss => None,
                    }
                }
                _ => match remote_hits.get(&r.ih) {
                    Some((_, h)) if h.conflicted => Some((Status::Blocked { ih: r.ih }, None)),
                    Some((i, h)) if h.outputs.keys().eq(r.job.outputs.iter()) => {
                        let from = Some(cx.remotes[*i].name().to_owned());
                        used.push((r.ih, h.outputs.clone(), r.store.clone()));
                        hit(&r, h.outputs.clone(), from, None)
                    }
                    _ => None,
                },
            };
            Ok((r, found))
        })
        .collect();
    for (ih, outputs, store) in used {
        transfers.remote_hit(cx, ih, outputs, store)?;
    }
    out
}

/// Keep the recipe of a job whose IH is known in `d/`, before it is looked up (not in a dry
/// run, D-147): every IH a snapshot names has its recipe, also that of a job superseded,
/// interrupted or blocked before it ran (D-157).
pub(super) fn put_recipe(cx: &Context, r: &Ready) -> Result<(), Report<EvalError>> {
    if cx.plan.is_none() {
        cx.store.put_recipe(&r.identity()).pass()?;
        // One whose pinned result is gone is recorded by its recipe (D-197).
        if r.job.kind == JobKind::Impure && r.expected.is_some() {
            cx.store.put_recipe(&r.job.recipe()).pass()?;
        }
    }
    Ok(())
}

/// Whether `ih` has a successful traced run in `store` (D-57).
fn traced(store: &Store, ih: &Ih) -> Result<bool, Report<EvalError>> {
    Ok(store.exec_records(ih).pass()?.iter().any(|(_, rec)| {
        matches!(rec, Value::Object(m) if m.get("status") == Some(&Value::str("ok"))
            && matches!(m.get("accessed"), Some(Value::Object(_))))
    }))
}
