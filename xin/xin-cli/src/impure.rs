//! Impure jobs (D-197): which the command line names, and `xin job impure`, which says what they
//! would do.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};

use xin_graph::eval::ImpureEvent;
use xin_graph::format::{BuildNode, Cpus, InputExpr, RefExpr};
use xin_graph::{Graph, Node, shell_word};
use xin_sandbox::JobKind;
use xin_store::{Digest, Ih, LockFile, Oh, Pass, Running, Store, Value};

use crate::context::Ctx;
use crate::error::Wrap as _;
use crate::format::{duration, plural, short, status};
use crate::snapshot::parse_id;
use crate::suggest::did_you_mean;
use crate::{Res, err, style};

/// Hex digits of a grant.
const GRANT: usize = 32;

/// One `--run`.
struct Wanted {
    job: String,
    matcher: xin_graph::glob::GlobMatcher,
    grant: Option<String>,
}

/// The impure jobs the command line names.
pub(crate) struct Allowed {
    wanted: Vec<Wanted>,
    /// The jobs and grants xin said don't match.
    changed: Mutex<BTreeSet<(String, String)>>,
    /// The jobs that ran.
    ran: Mutex<BTreeSet<String>>,
}

impl Allowed {
    /// `given`: `<job|glob>` or `<job|glob>@<grant>`.
    pub(crate) fn new(given: &[String]) -> Res<Allowed> {
        let wanted = given
            .iter()
            .map(|g| {
                // A job id may have an `@` of its own.
                let (job, grant) = match g.rsplit_once('@') {
                    Some((job, x))
                        if x.len() == GRANT && x.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        (job, Some(x.to_ascii_lowercase()))
                    }
                    _ => (g.as_str(), None),
                };
                Ok(Wanted {
                    job: job.to_owned(),
                    matcher: xin_graph::glob::glob_matcher(job).wrap(|e| format!("{job}: {e}"))?,
                    grant,
                })
            })
            .collect::<Res<_>>()?;
        Ok(Allowed {
            wanted,
            changed: Mutex::default(),
            ran: Mutex::default(),
        })
    }

    /// The jobs and globs, without their grants.
    pub(crate) fn jobs(&self) -> Vec<String> {
        self.wanted.iter().map(|w| w.job.clone()).collect()
    }

    /// Does each name an impure job of `graph`?
    pub(crate) fn check(&self, graph: &Graph) -> Res<()> {
        for w in &self.wanted {
            if !impure_jobs(graph).any(|(id, _)| w.matcher.is_match(id)) {
                return Err(none_like(graph, &w.job));
            }
        }
        Ok(())
    }

    /// May impure job `id` of `graph` run? Says so if it isn't what its grant is for.
    pub(crate) fn may(&self, root: &Path, graph: &Graph, id: &str) -> bool {
        let mut stale = None;
        for w in self.wanted.iter().filter(|w| w.matcher.is_match(id)) {
            let Some(given) = &w.grant else {
                return true;
            };
            match graph.nodes.get(id) {
                Some(Node::Build(b)) if grant(root, graph, b).as_ref() == Ok(given) => return true,
                _ => stale = Some(given),
            }
        }
        if let Some(given) = stale {
            let mut told = self.changed.lock().unwrap_or_else(PoisonError::into_inner);
            if told.insert((id.to_owned(), given.clone())) {
                eprintln!(
                    "xin: {} {id} isn't what the grant {given} is for: it changed since, so it is not run; \
                     \"xin job impure {}\" shows what it is now",
                    style::warning(),
                    shell_word(id)
                );
            }
        }
        false
    }

    /// Say what happens in a run.
    pub(crate) fn told(&self, id: &str, e: ImpureEvent) {
        match e {
            ImpureEvent::Runs { with, on } => {
                let mut ran = self.ran.lock().unwrap_or_else(PoisonError::into_inner);
                ran.insert(id.to_owned());
                let with = match with.is_empty() {
                    true => "nothing of the machine".to_owned(),
                    false => with.join(" "),
                };
                let on = on.map_or(String::new(), |w| format!("  on {w}"));
                println!(
                    "{}",
                    style::status(&status("runs", &format!("{id}{on}  with: {with}")))
                );
            }
            ImpureEvent::InfoFailed(info) => {
                let last = info.output.trim_end().lines().last().unwrap_or_default();
                eprintln!(
                    "xin: {} {id}: its info= command failed ({}){}{last}",
                    style::warning(),
                    info.status,
                    if last.is_empty() { "" } else { ": " },
                );
            }
        }
    }

    /// The jobs that ran, but whose newest build in `store` waits for another result: say so.
    pub(crate) fn outdated(&self, store: &Store) -> Res<()> {
        for id in &*self.ran.lock().unwrap_or_else(PoisonError::into_inner) {
            let Some((_, job)) = crate::snapshot::latest_job(store, id)? else {
                continue;
            };
            let waits = match (job.get("state"), job.get("ih")) {
                (Some(Value::Str(s)), Some(Value::Str(ih))) if s == "waiting" => parse_id::<Ih>(ih),
                _ => None,
            };
            // Pinned: a build from before the run ended.
            if let Some(ih) = waits
                && !pinned(store, id, &ih)
            {
                println!(
                    "{id}: the result is for what the job was when it started; it changed since, and \
                     waits for one for ih_{}",
                    short(&ih)
                );
            }
        }
        Ok(())
    }
}

