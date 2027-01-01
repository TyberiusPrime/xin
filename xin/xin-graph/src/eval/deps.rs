//! The scheduling core: which nodes of one version wait for which, and what is known so far.
//! A node starts when its dependencies are done: a build becomes a lookup (with its job and
//! IH), any other node a leaf to run; one whose inputs did not succeed is skipped.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use petgraph::Direction::Incoming;
use xin_sandbox::{ExprInput, Ref};
use xin_store::{ClaimOutcome, Ih};

use super::Status;
use super::build::{Ready, build_job, resolve_ref};
use crate::format::{Graph, Needs, Node};

/// Which nodes wait for which, and what is known so far, for one version of the graph.
pub(super) struct Sched {
    graph: Arc<Graph>,
    /// Per node: dependencies not finished yet.
    pub(super) waiting: HashMap<String, usize>,
    dependents: HashMap<String, Vec<String>>,
    pub(super) values: HashMap<String, BTreeMap<String, Ref>>,
    pub(super) statuses: HashMap<String, Status>,
    /// Started (or taken over from the previous version, D-53).
    pub(super) begun: HashSet<String>,
    /// The IHs of builds that got one.
    pub(super) ihs: HashMap<String, Ih>,
    pub(super) leaves: VecDeque<String>,
    pub(super) lookups: Vec<Ready>,
    /// The inputs of ready `nix` expression nodes (D-84), until they run.
    pub(super) leaf_inputs: HashMap<String, BTreeMap<String, ExprInput>>,
    /// [`super::Version::held`].
    held: BTreeSet<String>,
}

impl Sched {
    pub(super) fn new(graph: Arc<Graph>, needs: &Needs, held: BTreeSet<String>) -> Self {
        let waiting = needs
            .nodes()
            .map(|id| (id.to_owned(), needs.neighbors(id).count()))
            .collect();
        let dependents = needs
            .nodes()
            .map(|id| {
                (
                    id.to_owned(),
                    needs
                        .neighbors_directed(id, Incoming)
                        .map(str::to_owned)
                        .collect(),
                )
            })
            .collect();
        Sched {
            graph,
            waiting,
            dependents,
            values: HashMap::new(),
            statuses: HashMap::new(),
            begun: HashSet::new(),
            ihs: HashMap::new(),
            leaves: VecDeque::new(),
            lookups: Vec::new(),
            leaf_inputs: HashMap::new(),
            held,
        }
    }

