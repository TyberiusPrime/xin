//! One version of the graph being evaluated (D-53): its order, priorities and scheduler, and
//! how a new version takes over from it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use petgraph::Direction::Incoming;
use xin_store::{Ingested, Pass, Referenced, Report, Store};

use super::deps::Sched;
use super::estimates::{Estimates, critical_paths, learn};
use super::transfers::Transfers;
use super::{Context, EvalError, Evaluation, Status, Version, check};
use crate::format::{Graph, Needs, Node, topo_order};
use crate::hosts::Plan;

/// The state of one version's evaluation.
pub(super) struct Run {
    pub(super) version: Version,
    pub(super) order: Vec<String>,
    pub(super) sched: Sched,
    pub(super) priority: HashMap<String, u64>,
    /// Per build: its own wall time in `priority`, from the estimates when the version came
    /// (its group's, unless its own was read already, D-171).
    pub(super) own_wall: HashMap<String, u64>,
    /// Builds that may stay without their outputs here (D-146, generalising D-115): only
    /// builds use them, and they aren't wanted. Their bytes come when a job that runs needs
    /// them.
    pub(super) lazy: HashSet<String>,
    /// Running tasks that belong to this version, by task number.
    pub(super) tasks: HashMap<u64, String>,
    pub(super) reported: bool,
    /// Reported as drained (D-122): it starts nothing any more, also if the drain is lifted.
    pub(super) drained: bool,
    /// The jobs of each fork host id (D-91), latest in the order first, and the host's
    /// memory limit.
    pub(super) host_jobs: HashMap<String, (Vec<String>, Option<u64>)>,
    /// Groups in which a check found a difference (D-93): their other jobs go last.
    pub(super) demoted: HashSet<String>,
}

impl Run {
    pub(super) fn new(
        cx: &Context,
        version: Version,
        estimates: &mut Estimates,
    ) -> Result<Run, Report<EvalError>> {
        let graph = version.graph.clone();
        let targets = version.targets.as_deref();
        let order = topo_order(&graph, targets).pass()?;
        let needs = graph.needs(order.iter().map(String::as_str));
        let mut learned = learn(cx.store, &graph, &order, estimates.cpus());
        learned.keep_jobs(estimates);
        *estimates = learned;
        let (mut priority, own_wall) = critical_paths(&graph, &needs, &order, estimates);
        check::priorities(cx, &mut priority);
        let wanted = wanted(&needs, &order, &version.linked);
        // Builds and fetches only builds use: their bytes come only when one of those runs
        // (D-146). A fetch is lazy only if pinned (see `known_fetch`).
        let lazy = order
            .iter()
            .filter(|id| {
                matches!(&graph.nodes[*id], Node::Build(_) | Node::Fetch { .. })
                    && !wanted.contains(*id)
            })
            .filter(|id| {
                let mut users = needs.neighbors_directed(id, Incoming).peekable();
                users.peek().is_some()
                    && users.all(|u| {
                        // An extern reads its inputs (D-208), whatever becomes of its job.
                        matches!(graph.nodes[u], Node::Build(_)) && !version.held.contains(u)
                    })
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
            sched: Sched::new(graph.clone(), &needs, version.held.clone()),
            version,
            order,
            priority,
            own_wall,
            lazy,
            tasks: HashMap::new(),
            reported: false,
            drained: false,
            demoted: HashSet::new(),
        })
    }

    pub(super) fn graph(&self) -> &Graph {
        &self.version.graph
    }

    /// Whether a job of fork host id `host` is still to run (queued, waiting for its inputs,
    /// or running).
    pub(super) fn host_pending(&self, host: &str) -> bool {
        self.host_jobs
            .get(host)
            .is_some_and(|(jobs, _)| jobs.iter().any(|j| !self.sched.statuses.contains_key(j)))
    }