/// Does the lock of the project in `store` have a result for recipe `ih` of job `id`?
fn pinned(store: &Store, id: &str, ih: &Ih) -> bool {
    let root = store.root().parent().and_then(Path::parent);
    root.is_some_and(|root| {
        let (lock, _) = crate::lock::home(&root.join(crate::context::LOCK), id);
        LockFile::load(&lock)
            .is_ok_and(|l| xin_graph::eval::output_pin(&l, JobKind::Impure, ih).is_some())
    })
}

fn impure_jobs(graph: &Graph) -> impl Iterator<Item = (&String, &BuildNode)> {
    graph.nodes.iter().filter_map(|(id, n)| match n {
        Node::Build(b) if b.kind == JobKind::Impure => Some((id, &**b)),
        _ => None,
    })
}

/// Why `what` names no impure job.
fn none_like(graph: &Graph, what: &str) -> xin_store::Report<crate::error::CliError> {
    if graph.nodes.contains_key(what) {
        return err!("{what} is not an impure job: a build runs it anyway");
    }
    let ids = impure_jobs(graph).map(|(id, _)| id.as_str());
    err!(
        "{what}: no impure job of the graph{}",
        did_you_mean(what, ids)
    )
}

/// The hash of what is decided when `b` is named: its recipe as the graph has it, its holes, and
/// the content of the file its script is from. Tools and data are in it by name. `Err`: why there is none.
fn grant(root: &Path, graph: &Graph, b: &BuildNode) -> Result<String, String> {
    let script = xin_sandbox::split_script(&b.argv)
        .and_then(|(s, _)| crate::job::script_input(std::str::from_utf8(s).ok()?))
        .and_then(|(name, sub)| Some((b.inputs.get(name)?, sub)));
    let file = match script {
        Some((InputExpr::One(r), sub)) => content(root, graph, r, sub)?,
        Some(_) => return Err("its script is one of several inputs".to_owned()),
        None => Value::Null,
    };
    let what = Value::object([
        ("v", Value::Int(1)),
        (
            "recipe",
            b.written.map_or(Value::Null, |d| Value::str(d.to_hex())),
        ),
        ("holes", b.holes.value()),
        ("script", file),
    ]);
    Ok(Digest::of(&what.encode()).to_hex()[..GRANT].to_owned())
}

