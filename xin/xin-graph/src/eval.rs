//! Evaluating a graph (D-36): in dependency order, ingest and resolve the leaves, then
//! for each build node compute its IH and either use the existing realisation (cache
//! hit) or build it. A failure stops the node's dependents, not its siblings.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use xin_sandbox::{BuildJob, Hints, How, Input, Limits, NixSpec, Ref, Status as BuildStatus, Supervisor};
use xin_store::{AttachedHit, ClaimOutcome, Forbidden, HashKind, Id, Ingested, LockError, LockFile, NixPath, Store, StoreError};

use crate::format::{BuildNode, FormatError, Graph, InputExpr, Node, RefExpr, topo_order};

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error(transparent)]
    Format(#[from] FormatError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What happened to one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ingested { oh: Id, how: Ingested },
    Resolved { path: NixPath, how: How },
    /// `from`: the attached store it was glued in from (D-42).
    Fetched { oh: Id, ih: Id, how: xin_sandbox::fetch::How, pin: String, from: Option<String> },
    /// A realisation existed and all its outputs are present; `from` names the attached
    /// store it was found in (its outputs are glued into the project store, D-42).
    Cached { ih: Id, outputs: BTreeMap<String, Id>, from: Option<String> },
    /// `into`: the attached store the outputs were placed into (D-43).
    Built { ih: Id, outputs: BTreeMap<String, Id>, claim: ClaimOutcome, wall: Duration, into: Option<String> },
    /// Copied into the store the graph wants it in (`xin store locations makeitso`, D-45):
    /// `from` where the project had it, `into` where it is now (`None`: the project store).
    Placed { ih: Id, outputs: BTreeMap<String, Id>, from: Option<String>, into: Option<String> },
    Failed { why: String, ih: Option<Id>, record: Option<String>, kept: Option<String> },
    /// The IH has conflicting realisations (D-4); dependents must not run (D-22).
    Blocked { ih: Id },
    /// A dependency did not succeed.
    Skipped { because: String },
}

impl Status {
    pub fn ok(&self) -> bool {
        matches!(
            self,
            Status::Ingested { .. }
                | Status::Fetched { .. }
                | Status::Resolved { .. }
                | Status::Cached { .. }
                | Status::Built { .. }
                | Status::Placed { .. }
        )
    }

    /// The store a successful job's outputs are in: an attached one by name, or `None` for
    /// the project store (D-42, D-43). Recorded in snapshots.
    pub fn store(&self) -> Option<&str> {
        match self {
            Status::Ingested { how: xin_store::Ingested::Glued { from }, .. } => Some(from),
            Status::Fetched { from, .. } | Status::Cached { from, .. } => from.as_deref(),
            Status::Built { into, .. } | Status::Placed { into, .. } => into.as_deref(),
            _ => None,
        }
    }

    /// The word recorded in snapshots and shown by `xin history`.
    pub fn state(&self) -> &'static str {
        match self {
            Status::Ingested { .. } => "ingested",
            Status::Fetched { .. } => "fetched",
            Status::Resolved { .. } => "resolved",
            Status::Cached { .. } => "cached",
            Status::Built { .. } => "built",
            Status::Placed { .. } => "placed",
            Status::Failed { .. } => "failed",
            Status::Blocked { .. } => "blocked",
            Status::Skipped { .. } => "skipped",
        }
    }
}

pub struct Evaluation {
    /// In evaluation order.
    pub nodes: Vec<(String, Status)>,
}

impl Evaluation {
    pub fn ok(&self) -> bool {
        self.nodes.iter().all(|(_, s)| s.ok())
    }
}

pub struct Context<'a> {
    pub store: &'a Store,
    pub sup: &'a Supervisor,
    /// Project root: relative ingest paths and flakes are resolved against it, and it
    /// must not appear in outputs.
    pub root: &'a Path,
    pub lock: &'a Path,
    /// Other stores, by name, in lookup order after `store` (D-12, D-42).
    pub attached: &'a [(String, Store)],
}

