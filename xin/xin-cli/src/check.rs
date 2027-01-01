//! `xin check` (D-93): run jobs again and compare their outputs with their result. A
//! difference is a conflict (D-4, D-22): the jobs that use it wait until the job is made
//! deterministic. Which jobs, in which order: those reproduced least first, one per group
//! before the rest of it. `xin check report` says how far a tree is checked; which files differ is
//! `xin job diff --conflict`'s (D-166).

use crate::err;
use crate::error::{Context, Wrap};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use fs_err as fs;
use petgraph::visit::{Dfs, Walker};
use xin_graph::{BuildNode, Cpus, Graph, Needs, Node, Status};
use xin_sandbox::JobKind;
use xin_sandbox::cpu::{self, Level, Model, Shown};
use xin_store::{ClaimOutcome, Ih, Oh, Pass, Snap, SourceKind, Store, Value, passed, source_ih};

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;

use crate::context::{Ctx, project_of};
use crate::format::{outs, plural, short, snap8, status};
use crate::snapshot::{jobs, parse_id, resolve_given};
use crate::util::{parse_duration, parse_memory, supervisor};
use crate::{Res, complete, interrupt, keys, statusbar, style};

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct CheckArgs {
    #[command(subcommand)]
    cmd: Option<CheckCmd>,
    /// Exports, job ids or globs (quoted: `'align/*'`): their jobs, not what they need (that
    /// too with `--deps`). Default: every job of the build.
    #[arg(add = ArgValueCompleter::new(complete::jobs))]
    targets: Vec<String>,
    /// Check the jobs the targets need too, as `build` would build them.
    #[arg(long)]
    deps: bool,
    /// Check this build: `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix [default: the
    /// latest with a result].
    #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
    snap: Option<String>,
    /// How many times each result must have been reproduced.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    times: u64,
    /// Run with another CPU count than the run compared with (half, or 2 instead of 1): a
    /// result that depends on it differs.
    #[arg(long)]
    vary_cores: bool,
    /// Run as on another CPU [default: this one without its newest features, one x86-64 level
    /// down]. Finds results whose last bits depend on the CPU, as those of numpy, BLAS and the
    /// C math library do. Jobs that name their CPU (`cpu=`) keep it. Needs a CPU with
    /// `cpuid_fault` in the flags of `/proc/cpuinfo`.
    // D-209. `Some(None)`: without a CPU.
    #[arg(long, value_enum, value_name = "CPU", num_args = 0..=1, require_equals = true)]
    vary_cpu: Option<Option<ShownCpu>>,
    /// Run jobs with a prelude without their fork host.
    #[arg(long)]
    cold: bool,
    /// Check at most this many jobs of each group (the least checked, the cheapest).
    #[arg(long, value_name = "K")]
    per_group: Option<usize>,
    /// Start no job after this long, e.g. `90m`, `2h` (or `500ms`); what isn't started stays
    /// unchecked.
    #[arg(long, value_parser = parse_duration)]
    budget: Option<std::time::Duration>,
    /// Leave out the jobs this glob or job id matches (repeatable). It is written into the
    /// check's record.
    #[arg(add = ArgValueCompleter::new(complete::jobs), long, value_name = "GLOB")]
    skip: Vec<String>,
    #[command(flatten)]
    kinds: KindArgs,
    /// Use at most this many CPUs for builds (default: all this process may use).
    #[arg(short = 'j', long)]
    cores: Option<usize>,
    /// Reserve at most this much memory for builds, e.g. `16G`.
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
}

/// A CPU a job can be shown (`--vary-cpu`).
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum ShownCpu {
    /// This CPU without AVX, AVX2, FMA and what came later
    #[value(name = "x86-64-v2")]
    V2,
    /// This CPU without AVX-512, AVX-VNNI, AMX
    #[value(name = "x86-64-v3")]
    V3,
    /// An Intel CPU of 2008 (x86-64-v2)
    Nehalem,
    /// An Intel CPU of 2013 (x86-64-v3)
    Haswell,
    /// An AMD CPU of 2020 (x86-64-v3)
    Zen3,
}

/// The CPU jobs are shown: the one asked for, or this one, of level `host`, at the highest
/// level below.
fn shown_cpu(asked: Option<ShownCpu>, host: Option<Level>) -> Result<Shown, String> {
    let host = host.ok_or("--vary-cpu knows x86-64 CPUs only")?;
    let level = match asked {
        Some(ShownCpu::Nehalem) => return Ok(Shown::Model(Model::Nehalem)),
        Some(ShownCpu::Haswell) => return Ok(Shown::Model(Model::Haswell)),
        Some(ShownCpu::Zen3) => return Ok(Shown::Model(Model::Zen3)),
        Some(ShownCpu::V2) => Some(Level::V2),
        Some(ShownCpu::V3) => Some(Level::V3),
        None => host.below().next(),
    };
    level
        .filter(|l| *l < host)
        .map(Shown::Level)
        .ok_or_else(|| {
            format!(
                "--vary-cpu: this CPU is {}: a level to show must be below that (or name another \
                 CPU: nehalem, haswell, zen3)",
                host.as_str()
            )
        })
}

/// Which kinds of job a check (or its report) is about.
#[derive(clap::Args, Clone)]
pub(crate) struct KindArgs {
    /// Check these kinds of job too: `netbuilds`, `fetches` (their result is what the network
    /// gave), `ingests`, `references` (their data is read again), `builds`, `placed` (jobs whose
    /// outputs are in another store). Repeatable or comma-separated. Default: builds and placed.
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    include: Vec<Kind>,
    /// Leave these kinds of job out (as for --include).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    exclude: Vec<Kind>,
}

impl KindArgs {
    fn kinds(&self) -> Kinds {
        Kinds::new(&self.include, &self.exclude)
    }
}

#[derive(Subcommand)]
pub(crate) enum CheckCmd {
    /// How far the jobs are checked: per group, reproduced, unchecked, differing.
    Report {
        /// Exports, job ids or globs, as for `xin check` (default: every job of the build).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// The jobs the targets need too, as for `xin check --deps`.
        #[arg(long)]
        deps: bool,
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix [default: the
        /// latest with a result].
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        kinds: KindArgs,
    },
}

/// `xin check …`.
pub(crate) fn cmd(cx: &Ctx, a: CheckArgs, show_status: bool) -> Res<ExitCode> {
    match &a.cmd {
        Some(CheckCmd::Report {
            targets,
            deps,
            snap,
            json,
            kinds,
        }) => {
            let s = cx.open_to_read()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            report(
                &s,
                &cx.store_path,
                snap.as_ref(),
                targets,
                *deps,
                &kinds.kinds(),
                *json,
            )
        }
        None => {
            let vary_cpu = match a.vary_cpu {
                Some(asked) => {
                    let shown = shown_cpu(asked, cpu::cpu().level).map_err(|e| err!("{e}"))?;
                    shown.check().map_err(|e| err!("--vary-cpu: {e}"))?;
                    Some(shown)
                }
                None => None,
            };
            // First: it may re-execute us in a delegated scope, which would lose an open store's lease.
            let sup = supervisor()?;
            let s = cx.open()?;
            let snap = resolve_given(&s, a.snap.as_deref())?;
            run(
                &s,
                &cx.store_path,
                &sup,
                &a,
                vary_cpu,
                snap.as_ref(),
                show_status,
            )
        }
    }
}

/// What the store knows about one result's reproducibility: its runs (execution records).
#[derive(Clone, Debug, Default)]
pub struct Evidence {
    /// The canonical claim's outputs.
    pub outputs: BTreeMap<String, Oh>,
    /// Successful runs that gave those outputs.
    pub agree: usize,
    /// Runs (or alternate claims, when their records are elsewhere) that gave others.
    pub differ: usize,
    pub conflicted: bool,
    pub hosts: BTreeSet<String>,
    /// Of the latest run that agrees: its wall time and how many CPUs it had.
    pub wall_ms: Option<u64>,
    pub cpus: Option<usize>,
    /// Of the runs that agree, how many saw each CPU ([`cpu_seen`]; older records don't say).
    pub seen: BTreeMap<String, usize>,
    /// How the latest run that agrees ran (D-91): `forked`, `cold: <why>`.
    pub fork: Option<String>,
}

impl Evidence {
    /// To have the result reproduced `times` times on the CPU `shown` as well as on another
    /// (`--vary-cpu`): the CPU to show the job (`None`: this one as it is) and the runs wanted.
    fn on_another_cpu(&self, shown: Shown, times: usize) -> (Option<Shown>, usize) {
        match self.seen.get(shown.as_str()) {
            // Every run saw that one (a result made on such a machine).
            Some(&n) if n >= self.agree => (None, times),
            Some(&n) => (Some(shown), times.saturating_sub(n)),
            None => (Some(shown), times),
        }
    }

