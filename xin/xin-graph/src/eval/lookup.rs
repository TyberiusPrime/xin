//! Looking up ready builds in waves (D-47): is there a result already, or must it run?

use std::collections::{BTreeSet, HashMap, HashSet};

use xin_sandbox::Ref;
use xin_store::{AttachedHit, Ih, LockFile, Pass, Report, Store, Value};

use super::build::{Ready, netbuild_key, netbuild_pin, netbuild_pin_value};
use super::transfers::Transfers;
use super::{Context, EvalError, Hit, Status};

/// A netbuild is looked up by its output (D-83): pinned in the lock, it gets the IH of that
/// output (recorded in `ihs`); not pinned yet, it is taken out of `wave` and returned: it
/// runs without a lookup.
pub(super) fn pin_netbuilds(
    lock: &mut LockFile,
    wave: &mut Vec<Ready>,
    ihs: &mut HashMap<String, Ih>,
) -> Vec<(Ready, Hit)> {
    let mut unpinned = Vec::new();
    for mut r in std::mem::take(wave) {
        if r.job.net && r.expected.is_none() {
            match netbuild_pin(lock, &r.ih) {
                Some(oh) => {
                    lock.pin(&netbuild_key(&r.ih), netbuild_pin_value(&oh), Some(&r.id));
                    r.expected = Some(oh);
                    r.ih = xin_sandbox::exec::netbuild_ih(&oh);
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
/// missing. Hits in an attached store are glued into the project store (D-42); remote hits
/// are not downloaded here: the closure the remote announced is noted in `transfers`
/// (D-50). A remote that is down answers soft misses, noted there too.
pub(super) fn lookup_wave(
    cx: &Context,
    wave: Vec<Ready>,
    lazy: &HashSet<String>,
    transfers: &mut Transfers,
) -> Result<Vec<(Ready, Hit)>, Report<EvalError>> {
    let ihs: Vec<Ih> = wave.iter().map(|r| r.ih).collect();
    let local = cx.store.lookup_many(&ihs).pass()?;
    let usable = |r: &Ready| {
        local.get(&r.ih).is_some_and(|real| {
            real.conflicted
                || (real.outputs.keys().eq(r.job.outputs.iter())
                    && real.outputs.values().all(|oh| cx.store.available(oh)))
        })
    };
    let mut rest: Vec<Ih> = wave.iter().filter(|r| !usable(r)).map(|r| r.ih).collect();
    let mut elsewhere = BTreeSet::new();
    for (_, s) in cx.attached {
        if rest.is_empty() {
            break;
        }
        let found = s.lookup_many(&rest).pass()?;
        rest.retain(|ih| !found.contains_key(ih));
        elsewhere.extend(found.into_keys());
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
        for oh in answer.objects.into_keys() {
            transfers.announced(oh, i);
        }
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
                        let from = Some(cx.remotes[*i].name().to_owned());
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

/// Whether `ih` has a successful traced run in `store` (D-57).
fn traced(store: &Store, ih: &Ih) -> Result<bool, Report<EvalError>> {
    Ok(store.exec_records(ih).pass()?.iter().any(|(_, rec)| {
        matches!(rec, Value::Object(m) if m.get("status") == Some(&Value::str("ok"))
            && matches!(m.get("accessed"), Some(Value::Object(_))))
    }))
}
