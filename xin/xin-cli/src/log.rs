//! `xin job log`: find the runs behind an object or a job and show their logs (D-37).

use crate::err;
use crate::format::{secs, short, utc};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use fs_err as fs;
use xin_store::{Digest, HashKind, Id, Ih, Log, Oh, Pass, Producer, Snap, Store, Value};

use crate::Res;

/// What the user asked about.
pub(crate) enum Target {
    Object(Oh),
    Job(Ih),
    /// An ingest node (or a reference, D-62): its object, and when the build that last
    /// ingested (checked) it ran.
    Ingested {
        oh: Oh,
        snap: Snap,
        time_ms: i64,
        changed: bool,
        reference: bool,
    },
    /// The fork hosts of an id (D-91): their identities.
    Hosts(Vec<Ih>),
    /// A nix node: the store path Nix provided (built or substituted by Nix, not by xin).
    Nix {
        job: String,
        path: String,
    },
}

/// Nix's build log of `path` and where it came from: the store's archive of it (D-106), else
/// Nix (built here, or a binary cache).
fn nix_log(store: &Store, path: &str) -> Option<(Vec<u8>, String)> {
    let archived = xin_store::NixPath::new(path)
        .ok()
        .and_then(|p| store.nix_archive(&p).ok().flatten())
        .and_then(|a| a.log)
        .and_then(|log| store.read_log_bytes(&log));
    match archived {
        Some(text) => Some((text, "this store's archive".to_owned())),
        None => xin_sandbox::nix::build_log(path),
    }
}

