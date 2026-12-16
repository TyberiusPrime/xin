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

/// What earlier runs of a job used (H-3), from the execution record of its latest result.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Learned {
    pub(super) memory_peak: Option<u64>,
    pub(super) wall_ms: Option<u64>,
}

/// Runs kept per group in `cache/estimates/` (D-53).
const GROUP_RUNS: usize = 32;

/// What jobs are expected to use (D-53): a job's own last run, else its group's runs (the
/// graph's other members with history, and `cache/estimates/`), which grow as members finish.
#[derive(Default)]
pub(super) struct Estimates {
    jobs: HashMap<String, Learned>,
    groups: HashMap<String, VecDeque<Learned>>,
}

impl Estimates {
    pub(super) fn get(&self, id: &str, group: &str) -> Option<Learned> {
        if let Some(l) = self.jobs.get(id) {
            return Some(*l);
        }
        let runs = self.groups.get(group).filter(|r| !r.is_empty())?;
        let mut walls: Vec<u64> = runs.iter().filter_map(|l| l.wall_ms).collect();
        walls.sort_unstable();
        Some(Learned {
            // An OOM costs a run: the biggest; time: the median.
            memory_peak: runs.iter().filter_map(|l| l.memory_peak).max(),
            wall_ms: walls.get(walls.len() / 2).copied(),
        })
    }

    fn add(&mut self, group: &str, l: Learned) {
        let runs = self.groups.entry(group.to_owned()).or_default();
        runs.push_back(l);
        while runs.len() > GROUP_RUNS {
            runs.pop_front();
        }
    }

    /// A member of `group` finished: remember it, here and in the store's cache.
    pub(super) fn record(&mut self, store: &Store, group: &str, job: &str, l: Learned) {
        self.add(group, l);
        let path = estimates_path(store, group);
        let mut runs = read_group_runs(&path);
        runs.push(Value::object([
            ("job", Value::str(job)),
            (
                "memory_peak_bytes",
                l.memory_peak.map_or(Value::Null, |n| Value::Int(n as i64)),
            ),
            (
                "wall_ms",
                l.wall_ms.map_or(Value::Null, |n| Value::Int(n as i64)),
            ),
        ]));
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

pub(super) fn learn(store: &Store, graph: &Graph, order: &[String]) -> Estimates {
    let mut out = Estimates::default();
    let latest = crate::locations::latest_results(store).unwrap_or_default();
    let mut groups = BTreeSet::new();
    for id in order {
        let Node::Build(b) = &graph.nodes[id] else {
            continue;
        };
        let group = b.group(id);
        groups.insert(group.clone());
        let Some((ih, _)) = latest.get(id) else {
            continue;
        };
        let Ok(records) = store.exec_records(ih) else {
            continue;
        };
        // The newest record of a run (copies, D-45, have no usage).
        let Some(rec) = records
            .iter()
            .rev()
            .map(|(_, r)| r)
            .find(|r| num(r, &["resources", "used", "memory_peak_bytes"]).is_some())
        else {
            continue;
        };
        let l = Learned {
            memory_peak: num(rec, &["resources", "used", "memory_peak_bytes"]),
            wall_ms: num(rec, &["wall_ms"]),
        };
        out.jobs.insert(id.clone(), l);
        out.add(&group, l);
    }
    for group in groups {
        for run in read_group_runs(&estimates_path(store, &group)) {
            out.add(
                &group,
                Learned {
                    memory_peak: num(&run, &["memory_peak_bytes"]),
                    wall_ms: num(&run, &["wall_ms"]),
                },
            );
        }
    }
    out
}

/// The memory to reserve for a build (D-46): what it declares, else its (or its group's,
/// D-53) last peak plus a quarter, else [`DEFAULT_RESERVATION`]. Only a declared amount is
/// also a limit.
pub(super) fn reservation(b: &BuildNode, learned: Option<Learned>) -> u64 {
    b.resources
        .memory_bytes
        .or_else(|| learned?.memory_peak.map(|p| p + p / 4))
        .unwrap_or(DEFAULT_RESERVATION)
}

/// Per node: the expected time from its start to the end of the longest chain of
/// dependents (each build counts its last wall time, at least 1 ms).
pub(super) fn critical_paths(
    graph: &Graph,
    needs: &Needs,
    order: &[String],
    learned: &Estimates,
) -> HashMap<String, u64> {
    let mut out: HashMap<String, u64> = HashMap::new();
    for id in order.iter().rev() {
        let own = match &graph.nodes[id] {
            Node::Build(b) => learned.get(id, &b.group(id)).and_then(|l| l.wall_ms),
            _ => None,
        };
        let own = own.unwrap_or(0).max(1);
        let after = needs
            .neighbors_directed(id, Incoming)
            .map(|d| out[d])
            .max()
            .unwrap_or(0);
        out.insert(id.clone(), own + after);
    }
    out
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
        };
        assert!(e.get("a/1", "a/*").is_none());
        e.add("a/*", l(100, 10));
        e.add("a/*", l(300, 30));
        e.add("a/*", l(200, 1000));
        // The biggest peak, the median time.
        let g = e.get("a/9", "a/*").unwrap();
        assert_eq!((g.memory_peak, g.wall_ms), (Some(300), Some(30)));
        // A job's own history comes first.
        e.jobs.insert("a/1".into(), l(5, 5));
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
}