    /// The word for the state: `differs`, `reproduced`, `unchecked`, `no local runs`.
    pub(crate) fn state(&self) -> &'static str {
        if self.conflicted || self.differ > 0 {
            "differs"
        } else if self.agree >= 2 {
            "reproduced"
        } else if self.agree == 1 {
            "unchecked"
        } else {
            "no local runs"
        }
    }
}

pub(crate) fn get<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k)
}

pub(crate) fn str_of<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> &'a str {
    match get(m, k) {
        Some(Value::Str(s)) => s,
        _ => "",
    }
}

/// The CPU a run saw, by its record (D-209): the one it was shown, else the machine's x86-64
/// level.
pub(crate) fn cpu_seen(r: &BTreeMap<String, Value>) -> Option<String> {
    let Some(Value::Object(c)) = get(r, "cpu") else {
        return None;
    };
    ["shown", "level"]
        .map(|k| str_of(c, k))
        .into_iter()
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The evidence for `ih`: its claim in `claims` (`None` if there is none), the runs recorded in
/// `store`. A job placed in another store (D-43) is claimed there, its runs are recorded here.
pub fn evidence(store: &Store, claims: &Store, ih: &Ih) -> Res<Option<Evidence>> {
    let Some(real) = claims.lookup(ih).pass()? else {
        return Ok(None);
    };
    let mut e = Evidence {
        outputs: real.outputs,
        conflicted: real.conflicted,
        ..Evidence::default()
    };
    for (_, r) in store.exec_records(ih).pass()? {
        let Value::Object(r) = r else { continue };
        if xin_store::is_copy(&r) {
            continue;
        }
        // A netbuild or fetch the network answered with other content than its pin.
        if str_of(&r, "status") == "mismatch" {
            e.differ += 1;
            continue;
        }
        if str_of(&r, "status") != "ok" {
            continue;
        }
        let Some(Value::Object(o)) = get(&r, "outputs") else {
            continue;
        };
        let got: Option<BTreeMap<String, Oh>> = o
            .iter()
            .map(|(k, v)| match v {
                Value::Str(s) => Some((k.clone(), parse_id::<Oh>(s)?)),
                _ => None,
            })
            .collect();
        if got.as_ref() != Some(&e.outputs) {
            e.differ += 1;
            continue;
        }
        e.agree += 1;
        e.hosts.insert(str_of(&r, "host").to_owned());
        e.wall_ms = match get(&r, "wall_ms") {
            Some(Value::Int(n)) => Some(*n as u64),
            _ => e.wall_ms,
        };
        let requested = match get(&r, "resources") {
            Some(Value::Object(res)) => match get(res, "requested") {
                Some(Value::Object(req)) => match get(req, "cpus") {
                    Some(Value::Array(c)) => Some(c.len()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        e.cpus = requested.or(e.cpus);
        if let Some(c) = cpu_seen(&r) {
            *e.seen.entry(c).or_default() += 1;
        }
        e.fork = match get(&r, "fork") {
            Some(Value::Object(f)) => Some(str_of(f, "outcome").to_owned()),
            _ => e.fork,
        };
    }
    if e.conflicted && e.differ == 0 {
        e.differ = claims.alternates(ih).pass()?.len().max(1);
    }
    Ok(Some(e))
}

/// The evidence for a source (D-144): the build's reading of it, and the check runs recorded
/// for `ih` since. Its data can be put right, so only the readings since the last that differed
/// count: the last one decides whether it differs.
pub fn source_evidence(store: &Store, ih: &Ih, oh: &Oh) -> Res<Evidence> {
    let mut e = Evidence {
        outputs: [("out".to_owned(), *oh)].into(),
        agree: 1,
        ..Evidence::default()
    };
    // In the order they were read (record names have seconds only).
    let mut records: Vec<BTreeMap<String, Value>> = store
        .exec_records(ih)
        .pass()?
        .into_iter()
        .filter_map(|(_, r)| match r {
            Value::Object(r) => Some(r),
            _ => None,
        })
        .collect();
    records.sort_by_key(|r| match get(r, "start_ms") {
        Some(Value::Int(t)) => *t,
        _ => 0,
    });
    for r in records {
        match str_of(&r, "status") {
            "ok" => {
                e.agree += 1;
                e.differ = 0;
                e.hosts.insert(str_of(&r, "host").to_owned());
                if let Some(Value::Int(n)) = get(&r, "wall_ms") {
                    e.wall_ms = Some(*n as u64);
                }
            }
            "mismatch" => {
                e.agree = 1;
                e.differ = 1;
            }
            _ => {}
        }
    }
    Ok(e)
}

/// A kind of job a check is about (`--include`, `--exclude`).
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Build jobs.
    Builds,
    /// Netbuilds: their result is what the network gave.
    Netbuilds,
    /// Fetches: downloaded again, compared with their pin.
    Fetches,
    /// Ingests: their data read again, compared with what the build read.
    Ingests,
    /// References: their data read again, compared with what the build read.
    References,
    /// Jobs whose outputs are placed in another store, of any kind.
    Placed,
}

impl Kind {
    fn plural(self, n: usize) -> String {
        let (one, many) = match self {
            Kind::Builds => ("build job", "build jobs"),
            Kind::Netbuilds => ("netbuild", "netbuilds"),
            Kind::Fetches => ("fetch", "fetches"),
            Kind::Ingests => ("ingest", "ingests"),
            Kind::References => ("reference", "references"),
            Kind::Placed => ("job in another store", "jobs in other stores"),
        };
        plural(n, one, many)
    }

    fn flag(self) -> &'static str {
        match self {
            Kind::Builds => "builds",
            Kind::Netbuilds => "netbuilds",
            Kind::Fetches => "fetches",
            Kind::Ingests => "ingests",
            Kind::References => "references",
            Kind::Placed => "placed",
        }
    }
}

/// The kinds of job a check is about: builds and placed jobs unless said otherwise.
#[derive(Clone, Debug)]
pub struct Kinds(BTreeSet<Kind>);

impl Kinds {
    pub fn new(include: &[Kind], exclude: &[Kind]) -> Self {
        let mut k: BTreeSet<Kind> = [Kind::Builds, Kind::Placed].into();
        k.extend(include);
        for x in exclude {
            k.remove(x);
        }
        Kinds(k)
    }

    /// Whether node `n` is in, and if not the kind that leaves it out. `None`: a node there is
    /// nothing to check of (literal, Nix), or an impure job.
    fn admit(&self, n: &Node) -> Option<Result<(), Kind>> {
        let (kind, placed) = match n {
            Node::Build(b) => (
                match b.kind {
                    JobKind::Build => Kind::Builds,
                    JobKind::Netbuild => Kind::Netbuilds,
                    // Never run by xin on its own (D-197).
                    JobKind::Impure => return None,
                },
                b.store.is_some(),
            ),
            Node::Fetch { store, .. } => (Kind::Fetches, store.is_some()),
            Node::Ingest { .. } => (Kind::Ingests, false),
            Node::Reference { .. } => (Kind::References, false),
            _ => return None,
        };
        Some(if !self.0.contains(&kind) {
            Err(kind)
        } else if placed && !self.0.contains(&Kind::Placed) {
            Err(Kind::Placed)
        } else {
            Ok(())
        })
    }
}

/// The jobs a check (or report) is about, in a snapshot.
struct Scope {
    snap: Snap,
    time_ms: Option<i64>,
    graph: Graph,
    lock: Option<Oh>,
    /// Those of nested projects (D-205), by folder.
    nested_locks: BTreeMap<String, Oh>,
    entries: BTreeMap<String, BTreeMap<String, Value>>,
    /// The jobs of the kinds asked for, sorted.
    ids: Vec<String>,
    /// The jobs of those kinds that `ids` need but that aren't checked (without `--deps`):
    /// one that differs still stops a check of what uses it.
    above: Vec<String>,
    /// The jobs of other kinds, by the kind that leaves them out.
    left: BTreeMap<Kind, usize>,
    /// The impure jobs among those asked for: a check never runs them (D-197).
    unverified: Vec<String>,
    /// The graph's attached stores (D-42), where placed jobs are claimed.
    attached: Vec<(String, Store)>,
}

impl Scope {
    fn ih(&self, id: &str) -> Option<Ih> {
        if let Some((kind, oh)) = self.source(id) {
            return Some(source_ih(kind, &oh));
        }
        self.entries
            .get(id)
            .and_then(|e| parse_id::<Ih>(str_of(e, "ih")))
    }

    /// An ingest or reference: its kind, and the content the build read (D-144).
    fn source(&self, id: &str) -> Option<(SourceKind, Oh)> {
        match self.graph.nodes.get(id)? {
            Node::Ingest { .. } | Node::Reference { .. } => {
                crate::job_diff::entry_source(self.entries.get(id)?)
            }
            _ => None,
        }
    }

    fn build(&self, id: &str) -> Option<&BuildNode> {
        match &self.graph.nodes[id] {
            Node::Build(b) => Some(b),
            _ => None,
        }
    }

    /// The store `id`'s outputs are placed in (D-43).
    fn placed(&self, id: &str) -> Option<&str> {
        self.graph.nodes[id].placed()
    }

    /// The store `id`'s result is claimed in: the project's, or the one it is placed in.
    fn claims<'a>(&'a self, store: &'a Store, id: &str) -> Result<&'a Store, String> {
        match self.placed(id) {
            None => Ok(store),
            Some(name) => self
                .attached
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| s)
                .ok_or_else(|| format!("its result is in store {name}, which isn't open")),
        }
    }

    /// What was left out, for a note: "2 netbuilds (--include netbuilds)".
    fn left_notes(&self) -> Vec<String> {
        self.left
            .iter()
            .map(|(k, n)| format!("{} left out (--include {})", k.plural(*n), k.flag()))
            .chain(unverified(&self.unverified))
            .collect()
    }
}

/// The note on impure jobs: "unverified: gpu/hits (an impure job: a check never runs it)".
fn unverified(ids: &[String]) -> Option<String> {
    let why = match ids.len() {
        0 => return None,
        1 => "an impure job: a check never runs it",
        _ => "impure jobs: a check never runs them",
    };
    Some(format!("unverified: {} ({why})", ids.join(" ")))
}

/// The graph of snapshot `snap`.
pub(crate) fn snapshot_graph(
    store: &Store,
    snap: &Snap,
    m: &BTreeMap<String, Value>,
) -> Res<Graph> {
    match m.get("graph") {
        Some(Value::Str(g)) => {
            let oh = Oh::parse(g).pass()?;
            let text = fs::read_to_string(store.object_path(&oh)).pass()?;
            Ok(xin_graph::parse(&text).wrap(|e| {
                format!(
                    "the graph of snapshot {} doesn't parse any more: {e}",
                    snap8(snap)
                )
            })?)
        }
        _ => Err(err!("snapshot {} has no graph", snap8(snap))),
    }
}

/// `targets` (as `xin build` takes them; what they need only with `deps`) in snapshot `given`
/// (default: the latest build with a result); without targets, every job that build evaluated. Only jobs of
/// `kinds`.
fn scope(
    store: &Store,
    store_path: &Path,
    given: Option<&Snap>,
    targets: &[String],
    deps: bool,
    kinds: &Kinds,
) -> Res<Scope> {
    let snap = match given {
        Some(s) => *s,
        None => crate::snapshot::latest_with_result(store)?
            .context("nothing to check: no build has a result yet")?,
    };
    let (m, entries) = jobs(store, &snap)?;
    crate::snapshot::need_result(&snap, &m)?;
    let graph = snapshot_graph(store, &snap, &m)?;
    let lock = ["config_after", "config_before"]
        .iter()
        .find_map(|k| match m.get(*k) {
            Some(Value::Str(s)) => Oh::parse(s).ok(),
            _ => None,
        });
    let time_ms = match m.get("time_ms") {
        Some(Value::Int(t)) => Some(*t),
        _ => None,
    };
    let (all, mut above): (Vec<String>, Vec<String>) = if targets.is_empty() {
        let all = entries
            .keys()
            .filter(|id| graph.nodes.contains_key(*id))
            .cloned()
            .collect();
        (all, vec![])
    } else {
        let t = graph
            .target(targets)
            .wrap(|e| format!("in snapshot {}: {e}", snap8(&snap)))?;
        let closure = xin_graph::topo_order(&graph, Some(&t.jobs)).pass()?;
        if deps {
            (closure, vec![])
        } else {
            let above = closure.into_iter().filter(|id| !t.jobs.contains(id));
            (t.jobs.clone(), above.collect())
        }
    };
    above.retain(|id| matches!(kinds.admit(&graph.nodes[id]), Some(Ok(()))));
    let mut ids = vec![];
    let mut left: BTreeMap<Kind, usize> = BTreeMap::new();
    let mut impure = vec![];
    for id in all {
        if matches!(&graph.nodes[&id], Node::Build(b) if b.kind == JobKind::Impure) {
            impure.push(id);
            continue;
        }
        match kinds.admit(&graph.nodes[&id]) {
            Some(Ok(())) => ids.push(id),
            Some(Err(k)) => *left.entry(k).or_default() += 1,
            None => {}
        }
    }
    if ids.is_empty() {
        let what = if targets.is_empty() {
            "the snapshot".to_owned()
        } else {
            targets.join(" ")
        };
        let mut why = "literal and Nix nodes have nothing to check".to_owned();
        for (k, n) in &left {
            why.push_str(&format!(
                "; {} left out (--include {})",
                k.plural(*n),
                k.flag()
            ));
        }
        if let Some(note) = unverified(&impure) {
            why.push_str(&format!("; {note}"));
        }
        return Err(err!("{what}: no job to check ({why})"));
    }
    ids.sort();
    let attached = match project_of(store_path) {
        Some(root) if ids.iter().any(|id| graph.nodes[id].placed().is_some()) => {
            // As the project store was opened: `xin check report` only reads (D-189).
            if store.writable() {
                graph.open_stores(&root, store).pass()?
            } else {
                graph.open_stores_unleased(&root, store).pass()?
            }
        }
        _ => vec![],
    };
    Ok(Scope {
        snap,
        time_ms,
        graph,
        lock,
        nested_locks: crate::snapshot::nested_locks(&m),
        entries,
        ids,
        above,
        left,
        unverified: impure,
        attached,
    })
}

/// The evidence for each of `ids` (jobs of `sc`'s snapshot) that has a result (`Err`: why
/// there's none to look at).
fn evidences<'a>(
    store: &Store,
    sc: &Scope,
    ids: impl IntoIterator<Item = &'a String>,
) -> Res<BTreeMap<String, Result<Evidence, String>>> {
    let mut out = BTreeMap::new();
    for id in ids {
        let state = sc.entries.get(id).map_or("", |e| str_of(e, "state"));
        if let Some((kind, oh)) = sc.source(id) {
            let ev = source_evidence(store, &source_ih(kind, &oh), &oh)?;
            out.insert(id.clone(), Ok(ev));
            continue;
        }
        let ev = match (sc.ih(id), sc.claims(store, id)) {
            (None, _) => Err(format!("no recipe in that build (state {state})")),
            (_, Err(why)) => Err(why),
            (Some(ih), Ok(claims)) => evidence(store, claims, &ih)?.ok_or_else(|| {
                let held = sc.entries.get(id).map_or("", |e| str_of(e, "store"));
                if held.is_empty() || sc.placed(id) == Some(held) {
                    return format!("no result to compare with (state {state})");
                }
                format!(
                    "its result is in store {held}, where the graph doesn't place it \
                     (`xin store locations makeitso` puts it where it belongs)"
                )
            }),
        };
        out.insert(id.clone(), ev);
    }
    Ok(out)
}

/// The jobs whose evidence says they differ.
fn known_set(ev: &BTreeMap<String, Result<Evidence, String>>) -> BTreeSet<String> {
    ev.iter()
        .filter(|(_, e)| e.as_ref().is_ok_and(|e| e.state() == "differs"))
        .map(|(id, _)| id.clone())
        .collect()
}

/// A job of `bad` that `id` needs (directly or not), if any.
fn upstream_of(needs: &Needs, id: &str, bad: &BTreeSet<String>) -> Option<String> {
    Dfs::new(needs, id)
        .iter(needs)
        .skip(1)
        .find(|d| bad.contains(*d))
        .map(str::to_owned)
}

/// A job to run again.
struct Todo {
    id: String,
    group: String,
    ih: Ih,
    ev: Evidence,
    /// Runs still wanted.
    need: usize,
    cpus: Option<Cpus>,
    /// The CPU it is shown (`--vary-cpu`); `None`: this one.
    cpu: Option<Shown>,
    placed: Option<String>,
    /// It has a prelude (D-91).
    fork: bool,
    /// An ingest or reference: the content the build read.
    source: Option<Oh>,
}

/// What a check found for one job.
#[derive(Clone, Debug)]
enum Outcome {
    Pending,
    Same,
    /// Before and now: output names (or `sha256`, `commit`) to what they were.
    Differs {
        before: Value,
        now: Value,
    },
    Failed(String),
    Unchecked(String),
    Skipped(String),
}

impl Outcome {
    fn word(&self) -> &'static str {
        match self {
            Outcome::Pending => "pending",
            Outcome::Same => "same",
            Outcome::Differs { .. } => "differs",
            Outcome::Failed(_) => "failed",
            Outcome::Unchecked(_) => "unchecked",
            Outcome::Skipped(_) => "skipped",
        }
    }
}

