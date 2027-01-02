//! What jobs are expected to use (D-46, D-53), learned from earlier runs: their memory
//! reservations, and the longest-remaining-path priorities of the queue.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use fs_err as fs;
use petgraph::Direction::Incoming;
use xin_store::{Store, Value};

use crate::format::{BuildNode, Graph, Needs, Node};

/// The memory reserved for a build that declares none and has no history (D-46).
const DEFAULT_RESERVATION: u64 = 1 << 30;

/// What earlier runs of a job used (H-3): its last run's, or its group's.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Learned {
    pub(super) memory_peak: Option<u64>,
    pub(super) wall_ms: Option<u64>,
    /// The size of its outputs (D-211).
    pub(super) output_bytes: Option<u64>,
}

/// Runs kept per group in `cache/estimates/` (D-53).
const GROUP_RUNS: usize = 32;

/// What jobs are expected to use (D-53): a job's own last run, else its group's runs
/// (`cache/estimates/`), which grow as members finish. A job's own is read only when it is
/// queued (D-171): most jobs of a large graph are cached and need none.
#[derive(Default)]
pub(super) struct Estimates {
    /// A job's own last run, `None` if it has none; absent if not read yet.
    jobs: HashMap<String, Option<Learned>>,
    groups: HashMap<String, VecDeque<Learned>>,
}

impl Estimates {
    /// A job's own last run if read ([`Self::load_job`]), else its group's.
    pub(super) fn get(&self, id: &str, group: &str) -> Option<Learned> {
        if let Some(Some(l)) = self.jobs.get(id) {
            return Some(*l);
        }
        self.group(group)
    }

    /// What the runs of `group` used: the biggest peak, the median time and size.
    fn group(&self, group: &str) -> Option<Learned> {
        let runs = self.groups.get(group).filter(|r| !r.is_empty())?;
        let median = |of: fn(&Learned) -> Option<u64>| {
            let mut all: Vec<u64> = runs.iter().filter_map(of).collect();
            all.sort_unstable();
            all.get(all.len() / 2).copied()
        };
        Some(Learned {
            // An OOM costs a run: the biggest; time: the median.
            memory_peak: runs.iter().filter_map(|l| l.memory_peak).max(),
            wall_ms: median(|l| l.wall_ms),
            output_bytes: median(|l| l.output_bytes),
        })
    }

    fn add(&mut self, group: &str, l: Learned) {
        let runs = self.groups.entry(group.to_owned()).or_default();
        runs.push_back(l);
        while runs.len() > GROUP_RUNS {
            runs.pop_front();
        }
    }

    /// Read job `id`'s own last run from the store's cache, once.
    pub(super) fn load_job(&mut self, store: &Store, id: &str) {
        if !self.jobs.contains_key(id) {
            let l = read_job_run(&job_path(store, id));
            self.jobs.insert(id.to_owned(), l);
        }
    }

    /// Keep what was read of jobs' own runs (for a new version: they are still true).
    pub(super) fn keep_jobs(&mut self, from: &mut Estimates) {
        self.jobs = std::mem::take(&mut from.jobs);
    }

    /// A member of `group` finished: remember it, here and in the store's cache.
    pub(super) fn record(&mut self, store: &Store, group: &str, job: &str, l: Learned) {
        self.add(group, l);
        self.jobs.insert(job.to_owned(), Some(l));
        // A cache: losing it costs estimates, nothing else.
        let _ = store.write_cache_entry(&job_path(store, job), &learned_value(job, l).pretty());
        let path = estimates_path(store, group);
        let mut runs = read_group_runs(&path);
        runs.push(learned_value(job, l));
        let skip = runs.len().saturating_sub(GROUP_RUNS);
        let v = Value::object([
            ("group", Value::str(group)),
            ("runs", Value::Array(runs.into_iter().skip(skip).collect())),
        ]);
        // A cache: losing it costs estimates, nothing else.
        let _ = store.write_cache_entry(&path, &v.pretty());
    }
}

fn estimates_path(store: &Store, group: &str) -> PathBuf {
    store.root().join("cache/estimates").join(format!(
        "{}.json",
        xin_store::Digest::of(group.as_bytes()).to_hex()
    ))
}

/// Where job `id`'s last run is kept (D-171).
fn job_path(store: &Store, id: &str) -> PathBuf {
    store.root().join("cache/job-estimates").join(format!(
        "{}.json",
        xin_store::Digest::of(id.as_bytes()).to_hex()
    ))
}

fn learned_value(job: &str, l: Learned) -> Value {
    let n = |n: Option<u64>| n.map_or(Value::Null, |n| Value::Int(n as i64));
    Value::object([
        ("job", Value::str(job)),
        ("memory_peak_bytes", n(l.memory_peak)),
        ("wall_ms", n(l.wall_ms)),
        ("output_bytes", n(l.output_bytes)),
    ])
}