/// The content of a script's file, if it can be known without a build.
fn content(root: &Path, graph: &Graph, r: &RefExpr, inner: Option<&str>) -> Result<Value, String> {
    let (id, sub) = match r {
        RefExpr::Node { id, sub, .. } => (id, sub),
        // Named by their content.
        RefExpr::Object(_) | RefExpr::Nix(_) => return Ok(Value::Null),
    };
    match &graph.nodes[id] {
        Node::Literal { files } => Ok(Value::object(files.iter().map(|(at, (text, x))| {
            (
                at.clone(),
                Value::Array(vec![Value::str(text), Value::Bool(*x)]),
            )
        }))),
        Node::Ingest { path, name } | Node::Reference { path, name } => {
            let mut at = root.join(path);
            // With a name, the data is a file in a directory of its own (D-181).
            if name.is_none() {
                at.extend([sub.as_deref(), inner].into_iter().flatten());
            }
            // Followed if a link, as an ingest is.
            let node = fs_err::canonicalize(&at)
                .pass()
                .and_then(|at| xin_store::hash_path(&at).map_err(xin_store::passed))
                .map_err(|e: xin_store::Report<crate::error::CliError>| {
                    format!("its script: {e}")
                })?;
            Ok(Value::id(node.oh()))
        }
        _ => Err(format!(
            "its script comes from {id}, known only once that is built"
        )),
    }
}

/// The line of an impure job a build leaves (D-197): why, and what gives it a result. `running`: the
/// runs going on in the store.
pub(crate) fn waiting_line(running: &[Running], id: &str, ih: &Ih, gone: Option<&Oh>) -> String {
    let q = shell_word(id);
    let now = jiff::Timestamp::now().as_millisecond();
    let since = |r: &Running| {
        let ms = u64::try_from(now - r.start_ms).unwrap_or(0);
        format!(
            "pid {}, for {}",
            r.pid,
            duration(std::time::Duration::from_millis(ms))
        )
    };
    let why = if let Some(r) = running.iter().find(|r| r.recipe == *ih) {
        format!(
            "impure, and it runs now ({}): its result comes when that is done",
            since(r)
        )
    } else if let Some(oh) = gone {
        format!(
            "impure, and its pinned result oh_{} is gone: \"xin lock update {q}\" forgets it, then \
             \"xin run {q}\" makes another",
            short(oh)
        )
    } else {
        let older = match running.iter().find(|r| r.job == id) {
            Some(r) => format!(" (a run for what it was before goes on: {})", since(r)),
            None => String::new(),
        };
        format!(
            "impure: \"xin run {q}\" runs it here, \"xin lock adopt {q} <dir>\" takes a result made \
             elsewhere{older}"
        )
    };
    format!("{id}  (ih_{})  {why}", short(ih))
}

/// What `xin job impure` says about a job.
struct About<'a> {
    id: &'a str,
    b: &'a BuildNode,
    /// `waiting`, `running`, `has a result`, or a state of its latest build.
    state: String,
    running: Option<Running>,
    grant: Result<String, String>,
    declared: Vec<String>,
    /// Per pattern of `host_paths`: what it comes to here.
    paths: Vec<(&'a str, Result<Vec<String>, String>)>,
    last: Option<crate::log::Run>,
}