/// The locks of the nested projects (D-205) of the snapshot's graph, copies next to `ours`: as
/// that build left them.
fn nested_locks(store: &Store, sc: &Scope, ours: &Path) -> Res<BTreeMap<String, TempLock>> {
    let mut out = BTreeMap::new();
    for n in sc.graph.nested.values() {
        if out.contains_key(&n.project) {
            continue;
        }
        let lock = TempLock(ours.with_extension(format!("{}.lock", out.len())));
        if let Some(oh) = sc.nested_locks.get(&n.project) {
            fs::write(&lock.0, fs::read(store.object_path(oh)).pass()?).pass()?;
        }
        out.insert(n.project.clone(), lock);
    }
    Ok(out)
}

/// Deleted when dropped: the lock the check evaluates with (a copy of the snapshot's).
struct TempLock(PathBuf);

impl Drop for TempLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Another CPU count than `ran` (`--vary-cores`): half of it, rounded up, or 2 for one.
fn varied(ran: usize) -> usize {
    if ran > 1 { ran.div_ceil(2) } else { 2 }
}

/// `xin check [targets…]`: see the module.
fn run(
    store: &Store,
    store_path: &Path,
    sup: &xin_sandbox::Supervisor,
    a: &CheckArgs,
    vary_cpu: Option<Shown>,
    snap: Option<&Snap>,
    show_status: bool,
) -> Res<ExitCode> {
    let root = project_of(store_path)
        .context("not a project store (<project>/.xin/store): a check runs a project's jobs")?;
    let kinds = a.kinds.kinds();
    let sc = scope(store, store_path, snap, &a.targets, a.deps, &kinds)?;
    let skip: Vec<_> = a
        .skip
        .iter()
        .map(|g| xin_graph::glob::glob_matcher(g))
        .collect::<Result<_, _>>()
        .map_err(|e| err!("{e}"))?;
    let budget = xin_graph::Budget::detect().limited(a.cores, a.memory);

    // What there is to know already, and what to run.
    let mut skipped_by_user = vec![];
    let mut not_checkable: Vec<(String, String)> = vec![];
    let mut done = 0usize;
    let mut known: Vec<String> = vec![];
    let mut todo: Vec<Todo> = vec![];
    let evs = evidences(store, &sc, &sc.ids)?;
    // A source that differed is read again: its data may have been put right.
    let mut conflicted = known_set(&evs);
    // What the targets need but this check doesn't run: one that differs still counts.
    conflicted.extend(known_set(&evidences(store, &sc, &sc.above)?));
    conflicted.retain(|id| sc.source(id).is_none());
    let needs = sc.graph.needs(sc.graph.nodes.keys().map(String::as_str));
    for id in &sc.ids {
        if skip.iter().any(|g| g.is_match(id)) {
            skipped_by_user.push(id.clone());
            continue;
        }
        let ev = match &evs[id] {
            Ok(ev) => ev.clone(),
            Err(why) => {
                not_checkable.push((id.clone(), why.clone()));
                continue;
            }
        };
        let ih = sc.ih(id).expect("evidence needs an ih");
        if conflicted.contains(id) {
            known.push(id.clone());
            continue;
        }
        if let Some(d) = upstream_of(&needs, id, &conflicted) {
            not_checkable.push((
                id.clone(),
                format!("its input {d} differs: fixing that gives it a new recipe"),
            ));
            continue;
        }
        // A source's data can change any time: asked for, it is read again every time.
        let b = sc.build(id);
        let times = a.times as usize;
        // A job that names its CPU is shown no other (D-210): that would be another recipe.
        let shown = vary_cpu.filter(|_| b.is_some_and(|b| b.cpu.is_none()));
        let (cpu, need) = match (sc.source(id), shown) {
            (Some(_), _) => (None, times),
            (None, Some(shown)) => ev.on_another_cpu(shown, times),
            (None, None) => (None, (times + 1).saturating_sub(ev.agree)),
        };
        if need == 0 {
            done += 1;
            continue;
        }
        let cpus = b.filter(|_| a.vary_cores).map(|b| {
            let ran = ev.cpus.unwrap_or(match b.resources.cpus {
                Cpus::Count(n) => n,
                Cpus::All | Cpus::Exclusive => budget.cpus.len(),
            });
            Cpus::Count(varied(ran))
        });
        todo.push(Todo {
            id: id.clone(),
            group: sc.graph.group_of(id),
            ih,
            ev,
            need,
            cpus,
            cpu,
            placed: sc.placed(id).map(str::to_owned),
            fork: b.is_some_and(|b| b.fork.is_some()),
            source: sc.source(id).map(|(_, oh)| oh),
        });
    }
    if a.vary_cores && budget.cpus.len() < 2 && todo.iter().any(|t| t.cpus == Some(Cpus::Count(2)))
    {
        return Err(err!(
            "--vary-cores runs a job that had 1 CPU on 2, but this check may use only 1 (-j)"
        ));
    }

    // The order (D-93): least checked first; in a group, the cheapest first, and the groups'
    // first jobs before their second ones.
    let mut by_group: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, t) in todo.iter().enumerate() {
        by_group.entry(t.group.clone()).or_default().push(i);
    }
    let mut place = vec![0usize; todo.len()];
    for members in by_group.values_mut() {
        members.sort_by_key(|&i| {
            (
                todo[i].ev.agree,
                todo[i].ev.wall_ms.unwrap_or(u64::MAX),
                todo[i].id.clone(),
            )
        });
        for (n, &i) in members.iter().enumerate() {
            place[i] = n;
        }
    }
    let mut order: Vec<usize> = (0..todo.len())
        .filter(|&i| a.per_group.is_none_or(|k| place[i] < k))
        .collect();
    let left_out = todo.len() - order.len();
    order.sort_by_key(|&i| {
        (
            todo[i].ev.agree,
            place[i],
            todo[i].ev.wall_ms.unwrap_or(u64::MAX),
            todo[i].id.clone(),
        )
    });

    let session = format!("{:016x}", rand_u64());
    let start_ms = jiff::Timestamp::now().as_millisecond();
    let mut outcomes: BTreeMap<String, Outcome> = order
        .iter()
        .map(|&i| (todo[i].id.clone(), Outcome::Pending))
        .collect();
    let record = |outcomes: &BTreeMap<String, Outcome>, end: Option<i64>| -> Res<()> {
        let jobs = order.iter().map(|&i| {
            let t = &todo[i];
            let mut fields = vec![
                ("ih", Value::id(t.ih)),
                ("group", Value::str(&t.group)),
                ("outcome", Value::str(outcomes[&t.id].word())),
            ];
            match &outcomes[&t.id] {
                Outcome::Failed(why) | Outcome::Unchecked(why) | Outcome::Skipped(why) => {
                    fields.push(("why", Value::str(why)))
                }
                Outcome::Differs { before, now } => {
                    fields.push(("before", before.clone()));
                    fields.push(("outputs", now.clone()));
                }
                _ => {}
            }
            if let Some(Cpus::Count(n)) = t.cpus {
                fields.push(("cpus", Value::Int(n as i64)));
            }
            if let Some(l) = t.cpu {
                fields.push(("cpu", Value::str(l.as_str())));
            }
            (t.id.clone(), Value::object(fields))
        });
        let v = Value::object([
            ("v", Value::Int(1)),
            ("session", Value::str(&session)),
            ("start_ms", Value::Int(start_ms)),
            ("end_ms", end.map_or(Value::Null, Value::Int)),
            ("snapshot", Value::id(sc.snap)),
            (
                "argv",
                Value::Array(std::env::args().skip(1).map(Value::str).collect()),
            ),
            (
                "host",
                Value::str(
                    fs::read_to_string("/proc/sys/kernel/hostname")
                        .unwrap_or_default()
                        .trim(),
                ),
            ),
            ("times", Value::Int(a.times as i64)),
            ("cold", Value::Bool(a.cold)),
            ("vary_cores", Value::Bool(a.vary_cores)),
            (
                "vary_cpu",
                vary_cpu.map_or(Value::Null, |l| Value::str(l.as_str())),
            ),
            (
                "kinds",
                Value::Array(kinds.0.iter().map(|k| Value::str(k.flag())).collect()),
            ),
            (
                "skip",
                Value::Array(a.skip.iter().map(Value::str).collect()),
            ),
            (
                "skipped",
                Value::Array(skipped_by_user.iter().map(Value::str).collect()),
            ),
            ("jobs", Value::Object(jobs.collect())),
        ]);
        store.write_check_session(start_ms, &session, &v).pass()?;
        Ok(())
    };

    // What it is about to do.
    let mut notes = vec![];
    if done > 0 {
        notes.push(format!(
            "{} already reproduced",
            plural(done, "job", "jobs")
        ));
    }
    if !known.is_empty() {
        notes.push(format!(
            "{} known to differ",
            plural(known.len(), "job", "jobs")
        ));
    }
    if left_out > 0 {
        notes.push(format!("{left_out} left out by --per-group"));
    }
    if !skipped_by_user.is_empty() {
        notes.push(format!("{} skipped by --skip", skipped_by_user.len()));
    }
    notes.extend(sc.left_notes());
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    // `--budget`: none unless given.
    let limit = match a.budget {
        Some(d) => format!("time budget: {}", crate::format::duration(d)),
        None => "no time limit".to_owned(),
    };
    println!(
        "{}",
        style::header(&format!(
            "--- checking {} of snapshot {}, {limit}{notes}",
            plural(order.len(), "job", "jobs"),
            snap8(&sc.snap)
        ))
    );
    for id in &known {
        println!(
            "{}",
            style::status(&status(
                "DIFFERS",
                &format!(
                    "{id}  known: an earlier run differs    files: \"xin job diff {} --conflict\"",
                    xin_graph::shell_word(id)
                )
            ))
        );
    }
    for (id, why) in &not_checkable {
        println!(
            "{}",
            style::status(&status("unchecked", &format!("{id}: {why}")))
        );
    }
    if a.cold && !order.iter().any(|&i| todo[i].fork) && !order.is_empty() {
        println!(
            "{}",
            style::quiet("none of them has a prelude: --cold changes nothing")
        );
    }

    // Stopped by Ctrl-C or `x` (D-122) before every job was checked.
    let mut stopped: Option<&str> = None;
    if !order.is_empty() {
        record(&outcomes, None)?;
        // As `xin build` (D-107, D-135): Ctrl-C stops cleanly, the status line and its keys.
        interrupt::install();
        let status = statusbar::Status::new(false);
        let bar = statusbar::Bar::start(
            &status,
            show_status,
            Some(sup.scope().to_owned()),
            budget.cpus.len(),
        );
        let keys = bar.as_ref().and_then(|_| keys::Keys::start(&status, None));
        status.version_started();
        let attached = if sc.attached.is_empty() {
            sc.graph.open_stores(&root, store).pass()?
        } else {
            vec![]
        };
        let attached = if sc.attached.is_empty() {
            &attached
        } else {
            &sc.attached
        };
        let open = sc.graph.open_remotes(&xin_remote::default_marks_dir());
        let remotes = xin_graph::world::tiers(&open);
        let lock = TempLock(root.join(format!(".xin/check-{session}.lock")));
        if let Some(oh) = &sc.lock {
            fs::write(&lock.0, fs::read(store.object_path(oh)).pass()?).pass()?;
        }
        let nested_locks = nested_locks(store, &sc, &lock.0)?;
        let host_line = crate::build::host_line;
        let deadline = a.budget.map(|d| Instant::now() + d);
        let rounds = order.iter().map(|&i| todo[i].need).max().unwrap_or(0);
        for round in 1..=rounds {
            // Each round runs every job once that still needs a run; one that differed is done.
            let this: Vec<&Todo> = order
                .iter()
                .map(|&i| &todo[i])
                .filter(|t| {
                    t.need >= round && matches!(outcomes[&t.id], Outcome::Pending | Outcome::Same)
                })
                .collect();
            if this.is_empty() || stopped.is_some() {
                break;
            }
            // This round's jobs: a checked job that one of them needs is only its input now
            // (a cache hit), and keeps its outcome.
            let by_id: HashMap<&str, &Todo> = this.iter().map(|t| (t.id.as_str(), *t)).collect();
            if rounds > 1 {
                status.phase(Some(format!("round {round} of {rounds}")));
            }
            if round > 1 {
                println!(
                    "{}",
                    style::header(&format!(
                        "--- round {round}: {} again",
                        plural(this.len(), "job", "jobs")
                    ))
                );
            }
            let plan = xin_graph::Check {
                jobs: this
                    .iter()
                    .enumerate()
                    .map(|(rank, t)| {
                        (
                            t.id.clone(),
                            xin_graph::CheckJob {
                                ih: t.ih,
                                rank: rank as u64,
                                cpus: t.cpus,
                                cpu: t.cpu,
                                placed: t.placed.clone(),
                                source: t.source,
                            },
                        )
                    })
                    .collect(),
                session: session.clone(),
                cold: a.cold,
                deadline,
                nested_locks: nested_locks
                    .iter()
                    .map(|(p, l)| (p.clone(), l.0.clone()))
                    .collect(),
            };
            let cx = xin_graph::Context {
                store,
                sup,
                root: &root,
                lock: &lock.0,
                attached,
                remotes: &remotes,
                hosts: Some(&host_line),
                check: Some(&plan),
                load: Some(&|l| status.load(l)),
                interrupt: Some(&interrupt::INTERRUPTED),
                drain: Some(&interrupt::DRAIN),
                exit: None,
                plan: None,
                impure: None,
                workers: None,
            };
            let version = xin_graph::eval::Version {
                graph: std::sync::Arc::new(sc.graph.clone()),
                snapshot: Some(sc.snap),
                changed: Default::default(),
                targets: Some(this.iter().map(|t| t.id.clone()).collect()),
                // A check runs what it checks: nothing stays absent.
                linked: this.iter().map(|t| t.id.clone()).collect(),
                held: Default::default(),
                starts_nothing: false,
            };
            let result = xin_graph::eval::evaluate_versions(
                &cx,
                version,
                budget.clone(),
                None,
                &mut |id, st| {
                    status.settled(id, st);
                    let line = match by_id.get(id) {
                        Some(t) => {
                            let (o, line) = checked_line(id, t, st, a.cold || t.cpu.is_some());
                            // A run that gave other outputs: for `f`, with the job's failures.
                            if matches!((&o, st), (Outcome::Differs { .. }, Status::Built { .. })) {
                                status.went_wrong(id, "differs from its result");
                            }
                            outcomes.insert(id.to_owned(), o);
                            line
                        }
                        None => match needed_line(id, st) {
                            Some(l) => l,
                            None => return,
                        },
                    };
                    println!("{}", style::status(&line));
                },
                &mut |_, _| {},
                &mut |_, eval| {
                    if eval.interrupted {
                        stopped = Some(if eval.drained {
                            "stopped (x)"
                        } else {
                            "interrupted"
                        });
                    }
                    Ok(())
                },
            );
            if let Err(e) = result {
                drop(keys);
                drop(bar);
                record(&outcomes, Some(jiff::Timestamp::now().as_millisecond()))?;
                return Err(passed(e));
            }
        }
        status.phase(None);
        status.version_done();
        drop(keys);
        drop(bar);
        // What a stop left: unchecked, and the next check goes on with it.
        if let Some(how) = stopped {
            let why = format!("the check was {how}");
            for o in outcomes.values_mut() {
                if matches!(o, Outcome::Pending) {
                    *o = Outcome::Unchecked(why.clone());
                }
            }
        }
        record(&outcomes, Some(jiff::Timestamp::now().as_millisecond()))?;
    }

    // The summary.
    let count = |w: &str| outcomes.values().filter(|o| o.word() == w).count();
    let (same, differs, failed, unchecked, skipped) = (
        count("same"),
        count("differs"),
        count("failed"),
        count("unchecked"),
        count("skipped"),
    );
    let mut parts = vec![format!("{same} same")];
    let differ_text = format!("{} differ", differs + known.len());
    parts.push(if differs + known.len() > 0 {
        style::paint(style::Stream::Out, style::FAILED, &differ_text)
    } else {
        differ_text
    });
    if failed > 0 {
        parts.push(style::paint(
            style::Stream::Out,
            style::FAILED,
            &format!("{failed} failed"),
        ));
    }
    if unchecked + not_checkable.len() > 0 {
        parts.push(format!("{} unchecked", unchecked + not_checkable.len()));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    if done > 0 {
        parts.push(format!("{done} reproduced before"));
    }
    let session_note = if order.is_empty() {
        String::new()
    } else {
        format!("; session {session}")
    };
    let head = match stopped {
        Some(how) => format!("--- check {how}:"),
        None => "--- check done:".to_owned(),
    };
    println!(
        "{} {}{session_note}",
        style::header(&head),
        parts.join(", ")
    );
    if stopped.is_some() {
        println!(
            "{}",
            style::quiet("what wasn't checked is checked first next time: \"xin check\" again")
        );
    }
    // Builds that differ are conflicts; a netbuild or fetch keeps its pin (D-93).
    let differing = outcomes
        .iter()
        .filter(|(_, o)| o.word() == "differs")
        .map(|(id, _)| id)
        .chain(&known);
    let (sources, differing): (Vec<&String>, Vec<&String>) =
        differing.partition(|id| sc.source(id).is_some());
    let (pinned, built): (Vec<&String>, Vec<&String>) =
        differing
            .into_iter()
            .partition(|id| match &sc.graph.nodes[id.as_str()] {
                Node::Fetch { .. } => true,
                Node::Build(b) => b.kind.by_output(),
                _ => false,
            });
    if !built.is_empty() {
        println!(
            "    a job that differs blocks the jobs that use it until it is deterministic: fix its recipe (a seed, a thread count as a parameter, a sorted listing)"
        );
    }
    if vary_cpu.is_some() && differs > 0 {
        println!(
            "    differing on another CPU: libraries (numpy, BLAS, the C math library) choose their code by the CPU, and its variants round differently; cpu=\"haswell\" on the job shows it the same CPU everywhere"
        );
    }
    if !sources.is_empty() {
        println!(
            "    an ingest or reference that differs holds other data than the build read: the jobs that use it get new recipes, and aren't checked; put the data back, or build with it"
        );
    }
    if !pinned.is_empty() {
        println!(
            "    a netbuild or fetch that differs keeps its pin: its source changed, or doesn't give the same twice; \"xin lock update <job>\" takes what it gives now"
        );
    }
    Ok(if stopped.is_some() {
        ExitCode::from(130)
    } else if differs + known.len() + failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// A random session id.
fn rand_u64() -> u64 {
    use std::io::Read;
    let mut b = [0u8; 8];
    match fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
        Ok(()) => u64::from_le_bytes(b),
        Err(_) => jiff::Timestamp::now().as_nanosecond() as u64,
    }
}

/// The line and outcome of a job that was to be checked.
fn checked_line(id: &str, t: &Todo, st: &Status, cold: bool) -> (Outcome, String) {
    let q = xin_graph::shell_word(id);
    let cores = match t.cpus {
        Some(Cpus::Count(n)) => format!(
            ", {} (vs {})",
            plural(n, "cpu", "cpus"),
            t.ev.cpus.map_or("?".to_owned(), |c| c.to_string())
        ),
        _ => String::new(),
    };
    let cores = match t.cpu {
        Some(l) => format!("{cores}, on {}", l.as_str()),
        None => cores,
    };
    // A cold check of a job whose result ran in a host (D-91): how that one ran.
    let how = match (&t.ev.fork, cold) {
        (Some(f), true) => format!("; its result's run: {f}"),
        _ => String::new(),
    };
    match st {
        Status::Built {
            outputs,
            claim: ClaimOutcome::Same | ClaimOutcome::New,
            wall,
            ..
        } => (
            Outcome::Same,
            status(
                "same",
                &format!(
                    "{id}  {}  {:.1}s{cores}{how}",
                    outs(outputs),
                    wall.as_secs_f64()
                ),
            ),
        ),
        Status::Built {
            ih,
            outputs,
            claim: ClaimOutcome::Conflict { canonical },
            ..
        } => (
            Outcome::Differs {
                before: ids(canonical),
                now: ids(outputs),
            },
            status(
                "DIFFERS",
                &format!(
                    "{id}  before {}, now {}{cores}{how}\nfiles: \"xin job diff {q} --conflict\"\nlogs: \"xin job log ih_{} --all\"",
                    outs(canonical),
                    outs(outputs),
                    short(ih)
                ),
            ),
        ),
        Status::Differs {
            ih, before, now, ..
        } => {
            let strs = |m: &BTreeMap<String, String>| {
                Value::object(m.iter().map(|(k, v)| (k.clone(), Value::str(v))))
            };
            let text = |m: &BTreeMap<String, String>| {
                m.iter()
                    .map(|(k, v)| format!("{k} {}", abbrev(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            (
                Outcome::Differs {
                    before: strs(before),
                    now: strs(now),
                },
                status(
                    "DIFFERS",
                    &if t.source.is_some() {
                        format!(
                            "{id}  its data isn't what the build read: then {}, now {}\n\
                         files: \"xin job diff {q} --conflict\"",
                            text(before),
                            text(now)
                        )
                    } else {
                        format!(
                            "{id}  the network gave other content: pinned {}, now {}{cores}\n\
                         files: \"xin job diff {q} --conflict\"\nlogs: \"xin job log ih_{} --all\"",
                            text(before),
                            text(now),
                            short(ih)
                        )
                    },
                ),
            )
        }
        Status::Failed { why, .. } => {
            let why = why.trim_end().lines().next().unwrap_or("").to_owned();
            (
                Outcome::Failed(why.clone()),
                status(
                    "FAILED",
                    &format!(
                        "{id}: {why}\na failed run says nothing about reproducibility\nlogs: \"xin job log {q}\""
                    ),
                ),
            )
        }
        Status::Cached { from: None, .. }
        | Status::Fetched { .. }
        | Status::Ingested { .. }
        | Status::Referenced { .. } => {
            let why = "the time budget (--budget) was used up".to_owned();
            (
                Outcome::Unchecked(why.clone()),
                status("unchecked", &format!("{id}: {why}")),
            )
        }
        Status::Cached { from: Some(s), .. } => {
            let why = format!("its result is in store {s}");
            (
                Outcome::Unchecked(why.clone()),
                status("unchecked", &format!("{id}: {why}")),
            )
        }
        Status::Blocked { .. } => {
            let why = "a conflict: an earlier run differs".to_owned();
            (
                Outcome::Differs {
                    before: ids(&t.ev.outputs),
                    now: Value::Null,
                },
                status("DIFFERS", &format!("{id}  known: {why}")),
            )
        }
        Status::Skipped { because } => (
            Outcome::Skipped(because.clone()),
            status("skipped", &format!("{id}: {because}")),
        ),
        other => {
            let why = format!("not run ({})", other.state());
            (
                Outcome::Unchecked(why.clone()),
                status("unchecked", &format!("{id}: {why}")),
            )
        }
    }
}

/// Outputs as a record's object.
fn ids(m: &BTreeMap<String, Oh>) -> Value {
    Value::object(m.iter().map(|(k, v)| (k.clone(), Value::id(*v))))
}

/// An `oh_…` or a hash, shortened as [`short`] does.
fn abbrev(v: &str) -> String {
    match parse_id::<Oh>(v) {
        Some(oh) => short(&oh),
        None => v.chars().take(12).collect(),
    }
}

/// The line of a job a checked one needs, if it is worth one: rebuilt (its outputs were
/// forgotten), failed, skipped.
fn needed_line(id: &str, st: &Status) -> Option<String> {
    match st {
        Status::Built {
            outputs,
            claim,
            wall,
            ..
        } => {
            let c = match claim {
                ClaimOutcome::Conflict { .. } => "  CONFLICT: differs from its result".to_owned(),
                _ => "  (its outputs were gone)".to_owned(),
            };
            Some(status(
                "built",
                &format!("{id}  {}  {:.1}s{c}", outs(outputs), wall.as_secs_f64()),
            ))
        }
        Status::Failed { why, .. } => Some(status(
            "FAILED",
            &format!("{id}: {}", why.trim_end().lines().next().unwrap_or("")),
        )),
        Status::Blocked { .. } => Some(status(
            "BLOCKED",
            &format!("{id}: an earlier run of it differs"),
        )),
        Status::Differs { .. } => Some(status(
            "DIFFERS",
            &format!("{id}: the network gave other content than its pin"),
        )),
        Status::Skipped { because } => Some(status("skipped", &format!("{id}: {because}"))),
        Status::Waiting { .. } => Some(status(
            "waiting",
            &format!("{id}: impure, and its pinned result is gone"),
        )),
        _ => None,
    }
}

/// `xin check report [targets…]`: how far the jobs are checked, by group.
pub fn report(
    store: &Store,
    store_path: &Path,
    given: Option<&Snap>,
    targets: &[String],
    deps: bool,
    kinds: &Kinds,
    json: bool,
) -> Res<ExitCode> {
    let sc = scope(store, store_path, given, targets, deps, kinds)?;
    let mut rows: Vec<(String, String, Option<Evidence>)> = vec![];
    for (id, ev) in evidences(store, &sc, &sc.ids)? {
        let group = sc.graph.group_of(&id);
        rows.push((id, group, ev.ok()));
    }
    let state = |ev: &Option<Evidence>| ev.as_ref().map_or("no result", Evidence::state);
    let differ = rows.iter().filter(|r| state(&r.2) == "differs").count();
    if json {
        let jobs = rows.iter().map(|(id, group, ev)| {
            let mut f = vec![
                ("group", Value::str(group)),
                ("state", Value::str(state(ev))),
            ];
            if let Some(e) = ev {
                f.push(("runs", Value::Int(e.agree as i64)));
                f.push(("differing_runs", Value::Int(e.differ as i64)));
                f.push((
                    "hosts",
                    Value::Array(e.hosts.iter().map(Value::str).collect()),
                ));
            }
            if let Some(ih) = sc.ih(id) {
                f.push(("ih", Value::id(ih)));
            }
            (id.clone(), Value::object(f))
        });
        let v = Value::object([
            ("snapshot", Value::id(sc.snap)),
            ("jobs", Value::Object(jobs.collect())),
        ]);
        print!("{}", String::from_utf8_lossy(&v.pretty()));
        return Ok(if differ > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }
    let when = sc
        .time_ms
        .map(|t| format!(", built {} UTC", crate::format::utc(t)))
        .unwrap_or_default();
    println!(
        "snapshot {}{when}: {}",
        snap8(&sc.snap),
        plural(rows.len(), "job", "jobs")
    );
    // By group: counts per state.
    let mut groups: BTreeMap<&str, [usize; 5]> = BTreeMap::new();
    let col = |s: &str| match s {
        "reproduced" => 0,
        "unchecked" => 1,
        "differs" => 2,
        "no local runs" => 3,
        _ => 4,
    };
    for (_, g, ev) in &rows {
        groups.entry(g.as_str()).or_default()[col(state(ev))] += 1;
    }
    let n = |c: usize| {
        if c == 0 {
            "-".to_owned()
        } else {
            c.to_string()
        }
    };
    // A result without local runs (pushed, or from a remote) is unchecked here.
    let table: Vec<Vec<String>> = groups
        .iter()
        .map(|(g, c)| {
            vec![
                (*g).to_owned(),
                c.iter().sum::<usize>().to_string(),
                n(c[0]),
                n(c[1] + c[3]),
                n(c[2]),
                n(c[4]),
            ]
        })
        .collect();
    crate::snapshot::table(
        &[
            "GROUP",
            "JOBS",
            "REPRODUCED",
            "UNCHECKED",
            "DIFFER",
            "NO RESULT",
        ],
        &table,
    );
    if differ > 0 {
        println!(
            "\n{}",
            style::paint(
                style::Stream::Out,
                style::FAILED,
                &format!("{}:", plural(differ, "job differs", "jobs differ"))
            )
        );
        for (id, _, ev) in rows.iter().filter(|r| state(&r.2) == "differs") {
            let e = ev.as_ref().expect("differs has evidence");
            println!(
                "  {id}  {} gave its result, {} other outputs    files: \"xin job diff {} --conflict\"",
                plural(e.agree, "run", "runs"),
                e.differ,
                xin_graph::shell_word(id)
            );
        }
    }
    let unchecked = rows
        .iter()
        .filter(|r| matches!(state(&r.2), "unchecked" | "no local runs"))
        .count();
    if unchecked > 0 {
        println!(
            "\n{} not run again yet: \"xin check\"",
            plural(unchecked, "job", "jobs")
        );
    }
    for note in sc.left_notes() {
        println!("{note}");
    }
    if let Some((session, v)) = store.check_sessions().pass()?.last() {
        let Value::Object(m) = v else {
            return Ok(ExitCode::SUCCESS);
        };
        let start = match m.get("start_ms") {
            Some(Value::Int(t)) => crate::format::utc(*t),
            _ => "?".into(),
        };
        let jobs = match m.get("jobs") {
            Some(Value::Object(j)) => j.len(),
            _ => 0,
        };
        let open = if matches!(m.get("end_ms"), Some(Value::Null) | None) {
            ", interrupted"
        } else {
            ""
        };
        println!(
            "last check: {start} UTC, {} (session {session}{open})",
            plural(jobs, "job", "jobs")
        );
    }
    Ok(if differ > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use xin_store::Digest;

    use super::*;

    #[test]
    fn the_state_of_the_evidence() {
        let state = |agree, differ, conflicted| {
            Evidence {
                agree,
                differ,
                conflicted,
                ..Evidence::default()
            }
            .state()
        };
        assert_eq!(state(0, 0, false), "no local runs");
        assert_eq!(state(1, 0, false), "unchecked");
        assert_eq!(state(2, 0, false), "reproduced");
        assert_eq!(state(3, 0, false), "reproduced");
        assert_eq!(state(3, 1, false), "differs");
        assert_eq!(state(3, 0, true), "differs");
    }

    /// A run's record: its status, when it started, and more.
    fn ran(store: &Store, ih: &Ih, status: &str, start_ms: i64, more: &[(&str, Value)]) {
        let record = [
            ("status", Value::str(status)),
            ("start_ms", Value::Int(start_ms)),
        ];
        let record = Value::object(record.into_iter().chain(more.iter().cloned()));
        store.put_exec_record(ih, &record).unwrap();
    }

    /// The runs behind a result: those that agree and those that don't, and of the latest that
    /// agrees where and how it ran.
    #[test]
    fn evidence_from_the_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let object = |b: &[u8]| store.put_bytes_object(b).unwrap();
        let outputs = |oh: Oh| -> BTreeMap<String, Oh> { [("out".to_owned(), oh)].into() };
        let recorded = |oh: Oh| ("outputs", Value::object([("out", Value::id(oh))]));
        let (a, b, c) = (object(b"a"), object(b"b"), object(b"c"));
        let ih = Ih::new(Digest::of(b"job"));
        assert!(evidence(&store, &store, &ih).unwrap().is_none());

        store.claim(&ih, &outputs(a), None).unwrap();
        let e = evidence(&store, &store, &ih).unwrap().unwrap();
        assert_eq!((e.agree, e.differ, e.conflicted), (0, 0, false));
        let cpus = |n: i64| {
            let cpus = Value::Array((0..n).map(Value::Int).collect());
            let requested = Value::object([("cpus", cpus)]);
            ("resources", Value::object([("requested", requested)]))
        };
        let host = |h: &str| ("host", Value::str(h));
        let forked = ("fork", Value::object([("outcome", Value::str("forked"))]));
        ran(&store, &ih, "failed", 1, &[host("h0")]);
        ran(&store, &ih, "mismatch", 2, &[]);
        ran(&store, &ih, "mismatch", 3, &[]);
        ran(&store, &ih, "ok", 4, &[recorded(b), host("h1")]);
        let first = [
            recorded(a),
            host("h2"),
            ("wall_ms", Value::Int(70)),
            cpus(1),
        ];
        ran(&store, &ih, "ok", 5, &first);
        let second = [
            recorded(a),
            host("h3"),
            ("wall_ms", Value::Int(80)),
            cpus(3),
            forked,
            (
                "cpu",
                Value::object([("level", Value::str("x86-64-v3")), ("shown", Value::Null)]),
            ),
        ];
        ran(&store, &ih, "ok", 6, &second);
        ran(&store, &ih, "ok", 7, &[recorded(a), host("h3")]);
        let e = evidence(&store, &store, &ih).unwrap().unwrap();
        assert_eq!((e.agree, e.differ, e.conflicted), (3, 3, false));
        assert_eq!(e.hosts, ["h2", "h3"].map(str::to_owned).into());
        assert_eq!((e.wall_ms, e.cpus), (Some(80), Some(3)));
        assert_eq!(e.fork.as_deref(), Some("forked"));
        assert_eq!(e.seen, [("x86-64-v3".to_owned(), 1)].into());

        // A copy of the result reproduces nothing.
        let copy = [
            recorded(a),
            ("kind", Value::str("copy")),
            ("wall_ms", Value::Int(1)),
        ];
        ran(&store, &ih, "ok", 8, &copy);
        let e = evidence(&store, &store, &ih).unwrap().unwrap();
        assert_eq!((e.agree, e.wall_ms, e.hosts.len()), (3, Some(80), 2));

        // A conflict whose runs were elsewhere: by its claims.
        let ih = Ih::new(Digest::of(b"other"));
        for oh in [a, b, c] {
            store.claim(&ih, &outputs(oh), None).unwrap();
        }
        let e = evidence(&store, &store, &ih).unwrap().unwrap();
        assert_eq!((e.agree, e.differ, e.conflicted), (0, 2, true));
        assert_eq!(e.state(), "differs");
        ran(&store, &ih, "ok", 1, &[recorded(c)]);
        let e = evidence(&store, &store, &ih).unwrap().unwrap();
        assert_eq!(e.differ, 1);
    }

    /// A source's readings count since the last that differed, in the order they were made.
    #[test]
    fn evidence_from_a_sources_readings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let oh = Oh::new(Digest::of(b"data"));
        let of = |readings: &[(i64, &str)]| {
            let name: Vec<String> = readings.iter().map(|(t, s)| format!("{t}{s}")).collect();
            let ih = Ih::new(Digest::of(name.join(" ").as_bytes()));
            for (t, status) in readings {
                let more = [("wall_ms", Value::Int(*t * 10)), ("host", Value::str("h"))];
                ran(&store, &ih, status, *t, &more);
            }
            let e = source_evidence(&store, &ih, &oh).unwrap();
            (e.agree, e.differ, e.wall_ms, e.state())
        };
        assert_eq!(of(&[]), (1, 0, None, "unchecked"));
        assert_eq!(of(&[(1, "failed")]), (1, 0, None, "unchecked"));
        assert_eq!(
            of(&[(3, "ok"), (1, "ok"), (2, "ok")]),
            (4, 0, Some(30), "reproduced")
        );
        assert_eq!(
            of(&[(3, "mismatch"), (2, "ok"), (1, "ok")]),
            (1, 1, Some(20), "differs")
        );
        assert_eq!(
            of(&[(4, "ok"), (2, "mismatch"), (1, "ok")]),
            (2, 0, Some(40), "reproduced")
        );
    }

    #[test]
    fn a_cpu_to_show() {
        let v = |asked, host| shown_cpu(asked, Some(host)).ok();
        let level = |l| Some(Shown::Level(l));
        assert_eq!(v(None, Level::V4), level(Level::V3));
        assert_eq!(v(None, Level::V3), level(Level::V2));
        assert_eq!(v(None, Level::V2), None);
        assert_eq!(v(Some(ShownCpu::V2), Level::V4), level(Level::V2));
        assert_eq!(v(Some(ShownCpu::V3), Level::V3), None);
        // Another CPU of the same level is another CPU.
        assert_eq!(
            v(Some(ShownCpu::Zen3), Level::V3),
            Some(Shown::Model(Model::Zen3))
        );
        let e = shown_cpu(None, Some(Level::V1)).unwrap_err();
        assert!(e.contains("this CPU is x86-64-v1"), "{e}");
        assert!(shown_cpu(None, None).is_err());
        // Each name is that of what it stands for.
        for c in <ShownCpu as clap::ValueEnum>::value_variants() {
            let name = clap::ValueEnum::to_possible_value(c).unwrap();
            assert_eq!(v(Some(*c), Level::V4).unwrap().as_str(), name.get_name());
        }
    }

    /// Runs on the CPU count, not those elsewhere: a result reproduced on this one often still
    /// needs a run on another.
    #[test]
    fn runs_wanted_on_another_cpu() {
        let ev = |agree, seen: &[(&str, usize)]| Evidence {
            agree,
            seen: seen.iter().map(|(c, n)| ((*c).to_owned(), *n)).collect(),
            ..Evidence::default()
        };
        let v3 = Shown::Level(Level::V3);
        let zen3 = Shown::Model(Model::Zen3);
        let (on3, on4) = (("x86-64-v3", 1), ("x86-64-v4", 1));
        assert_eq!(ev(1, &[on4]).on_another_cpu(v3, 1), (Some(v3), 1));
        // Records that don't say, and a result without runs here.
        assert_eq!(ev(2, &[]).on_another_cpu(v3, 1), (Some(v3), 1));
        assert_eq!(ev(0, &[]).on_another_cpu(v3, 2), (Some(v3), 2));
        let both = ev(2, &[on4, on3]);
        assert_eq!(both.on_another_cpu(v3, 1), (Some(v3), 0));
        assert_eq!(both.on_another_cpu(v3, 3), (Some(v3), 2));
        assert_eq!(both.on_another_cpu(zen3, 1), (Some(zen3), 1));
        // Made on such a CPU: this one, as it is, is the other.
        assert_eq!(ev(1, &[on3]).on_another_cpu(v3, 1), (None, 1));
    }

    #[test]
    fn another_number_of_cpus() {
        assert_eq!([1, 2, 3, 4, 8].map(varied), [2, 1, 2, 2, 4]);
    }

    #[test]
    fn ids_are_shortened() {
        let oh = Oh::new(Digest::of(b"x"));
        assert_eq!(abbrev(&format!("oh_{}", oh.digest.to_hex())), short(&oh));
        assert_eq!(abbrev("0123456789abcdef"), "0123456789ab");
        assert_eq!(abbrev("main"), "main");
    }

    /// What a check says about a job it needs but doesn't check.
    #[test]
    fn lines_of_needed_jobs() {
        let ih = Ih::new(Digest::of(b"x"));
        let oh = Oh::new(Digest::of(b"y"));
        let outputs: BTreeMap<String, Oh> = [("out".to_owned(), oh)].into();
        let built = |claim| Status::Built {
            ih,
            outputs: outputs.clone(),
            claim,
            wall: Duration::from_millis(1500),
            into: None,
            again_for: None,
        };
        let line = |st: &Status| needed_line("a", st);
        let has = |st: &Status, label: &str, what: &str| {
            let l = line(st).unwrap();
            assert!(l.starts_with(label) && l.contains(what), "{l}");
        };
        has(
            &built(ClaimOutcome::Same),
            "built",
            "1.5s  (its outputs were gone)",
        );
        has(
            &built(ClaimOutcome::Conflict {
                canonical: BTreeMap::new(),
            }),
            "built",
            "CONFLICT: differs from its result",
        );
        let failed = Status::Failed {
            why: "exit code 3\nmore\n".into(),
            ih: None,
            record: None,
            kept: None,
            wall: Duration::ZERO,
        };
        has(&failed, "FAILED", "a: exit code 3");
        assert!(!line(&failed).unwrap().contains("more"));
        has(
            &Status::Blocked { ih },
            "BLOCKED",
            "a: an earlier run of it differs",
        );
        let differs = Status::Differs {
            ih,
            before: BTreeMap::new(),
            now: BTreeMap::new(),
            record: None,
        };
        has(&differs, "DIFFERS", "other content than its pin");
        let because = "b failed".into();
        has(&Status::Skipped { because }, "skipped", "a: b failed");
        // Nothing was done for it: no line.
        let cached = Status::Cached {
            ih,
            outputs,
            from: None,
            into: None,
        };
        assert_eq!(line(&cached), None);
    }
}