fn learned(v: &Value) -> Learned {
    Learned {
        memory_peak: num(v, &["memory_peak_bytes"]),
        wall_ms: num(v, &["wall_ms"]),
        output_bytes: num(v, &["output_bytes"]),
    }
}

fn read_job_run(path: &Path) -> Option<Learned> {
    let v = Value::decode_lenient(&fs::read(path).ok()?).ok()?;
    Some(learned(&v))
}

fn read_group_runs(path: &Path) -> Vec<Value> {
    let Some(Value::Object(m)) = fs::read(path)
        .ok()
        .and_then(|b| Value::decode_lenient(&b).ok())
    else {
        return vec![];
    };
    match m.get("runs") {
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    }
}

fn num(v: &Value, path: &[&str]) -> Option<u64> {
    let mut v = v;
    for k in path {
        let Value::Object(m) = v else { return None };
        v = m.get(*k)?;
    }
    match v {
        Value::Int(n) if *n >= 0 => Some(*n as u64),
        _ => None,
    }
}

/// The estimates of the groups of the graph's builds, from the store's cache; a job's own
/// last run is read when it is queued ([`Estimates::load_job`], D-171).
pub(super) fn learn(store: &Store, graph: &Graph, order: &[String]) -> Estimates {
    let mut out = Estimates::default();
    let groups: BTreeSet<String> = order
        .iter()
        .filter_map(|id| match &graph.nodes[id] {
            Node::Build(b) => Some(b.group(id)),
            _ => None,
        })
        .collect();
    for group in groups {
        for run in read_group_runs(&estimates_path(store, &group)) {
            out.add(&group, learned(&run));
        }
    }
    out
}

/// The memory to reserve for a build (D-46): what it declares, else its (or its group's,
/// D-53) last peak plus a quarter, else [`DEFAULT_RESERVATION`]. Only a declared amount is
/// also a limit.
pub(super) fn reservation(b: &BuildNode, learned: Option<Learned>) -> u64 {
    known_memory(b, learned).unwrap_or(DEFAULT_RESERVATION)
}

/// The same, unless it is only a guess.
pub(super) fn known_memory(b: &BuildNode, learned: Option<Learned>) -> Option<u64> {
    let declared = b.resources.memory_bytes;
    declared.or_else(|| learned?.memory_peak.map(|p| p + p / 4))
}

/// Per node: the expected time from its start to the end of the longest chain of
/// dependents (each build counts its estimated wall time, [`own_wall`]); and per build, its
/// own share of that.
pub(super) fn critical_paths(
    graph: &Graph,
    needs: &Needs,
    order: &[String],
    learned: &Estimates,
) -> (HashMap<String, u64>, HashMap<String, u64>) {
    let mut out: HashMap<String, u64> = HashMap::new();
    let mut owns = HashMap::new();
    for id in order.iter().rev() {
        let own = match &graph.nodes[id] {
            Node::Build(b) => {
                let own = own_wall(learned.get(id, &b.group(id)));
                owns.insert(id.clone(), own);
                own
            }
            _ => own_wall(None),
        };
        let after = needs
            .neighbors_directed(id, Incoming)
            .map(|d| out[d])
            .max()
            .unwrap_or(0);
        out.insert(id.clone(), own + after);
    }
    (out, owns)
}

