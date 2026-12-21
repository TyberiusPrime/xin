//! Where jobs' results are, and getting them where the graph wants them (D-45).
//!
//! A build or fetch node's `meta.store` says where its outputs belong (D-43): one of the graph's
//! `stores`, or the project store. Placement applies when a job is built; a result built
//! or found elsewhere stays there. `verify` lists jobs whose latest result isn't held and
//! claimed by their wanted store; `make_it_so` copies it there (up, down or across), and
//! with `remove` drops the other copies.

use std::collections::{BTreeMap, BTreeSet};

use xin_sandbox::place::{PlaceError, copy_result};
use xin_store::{GcOptions, GcReport, Ih, Oh, Pass, Passed, Report, Store, StoreError, Value};

use crate::eval::Status;
use crate::format::{Graph, Node};

#[derive(Debug, thiserror::Error)]
pub enum LocationError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error("{job}: {source}")]
    Place {
        job: String,
        source: Passed<PlaceError>,
    },
}

type Result<T, E = Report<LocationError>> = std::result::Result<T, E>;

/// A store of the project by name; `None` is the project store.
pub type StoreName = Option<String>;

/// Where one job's latest result is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobLocation {
    pub job: String,
    pub ih: Ih,
    pub outputs: BTreeMap<String, Oh>,
    /// Where the graph wants it (`meta.store`).
    pub wanted: StoreName,
    /// The stores that hold every output as a real object.
    pub holders: Vec<StoreName>,
    /// The stores with a realisation of `ih` to exactly these outputs.
    pub claimed: Vec<StoreName>,
    /// Where the project store gets the outputs from: itself (`None`) or the store its glue
    /// stubs point into.
    pub used_from: StoreName,
    /// Some output is neither in the project store nor reachable through a stub.
    pub missing: bool,
}

impl JobLocation {
    /// Held and claimed by its wanted store.
    pub fn placed(&self) -> bool {
        self.holders.contains(&self.wanted) && self.claimed.contains(&self.wanted)
    }

    /// Other stores that hold it too.
    pub fn extra(&self) -> Vec<&StoreName> {
        self.holders.iter().filter(|h| **h != self.wanted).collect()
    }
}

/// A job's result: its IH and outputs.
pub type JobResult = (Ih, BTreeMap<String, Oh>);

/// The latest result of each job: from the newest snapshot entry with an IH and outputs.
pub fn latest_results(project: &Store) -> Result<BTreeMap<String, JobResult>> {
    let mut out = BTreeMap::new();
    for e in project.history().pass()?.iter().rev() {
        let Ok(Value::Object(snap)) = project.snapshot(&e.snap) else {
            continue;
        };
        let Some(Value::Object(jobs)) = snap.get("jobs") else {
            continue;
        };
        for (job, entry) in jobs {
            if out.contains_key(job) {
                continue;
            }
            let Value::Object(entry) = entry else {
                continue;
            };
            let (Some(Value::Str(ih)), Some(Value::Object(outs))) =
                (entry.get("ih"), entry.get("outputs"))
            else {
                continue;
            };
            let Ok(ih) = Ih::parse(ih) else {
                continue;
            };
            let outputs: Option<BTreeMap<String, Oh>> = outs
                .iter()
                .map(|(k, v)| match v {
                    Value::Str(s) => Oh::parse(s).ok().map(|id| (k.clone(), id)),
                    _ => None,
                })
                .collect();
            if let Some(outputs) = outputs {
                out.insert(job.clone(), (ih, outputs));
            }
        }
    }
    Ok(out)
}

fn store_of<'a>(
    project: &'a Store,
    stores: &'a [(String, Store)],
    name: &StoreName,
) -> Option<&'a Store> {
    match name {
        None => Some(project),
        Some(n) => stores.iter().find(|(s, _)| s == n).map(|(_, s)| s),
    }
}

/// The locations of the graph's build and fetch jobs that have been made (or found) before.
pub fn locations(
    project: &Store,
    stores: &[(String, Store)],
    graph: &Graph,
) -> Result<Vec<JobLocation>> {
    let latest = latest_results(project)?;
    let roots: Vec<(StoreName, std::path::PathBuf)> = stores
        .iter()
        .filter_map(|(n, s)| {
            fs_err::canonicalize(s.root())
                .ok()
                .map(|r| (Some(n.clone()), r))
        })
        .collect();
    let mut out = Vec::new();
    for (job, node) in &graph.nodes {
        if !matches!(node, Node::Build(_) | Node::Fetch { .. }) {
            continue;
        }
        let Some((ih, outputs)) = latest.get(job) else {
            continue;
        };
        let all = |s: &Store| outputs.values().all(|o| s.has_object(o));
        let mut holders = Vec::new();
        let mut claimed = Vec::new();
        let named = std::iter::once((None, project))
            .chain(stores.iter().map(|(n, s)| (Some(n.clone()), s)));
        for (name, s) in named {
            if all(s) {
                holders.push(name.clone());
            }
            if s.lookup(ih).pass()?.is_some_and(|r| r.outputs == *outputs) {
                claimed.push(name);
            }
        }
        // The project's view: real objects, or stubs into one of its stores.
        let mut used_from = None;
        let mut missing = false;
        for o in outputs.values() {
            if project.has_object(o) {
                continue;
            }
            match fs_err::canonicalize(project.object_path(o)) {
                Ok(target) => match roots.iter().find(|(_, r)| target.starts_with(r)) {
                    Some((n, _)) => used_from = n.clone(),
                    None => missing = true,
                },
                Err(_) => missing = true,
            }
        }
        out.push(JobLocation {
            job: job.clone(),
            ih: *ih,
            outputs: outputs.clone(),
            wanted: node.placed().map(str::to_owned),
            holders,
            claimed,
            used_from,
            missing,
        });
    }
    Ok(out)
}