    /// What is known about the jobs of fork host id `host` when job `id` of it is admitted.
    pub(super) fn host_plan(&self, host: &str, id: &str) -> Plan {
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
    pub(super) fn start(&mut self, progress: &mut dyn FnMut(&str, &Status)) {
        for id in &self.order {
            if self.sched.waiting[id] == 0
                && !self.sched.begun.contains(id)
                && let Some(s) = self.sched.start(id)
            {
                self.sched.finish(id.clone(), s, None, progress);
            }
        }
    }

    pub(super) fn done(&self) -> bool {
        self.sched.statuses.len() == self.order.len()
    }

    /// The evaluation so far; nodes without a status are `superseded`. A hit whose outputs
    /// aren't all here is `known` (D-146).
    pub(super) fn evaluation(
        &self,
        cx: &Context,
        transfers: &mut Transfers,
        superseded: bool,
    ) -> Evaluation {
        let mut e = Evaluation {
            nodes: self
                .order
                .iter()
                .map(|id| {
                    let s = self.sched.statuses.get(id).cloned().unwrap_or_else(|| {
                        Status::Superseded {
                            ih: self.sched.ihs.get(id).copied(),
                        }
                    });
                    let s = match s {
                        Status::Cached {
                            ih,
                            outputs,
                            from,
                            into,
                        } if !outputs.values().all(|oh| cx.available(oh)) => Status::Known {
                            ih,
                            outputs,
                            from,
                            into,
                        },
                        // Its bytes came in another object's closure, which went where that
                        // one's producer is placed (Q-23): say where they are.
                        Status::Cached {
                            ih,
                            outputs,
                            from,
                            into: Some(name),
                        } => {
                            let there = cx.attached.iter().any(|(n, s)| {
                                *n == name && outputs.values().all(|oh| s.has_object(oh))
                            });
                            Status::Cached {
                                ih,
                                outputs,
                                from,
                                into: there.then_some(name),
                            }
                        }
                        s => s,
                    };
                    (id.clone(), s)
                })
                .collect(),
            superseded,
            ..Evaluation::default()
        };
        transfers.take_into(&mut e);
        e
    }
}

/// Take a new version while `old` runs (D-53). A node is kept if the old version evaluated a
/// node of that job id with the same recipe, its dependencies are kept and its source didn't
/// change, and no extern holds it (D-208): then a finished, successful status carries over (unless a job's outputs aren't
/// here any more: it is looked up again, D-146, D-151), and a running task finishes into
/// the new version. Other running builds are cancelled; returned: the job ids.
pub(super) fn supersede(
    store: &Store,
    old: &mut Run,
    new: &mut Run,
    cancels: &HashMap<u64, Arc<AtomicBool>>,
) -> Vec<String> {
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
            && !new.version.held.contains(id)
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
        // Bytes gone since (GC, an ephemeral job's outputs removed, D-151): looked up again,
        // so a job that needs them finds what makes them again (D-115, D-146), lazy or not.
        let bytes_missing = |s: &Status| match s {
            Status::Cached { outputs, .. }
            | Status::Built { outputs, .. }
            | Status::Placed { outputs, .. } => !outputs.values().all(|oh| store.available(oh)),
            Status::Fetched { oh, .. } => !store.available(oh),
            _ => false,
        };
        if let Some(s) = old
            .sched
            .statuses
            .get(id)
            .filter(|s| s.ok() && !bytes_missing(s))
        {
            // Nothing was done for it in this version: what it was, it is now from the store.
            let s = match s.clone() {
                Status::Built {
                    ih, outputs, into, ..
                } => Status::Cached {
                    ih,
                    outputs,
                    from: into.clone(),
                    into,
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
                    oh,
                    ih,
                    pin,
                    from,
                    into,
                    ..
                } => Status::Fetched {
                    oh,
                    ih,
                    how: xin_sandbox::fetch::How::Cached,
                    pin,
                    from,
                    into,
                    download: None,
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

/// The nodes whose results the user wants on disk (D-50, D-146): those the view links, and
/// the nodes nothing else evaluated depends on. Not the whole input tree of a target: other
/// nodes need only be known, and their bytes come when a job that runs needs them.
fn wanted(needs: &Needs, order: &[String], linked: &BTreeSet<String>) -> BTreeSet<String> {
    let evaluated: HashSet<&str> = order.iter().map(String::as_str).collect();
    order
        .iter()
        .filter(|id| {
            linked.contains(*id)
                || !needs
                    .neighbors_directed(id, Incoming)
                    .any(|u| evaluated.contains(u))
        })
        .cloned()
        .collect()
}

/// `meta.trace` was switched on (D-57): the node is not kept, so it gets its traced run.
fn trace_turned_on(old: &Node, new: &Node) -> bool {
    matches!((old, new), (Node::Build(o), Node::Build(n)) if n.trace && !o.trace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse;

    const GRAPH: &str = r#"{"xin":1,"nodes":{
        "src":{"kind":"ingest","drv":{"path":"src"}},
        "mid":{"kind":"build","drv":{"base":"src","argv":["/bin/sh"]}},
        "end":{"kind":"build","drv":{"base":"mid","argv":["/bin/sh"]}}
    }}"#;

    #[test]
    fn what_the_view_links_and_what_nothing_uses_is_wanted() {
        let graph = parse(GRAPH).unwrap();
        let wanted = |targets: Option<&[String]>, linked: &[&str]| {
            let order = topo_order(&graph, targets).unwrap();
            let needs = graph.needs(order.iter().map(String::as_str));
            let linked = linked.iter().map(|s| (*s).to_owned()).collect();
            super::wanted(&needs, &order, &linked)
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(wanted(None, &[]), ["end"]);
        assert_eq!(wanted(None, &["src"]), ["end", "src"]);
        // `end` isn't evaluated: its use of `mid` doesn't count.
        assert_eq!(wanted(Some(&["mid".to_owned()]), &[]), ["mid"]);
    }

    #[test]
    fn only_a_trace_switched_on_runs_a_job_again() {
        let plain = parse(GRAPH).unwrap();
        let traced = GRAPH.replace(
            r#""end":{"kind":"build","#,
            r#""end":{"kind":"build","meta":{"trace":true},"#,
        );
        let traced = parse(&traced).unwrap();
        let (off, on) = (&plain.nodes["end"], &traced.nodes["end"]);
        assert!(trace_turned_on(off, on));
        assert!(!trace_turned_on(on, on));
        assert!(!trace_turned_on(on, off));
        assert!(!trace_turned_on(off, off));
    }
}
