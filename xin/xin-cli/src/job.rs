//! `xin job …`. Here: `show` and `enter`, what a job is and what happened to it, and a shell in
//! its sandbox. (`xin job log`, `accessed` and `history` are in `log.rs`, `accessed.rs` and
//! `snapshot.rs`.)

use crate::err;
use crate::error::Wrap;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use xin_sandbox::{BuildJob, Input, Ref};
use xin_store::{HashKind, Id, Pass, Store, Value};

use crate::context::Ctx;
use crate::snapshot::{jobs, latest_job, parse_id, resolve_given, snap8};
use crate::util::supervisor;
use crate::{Res, accessed, complete, log, snapshot};

#[derive(Subcommand)]
pub(crate) enum JobCmd {
    /// What a job is and what happened to it, and its script.
    ///
    /// State, outputs, base, inputs (by job), env, its latest run, and its script.
    Show {
        /// A job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look it up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Print only the script (or command), e.g. to pipe it somewhere.
        #[arg(long)]
        script: bool,
    },
    /// The runs behind an object or job, and their logs.
    ///
    /// The run list and headers go to stderr, the log itself to stdout.
    Log {
        /// `<job id>[:<output>]`, a path into the store (in `xin-results/` or any other result
        /// view, e.g. `xin-results-<export>/…`), or a hash prefix of an object or job (`oh_…`,
        /// `ih_…`, or bare hex).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        what: String,
        /// Show only stdout, without a header (default: stdout, then stderr, each under a
        /// header).
        #[arg(long, conflicts_with = "stderr")]
        stdout: bool,
        /// Show only stderr, without a header.
        #[arg(long)]
        stderr: bool,
        /// Only list the runs (omit stdout / stderr).
        #[arg(long, short)]
        list: bool,
        /// Look the job id up in this snapshot instead of the latest one that has it:
        /// `HEAD~n`, a bookmark or a snapshot hash prefix (see `xin job history <job>`).
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Show the log of every run, not just the latest.
        #[arg(long, short)]
        all: bool,
        /// Show the log of run N (the N of `run N/M` in the list) instead of the latest's,
        /// with everything it used.
        #[arg(long, short, value_name = "N", conflicts_with_all = ["all", "list"])]
        run: Option<usize>,
        /// The runs of every version the job id had (each ih over the snapshots), not only
        /// of its current one: its literal last run, whatever its inputs were then.
        #[arg(long, conflicts_with = "snap")]
        history: bool,
    },
    // D-57
    /// What the latest traced run of a job used, per input.
    ///
    /// Paths opened or executed, and paths only looked up (stat, or missing). Unused inputs may be
    /// unneeded. Tracing is enabled with `"trace": true` in a job's `meta`.
    Accessed {
        /// `<job id>`, `<job id>:<output>`, or a hash prefix of an object or job.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        what: String,
        /// List the paths, too.
        #[arg(long, short)]
        paths: bool,
    },
    /// A shell in a job's sandbox, its command in /etc/xin/rerun.
    ///
    /// A failed job: its kept attempt, outputs writable. A built one: writable copies of its
    /// outputs, removed on exit; nothing done there changes its result.
    Enter {
        /// A job id, or what `xin failed list` prints (`failed/<ih-prefix>/<attempt>`), the path a build prints for it, or an ih prefix.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look the job up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
    },
    /// A job's states and outputs over the snapshots.
    ///
    /// With a glob (quoted: `'align/*'`), every matching job's.
    History {
        /// A job id, a glob, or a path into the store (in `xin-results/` or any other result
        /// view): the job that has it as an output.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// How many snapshots to look at.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
}

/// `xin job …`.
pub(crate) fn run(cx: &Ctx, cmd: JobCmd) -> Res<ExitCode> {
    // The result view `xin job log` and others take paths in.
    let results = Path::new(xin_graph::results::RESULTS_DIR);
    let found = match cmd {
        JobCmd::Show { job, snap, script } => {
            let s = cx.open()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            show(&s, &job, snap.as_ref(), script)?;
            true
        }
        JobCmd::Log {
            what,
            stdout,
            stderr,
            list,
            snap,
            all,
            history,
            run,
        } => {
            let s = cx.open()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            let streams: &[&str] = match (stdout, stderr) {
                (true, _) => &["stdout"],
                (_, true) => &["stderr"],
                _ => &["stdout", "stderr"],
            };
            log::log(
                &s,
                results,
                &what,
                snap.as_ref(),
                streams,
                list,
                all,
                history,
                run,
            )?
        }
        JobCmd::Accessed { what, paths } => accessed::accessed(&cx.open()?, results, &what, paths)?,
        JobCmd::Enter { job, snap } => {
            // First: it may re-execute us in a delegated scope, which would lose an open store's lease.
            let sup = supervisor()?;
            let s = cx.open()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            return enter(&s, &sup, &job, snap.as_ref());
        }
        JobCmd::History { job, limit } => {
            let s = cx.open()?;
            let job = match log::job_of_path(&s, results, &job)? {
                Some((id, output)) => {
                    eprintln!("{job}: output {output} of job {id}");
                    id
                }
                None => job,
            };
            snapshot::history(&s, Some(&job), limit)?;
            true
        }
    };
    Ok(if found {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

type Entry = BTreeMap<String, Value>;

fn s<'a>(m: &'a Entry, k: &str) -> &'a str {
    match m.get(k) {
        Some(Value::Str(x)) => x,
        _ => "",
    }
}

/// The job's entry: in `snap`, or its latest appearance in the history.
fn entry(store: &Store, job: &str, snap: Option<&Id>) -> Res<(Id, Entry)> {
    match snap {
        Some(snap) => match jobs(store, snap)?.1.remove(job) {
            Some(j) => Ok((*snap, j)),
            None => Err(err!(
                "{job} is not a job of snapshot {} (see `xin job history {}`)",
                snap8(snap),
                xin_graph::shell_word(job)
            )),
        },
        None => latest_job(store, job)?
            .ok_or_else(|| err!("{job}: not a job of any snapshot in the history (built yet?)")),
    }
}

fn outputs(j: &Entry) -> BTreeMap<String, Id> {
    let Some(Value::Object(o)) = j.get("outputs") else {
        return BTreeMap::new();
    };
    o.iter()
        .filter_map(|(k, v)| match v {
            Value::Str(x) => Some((k.clone(), Id::parse_as(HashKind::Oh, x).ok()?)),
            _ => None,
        })
        .collect()
}

/// `oh` → `job:output`, from a snapshot's jobs: what an input object is.
fn producers(store: &Store, snap: &Id) -> Res<BTreeMap<Id, String>> {
    let mut out = BTreeMap::new();
    for (id, j) in jobs(store, snap)?.1 {
        for (o, oh) in outputs(&j) {
            out.entry(oh).or_insert_with(|| {
                if o == "out" {
                    id.clone()
                } else {
                    format!("{id}:{o}")
                }
            });
        }
    }
    Ok(out)
}

fn short(id: &Id) -> String {
    let t = id.to_string();
    t[..t.len().min(15)].to_owned()
}

fn the_recipe(store: &Store, j: &Entry, job: &str) -> Res<(Id, BuildJob)> {
    let ih = parse_id(HashKind::Ih, s(j, "ih")).ok_or_else(|| -> xin_store::Report<crate::error::CliError> {
        let state = s(j, "state");
        match state {
            "resolved" | "fetched" | "ingested" | "written" | "referenced" => err!("{job} is a leaf ({state}): no script; `xin job log {}` says where it came from", xin_graph::shell_word(job)),
            _ => err!("{job}: no recipe in its snapshot entry (state {state})"),
        }
    })?;
    if store.recipe(&ih).pass()?.is_none() {
        return Err(err!(
            "{job}: its recipe ih_{} is not in this store",
            &ih.digest.to_hex()[..12]
        ));
    }
    Ok((ih, xin_sandbox::stored_job(store, &ih).pass()?))
}

/// Where a kept failed attempt is (`failed/<ih-prefix>/<attempt>`, store-relative), for a
/// person to look at: relative to the current directory when it is inside it, else absolute
/// (D-79); a link on a terminal (D-81). `xin job enter` takes it.
pub(crate) fn kept_dir(store: &Store, rel: &str) -> String {
    let p = store.root().join(rel);
    let cwd = std::env::current_dir().unwrap_or_default();
    let abs = if p.is_absolute() { p } else { cwd.join(p) };
    let shown = abs
        .strip_prefix(&cwd)
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|_| abs.clone());
    // A link to it, on a terminal (D-81).
    crate::style::file_link(&abs, &format!("{}/", shown.display()))
}

/// The script of a `/bin/sh -e -o pipefail -c <script>` command, if it is one.
fn script_of(argv: &[Vec<u8>]) -> Option<String> {
    let prefix = xin_graph::format::SCRIPT_PREFIX;
    (argv.len() == prefix.len() + 1 && argv.iter().zip(prefix).all(|(a, p)| a == p))
        .then(|| String::from_utf8_lossy(&argv[prefix.len()]).into_owned())
}

/// `xin job show <job>`: what the job is (its recipe, with inputs named by job) and what
/// happened to it. `script_only`: just the command, for piping.
pub fn show(store: &Store, job: &str, snap: Option<&Id>, script_only: bool) -> Res<()> {
    let (snap, j) = match entry(store, job, snap) {
        Ok(x) => x,
        Err(e) => match crate::snapshot::hosts(store, job, snap)? {
            Some(hosts) => return show_hosts(store, job, &hosts, script_only),
            None => return Err(e),
        },
    };
    let (ih, recipe) = the_recipe(store, &j, job)?;
    let command = match script_of(&recipe.argv) {
        Some(script) => script,
        None => {
            recipe
                .argv
                .iter()
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" ")
                + "\n"
        }
    };
    if script_only {
        print!("{command}");
        return Ok(());
    }
    let what = producers(store, &snap)?;
    let name = |r: &Ref| match r {
        Ref::Object(oh) => format!(
            "{}  {}",
            what.get(oh).map_or("(an object)", String::as_str),
            short(oh)
        ),
        Ref::Nix(p) => p.as_str().to_owned(),
    };
    let state = s(&j, "state");
    let why = s(&j, "why").lines().next().unwrap_or("");
    println!("job      {job}");
    println!(
        "state    {state}{}  (snapshot {})",
        if why.is_empty() {
            String::new()
        } else {
            format!(": {why}")
        },
        snap8(&snap)
    );
    println!("ih       {}", short(&ih));
    let outs = outputs(&j);
    for (i, o) in recipe.outputs.iter().enumerate() {
        let oh = outs.get(o).map_or("-".to_owned(), short);
        println!(
            "{}{o}  {oh}",
            if i == 0 { "outputs  " } else { "         " }
        );
    }
    if !s(&j, "store").is_empty() {
        println!("store    {}", s(&j, "store"));
    }
    println!("base     {}", name(&recipe.base));
    if !recipe.path.is_empty() {
        println!("path     {}", recipe.path.join(" "));
    }
    let mut first = true;
    for (n, input) in &recipe.inputs {
        let head = if std::mem::take(&mut first) {
            "inputs   "
        } else {
            "         "
        };
        match input {
            Input::One(r) => println!("{head}{n}  {}", name(r)),
            Input::List(rs) => {
                println!("{head}{n}  (a list of {})", rs.len());
                for r in rs {
                    println!("           {}", name(r));
                }
            }
            Input::Labelled(m) => {
                println!("{head}{n}  (labelled, {})", m.len());
                for (l, r) in m {
                    println!("           {l}: {}", name(r));
                }
            }
        }
    }
    for (k, v) in &recipe.env {
        println!("env      {k}={}", String::from_utf8_lossy(v));
    }
    if !recipe.salt.is_empty() {
        println!("salt     {}", recipe.salt);
    }
    // The latest run.
    let mut runs: Vec<Entry> = store
        .exec_records(&ih)
        .pass()?
        .into_iter()
        .filter_map(|(_, r)| match r {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .collect();
    runs.sort_by_key(|r| match r.get("start_ms") {
        Some(Value::Int(i)) => *i,
        _ => 0,
    });
    if let Some(r) = runs.last() {
        let int = |k: &str| match r.get(k) {
            Some(Value::Int(i)) => *i,
            _ => 0,
        };
        let detail = match r.get("detail") {
            Some(Value::Int(i)) => format!(" {i}"),
            Some(Value::Str(d)) => format!(": {d}"),
            _ => String::new(),
        };
        println!(
            "ran      {} UTC, {:.1}s, {}{detail}  ({} run(s): `xin job log {q} --list`)",
            crate::log::utc(int("start_ms")),
            int("wall_ms") as f64 / 1000.0,
            s(r, "status"),
            runs.len(),
            q = xin_graph::shell_word(job),
        );
        if let Some(u) = crate::log::usage_detail(r) {
            println!("used     {u}");
        }
    } else {
        println!(
            "ran      never here (its result came from elsewhere: a cache hit from another store or a remote)"
        );
    }
    // D-79: what the failed run left.
    let kept = s(&j, "kept");
    if !kept.is_empty() {
        let q = xin_graph::shell_word(job);
        match store.root().join(kept).exists() {
            true => println!(
                "failed   {}  (its outputs; `xin job enter {q}` opens a shell there)",
                kept_dir(store, kept)
            ),
            false => println!("failed   {kept}: deleted (`xin failed gc`)"),
        }
    }
    match script_of(&recipe.argv) {
        Some(_) => println!(
            "script   (/bin/sh -e -o pipefail; `xin job show {} --script` prints only this)",
            xin_graph::shell_word(job)
        ),
        None => println!(
            "command  (`xin job show {} --script` prints only this)",
            xin_graph::shell_word(job)
        ),
    }
    for line in command.lines() {
        println!("  {line}");
    }
    Ok(())
}

/// `xin job show <host>` for a fork host's id (D-91): each of its hosts (one per CPU count),
/// its latest start and the script that runs its prelude.
fn show_hosts(store: &Store, host: &str, ids: &[Id], script_only: bool) -> Res<()> {
    let q = xin_graph::shell_word(host);
    if !script_only {
        println!(
            "host     {host}  (a fork host: its jobs fork from it once their shared prelude ran)"
        );
    }
    if ids.is_empty() {
        println!("ran      never: its jobs ran cold (or not here)");
        return Ok(());
    }
    for ih in ids {
        let recipe = match store.recipe(ih).pass()? {
            Some(Value::Object(m)) => m,
            _ => {
                return Err(err!(
                    "{host}: its record ih_{} is not in this store",
                    &ih.digest.to_hex()[..12]
                ));
            }
        };
        let script = match recipe.get("builder") {
            Some(Value::Object(b)) => match b.get("argv") {
                Some(Value::Array(a)) => match a.last() {
                    Some(Value::Str(s)) => s.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            },
            _ => String::new(),
        };
        if script_only {
            print!("{script}");
            continue;
        }
        let cpus = match recipe.get("cpus") {
            Some(Value::Int(n)) => *n,
            _ => 0,
        };
        println!("identity {}  ({cpus} cpu(s))", short(ih));
        let runs: Vec<Entry> = store
            .exec_records(ih)
            .pass()?
            .into_iter()
            .filter_map(|(_, r)| match r {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .collect();
        match runs.last() {
            Some(r) => {
                let int = |k: &str| match r.get(k) {
                    Some(Value::Int(i)) => Some(*i),
                    _ => None,
                };
                let ready = int("ready_ms").map_or("its prelude didn't finish".to_owned(), |ms| {
                    format!("prelude {:.1}s", ms as f64 / 1000.0)
                });
                let detail = match r.get("detail") {
                    Some(Value::Str(d)) => format!(": {d}"),
                    _ => String::new(),
                };
                println!(
                    "ran      {} UTC, {:.1}s, {}{detail}; {ready}, {} job(s) forked  ({} start(s): `xin job log {q} --list`)",
                    crate::log::utc(int("start_ms").unwrap_or(0)),
                    int("wall_ms").unwrap_or(0) as f64 / 1000.0,
                    s(r, "status"),
                    int("forked").unwrap_or(0),
                    runs.len(),
                );
            }
            None => println!("ran      not yet"),
        }
        println!("script   (/bin/sh -e -o pipefail; it runs the prelude, then serves its jobs)");
        for line in script.lines() {
            println!("  {line}");
        }
    }
    Ok(())
}

/// `xin job enter <job>`: a shell in the job's sandbox. A failed job: its newest kept
/// attempt, outputs writable. A built one: writable copies of its outputs, removed on exit.
/// Also takes a kept attempt: the path a build prints, what `xin failed list` prints
/// (`failed/<ih-prefix>/<attempt>`, D-79), or an ih prefix.
pub fn enter(
    store: &Store,
    sup: &xin_sandbox::Supervisor,
    what: &str,
    snap: Option<&Id>,
) -> Res<ExitCode> {
    let found = match snap {
        Some(_) => Some(entry(store, what, snap)?),
        None => latest_job(store, what)?,
    };
    let status = match found {
        Some((_, j)) => {
            let (ih, _) = the_recipe(store, &j, what)?;
            let outs = outputs(&j);
            if s(&j, "state") == "failed" || outs.is_empty() {
                let attempt = crate::failed::resolve_attempt(store, &ih.digest.to_hex()).map_err(|_| {
                    err!(
                        "{what}: {} without outputs and without a kept attempt: nothing to enter",
                        s(&j, "state")
                    )
                })?;
                xin_sandbox::enter_failed(store, sup, &attempt, None).pass()?
            } else {
                xin_sandbox::enter_built(store, sup, &ih, &outs, None).pass()?
            }
        }
        None => {
            let attempt = crate::failed::resolve_attempt(store, what)
                .wrap(|e| format!("{what}: not a job of any snapshot, and {e}"))?;
            xin_sandbox::enter_failed(store, sup, &attempt, None).pass()?
        }
    };
    Ok(ExitCode::from(
        status.code().unwrap_or(1).clamp(0, 255) as u8
    ))
}