/// The outputs the project wants kept in store `name` although it may have its own copy:
/// those of jobs placed there whose latest result it holds (for its root there, D-42). Not
/// those of ephemeral jobs: nothing keeps them (D-115), so that store's GC collects them.
pub fn wanted_in(project: &Store, graph: &Graph, name: &str) -> Result<BTreeSet<Oh>> {
    let latest = latest_results(project)?;
    let ephemeral = graph.ephemeral_jobs();
    Ok(graph
        .nodes
        .iter()
        .filter(|(job, n)| n.placed() == Some(name) && !ephemeral.contains(job))
        .filter_map(|(job, _)| latest.get(job))
        .flat_map(|(_, outs)| outs.values().copied())
        .collect())
}

/// What [`make_it_so`] did.
#[derive(Debug, Default)]
pub struct MadeSo {
    /// Per moved job: [`Status::Placed`], for the snapshot.
    pub placed: Vec<(String, Status)>,
    /// Jobs that can't be placed: (job, why).
    pub skipped: Vec<(String, String)>,
    /// With `remove`: per store, its targeted GC (what it deleted, or why not).
    pub removed: Vec<(StoreName, std::result::Result<GcReport, String>)>,
    /// Project outputs replaced by stubs into their wanted store (with `remove`).
    pub unglued_local: usize,
}

/// Copy every misplaced job's latest result into its wanted store and claim it there,
/// logged (D-45). The project then uses that copy: stubs into it are made to point there,
/// and a copy down replaces stubs with real objects. With `remove`, the other copies go:
/// the project's own copy of something placed elsewhere becomes a stub (this needs the
/// project store to ourselves), and the other stores run a GC limited to these outputs,
/// which deletes only what no other project and no running process needs.
pub fn make_it_so(
    project: &Store,
    stores: &[(String, Store)],
    graph: &Graph,
    remove: bool,
) -> Result<MadeSo> {
    let _lock = if remove {
        Some(project.lock_exclusive().pass()?)
    } else {
        None
    };
    let mut done = MadeSo::default();
    let mut elsewhere: BTreeMap<StoreName, BTreeSet<Oh>> = BTreeMap::new();
    for loc in locations(project, stores, graph)? {
        let Some(to) = store_of(project, stores, &loc.wanted) else {
            done.skipped
                .push((loc.job.clone(), "its store is not open".into()));
            continue;
        };
        if loc.missing {
            done.skipped.push((
                loc.job.clone(),
                "its outputs are gone (collected?); build it again".into(),
            ));
            continue;
        }
        if !to.writable() {
            done.skipped
                .push((loc.job.clone(), "its store is read-only for us".into()));
            continue;
        }
        let moved = !loc.placed();
        if moved {
            copy_result(
                project,
                to,
                &loc.ih,
                &loc.outputs,
                Some(&loc.job),
                loc.used_from.as_deref(),
                loc.wanted.as_deref(),
            )
            .map_err(|e| {
                let place = LocationError::Place {
                    job: loc.job.clone(),
                    source: Passed::new(e.to_string()),
                };
                e.change_context(place)
            })?;
        }
        // The project uses the wanted copy.
        for o in loc.outputs.values() {
            let stub_elsewhere = project.is_glue(o) && loc.wanted.is_some();
            let local_copy = project.has_object(o) && loc.wanted.is_some() && remove;
            if !(stub_elsewhere || local_copy) {
                continue;
            }
            let changed = project.replace_with_glue(o, to).pass()?;
            done.unglued_local += usize::from(changed && local_copy);
        }
        if remove {
            for h in loc.extra() {
                if h.is_some() {
                    elsewhere
                        .entry(h.clone())
                        .or_default()
                        .extend(loc.outputs.values().copied());
                }
            }
        }
        if moved {
            let status = Status::Placed {
                ih: loc.ih,
                outputs: loc.outputs.clone(),
                from: loc.used_from.clone(),
                into: loc.wanted.clone(),
            };
            done.placed.push((loc.job.clone(), status));
        }
    }
    for (name, only) in elsewhere {
        let Some(s) = store_of(project, stores, &name) else {
            continue;
        };
        if !s.writable() {
            done.removed.push((name, Err("read-only for us".into())));
            continue;
        }
        // Our root there must not keep them: refresh it first.
        if let Some(n) = &name
            && let Some(root) = project_root_path(project)
        {
            project
                .refresh_root_in(s, &root, &wanted_in(project, graph, n)?)
                .pass()?;
        }
        let r = s.gc(&GcOptions {
            only: Some(only),
            ..Default::default()
        });
        done.removed.push((name, r.map_err(|e| e.to_string())));
    }
    Ok(done)
}

/// `<project>` for a project store at `<project>/.xin/store` (a clone's, D-68: the clone).
fn project_root_path(project: &Store) -> Option<std::path::PathBuf> {
    crate::results::project_root(project.root())
}