/// `job[:output]` (its latest appearance in the history, or in snapshot `snap`), a path in the
/// result view `results`, or a hex prefix of an OH or IH (optionally `oh_`/`ih_`-prefixed).
pub(crate) fn find(store: &Store, results: &Path, what: &str, snap: Option<&Snap>) -> Res<Target> {
    let (job, output) = what.split_once(':').unwrap_or((what, "out"));
    // A job id: its latest appearance in the history (failed runs included), or its entry in
    // the snapshot asked for.
    let found = match snap {
        None => {
            let found = crate::snapshot::latest_job(store, job)?;
            if let Some((sn, j)) = &found {
                crate::snapshot::warn_unfinished(store, job, (sn, j));
            }
            found
        }
        Some(snap) => match crate::snapshot::jobs(store, snap)?.1.remove(job) {
            Some(j) => Some((*snap, j)),
            None => {
                if let Some(hosts) = crate::snapshot::hosts(store, job, Some(snap))? {
                    return Ok(Target::Hosts(hosts));
                }
                return Err(err!(
                    "{job} is not a job of snapshot {} (see `xin job history {}`){}",
                    crate::format::snap8(snap),
                    xin_graph::shell_word(job),
                    crate::snapshot::did_you_mean(store, job, Some(snap))
                ));
            }
        },
    };
    if let Some((snap, j)) = found {
        let get = |k: &str| match j.get(k) {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        };
        // Nodes xin runs nothing for have no logs: say what they are instead.
        match get("state").as_deref() {
            Some("resolved") => {
                return Ok(Target::Nix {
                    job: job.to_owned(),
                    path: get("nix_path").unwrap_or_default(),
                });
            }
            Some(state @ ("ingested" | "referenced")) => {
                let oh = match j.get("outputs") {
                    Some(Value::Object(o)) => match o.get("out") {
                        Some(Value::Str(oh)) => Oh::parse(oh).pass()?,
                        _ => return Err(err!("{job}: snapshot entry without an output")),
                    },
                    _ => return Err(err!("{job}: snapshot entry without an output")),
                };
                let time_ms = store
                    .history()
                    .pass()?
                    .iter()
                    .rev()
                    .find(|e| e.snap == snap)
                    .map_or(0, |e| e.time_ms);
                let changed = j.get("changed") == Some(&Value::Bool(true));
                let reference = state == "referenced";
                return Ok(Target::Ingested {
                    oh,
                    snap,
                    time_ms,
                    changed,
                    reference,
                });
            }
            _ => {}
        }
        if !what.contains(':')
            && let Some(ih) = get("ih").and_then(|s| crate::snapshot::parse_id::<Ih>(&s))
        {
            return Ok(Target::Job(ih));
        }
        if let Some(Value::Object(outs)) = j.get("outputs") {
            return match outs.get(output) {
                Some(Value::Str(oh)) => Ok(Target::Object(Oh::parse(oh).pass()?)),
                _ => Err(err!(
                    "{job} has no output {output:?}; pick one with {job}:<output> ({})",
                    outs.keys().cloned().collect::<Vec<_>>().join(", ")
                )),
            };
        }
        let state = get("state").unwrap_or_default();
        let declared = crate::snapshot::declared(store, &snap, job)
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        let snap = crate::format::snap8(&snap);
        // A failure before any run (a nix node, a graph error): its error is all there is.
        let because = match get("why") {
            Some(why) if state == "failed" => format!(
                "it failed before xin ran anything for it (snapshot {snap}). The error:\n{}",
                why.trim_end()
                    .lines()
                    .map(|l| if l.is_empty() {
                        String::new()
                    } else {
                        format!("    {l}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            Some(why) => format!("it was {state} in snapshot {snap}: {why}"),
            None => format!("it was {state} in snapshot {snap}"),
        };
        return Err(err!("{job}{declared} has no log: {because}"));
    }
    // A fork host's id (D-91), in the latest build's graph.
    if let Some(hosts) = crate::snapshot::hosts(store, what, None)? {
        return Ok(Target::Hosts(hosts));
    }
    // A path into the store (D-60): the object it points into.
    if let Some(oh) = path_object(results, what) {
        return Ok(Target::Object(oh));
    }

    match hash_prefix(store, what) {
        Some(id) => Ok(match id? {
            id if id.kind == HashKind::Oh => Target::Object(Oh::new(id.digest)),
            id => Target::Job(Ih::new(id.digest)),
        }),
        None => Err(err!(
            "{what:?}: not a job, not a path into the store (in {} or another result view) and \
             not a hash prefix (≥ 4 hex characters). Failed jobs have no result; use the ih \
             from `xin build` or `xin failed list`{}",
            results.display(),
            crate::snapshot::did_you_mean(store, job, snap)
        )),
    }
}

/// `what` as a hash prefix of an object or a job: `oh_…`, `ih_…`, or bare hex (≥ 4
/// characters). `None` when it isn't shaped like one; an error when nothing in the store
/// matches, or more than one thing does.
pub(crate) fn hash_prefix(store: &Store, what: &str) -> Option<Res<Id>> {
    let (kinds, prefix): (&[HashKind], &str) = match what.split_once('_') {
        Some(("oh", p)) => (&[HashKind::Oh], p),
        Some(("ih", p)) => (&[HashKind::Ih], p),
        _ => (&[HashKind::Oh, HashKind::Ih], what),
    };
    if prefix.len() < 4 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let prefix = prefix.to_ascii_lowercase();
    let mut found = Vec::new();
    for kind in kinds {
        let dir = match kind {
            HashKind::Oh => "o",
            _ => "x",
        };
        let Ok(it) = fs::read_dir(store.root().join(dir).join(&prefix[..2])) else {
            continue;
        };
        for e in it.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix)
                && let Ok(d) = Digest::from_hex(&name)
            {
                found.push(Id::new(*kind, d));
            }
        }
    }
    Some(match &found[..] {
        [] => Err(err!("nothing in the store matches {what:?}")),
        [id] => Ok(*id),
        many => Err(err!(
            "{what:?} is ambiguous: {}",
            many.iter()
                .map(|i| format!("{}_{}", i.kind.prefix(), &i.digest.to_hex()[..12]))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    })
}

/// The object a path points into, following its links: `what` as given (relative to the current
/// directory: any result view, `results-<export>/…`, `results@<snap>/…`, or a path into a
/// store), else `what` inside the default view `results`. A path inside an object counts too.
pub(crate) fn path_object(results: &Path, what: &str) -> Option<Oh> {
    [Path::new(what).to_path_buf(), results.join(what)]
        .iter()
        .find_map(|p| {
            fs::canonicalize(p)
                .ok()
                .and_then(|t| xin_graph::results::object_of(&t))
        })
}

/// What a path into the store or a hash given for a job id is.
pub(crate) enum PathIs {
    /// Output `output` of job `job`, in snapshot `snap` (the latest that has it).
    Output {
        job: String,
        output: String,
        snap: Snap,
    },
    /// Job `job` as it was in snapshot `snap` (the latest with that ih).
    Job { job: String, snap: Snap },
    /// One of a snapshot's own objects, not a job's output.
    Snapshot(SnapshotPart),
    /// A job that ran but that no snapshot has (D-153): built for the graph program's reads
    /// before the program failed or was stopped. Its runs are all there is.
    Run(Ih),
}

/// For commands that take a job id: when `what` is not a job of the history (nor a glob) but a
/// path into the store, or an object's or job's hash (`oh_…`, `ih_…`, a hex prefix), what it
/// is: a job's output, a job, or one of a snapshot's own objects. `None` when `what` is to be
/// taken as a job id.
pub(crate) fn job_of_path(store: &Store, results: &Path, what: &str) -> Res<Option<PathIs>> {
    if xin_graph::glob::is_glob(what) || crate::snapshot::latest_job(store, what)?.is_some() {
        return Ok(None);
    }
    let oh = match path_object(results, what) {
        Some(oh) => oh,
        None => match hash_prefix(store, what) {
            // Bare hex that matches nothing is taken as a job id: its error says so.
            None => return Ok(None),
            Some(Err(_)) if !what.starts_with("oh_") && !what.starts_with("ih_") => {
                return Ok(None);
            }
            Some(id) => match id? {
                id if id.kind == HashKind::Oh => Oh::new(id.digest),
                id => return job_of_ih(store, what, &Ih::new(id.digest)).map(Some),
            },
        },
    };
    let mut seen = std::collections::BTreeSet::new();
    for e in store.history().pass()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let Ok((_, jobs)) = crate::snapshot::jobs(store, &e.snap) else {
            continue;
        };
        for (id, j) in &jobs {
            let Some(Value::Object(outs)) = j.get("outputs") else {
                continue;
            };
            for (name, v) in outs {
                if let Value::Str(s) = v
                    && crate::snapshot::parse_id::<Oh>(s) == Some(oh)
                {
                    return Ok(Some(PathIs::Output {
                        job: id.clone(),
                        output: name.clone(),
                        snap: e.snap,
                    }));
                }
            }
        }
    }
    if let Some(part) = SnapshotPart::find(store, &oh)? {
        return Ok(Some(PathIs::Snapshot(part)));
    }
    Err(err!(
        "{what} is object oh_{}, but no job in the history has it as an output",
        short(&oh)
    ))
}

/// The job with ih `ih`, as the latest snapshot that has it records it; a job no snapshot has
/// when it only has runs (D-153).
fn job_of_ih(store: &Store, what: &str, ih: &Ih) -> Res<PathIs> {
    let mut seen = std::collections::BTreeSet::new();
    for e in store.history().pass()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let Ok((_, jobs)) = crate::snapshot::jobs(store, &e.snap) else {
            continue;
        };
        for (id, j) in &jobs {
            if let Some(Value::Str(s)) = j.get("ih")
                && crate::snapshot::parse_id::<Ih>(s) == Some(*ih)
            {
                return Ok(PathIs::Job {
                    job: id.clone(),
                    snap: e.snap,
                });
            }
        }
    }
    if !store.exec_records(ih).pass()?.is_empty() {
        return Ok(PathIs::Run(*ih));
    }
    Err(err!(
        "{what} is job ih_{}, but no snapshot in the history has it (`xin job log {what}` shows its runs)",
        short(ih)
    ))
}

/// One of a snapshot's own objects: its graph, `xin.lock` before or after its build, or a file
/// the graph program was made from.
pub(crate) struct SnapshotPart {
    pub oh: Oh,
    pub snap: Snap,
    pub kind: Part,
}

pub(crate) enum Part {
    Graph,
    LockBefore,
    LockAfter,
    /// A nested project's lock after it (D-205): that project's folder.
    NestedLock(String),
    /// The file's path, as the snapshot records it.
    Source(String),
}

impl SnapshotPart {
    /// What `oh` is to the latest snapshot that keeps it, if one does.
    pub(crate) fn find(store: &Store, oh: &Oh) -> Res<Option<SnapshotPart>> {
        let is = |v: Option<&Value>| matches!(v, Some(Value::Str(s)) if crate::snapshot::parse_id::<Oh>(s) == Some(*oh));
        let mut seen = std::collections::BTreeSet::new();
        for e in store.history().pass()?.iter().rev() {
            if !seen.insert(e.snap) {
                continue;
            }
            let Ok(Value::Object(m)) = store.snapshot(&e.snap) else {
                continue;
            };
            let kind = if is(m.get("graph")) {
                Part::Graph
            } else if is(m.get("config_before")) {
                Part::LockBefore
            } else if is(m.get("config_after")) {
                Part::LockAfter
            } else if let Some(Value::Object(sources)) = m.get("sources")
                && let Some((path, _)) = sources.iter().find(|(_, v)| is(Some(v)))
            {
                Part::Source(path.clone())
            } else if let Some((project, _)) = crate::snapshot::nested_locks(&m)
                .into_iter()
                .find(|(_, lock)| lock == oh)
            {
                Part::NestedLock(project)
            } else {
                continue;
            };
            return Ok(Some(SnapshotPart {
                oh: *oh,
                snap: e.snap,
                kind,
            }));
        }
        Ok(None)
    }

    /// `label  value` lines, as `xin job show` prints a job.
    pub(crate) fn lines(&self, store: &Store) -> Vec<(&'static str, String)> {
        let snap = crate::format::snap8(&self.snap);
        let mut l = vec![
            (
                "object",
                crate::job::shown_path(&store.object_path(&self.oh), ""),
            ),
            ("oh", format!("oh_{}", self.oh.digest.to_hex())),
        ];
        match &self.kind {
            Part::Graph => {
                l.push(("is", format!("the graph of snapshot {snap}")));
                l.push(("see", format!("xin snapshot show {snap} --graph")));
            }
            Part::LockBefore | Part::LockAfter => {
                let when = match self.kind {
                    Part::LockBefore => "before",
                    _ => "after",
                };
                l.push((
                    "is",
                    format!("xin.lock {when} the build of snapshot {snap}"),
                ));
                l.push(("see", format!("xin snapshot show {snap}")));
            }
            Part::NestedLock(project) => {
                l.push((
                    "is",
                    format!("{project}/xin.lock after the build of snapshot {snap}"),
                ));
                l.push(("see", format!("xin snapshot show {snap}")));
            }
            Part::Source(path) => {
                l.push((
                    "is",
                    format!("a file the graph program of snapshot {snap} was made from"),
                ));
                l.push(("file", path.clone()));
                l.push((
                    "see",
                    format!(
                        "xin snapshot show {snap} --source {}",
                        crate::job::word(path)
                    ),
                ));
            }
        }
        l
    }

    /// For `--json`: full ids, an absolute path.
    pub(crate) fn json(&self, store: &Store) -> Value {
        let (is, source) = match &self.kind {
            Part::Graph => ("graph", None),
            Part::LockBefore => ("config_before", None),
            Part::LockAfter => ("config_after", None),
            Part::NestedLock(p) => ("nested_lock", Some(p)),
            Part::Source(p) => ("source", Some(p)),
        };
        let mut m = vec![
            (
                "object",
                Value::str(crate::job::abs_path(&store.object_path(&self.oh))),
            ),
            ("oh", Value::id(self.oh)),
            ("snapshot", Value::id(self.snap)),
            ("is", Value::str(is)),
        ];
        if let Some(p) = source {
            m.push(("source", Value::str(p)));
        }
        Value::object(m)
    }
}

/// A field of an execution record's measured usage (`resources.used`, D-32).
fn used(rec: &BTreeMap<String, Value>, k: &str) -> Option<u64> {
    let Some(Value::Object(r)) = rec.get("resources") else {
        return None;
    };
    let Some(Value::Object(u)) = r.get("used") else {
        return None;
    };
    match u.get(k) {
        Some(Value::Int(i)) => u64::try_from(*i).ok(),
        _ => None,
    }
}

/// A run's CPU time and peak memory, for the run list: fixed width, blank without a measurement
/// (copies, fork hosts, records from before D-32).
fn usage_short(rec: &BTreeMap<String, Value>) -> String {
    match (
        used(rec, "cpu_user_us"),
        used(rec, "cpu_system_us"),
        used(rec, "memory_peak_bytes"),
    ) {
        (Some(u), Some(s), Some(m)) => {
            format!(
                "cpu {:>8}  peak {:>10}",
                secs(u + s),
                crate::format::human(m)
            )
        }
        _ => " ".repeat(4 + 8 + 7 + 10),
    }
}

/// Everything measured about a run, labelled (`xin job show`, one per line; `--json`).
pub(crate) fn usage_parts(rec: &BTreeMap<String, Value>) -> Option<Vec<(&'static str, String)>> {
    let (u, s) = (used(rec, "cpu_user_us")?, used(rec, "cpu_system_us")?);
    let mut parts = vec![(
        "cpu",
        format!("{} (user {}, system {})", secs(u + s), secs(u), secs(s)),
    )];
    if let Some(m) = used(rec, "memory_peak_bytes") {
        let requested = match rec.get("resources") {
            Some(Value::Object(r)) => match r.get("requested") {
                Some(Value::Object(q)) => match q.get("memory_bytes") {
                    Some(Value::Int(b)) => u64::try_from(*b).ok(),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let of = requested
            .map(|q| format!(" of {} reserved", crate::format::human(q)))
            .unwrap_or_default();
        parts.push(("memory", format!("{} peak{of}", crate::format::human(m))));
    }
    if let (Some(r), Some(w)) = (used(rec, "read_bytes"), used(rec, "write_bytes")) {
        parts.push((
            "io",
            format!(
                "read {}, wrote {}",
                crate::format::human(r),
                crate::format::human(w)
            ),
        ));
    }
    if let Some(p) = used(rec, "pids_peak") {
        parts.push(("processes", format!("{p} at most")));
    }
    if let Some(k) = used(rec, "oom_kills").filter(|k| *k > 0) {
        parts.push(("oom", format!("{k} killed for lack of memory")));
    }
    Some(parts)
}

/// Everything measured about a run, in one line (`xin job log --run`).
fn usage_detail(rec: &BTreeMap<String, Value>) -> Option<String> {
    let parts = usage_parts(rec)?;
    Some(
        parts
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// Every IH job `job` had in the snapshots of the history, in the order they first appear.
/// A renamed job (D-95) starts over: the old id's runs are under the old id.
pub(crate) fn versions(store: &Store, job: &str) -> Res<Vec<Ih>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut ihs = Vec::new();
    for e in store.history().pass()? {
        if !seen.insert(e.snap) {
            continue;
        }
        let Ok((_, jobs)) = crate::snapshot::jobs(store, &e.snap) else {
            continue;
        };
        if let Some(Value::Str(ih)) = jobs.get(job).and_then(|j| j.get("ih"))
            && let Some(ih) = crate::snapshot::parse_id::<Ih>(ih)
            && !ihs.contains(&ih)
        {
            ihs.push(ih);
        }
    }
    Ok(ihs)
}

pub(crate) struct Run {
    pub(crate) ih: Ih,
    pub(crate) rel: String,
    pub(crate) rec: BTreeMap<String, Value>,
}

/// The runs of `ihs`, in the order `xin job log` numbers them (by start time).
pub(crate) fn runs_of(store: &Store, ihs: &[Ih]) -> Res<Vec<Run>> {
    let mut runs = Vec::new();
    for ih in ihs {
        for (rel, rec) in store.exec_records(ih).pass()? {
            if let Value::Object(rec) = rec {
                runs.push(Run { ih: *ih, rel, rec });
            }
        }
    }
    runs.sort_by_key(|r| r.int("start_ms"));
    Ok(runs)
}

impl Run {
    pub(crate) fn int(&self, k: &str) -> i64 {
        match self.rec.get(k) {
            Some(Value::Int(i)) => *i,
            _ => 0,
        }
    }
    pub(crate) fn str(&self, k: &str) -> String {
        match self.rec.get(k) {
            Some(Value::Str(s)) => s.clone(),
            Some(Value::Int(i)) => i.to_string(),
            _ => String::new(),
        }
    }
    fn log(&self, which: &str) -> Option<Log> {
        let Some(Value::Object(logs)) = self.rec.get("logs") else {
            return None;
        };
        match logs.get(which) {
            Some(Value::Str(s)) => Log::parse(s).ok(),
            _ => None,
        }
    }
    fn produced(&self, oh: &Oh) -> bool {
        matches!(self.rec.get("outputs"), Some(Value::Object(m)) if m.values().any(|v| *v == Value::id(*oh)))
    }
}

/// `streams`: which logs to print, in order (`stdout`, `stderr`). With both (or `all`), each
/// gets a header on stderr, and an empty one is only named; one stream alone is printed bare,
/// without the run list (unless `all`).
/// `history`: the runs of every version of job id `what` (each IH it had over the snapshots),
/// not only of the one in the latest (or chosen) snapshot. `run`: show the log of this run (the
/// `N` of `run N/M` in the list) instead of the latest one's.
#[allow(clippy::too_many_arguments)]
pub fn log(
    store: &Store,
    results: &Path,
    what: &str,
    snap: Option<&Snap>,
    streams: &[&str],
    list_only: bool,
    all: bool,
    history: bool,
    run: Option<usize>,
) -> Res<bool> {
    let mut runs = Vec::new();
    let mut ingested = false;
    let mut err = std::io::stderr().lock();
    // One stream of one run (`--stdout`, `--stderr`): just the log, no run list.
    let bare = streams.len() == 1 && !list_only && !all;
    // Numbers are those `--run` takes. The plain log lists the current version's runs only, so
    // it has none (D-184).
    let numbered = list_only || all || history || run.is_some();
    let mut every_version = history;
    let target = if history {
        if let Some((job, _)) = what.split_once(':') {
            return Err(err!("--history takes a job id, not an output: {job}"));
        }
        let ihs = versions(store, what)?;
        if ihs.is_empty() {
            return Err(err!(
                "{what}: no snapshot has a job with this id that ran (see `xin job history {}`)",
                xin_graph::shell_word(what)
            ));
        }
        if !bare {
            writeln!(err, "{what}: {} version(s) over the history", ihs.len()).pass()?;
        }
        Target::Hosts(ihs)
    } else {
        let found = find(store, results, what, snap);
        // The runs of a job id, listed, all shown or picked by number, are those of every
        // version it had (D-184); also when its latest one failed before anything ran.
        match found {
            Ok(Target::Job(_)) | Err(_) if numbered && snap.is_none() => {
                let mut ihs = versions(store, what)?;
                match found {
                    found if ihs.is_empty() => found?,
                    Ok(Target::Job(ih)) if !ihs.contains(&ih) => {
                        ihs.push(ih);
                        every_version = true;
                        Target::Hosts(ihs)
                    }
                    _ => {
                        every_version = true;
                        Target::Hosts(ihs)
                    }
                }
            }
            found => found?,
        }
    };
    match target {
        // Nix built (or substituted) it: its log is Nix's build log, which Nix keeps itself.
        Target::Nix { job, path } => {
            let Some((text, from)) = nix_log(store, &path) else {
                return Err(err!(
                    "{job} is a nix node: Nix provided {path}, and has no build log for it \
                     (substituted from a cache that keeps none, or its log was removed)"
                ));
            };
            if list_only {
                writeln!(
                    err,
                    "{job} is a nix node: Nix provided {path}; Nix has its build log (from {from})"
                )
                .pass()?;
            } else if !bare {
                writeln!(
                    err,
                    "{job} is a nix node: Nix provided {path}; its build log, from {from}:"
                )
                .pass()?;
            }
            if !list_only {
                let mut out = std::io::stdout().lock();
                out.write_all(&text).pass()?;
                out.flush().pass()?;
            }
            return Ok(true);
        }
        Target::Ingested {
            oh,
            snap,
            time_ms,
            changed,
            reference: true,
        } => {
            writeln!(err, "{what} is a reference node: xin uses the data where it is, nothing ran, so there is no log.").pass()?;
            let name = store.named_reference(&oh).map(|(_, name)| name);
            let data = store.reference_data(&oh, name.as_deref());
            writeln!(err, "  content   oh_{} (pinned in xin.lock)", short(&data)).pass()?;
            match store.reference_path(&oh) {
                Some(p) => writeln!(err, "  at        {}", p.display()).pass()?,
                None => writeln!(
                    err,
                    "  at        (no longer: the data changed or the store forgot it)"
                )
                .pass()?,
            }
            let new = if changed {
                ", newly pinned"
            } else {
                ", unchanged"
            };
            writeln!(
                err,
                "  checked   by the build started {} UTC ({}{new})",
                utc(time_ms),
                crate::format::snap8(&snap)
            )
            .pass()?;
            return Ok(true);
        }
        Target::Ingested {
            oh,
            snap,
            time_ms,
            changed,
            ..
        } => {
            writeln!(
                err,
                "{what} is an ingest node: xin copied it in, nothing ran, so there is no log."
            )
            .pass()?;
            writeln!(err, "  content   oh_{}", short(&oh)).pass()?;
            for p in store.producers(&oh).pass()? {
                if let Producer::Ingest { path, first_seen } = p {
                    writeln!(
                        err,
                        "  from      {}  (this content first seen there {} UTC)",
                        String::from_utf8_lossy(&path),
                        utc(first_seen * 1000)
                    )
                    .pass()?;
                }
            }
            let new = if changed {
                ", new content"
            } else {
                ", unchanged"
            };
            writeln!(
                err,
                "  ingested  by the build started {} UTC ({}{new})",
                utc(time_ms),
                crate::format::snap8(&snap)
            )
            .pass()?;
            return Ok(true);
        }
        Target::Object(oh) => {
            let producers = store.producers(&oh).pass()?;
            if producers.is_empty() {
                // One of a snapshot's own objects: no job made it, so no log; what it is.
                if let Some(part) = SnapshotPart::find(store, &oh)? {
                    for (head, text) in part.lines(store) {
                        writeln!(err, "{head:<9}{text}").pass()?;
                    }
                    return Ok(true);
                }
                writeln!(err, "oh_{}: no producer recorded", short(&oh)).pass()?;
            }
            for p in producers {
                match p {
                    Producer::Ingest { path, first_seen } => {
                        ingested = true;
                        writeln!(
                            err,
                            "oh_{}: ingested from {} (first seen {} UTC)",
                            short(&oh),
                            String::from_utf8_lossy(&path),
                            utc(first_seen * 1000)
                        )
                        .pass()?;
                    }
                    Producer::Job(ih) => {
                        for (rel, rec) in store.exec_records(&ih).pass()? {
                            let Value::Object(rec) = rec else { continue };
                            let r = Run { ih, rel, rec };
                            if r.produced(&oh) {
                                runs.push(r);
                            }
                        }
                    }
                }
            }
        }
        Target::Job(ih) => {
            for (rel, rec) in store.exec_records(&ih).pass()? {
                if let Value::Object(rec) = rec {
                    runs.push(Run { ih, rel, rec });
                }
            }
            if runs.is_empty() {
                writeln!(err, "ih_{}: no runs recorded", short(&ih)).pass()?;
            }
        }
        // All runs of these IHs: a fork host's (D-91; its log is its prelude's output), or with
        // `every_version` a job id's.
        Target::Hosts(ids) => {
            for ih in &ids {
                for (rel, rec) in store.exec_records(ih).pass()? {
                    if let Value::Object(rec) = rec {
                        runs.push(Run { ih: *ih, rel, rec });
                    }
                }
            }
            if runs.is_empty() && every_version {
                writeln!(err, "{what}: no runs recorded").pass()?;
            } else if runs.is_empty() {
                writeln!(err, "{what} is a fork host; none was started for its jobs yet (they ran cold, or not here)").pass()?;
            }
        }
    }
    runs.sort_by_key(|r| r.int("start_ms"));
    for (i, r) in runs.iter().enumerate().filter(|_| !bare) {
        let detail = r.str("detail");
        let mut status = if detail.is_empty() {
            r.str("status")
        } else {
            format!("{} ({detail})", r.str("status"))
        };
        // A fork host (D-91): what its prelude took, and what it served.
        if r.str("kind") == "fork-host" {
            let ready = match r.rec.get("ready_ms") {
                Some(Value::Int(ms)) => format!("prelude {:.1}s", *ms as f64 / 1000.0),
                _ => "prelude unfinished".to_owned(),
            };
            status = format!(
                "{status}; host, {} cpu(s), {ready}, {} job(s) forked",
                r.int("cpus"),
                r.int("forked")
            );
        }
        // Copies between stores (D-45) are runs too, without logs.
        if xin_store::is_copy(&r.rec) {
            let to = r.str("to");
            status = format!(
                "copied to {} ({})",
                if to.is_empty() { "(project)" } else { &to },
                status
            );
        }
        let number = match numbered {
            true => format!(" {}/{}", i + 1, runs.len()),
            false => String::new(),
        };
        writeln!(
            err,
            "run{number}  {} UTC  {:>7.1}s  {}  {}  job {}  ih_{}  {}",
            utc(r.int("start_ms")),
            r.int("wall_ms") as f64 / 1000.0,
            usage_short(&r.rec),
            status,
            r.str("job_id"),
            short(&r.ih),
            r.rel
        )
        .pass()?;
    }
    if list_only || runs.is_empty() {
        return Ok(ingested || !runs.is_empty());
    }
    let n = runs.len();
    let with_logs = |r: &&Run| r.log("stdout").is_some() || r.log("stderr").is_some();
    let shown: Vec<&Run> = match run {
        Some(k) if k == 0 || k > n => {
            return Err(err!(
                "there is no run {k}: {what} has {n} run(s), numbered 1 to {n}"
            ));
        }
        Some(k) => {
            if let Some(u) = usage_detail(&runs[k - 1].rec) {
                writeln!(err, "run {k}/{n} used {u}").pass()?;
            }
            vec![&runs[k - 1]]
        }
        None if all => runs.iter().collect(),
        None => runs.iter().rfind(with_logs).into_iter().collect(),
    };
    let mut out = LineEnd {
        to: std::io::stdout().lock(),
        mid_line: false,
    };
    for (i, r) in shown.iter().enumerate() {
        let idx = if all {
            i + 1
        } else {
            runs.iter()
                .position(|x| std::ptr::eq(x, *r))
                .map_or(n, |p| p + 1)
        };
        let name = match numbered {
            true => format!("run {idx}/{n}"),
            false => "the latest run".to_owned(),
        };
        for which in streams {
            let log = r.log(which);
            // By its id, the hash of its bytes: the file in the store is compressed.
            let nothing = Log::new(Digest::of(b""));
            let empty = match &log {
                None => " (none recorded)",
                Some(id) if *id == nothing => " (empty)",
                Some(_) => "",
            };
            // A single stream of a single run is printed bare.
            if streams.len() > 1 || all {
                // A log that doesn't end its last line would have the header on it. The newline
                // goes with the header, to stderr: stdout stays exactly what the job wrote.
                if std::mem::take(&mut out.mid_line) {
                    writeln!(err).pass()?;
                }
                writeln!(err, "── {which} of {name}{empty} ──").pass()?;
                err.flush().pass()?;
            } else if log.is_none() {
                writeln!(err, "{name} has no {which} recorded").pass()?;
            }
            if let Some(id) = log.filter(|id| *id != nothing) {
                let p = store.log_path(&id);
                std::io::copy(
                    &mut zstd::Decoder::new(fs::File::open(p).pass()?).pass()?,
                    &mut out,
                )
                .pass()?;
                out.flush().pass()?;
            }
        }
        out.flush().pass()?;
    }
    Ok(true)
}

/// Passes what is written on to `to`, and knows whether that ended in the middle of a line.
struct LineEnd<W> {
    to: W,
    mid_line: bool,
}

impl<W: Write> Write for LineEnd<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.to.write(buf)?;
        if let Some(last) = buf[..n].last() {
            self.mid_line = *last != b'\n';
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// The end of one of a run's logs, for the `FAILED` block of a build.
pub(crate) struct Tail {
    /// Its last lines (at most the `n` asked for), without blank ones at the end.
    pub lines: Vec<String>,
    /// How many lines the whole log has.
    pub total: usize,
}

/// The last `n` lines of log `which` (`stdout`, `stderr`) of the run whose execution record is
/// at `record`; `None` without a record or that log.
pub(crate) fn log_tail(store: &Store, record: &str, which: &str, n: usize) -> Option<Tail> {
    use std::io::Read;
    const WINDOW: usize = 64 * 1024;
    const WIDTH: usize = 200;
    let Value::Object(rec) =
        Value::decode_lenient(&fs::read(store.root().join(record)).ok()?).ok()?
    else {
        return None;
    };
    let Some(Value::Object(logs)) = rec.get("logs") else {
        return None;
    };
    let Some(Value::Str(id)) = logs.get(which) else {
        return None;
    };
    let f = fs::File::open(store.log_path(&Log::parse(id).ok()?)).ok()?;
    let dec = &mut zstd::Decoder::new(f).ok()?;
    let mut buf = [0u8; WINDOW];
    let mut pos = 0;
    let mut total = 0;
    let mut newlines = 0;
    let mut last = b'\n';
    loop {
        let read_bytes = dec.read(&mut buf[pos..]).ok()?;
        if read_bytes == 0 {
            break;
        }
        let got = &buf[pos..pos + read_bytes];
        newlines += got.iter().filter(|&&b| b == b'\n').count();
        last = got[read_bytes - 1];
        pos = (pos + read_bytes) % WINDOW;
        total += read_bytes;
    }
    // A last line without a newline counts too.
    let total_lines = newlines + usize::from(last != b'\n');
    let tail = if total <= WINDOW {
        &buf[..total]
    } else {
        buf.rotate_left(pos);
        &buf
    };

    let text = String::from_utf8_lossy(tail);
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // The first line of the window is cut: not worth showing, unless it is all there is.
    let cut = total > WINDOW && lines.len() == 1;
    if total > WINDOW && lines.len() > 1 {
        lines.remove(0);
    }
    let lines = lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| {
            // A progress bar's line is what its last carriage return left: one at the end
            // only moves the cursor.
            let l = l.trim_end_matches('\r');
            let (whole, l) = match l.rsplit_once('\r') {
                Some((_, l)) => (true, l),
                None => (!cut, l),
            };
            let len = l.chars().count();
            if len <= WIDTH {
                l.to_owned()
            } else if whole {
                l.chars().take(WIDTH).chain(['…']).collect()
            } else {
                // Its start is gone: its end.
                ['…']
                    .into_iter()
                    .chain(l.chars().skip(len - WIDTH))
                    .collect()
            }
        })
        .collect();
    Some(Tail {
        lines,
        total: total_lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(json: &str) -> BTreeMap<String, Value> {
        match Value::decode_lenient(json.as_bytes()).unwrap() {
            Value::Object(m) => m,
            v => panic!("{v:?}"),
        }
    }

    /// What a run used, short for the list and labelled for `xin job show`.
    #[test]
    fn what_a_run_used() {
        let rec = record(
            r#"{"resources": {
                "requested": {"memory_bytes": 4294967296},
                "used": {"cpu_user_us": 3000000, "cpu_system_us": 1000000,
                         "memory_peak_bytes": 1048576, "read_bytes": 2048, "write_bytes": 1024,
                         "pids_peak": 7, "oom_kills": 1}}}"#,
        );
        let human = crate::format::human;
        let s = usage_short(&rec);
        assert_eq!(
            s,
            format!("cpu {:>8}  peak {:>10}", secs(4_000_000), human(1 << 20))
        );
        assert_eq!(
            usage_parts(&rec).unwrap(),
            [
                (
                    "cpu",
                    format!(
                        "{} (user {}, system {})",
                        secs(4_000_000),
                        secs(3_000_000),
                        secs(1_000_000)
                    )
                ),
                (
                    "memory",
                    format!("{} peak of {} reserved", human(1 << 20), human(1 << 32))
                ),
                ("io", format!("read {}, wrote {}", human(2048), human(1024))),
                ("processes", "7 at most".to_owned()),
                ("oom", "1 killed for lack of memory".to_owned()),
            ]
        );

        // Nothing killed, nothing reserved: neither is said.
        let rec = record(
            r#"{"resources": {"used": {"cpu_user_us": 1, "cpu_system_us": 2,
                "memory_peak_bytes": 1024, "oom_kills": 0}}}"#,
        );
        let parts = usage_parts(&rec).unwrap();
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(parts[1].1, format!("{} peak", human(1024)));

        // Not measured: blank, as wide as a measurement.
        let none = record(r#"{"resources": {"requested": {}}}"#);
        assert_eq!(usage_parts(&none), None);
        assert!(usage_short(&none).trim().is_empty());
        assert_eq!(usage_short(&none).len(), s.len());
    }
}