impl<'a> About<'a> {
    /// `store`: `None` before the first build.
    fn new(
        store: Option<&Store>,
        root: &Path,
        graph: &'a Graph,
        running: &[Running],
        id: &'a str,
        b: &'a BuildNode,
    ) -> Res<About<'a>> {
        let running = running.iter().find(|r| r.job == id).cloned();
        let (latest, runs) = match store {
            Some(s) => (
                crate::snapshot::latest_job(s, id)?,
                crate::log::runs_of(s, &crate::log::versions(s, id)?)?,
            ),
            None => (None, vec![]),
        };
        let state = match (&running, latest) {
            (Some(_), _) => "running".to_owned(),
            (None, None) => "not built yet".to_owned(),
            (None, Some((_, job))) => match job.get("state") {
                Some(Value::Str(s)) if ["built", "cached", "known"].contains(&s.as_str()) => {
                    "has a result".to_owned()
                }
                Some(Value::Str(s)) => s.clone(),
                _ => "unknown".to_owned(),
            },
        };
        Ok(About {
            id,
            b,
            state,
            running,
            grant: grant(root, graph, b),
            declared: graph
                .declared_stack(id)
                .unwrap_or_default()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            paths: b
                .holes
                .host_paths
                .iter()
                .map(|p| {
                    let found = xin_sandbox::holes::look(p);
                    let names = |v: Vec<xin_sandbox::HostPath>| {
                        v.iter().map(|h| h.at.display().to_string()).collect()
                    };
                    (p.as_str(), found.map(names))
                })
                .collect(),
            last: runs.into_iter().rfind(|r| r.str("status") != "adopted"),
        })
    }

    /// Its script, or its command.
    fn script(&self) -> String {
        match xin_sandbox::split_script(&self.b.argv) {
            Some((s, _)) => String::from_utf8_lossy(s).into_owned(),
            None => self
                .b
                .argv
                .iter()
                .map(|a| shell_word(&String::from_utf8_lossy(a)))
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    fn holes(&self) -> String {
        let h = &self.b.holes;
        let paths = h.host_paths.iter().cloned();
        let env = h.host_env.iter().map(|k| format!("${k}"));
        let net = h.network.then(|| "network".to_owned());
        let all: Vec<String> = paths.chain(net).chain(env).collect();
        match all.is_empty() {
            true => "none".to_owned(),
            false => all.join(" "),
        }
    }

    fn print(&self) {
        let mut lines = vec![("job", self.id.to_owned())];
        let state = match &self.running {
            Some(r) => format!("{} (pid {})", self.state, r.pid),
            None => self.state.clone(),
        };
        lines.push(("state", state));
        lines.push((
            "grant",
            match &self.grant {
                Ok(g) => format!("{}@{g}", self.id),
                Err(why) => format!("none: {why}"),
            },
        ));
        lines.extend(self.declared.iter().map(|d| ("declared", d.clone())));
        lines.extend(
            self.script()
                .trim()
                .lines()
                .map(|l| ("script", l.to_owned())),
        );
        let r = &self.b.resources;
        let mut res = vec![match r.cpus {
            Cpus::Count(n) => plural(n, "cpu", "cpus"),
            Cpus::All => "all cpus".to_owned(),
            Cpus::Exclusive => "all cpus, exclusive".to_owned(),
        }];
        res.extend(
            r.memory_bytes
                .map(|m| format!("memory {}", xin_store::human(m))),
        );
        res.extend(r.timeout.map(|t| format!("timeout {}", duration(t))));
        lines.push(("limits", res.join(", ")));
        for (p, found) in &self.paths {
            lines.push((
                "path",
                match found {
                    Ok(f) if f.len() == 1 && f[0] == *p => (*p).to_owned(),
                    Ok(f) => format!("{p}: {}", f.join(" ")),
                    Err(why) => why.trim_start_matches("host_paths ").to_owned(),
                },
            ));
        }
        for k in &self.b.holes.host_env {
            let set = std::env::var_os(k).is_some();
            lines.push((
                "env",
                format!("{k} ({})", if set { "set here" } else { "not set here" }),
            ));
        }
        if self.b.holes.network {
            lines.push(("network", "yes".to_owned()));
        }
        if let Some(i) = &self.b.holes.info {
            lines.extend(i.trim().lines().map(|l| ("info", l.to_owned())));
        }
        if let Some(l) = &self.last {
            let ms = u64::try_from(l.int("wall_ms")).unwrap_or(0);
            lines.push((
                "last run",
                format!(
                    "{}, {} UTC on {}, {}",
                    l.str("status"),
                    crate::format::utc(l.int("start_ms")),
                    l.str("host"),
                    duration(std::time::Duration::from_millis(ms))
                ),
            ));
        }
        let mut before = "";
        for (head, text) in &mut lines {
            // A label once, blanks before its other lines.
            let same = *head == before;
            before = head;
            if same {
                *head = "";
            }
            crate::job::print_lines(&[(*head, std::mem::take(text))]);
        }
    }

    fn json(&self) -> Value {
        let opt = |v: Option<Value>| v.unwrap_or(Value::Null);
        let strs = |v: &[String]| Value::Array(v.iter().map(Value::str).collect());
        let int = |n: u64| Value::Int(i64::try_from(n).unwrap_or(i64::MAX));
        let r = &self.b.resources;
        let paths = self.paths.iter().map(|(p, f)| {
            // Nothing here: an empty list, or why.
            let found = f.as_ref().map(|f| strs(f)).unwrap_or(Value::Array(vec![]));
            ((*p).to_owned(), found)
        });
        let env = self.b.holes.host_env.iter();
        Value::object([
            ("state", Value::str(&self.state)),
            ("pid", opt(self.running.as_ref().map(|r| Value::Int(r.pid)))),
            ("grant", opt(self.grant.as_ref().ok().map(Value::str))),
            ("no_grant", opt(self.grant.as_ref().err().map(Value::str))),
            ("declared", strs(&self.declared)),
            ("script", Value::str(self.script())),
            (
                "resources",
                Value::object([
                    (
                        "cpus",
                        match r.cpus {
                            Cpus::Count(n) => int(n as u64),
                            Cpus::All => Value::str("all"),
                            Cpus::Exclusive => Value::str("exclusive"),
                        },
                    ),
                    ("memory", opt(r.memory_bytes.map(int))),
                    ("pids", opt(r.pids.map(int))),
                    ("timeout_s", opt(r.timeout.map(|t| int(t.as_secs())))),
                ]),
            ),
            ("host_paths", Value::Object(paths.collect())),
            (
                "host_env",
                Value::Object(
                    env.map(|k| (k.clone(), Value::Bool(std::env::var_os(k).is_some())))
                        .collect(),
                ),
            ),
            ("network", Value::Bool(self.b.holes.network)),
            ("info", opt(self.b.holes.info.as_ref().map(Value::str))),
            (
                "last_run",
                opt(self.last.as_ref().map(|l| {
                    let of = |k: &str| l.rec.get(k).cloned().unwrap_or(Value::Null);
                    Value::object(
                        ["status", "start_ms", "wall_ms", "host", "holes"].map(|k| (k, of(k))),
                    )
                })),
            ),
        ])
    }
}

/// `xin job impure`.
pub(crate) fn list(cx: &Ctx, jobs: &[String], verbose: bool, json: bool) -> Res<ExitCode> {
    let project = cx.project()?;
    let graph = &project.graph;
    let store = match cx.store_path.exists() {
        true => Some(cx.open_to_read()?),
        false => None,
    };
    let mut ids = BTreeSet::new();
    for j in jobs {
        let m = xin_graph::glob::glob_matcher(j).wrap(|e| format!("{j}: {e}"))?;
        let before = ids.len();
        ids.extend(
            impure_jobs(graph)
                .map(|(id, _)| id)
                .filter(|id| m.is_match(id)),
        );
        if ids.len() == before && !impure_jobs(graph).any(|(id, _)| m.is_match(id)) {
            return Err(none_like(graph, j));
        }
    }
    let running = match &store {
        Some(s) => s.running().pass()?,
        None => vec![],
    };
    let about = impure_jobs(graph)
        .filter(|(id, _)| jobs.is_empty() || ids.contains(id))
        .map(|(id, b)| About::new(store.as_ref(), &project.root, graph, &running, id, b))
        .collect::<Res<Vec<_>>>()?;
    if json {
        let all: BTreeMap<String, Value> =
            about.iter().map(|a| (a.id.to_owned(), a.json())).collect();
        std::io::Write::write_all(&mut std::io::stdout(), &Value::Object(all).pretty()).pass()?;
    } else if about.is_empty() {
        println!("no impure jobs in the graph");
    } else if verbose {
        for (i, a) in about.iter().enumerate() {
            if i > 0 {
                println!();
            }
            a.print();
        }
    } else {
        let rows: Vec<Vec<String>> = about
            .iter()
            .map(|a| {
                let missing = a.paths.iter().filter(|(_, f)| f.is_err()).count();
                let mut gets = a.holes();
                if missing > 0 {
                    gets.push_str(&format!(" ({missing} not here)"));
                }
                vec![
                    a.id.to_owned(),
                    a.state.clone(),
                    a.grant.clone().unwrap_or_else(|_| "-".to_owned()),
                    gets,
                ]
            })
            .collect();
        crate::snapshot::table(&["job", "state", "grant", "gets of this machine"], &rows);
    }
    Ok(ExitCode::SUCCESS)
}