/// A build's own share of a critical path: its estimated wall time, at least 1 ms.
pub(super) fn own_wall(learned: Option<Learned>) -> u64 {
    learned.and_then(|l| l.wall_ms).unwrap_or(0).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_fall_back_to_the_group() {
        let mut e = Estimates::default();
        let l = |m: u64, w: u64| Learned {
            memory_peak: Some(m),
            wall_ms: Some(w),
            ..Learned::default()
        };
        assert!(e.get("a/1", "a/*").is_none());
        e.add("a/*", l(100, 10));
        e.add("a/*", l(300, 30));
        e.add("a/*", l(200, 1000));
        // The biggest peak, the median time.
        let g = e.get("a/9", "a/*").unwrap();
        assert_eq!((g.memory_peak, g.wall_ms), (Some(300), Some(30)));
        // A job's own history comes first.
        e.jobs.insert("a/1".into(), Some(l(5, 5)));
        assert_eq!(e.get("a/1", "a/*").unwrap().memory_peak, Some(5));
        for i in 0..GROUP_RUNS {
            e.add("a/*", l(1, i as u64));
        }
        assert_eq!(
            e.get("a/9", "a/*").unwrap().memory_peak,
            Some(1),
            "only the last runs count"
        );
    }

    #[test]
    fn a_jobs_own_run_is_read_when_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let l = |m: u64, w: u64| Learned {
            memory_peak: Some(m),
            wall_ms: Some(w),
            ..Learned::default()
        };
        let mut e = Estimates::default();
        e.record(&store, "a/*", "a/1", l(100, 10));
        e.record(&store, "a/*", "a/2", l(300, 30));
        // A later evaluation: the group's runs from the start, the job's own once loaded.
        let mut e = Estimates::default();
        for run in read_group_runs(&estimates_path(&store, "a/*")) {
            e.add("a/*", learned(&run));
        }
        assert_eq!(e.get("a/1", "a/*").unwrap().memory_peak, Some(300));
        e.load_job(&store, "a/1");
        let own = e.get("a/1", "a/*").unwrap();
        assert_eq!((own.memory_peak, own.wall_ms), (Some(100), Some(10)));
        // A job that never ran: its group's.
        e.load_job(&store, "a/3");
        assert_eq!(e.get("a/3", "a/*").unwrap().memory_peak, Some(300));
    }

    const GRAPH: &str = r#"{"xin":1,"nodes":{
        "src":{"kind":"ingest","drv":{"path":"src"}},
        "long":{"kind":"build","drv":{"base":"src","argv":["/bin/sh"]}},
        "short":{"kind":"build","drv":{"base":"src","argv":["/bin/true"]}},
        "end":{"kind":"build","drv":{"base":"long","inputs":{"s":"short"},"argv":["/bin/sh"]},
               "meta":{"resources":{"memory":"2M"}}}
    }}"#;

    #[test]
    fn a_reservation_is_declared_or_learned_or_the_default() {
        let graph = crate::format::parse(GRAPH).unwrap();
        let build = |id: &str| match &graph.nodes[id] {
            Node::Build(b) => b,
            _ => panic!("{id}"),
        };
        let used = |m: Option<u64>| {
            Some(Learned {
                memory_peak: m,
                wall_ms: Some(1),
                ..Learned::default()
            })
        };
        assert_eq!(reservation(build("end"), used(Some(100))), 2 << 20);
        assert_eq!(reservation(build("long"), used(Some(100))), 125);
        assert_eq!(reservation(build("long"), used(None)), 1 << 30);
        assert_eq!(reservation(build("long"), None), 1 << 30);
        assert_eq!(known_memory(build("long"), None), None);
    }

    /// D-53: what the longest chain of dependents takes decides who goes first.
    #[test]
    fn priorities_are_critical_paths_from_earlier_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let graph = crate::format::parse(GRAPH).unwrap();
        let order = crate::format::topo_order(&graph, None).unwrap();
        let needs = graph.needs(order.iter().map(String::as_str));
        let paths = |e: &Estimates| {
            let (p, own) = critical_paths(&graph, &needs, &order, e);
            (["src", "long", "short", "end"].map(|id| p[id]), own)
        };
        // Nothing known: a millisecond each.
        assert_eq!(paths(&learn(&store, &graph, &order)).0, [3, 2, 2, 1]);
        let mut e = Estimates::default();
        for (id, wall_ms) in [("long", 500), ("short", 20), ("end", 7)] {
            let Node::Build(b) = &graph.nodes[id] else {
                panic!("{id}")
            };
            let l = Learned {
                memory_peak: None,
                wall_ms: Some(wall_ms),
                ..Learned::default()
            };
            e.record(&store, &b.group(id), id, l);
        }
        let (p, own) = paths(&learn(&store, &graph, &order));
        assert_eq!(p, [508, 507, 27, 7]);
        assert_eq!((own["long"], own["short"], own.len()), (500, 20, 3));
        // A new version knows what was read of the jobs' own runs.
        let mut next = Estimates::default();
        next.keep_jobs(&mut e);
        assert_eq!(next.get("long", "none").unwrap().wall_ms, Some(500));
    }

    #[test]
    fn a_group_keeps_its_latest_runs() {
        let mut e = Estimates::default();
        let l = |m: u64| Learned {
            memory_peak: Some(m),
            wall_ms: None,
            ..Learned::default()
        };
        e.add("g", l(1000));
        for _ in 1..GROUP_RUNS {
            e.add("g", l(1));
        }
        assert_eq!(e.get("x", "g").unwrap().memory_peak, Some(1000));
        e.add("g", l(1));
        assert_eq!(e.get("x", "g").unwrap().memory_peak, Some(1));
    }

    #[test]
    fn a_broken_estimate_is_none() {
        let v = Value::object([("a", Value::Int(-1)), ("b", Value::Int(0))]);
        assert_eq!(num(&v, &["a"]), None);
        assert_eq!(num(&v, &["b"]), Some(0));
        assert_eq!(num(&v, &["c"]), None);
    }
}