/// Evaluate `targets` (all nodes if empty) and what they need. The lock file is saved
/// afterwards, also when nodes failed. `progress` is called after each node.
pub fn evaluate(
    cx: &Context,
    graph: &Graph,
    targets: &[String],
    progress: &mut dyn FnMut(&str, &Status),
) -> Result<Evaluation, EvalError> {
    let order = topo_order(graph, (!targets.is_empty()).then_some(targets))?;
    let mut lock = LockFile::load(cx.lock)?;
    let forbidden = forbidden(cx.root);
    let mut values: HashMap<String, BTreeMap<String, Ref>> = HashMap::new();
    let mut nodes = Vec::new();
    let mut result = Ok(());
    for id in order {
        let node = &graph.nodes[&id];
        let failed_dep = node.deps().into_iter().find(|d| !values.contains_key(*d));
        let status = match failed_dep {
            Some(d) => Status::Skipped {
                because: format!("{d} did not succeed"),
            },
            None => match eval_node(cx, &mut lock, &forbidden, &values, &id, node) {
                Ok((status, value)) => {
                    if let Some(v) = value {
                        values.insert(id.clone(), v);
                    }
                    status
                }
                // Store errors are not the job's fault: stop.
                Err(e) => {
                    result = Err(e);
                    break;
                }
            },
        };
        progress(&id, &status);
        nodes.push((id, status));
    }
    lock.save()?;
    result.map(|()| Evaluation { nodes })
}

type NodeResult = Result<(Status, Option<BTreeMap<String, Ref>>), EvalError>;

fn out(r: Ref) -> Option<BTreeMap<String, Ref>> {
    Some([("out".to_owned(), r)].into())
}

fn failed(why: impl Into<String>) -> NodeResult {
    failed_ih(None, why)
}

fn failed_ih(ih: Option<Id>, why: impl Into<String>) -> NodeResult {
    Ok((
        Status::Failed {
            why: why.into(),
            ih,
            record: None,
            kept: None,
        },
        None,
    ))
}

fn eval_node(
    cx: &Context,
    lock: &mut LockFile,
    forbidden: &[Forbidden],
    values: &HashMap<String, BTreeMap<String, Ref>>,
    id: &str,
    node: &Node,
) -> NodeResult {
    match node {
        Node::Ingest { path } => {
            let p = cx.root.join(path);
            if !p.exists() {
                return failed(format!("{} does not exist", p.display()));
            }
            let (oh, how) = cx.store.ingest_from(&p, cx.attached)?;
            Ok((Status::Ingested { oh, how }, out(Ref::Object(oh))))
        }
        Node::Nix { flake, select } => {
            let spec = NixSpec {
                flake: flake.clone(),
                select: select.clone(),
                dir: Some(cx.root.to_owned()),
            };
            match xin_sandbox::resolve(cx.store, lock, &spec, Some(id)) {
                Ok(r) => match <[NixPath; 1]>::try_from(r.paths) {
                    Ok([path]) => Ok((Status::Resolved { path: path.clone(), how: r.how }, out(Ref::Nix(path)))),
                    Err(paths) => failed(format!(
                        "selects {} store paths; pick one output (e.g. `attr: \"pkg^bin\"`): {}",
                        paths.len(),
                        paths.iter().map(NixPath::as_str).collect::<Vec<_>>().join(" ")
                    )),
                },
                Err(xin_sandbox::NixError::Store(e)) => Err(e.into()),
                Err(e) => failed(e.to_string()),
            }
        }
        Node::Fetch(spec) => match xin_sandbox::fetch_from(cx.store, cx.attached, lock, spec, Some(id)) {
            Ok(f) => Ok((
                Status::Fetched {
                    oh: f.oh,
                    ih: f.ih,
                    how: f.how,
                    pin: f.pin,
                    from: f.from,
                },
                out(Ref::Object(f.oh)),
            )),
            Err(xin_sandbox::FetchError::Store(e)) => Err(e.into()),
            Err(e) => failed(e.to_string()),
        },
        Node::Build(b) => eval_build(cx, forbidden, values, id, b),
    }
}