    /// Why a job is skipped: its inputs that did not succeed, grouped by what happened to
    /// them: "its inputs a and b failed, c was skipped", "its inputs a, b and 3 more failed".
    fn why_skipped(&self, missing: &[&str]) -> String {
        let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
        for d in missing {
            let state = self
                .statuses
                .get(*d)
                .map_or("did not succeed", |s| match s {
                    Status::Failed { .. } => "failed",
                    Status::Built {
                        claim: ClaimOutcome::Conflict { .. },
                        ..
                    } => "conflicted",
                    // Not a conflict: the network gave other content than the pin.
                    Status::Differs { .. } => "differs",
                    Status::Blocked { .. } => "blocked",
                    Status::Skipped { .. } => "skipped",
                    Status::Held { .. } => "held",
                    Status::Waiting { .. } => "waiting",
                    _ => "did not succeed",
                });
            match groups.iter_mut().find(|(s, _)| *s == state) {
                Some((_, ds)) => ds.push(d),
                None => groups.push((state, vec![d])),
            }
        }
        let parts: Vec<String> = groups
            .iter()
            .map(|(state, ds)| {
                // Two names at most: a job with many failed inputs stays one line.
                let names = match ds.as_slice() {
                    [one] => (*one).to_owned(),
                    [a, b] => format!("{a} and {b}"),
                    [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
                    [] => unreachable!(),
                };
                let verb = match (*state, ds.len()) {
                    ("blocked", 1) => "is blocked",
                    ("blocked", _) => "are blocked",
                    ("conflicted", 1) => "is conflicted",
                    ("conflicted", _) => "are conflicted",
                    ("skipped", 1) => "was skipped",
                    ("differs", 1) => "differs",
                    ("differs", _) => "differ",
                    ("skipped", _) => "were skipped",
                    ("held", 1) => "is held",
                    ("held", _) => "are held",
                    ("waiting", 1) => "waits to be run",
                    ("waiting", _) => "wait to be run",
                    (s, _) => s,
                };
                format!("{names} {verb}")
            })
            .collect();
        format!(
            "{} {}",
            if missing.len() == 1 {
                "its input"
            } else {
                "its inputs"
            },
            parts.join(", ")
        )
    }

    /// The status of a node whose dependencies `missing` gave nothing: skipped if one went wrong;
    /// held if one is (D-208) or is an impure job that waits (D-197); else unknown: in a dry run
    /// (D-147) they would be done (or are unknown themselves).
    fn not_started(&self, missing: &[&str]) -> Status {
        let mut held = BTreeSet::new();
        let mut behind = BTreeSet::new();
        for d in missing {
            match self.statuses.get(*d) {
                Some(Status::Held { by }) => held.extend(by.iter().cloned()),
                Some(Status::Waiting { .. }) => {
                    held.insert((*d).to_owned());
                }
                Some(Status::Planned { .. }) => {
                    behind.insert((*d).to_owned());
                }
                Some(Status::Unknown { behind: b }) => behind.extend(b.iter().cloned()),
                _ => {
                    return Status::Skipped {
                        because: self.why_skipped(missing),
                    };
                }
            }
        }
        if held.is_empty() {
            Status::Unknown { behind }
        } else {
            Status::Held { by: held }
        }
    }

    /// Every dependency of `id` is done: queue it, or skip it (returned) if any did not succeed.
    pub(super) fn start(&mut self, id: &str) -> Option<Status> {
        self.begun.insert(id.to_owned());
        // Also if an input went wrong: its extern goes on with the last good one.
        if self.held.contains(id) {
            return Some(Status::Held {
                by: [id.to_owned()].into(),
            });
        }
        let node = &self.graph.nodes[id];
        let missing: Vec<&str> = node
            .deps()
            .into_iter()
            .filter(|d| !self.values.contains_key(*d))
            .collect();
        if !missing.is_empty() {
            return Some(self.not_started(&missing));
        }
        match node {
            Node::Build(b) => {
                let job = build_job(b, &self.values);
                let ih = match b.expect {
                    Some(oh) => b.kind.ih(&oh),
                    None => job.recipe().encode_with_id::<Ih>().1,
                };
                self.ihs.insert(id.to_owned(), ih);
                self.lookups.push(Ready {
                    id: id.to_owned(),
                    job,
                    ih,
                    trace: b.trace,
                    expected: b.expect,
                    host: None,
                    fork: None,
                    checked: None,
                    remake: None,
                    store: b.store.clone(),
                });
            }
            Node::NixExpr { inputs, .. } | Node::Nix { inputs, .. } => {
                let resolved = inputs
                    .iter()
                    .map(|(name, r)| {
                        let input = ExprInput::from(resolve_ref(r, &self.values));
                        (name.clone(), input)
                    })
                    .collect();
                self.leaf_inputs.insert(id.to_owned(), resolved);
                self.leaves.push_back(id.to_owned());
            }
            _ => self.leaves.push_back(id.to_owned()),
        }
        None
    }

    /// A status carried over from the previous version (D-53): recorded, its dependents'
    /// counts lowered, nothing started (see [`Run::start`]).
    pub(super) fn settle(
        &mut self,
        id: &str,
        status: Status,
        value: Option<BTreeMap<String, Ref>>,
    ) {
        self.begun.insert(id.to_owned());
        if let Some(v) = value {
            self.values.insert(id.to_owned(), v);
        }
        self.statuses.insert(id.to_owned(), status);
        for d in self.dependents.get(id).into_iter().flatten() {
            *self
                .waiting
                .get_mut(d)
                .expect("dependents are in the order") -= 1;
        }
    }

    /// What `id` gives is known, though it isn't finished: its outputs are at a worker (D-211).
    /// The builds that wait for it and nothing else unknown, and that `go`, start.
    pub(super) fn known(
        &mut self,
        id: &str,
        value: BTreeMap<String, Ref>,
        go: impl Fn(&str) -> bool,
    ) {
        self.values.insert(id.to_owned(), value);
        for d in self.dependents.get(id).cloned().unwrap_or_default() {
            let node = &self.graph.nodes[&d];
            if matches!(node, Node::Build(_))
                && !self.begun.contains(&d)
                && !self.held.contains(&d)
                && node.deps().iter().all(|x| self.values.contains_key(*x))
                && go(&d)
            {
                let s = self.start(&d);
                debug_assert!(s.is_none(), "all it needs is known");
            }
        }
    }

    /// Record a finished node and start what waited for it.
    pub(super) fn finish(
        &mut self,
        id: String,
        status: Status,
        value: Option<BTreeMap<String, Ref>>,
        progress: &mut dyn FnMut(&str, &Status),
    ) {
        let mut work = vec![(id, status, value)];
        while let Some((id, status, value)) = work.pop() {
            progress(&id, &status);
            match value {
                Some(v) => self.values.insert(id.clone(), v),
                // It was known, but its outputs can't be had after all.
                None => self.values.remove(&id),
            };
            let dependents = self.dependents.get(&id).cloned().unwrap_or_default();
            self.statuses.insert(id, status);
            for d in dependents {
                let w = self
                    .waiting
                    .get_mut(&d)
                    .expect("dependents are in the order");
                *w -= 1;
                if *w == 0
                    && !self.begun.contains(&d)
                    && let Some(s) = self.start(&d)
                {
                    work.push((d, s, None));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{parse, topo_order};
    use xin_store::{Digest, Ingested, Oh};

    const GRAPH: &str = r#"{"xin":1,"nodes":{
        "a":{"kind":"ingest","drv":{"path":"a"}},
        "b":{"kind":"ingest","drv":{"path":"b"}},
        "c":{"kind":"build","drv":{"base":"a","inputs":{"x":"b"},"argv":["/bin/sh"]}},
        "d":{"kind":"build","drv":{"base":"c","argv":["/bin/sh"]}}
    }}"#;

    /// The graph's scheduler, its ready nodes started.
    fn sched() -> Sched {
        holding(&[])
    }

    /// …with externs in place of the jobs `held`.
    fn holding(held: &[&str]) -> Sched {
        let graph = Arc::new(parse(GRAPH).unwrap());
        let order = topo_order(&graph, None).unwrap();
        let needs = graph.needs(order.iter().map(String::as_str));
        let mut s = Sched::new(
            graph.clone(),
            &needs,
            held.iter().map(|h| (*h).to_owned()).collect(),
        );
        for id in &order {
            if s.waiting[id] == 0 {
                assert_eq!(s.start(id), None);
            }
        }
        s
    }

    fn ingested(name: &str) -> (Status, Option<BTreeMap<String, Ref>>) {
        let oh = Oh::new(Digest::of(name.as_bytes()));
        let value = [("out".to_owned(), Ref::Object(oh))].into();
        (
            Status::Ingested {
                oh,
                how: Ingested::Copied,
            },
            Some(value),
        )
    }

    #[test]
    fn a_build_is_looked_up_once_its_inputs_are_done() {
        let mut s = sched();
        assert_eq!(s.leaves, ["a", "b"]);
        let mut seen = vec![];
        let mut progress = |id: &str, _: &Status| seen.push(id.to_owned());
        let (st, v) = ingested("a");
        s.finish("a".into(), st, v, &mut progress);
        assert!(s.lookups.is_empty(), "c still waits for b");
        let (st, v) = ingested("b");
        s.finish("b".into(), st, v, &mut progress);
        let [c] = s.lookups.as_slice() else {
            panic!("c is ready")
        };
        assert_eq!(c.id, "c");
        assert_eq!(s.ihs["c"], c.ih);
        assert_eq!(seen, ["a", "b"]);
    }

    #[test]
    fn a_failure_skips_its_dependents_and_theirs() {
        let mut s = sched();
        let mut seen = vec![];
        let mut progress = |id: &str, st: &Status| seen.push((id.to_owned(), st.clone()));
        let failed = super::super::failed_status(None, "no");
        s.finish("a".into(), failed, None, &mut progress);
        let (st, v) = ingested("b");
        s.finish("b".into(), st, v, &mut progress);
        let skipped: Vec<(&str, &str)> = seen
            .iter()
            .filter_map(|(id, st)| match st {
                Status::Skipped { because } => Some((id.as_str(), because.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            skipped,
            [
                ("c", "its input a failed"),
                ("d", "its input c was skipped")
            ]
        );
        assert!(s.lookups.is_empty());
        assert_eq!(s.statuses.len(), 4);
    }

    #[test]
    fn behind_a_job_that_would_run_is_unknown_not_skipped() {
        // D-147: a dry run's miss gives no outputs; what needs it waits for it, through c.
        let mut s = sched();
        let mut seen = BTreeMap::new();
        let mut progress = |id: &str, st: &Status| {
            seen.insert(id.to_owned(), st.clone());
        };
        let would = Status::Planned {
            ih: None,
            what: super::super::Planned::Run,
        };
        s.finish("a".into(), would, None, &mut progress);
        let (st, v) = ingested("b");
        s.finish("b".into(), st, v, &mut progress);
        let behind = |id: &str| match &seen[id] {
            Status::Unknown { behind } => behind.iter().cloned().collect::<Vec<_>>(),
            s => panic!("{id}: {s:?}"),
        };
        assert_eq!(behind("c"), ["a"]);
        assert_eq!(behind("d"), ["a"]);
    }

    /// D-208: the job and what needs it are held, not wrong; an input that failed changes
    /// nothing for the job, but what needs that too is skipped.
    #[test]
    fn an_extern_holds_its_job_and_what_needs_it() {
        for a_fails in [false, true] {
            let mut s = holding(&["c"]);
            let mut seen = BTreeMap::new();
            let mut progress = |id: &str, st: &Status| {
                seen.insert(id.to_owned(), st.clone());
            };
            let (st, v) = match a_fails {
                true => (super::super::failed_status(None, "no"), None),
                false => ingested("a"),
            };
            s.finish("a".into(), st, v, &mut progress);
            let (st, v) = ingested("b");
            s.finish("b".into(), st, v, &mut progress);
            let held = Status::Held {
                by: ["c".to_owned()].into(),
            };
            assert_eq!((&seen["c"], &seen["d"]), (&held, &held));
            assert!(!held.ok() && !held.wrong());
            assert!(s.lookups.is_empty());
        }
        let mut s = sched();
        let held = Status::Held {
            by: ["a".to_owned()].into(),
        };
        s.statuses.insert("a".into(), held);
        s.statuses
            .insert("b".into(), super::super::failed_status(None, "no"));
        let Status::Skipped { because } = s.not_started(&["a", "b"]) else {
            panic!("b failed")
        };
        assert_eq!(because, "its inputs a is held, b failed");
    }

    /// D-197: what needs an impure job that waits is held by it, also behind a job a dry run
    /// would run; something that failed still skips it.
    #[test]
    fn what_needs_a_waiting_job_is_held() {
        let mut s = sched();
        let waiting = Status::Waiting {
            ih: Ih::new(Digest::of(b"r")),
            gone: None,
        };
        assert!(!waiting.ok() && !waiting.wrong());
        s.statuses.insert("a".into(), waiting);
        let planned = Status::Planned {
            ih: None,
            what: super::super::Planned::Run,
        };
        s.statuses.insert("b".into(), planned);
        let by_a = Status::Held {
            by: ["a".to_owned()].into(),
        };
        assert_eq!(s.not_started(&["a"]), by_a);
        assert_eq!(s.not_started(&["a", "b"]), by_a);
        s.statuses.insert("c".into(), by_a.clone());
        assert_eq!(s.not_started(&["b", "c"]), by_a);
        s.statuses
            .insert("b".into(), super::super::failed_status(None, "no"));
        let Status::Skipped { because } = s.not_started(&["a", "b"]) else {
            panic!("b failed")
        };
        assert_eq!(because, "its inputs a waits to be run, b failed");
    }

    #[test]
    fn why_skipped_names_two_inputs_at_most() {
        let mut s = sched();
        for id in ["a", "b", "c"] {
            s.statuses
                .insert(id.into(), super::super::failed_status(None, "no"));
        }
        s.statuses.insert(
            "d".into(),
            Status::Skipped {
                because: String::new(),
            },
        );
        assert_eq!(
            s.why_skipped(&["a", "b", "c", "d"]),
            "its inputs a, b and 1 more failed, d was skipped"
        );
    }

    /// A blocked input (D-22) is said to be blocked.
    #[test]
    fn a_blocked_input_is_named_as_such() {
        let mut s = sched();
        for (id, letter) in [("a", b"a"), ("b", b"b")] {
            let ih = xin_store::Ih::new(Digest::of(letter));
            s.statuses.insert(id.into(), Status::Blocked { ih });
        }
        let one = s.why_skipped(&["a"]);
        assert!(one.contains("its input a is blocked"), "{one}");
        let both = s.why_skipped(&["a", "b"]);
        assert!(both.contains("a and b are blocked"), "{both}");
    }
}