fn eval_build(
    cx: &Context,
    forbidden: &[Forbidden],
    values: &HashMap<String, BTreeMap<String, Ref>>,
    id: &str,
    b: &BuildNode,
) -> NodeResult {
    let resolve = |r: &RefExpr| match r {
        RefExpr::Node { id, output } => values[id][output].clone(),
        RefExpr::Object(oh) => Ref::Object(*oh),
        RefExpr::Nix(p) => Ref::Nix(p.clone()),
    };
    let job = BuildJob {
        base: resolve(&b.base),
        argv: b.argv.clone(),
        env: b.env.clone(),
        inputs: b
            .inputs
            .iter()
            .map(|(name, i)| {
                let input = match i {
                    InputExpr::One(r) => Input::One(resolve(r)),
                    InputExpr::List(v) => Input::List(v.iter().map(resolve).collect()),
                    InputExpr::Labelled(m) => Input::Labelled(m.iter().map(|(k, r)| (k.clone(), resolve(r))).collect()),
                };
                (name.clone(), input)
            })
            .collect(),
        path: b.path.clone(),
        outputs: b.outputs.clone(),
        salt: b.salt.clone(),
    };
    let ih = job.recipe().encode_with_id(HashKind::Ih).1;

    // Cache hit: a realisation whose outputs are all present.
    if let Some(r) = cx.store.lookup(&ih)? {
        if r.conflicted {
            return Ok((Status::Blocked { ih }, None));
        }
        if r.outputs.keys().eq(job.outputs.iter()) && r.outputs.values().all(|oh| cx.store.available(oh)) {
            let value = r.outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
            return Ok((Status::Cached { ih, outputs: r.outputs, from: None }, Some(value)));
        }
    }
    // Then in the attached stores: glue a hit into the project store (D-42).
    match cx.store.lookup_attached(cx.attached, &ih, |o| o.keys().eq(job.outputs.iter()))? {
        AttachedHit::Glued { from, outputs } => {
            cx.store.put_recipe(&job.recipe())?;
            let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
            return Ok((Status::Cached { ih, outputs, from: Some(from) }, Some(value)));
        }
        AttachedHit::Blocked => return Ok((Status::Blocked { ih }, None)),
        AttachedHit::Miss => {}
    }

    // Placement (D-43): the outputs go to an attached store.
    let target = match &b.store {
        None => cx.store,
        Some(name) => match cx.attached.iter().find(|(n, _)| n == name) {
            Some((_, s)) if s.writable() => s,
            Some(_) => return failed_ih(Some(ih), format!("store {name} is read-only for us; can't place outputs there")),
            None => return failed_ih(Some(ih), format!("store {name} is not open (is it in the graph's `stores`?)")),
        },
    };
    let limits = match &b.resources.cpus {
        None => Limits {
            cpus: vec![],
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
        },
        Some(n) => {
            let allowed = allowed_cpus();
            if *n > allowed.len() {
                return failed_ih(Some(ih), format!("requests {n} cpus, but only {} are available", allowed.len()));
            }
            Limits {
                cpus: allowed[..*n].to_vec(),
                memory_bytes: b.resources.memory_bytes,
                pids: b.resources.pids,
            }
        }
    };
    let hints = Hints {
        job_id: Some(id.to_owned()),
        limits,
        walltime: b.resources.walltime,
        forbidden: forbidden.to_vec(),
    };
    let o = match xin_sandbox::run_build_into(cx.store, target, cx.sup, &job, &hints) {
        Ok(o) => o,
        Err(xin_sandbox::exec::ExecError::Store(e)) => return Err(e.into()),
        Err(e) => return failed_ih(Some(ih), e.to_string()),
    };
    Ok(match o.status {
        BuildStatus::Built { outputs, claim } => {
            let value = outputs.iter().map(|(k, oh)| (k.clone(), Ref::Object(*oh))).collect();
            (
                Status::Built {
                    ih: o.ih,
                    outputs,
                    claim,
                    wall: o.wall,
                    into: b.store.clone(),
                },
                Some(value),
            )
        }
        BuildStatus::Failed(f) => (
            Status::Failed {
                why: describe_failure(&f),
                ih: Some(o.ih),
                record: Some(o.record),
                kept: o.failed,
            },
            None,
        ),
    })
}

fn describe_failure(f: &xin_sandbox::Failure) -> String {
    use xin_sandbox::Failure::*;
    match f {
        Exit(c) => format!("exit code {c}"),
        Signal(s) => format!("killed by signal {s}"),
        OutOfMemory => "out of memory (raise resources.memory)".into(),
        Timeout => "walltime exceeded".into(),
        Commit(e) => e.clone(),
    }
}

/// Strings that must not appear in outputs, beyond what the executor adds (§5.2).
fn forbidden(root: &Path) -> Vec<Forbidden> {
    let mut f = vec![];
    let root: PathBuf = fs_err::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    if root.as_os_str().len() > 1 {
        f.push(Forbidden::new("project root", root.as_os_str().as_encoded_bytes().to_vec()));
    }
    if let Some(home) = std::env::var_os("HOME")
        && home.len() > 1
    {
        f.push(Forbidden::new("$HOME", home.as_encoded_bytes().to_vec()));
    }
    f
}

/// CPUs this process may run on, ascending.
fn allowed_cpus() -> Vec<usize> {
    // SAFETY: a zeroed cpu_set_t is valid, and we pass its exact size.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return (0..std::thread::available_parallelism().map_or(1, |n| n.get())).collect();
        }
        (0..libc::CPU_SETSIZE as usize).filter(|&c| libc::CPU_ISSET(c, &set)).collect()
    }
}
