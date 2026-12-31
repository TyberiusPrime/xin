//! `xin job …`. Here: `show` and `enter`, what a job is and what happened to it, and a shell in
//! its sandbox. (`xin job log`, `accessed` and `history` are in `log.rs`, `accessed.rs` and
//! `snapshot.rs`.)

use crate::err;
use crate::error::{Context, Wrap};
use crate::style;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use xin_graph::format::RefExpr;
use xin_sandbox::{BuildJob, Input, Ref};
use xin_store::{Ih, Oh, Pass, Snap, Store, Value};

use crate::context::Ctx;
use crate::format::snap8;
use crate::snapshot::{jobs, latest_job, parse_id, resolve_given};
use crate::util::supervisor;
use crate::{Res, accessed, complete, log, snapshot};

#[derive(Subcommand)]
pub(crate) enum JobCmd {
    /// What a job is and what happened to it, and its script.
    ///
    /// State (and whether the job is ephemeral), exports, recipe, base, inputs (by job),
    /// arguments, env, the store its outputs are in (when not the project's: its name and
    /// path), outputs (and whether they are still in the store), its latest run and what it
    /// used, and its script. Objects are shown as paths into the store. `xin job log
    /// <job> --list` lists all runs.
    Show {
        /// A job id; a path into the store (in `results/` or any other result view) or an
        /// object's hash (`oh_…`): the job that has it as an output; or a job's hash (`ih_…`,
        /// or bare hex for either), as the snapshot it was found in had it.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look it up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Print only the script (or command) as it runs, e.g. to pipe it somewhere. For a script
        /// file, the line that runs it.
        #[arg(long, conflicts_with = "json")]
        script: bool,
        /// Print it all as JSON: full ids, absolute paths, the latest run's record as stored.
        #[arg(long)]
        json: bool,
    },
    /// The runs behind an object or job, and their logs.
    ///
    /// The run list and headers go to stderr, the log itself to stdout. With `--stdout` or
    /// `--stderr`, only that log is shown.
    Log {
        /// `<job id>[:<output>]`, a path into the store (in `results/` or any other result
        /// view, e.g. `results-<export>/…`), or a hash prefix of an object or job (`oh_…`,
        /// `ih_…`, or bare hex).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        what: String,
        /// Show only stdout, without the run list or a header (default: the run list, then
        /// stdout and stderr, each under a header).
        #[arg(long, conflicts_with = "stderr")]
        stdout: bool,
        /// Show only stderr, without the run list or a header.
        #[arg(long)]
        stderr: bool,
        /// Only list the runs (omit stdout / stderr): a job id's, of every version it had
        /// (each ih over the snapshots); with `--snap`, only of the one in that snapshot.
        #[arg(long, short)]
        list: bool,
        /// Look the job id up in this snapshot instead of the latest one that has it:
        /// `HEAD~n`, a bookmark or a snapshot hash prefix (see `xin job history <job>`).
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Show the log of every run in the list, not just the latest.
        #[arg(long, short)]
        all: bool,
        /// Show the log of run N (the N of `run N/M` in the list) instead of the latest's,
        /// with everything it used.
        #[arg(long, short, value_name = "N", conflicts_with_all = ["all", "list"])]
        run: Option<usize>,
        /// Show the log of the job id's literal last run, whatever its inputs were then, not
        /// that of its current version (`--list`, `--all` and `--run` cover every version anyway).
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
    // D-211
    /// Write a job's sandbox to a directory, to run it in Rewind VM.
    ///
    /// Rewind VM (rewindvm.dev) runs it under many thread schedules, directory orders and random
    /// seeds, and finds the step at which two runs part. The new directory has the job's root file
    /// system (`root/`: copies of its inputs, its outputs empty) and `rewind-check`, a script that
    /// runs `rewind check` on it and compares the outputs. Nothing is run or built, and nothing it
    /// finds changes the job's result.
    Image {
        /// A job id; it may have failed.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// The directory to make.
        dir: PathBuf,
        /// How many CPUs the job sees. The machine has one, on which its threads take turns.
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
        cpus: u16,
        /// Look the job up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
    },
    /// How a job's result changed: its definition and its outputs' files.
    ///
    /// By default its latest successful run against the latest successful run of an earlier
    /// recipe: the node's fields that changed, the inputs with a new recipe, then per output
    /// the files that differ. With `--conflict`, the results its recipe gave (the accepted one
    /// and the others runs gave, lettered A, B, …), the files that vary between them, and each
    /// against the accepted one.
    Diff {
        /// A job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// What to compare: builds, by `HEAD~n`, a bookmark or a snapshot hash prefix (the
        /// job's result there; see `xin job history <job>`), or runs, by number (the N of
        /// `run N/M` in `xin job log <job> --list`). One: it against the latest. With
        /// `--conflict`, results: a letter or a run number of `xin job log <ih> --list` (one: it
        /// against the accepted result).
        #[arg(add = ArgValueCompleter::new(complete::snapshots), num_args = 0..=2, value_name = "BUILD|RUN")]
        sides: Vec<String>,
        /// Compare the results one recipe gave: a conflict, as `xin check` finds it.
        #[arg(long)]
        conflict: bool,
        /// With `--conflict`: the job's recipe in this snapshot instead of the latest one that
        /// has it.
        #[arg(
            add = ArgValueCompleter::new(complete::snapshots),
            long,
            visible_alias = "snapshot",
            requires = "conflict"
        )]
        snap: Option<String>,
    },
    /// A job's states, wall times and outputs over the snapshots.
    ///
    /// The time of a cached job is that of the run that made its result. Piped, it is in seconds.
    /// With a glob (quoted: `'align/*'`), every matching job's.
    History {
        /// A job id, a glob, a path into the store (in `results/` or any other result view) or
        /// an object's hash (`oh_…`): the job that has it as an output; or a job's hash
        /// (`ih_…`, or bare hex for either).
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
        JobCmd::Show {
            job,
            snap,
            script,
            json,
        } => {
            let s = cx.open_to_read()?;
            let how = match (script, json) {
                (true, _) => ShowAs::Script,
                (_, true) => ShowAs::Json,
                _ => ShowAs::Text,
            };
            let given = resolve_given(&s, snap.as_deref())?;
            let (job, found_in) = match log::job_of_path(&s, results, &job)? {
                Some(log::PathIs::Output {
                    job: id,
                    output,
                    snap,
                }) => {
                    eprintln!("{job}: output {output} of job {id}");
                    (id, Some(snap))
                }
                Some(log::PathIs::Job { job: id, snap }) => {
                    eprintln!("{job}: job {id}");
                    (id, Some(snap))
                }
                // A run no snapshot has (D-153): as its latest run record has it.
                Some(log::PathIs::Run(ih)) => {
                    show_run(&s, &ih, how)?;
                    return Ok(ExitCode::SUCCESS);
                }
                // Not a job's: what it is, in a job's place.
                Some(log::PathIs::Snapshot(part)) => {
                    match how {
                        ShowAs::Script => {
                            return Err(err!("{job} is not a job's output: it has no script"));
                        }
                        ShowAs::Json => std::io::Write::write_all(
                            &mut std::io::stdout(),
                            &part.json(&s).pretty(),
                        )
                        .pass()?,
                        ShowAs::Text => print_lines(&part.lines(&s)),
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                None => (job, None),
            };
            // As it was where the object or hash was found, unless a snapshot is given.
            show(&s, &job, given.or(found_in).as_ref(), how)?;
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
            let s = cx.open_to_read()?;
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
        JobCmd::Diff {
            job,
            sides,
            conflict,
            snap,
        } => {
            let s = cx.open_to_read()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            return crate::job_diff::diff(
                &s,
                &cx.store_path,
                &job,
                &sides,
                conflict,
                snap.as_ref(),
            );
        }
        JobCmd::Accessed { what, paths } => {
            accessed::accessed(&cx.open_to_read()?, results, &what, paths)?
        }
        JobCmd::Enter { job, snap } => {
            // First: it may re-execute us in a delegated scope, which would lose an open store's lease.
            let sup = supervisor()?;
            let s = cx.open()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            return enter(&s, &sup, &job, snap.as_ref());
        }
        JobCmd::Image {
            job,
            dir,
            cpus,
            snap,
        } => {
            let s = cx.open()?;
            let snap = resolve_given(&s, snap.as_deref())?;
            image(&s, &job, snap.as_ref(), &dir, cpus.into())?;
            true
        }
        JobCmd::History { job, limit } => {
            let s = cx.open_to_read()?;
            let job = match log::job_of_path(&s, results, &job)? {
                Some(log::PathIs::Output {
                    job: id, output, ..
                }) => {
                    eprintln!("{job}: output {output} of job {id}");
                    id
                }
                Some(log::PathIs::Job { job: id, .. }) => {
                    eprintln!("{job}: job {id}");
                    id
                }
                // Not a job's: no history of its own, but what it is.
                Some(log::PathIs::Snapshot(part)) => {
                    print_lines(&part.lines(&s));
                    return Ok(ExitCode::SUCCESS);
                }
                Some(log::PathIs::Run(ih)) => {
                    return Err(err!(
                        "{job} is job ih_{}, which ran but is in no snapshot (built for the graph \
                         program's reads before it failed?): `xin job log {}` shows its runs",
                        crate::format::short(&ih),
                        xin_graph::shell_word(&job)
                    ));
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
fn entry(store: &Store, job: &str, snap: Option<&Snap>) -> Res<(Snap, Entry)> {
    match snap {
        Some(snap) => match jobs(store, snap)?.1.remove(job) {
            Some(j) => Ok((*snap, j)),
            None => Err(err!(
                "{job} is not a job of snapshot {} (see `xin job history {}`){}",
                snap8(snap),
                xin_graph::shell_word(job),
                crate::snapshot::did_you_mean(store, job, Some(snap))
            )),
        },
        None => match latest_job(store, job)? {
            Some(found) => {
                crate::snapshot::warn_unfinished(store, job, (&found.0, &found.1));
                Ok(found)
            }
            None => Err(match crate::snapshot::unfinished_with(store, job, None) {
                Some((running, _)) => err!(
                    "{job}: in no finished build yet; build {} has it but no result yet \
                     (still running, or killed)",
                    snap8(&running)
                ),
                None => err!(
                    "{job}: not a job of any snapshot in the history (built yet?){}",
                    crate::snapshot::did_you_mean(store, job, None)
                ),
            }),
        },
    }
}

fn outputs(j: &Entry) -> BTreeMap<String, Oh> {
    let Some(Value::Object(o)) = j.get("outputs") else {
        return BTreeMap::new();
    };
    o.iter()
        .filter_map(|(k, v)| match v {
            Value::Str(x) => Some((k.clone(), Oh::parse(x).ok()?)),
            _ => None,
        })
        .collect()
}

/// What an input is, from a snapshot's jobs: an object (`oh_…`) or a Nix path → the job
/// (`job:output`) that has it.
fn producers(store: &Store, snap: &Snap) -> Res<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (id, j) in jobs(store, snap)?.1 {
        for (o, oh) in outputs(&j) {
            out.entry(oh.to_string())
                .or_insert_with(|| output_name(&id, &o));
        }
        let nix = s(&j, "nix_path");
        if !nix.is_empty() {
            out.entry(nix.to_owned()).or_insert_with(|| id.clone());
        }
    }
    Ok(out)
}

/// The jobs the graph says `job`'s references come from (`job:output`): its base, under `""`,
/// and each input's, in the order of [`Input::refs`]. Several jobs can have the same content:
/// [`producers`] finds one of them, this the one that is meant.
fn declared_producers(
    graph: Option<&xin_graph::Graph>,
    job: &str,
) -> BTreeMap<String, Vec<Option<String>>> {
    let Some(xin_graph::Node::Build(b)) = graph.and_then(|g| g.nodes.get(job)) else {
        return BTreeMap::new();
    };
    let name = |r: &RefExpr| match r {
        RefExpr::Node { id, output, .. } => Some(output_name(id, output)),
        RefExpr::Object(_) | RefExpr::Nix(_) => None,
    };
    let inputs = b
        .inputs
        .iter()
        .map(|(n, i)| (n.clone(), i.refs().into_iter().map(name).collect()));
    std::iter::once((String::new(), vec![name(&b.base)]))
        .chain(inputs)
        .collect()
}

/// `<job>`, or `<job>:<output>` for another output than `out`.
fn output_name(job: &str, output: &str) -> String {
    match output {
        "out" => job.to_owned(),
        o => format!("{job}:{o}"),
    }
}

/// The snapshot's graph. `None` when it can't be read: what it tells is only said, not needed.
fn graph_of(store: &Store, snap: &Snap) -> Option<xin_graph::Graph> {
    let v = store.snapshot(snap).ok()?;
    let Value::Object(m) = v else { return None };
    let oh = Oh::parse(s(&m, "graph")).ok()?;
    let text = fs_err::read_to_string(store.object_path(&oh)).ok()?;
    xin_graph::parse(&text).ok()
}

/// The exports (D-61) of the graph that have `job`, and its names there (D-204).
fn exports_of(graph: Option<&xin_graph::Graph>, job: &str) -> Vec<(String, Vec<String>)> {
    graph.map_or_else(Vec::new, |g| {
        g.exports
            .iter()
            .map(|(n, e)| {
                let names = e.iter().filter(|(_, r)| r.job == job);
                (n.clone(), names.map(|(name, _)| name.clone()).collect())
            })
            .filter(|(_, names): &(_, Vec<String>)| !names.is_empty())
            .collect()
    })
}

/// `default, qc as counts`: the names only where they aren't the job's id.
fn exports_row(job: &str, exports: &[(String, Vec<String>)]) -> String {
    let one = |(n, names): &(String, Vec<String>)| {
        if names.iter().eq([job]) {
            n.clone()
        } else {
            format!("{n} as {}", names.join(" and "))
        }
    };
    exports.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// Is `job` ephemeral (D-115) in the graph: no snapshot keeps its outputs.
fn is_ephemeral(graph: Option<&xin_graph::Graph>, job: &str) -> bool {
    graph.is_some_and(|g| g.ephemeral_jobs().iter().any(|e| e == job))
}

/// The store a placed job's outputs are in (D-43): its name in the snapshot, its path from
/// the snapshot's graph, and the store there, opened to read only (no lease, D-147).
struct Placed {
    name: String,
    path: Option<PathBuf>,
    /// The store, or why it couldn't be opened.
    opened: Result<Store, String>,
}

impl Placed {
    /// `None` for a job whose outputs are in the project store.
    fn of(store: &Store, graph: Option<&xin_graph::Graph>, j: &Entry) -> Option<Placed> {
        let name = s(j, "store");
        if name.is_empty() {
            return None;
        }
        let decl = graph.and_then(|g| {
            g.stores
                .iter()
                .find(|d| d.name == name || d.aliases.iter().any(|a| a == name))
        });
        let root = crate::context::project_of(store.root());
        let path = decl.zip(root.as_ref()).map(|(d, root)| root.join(&d.path));
        let opened = match (decl, &path) {
            (Some(d), Some(path)) => {
                let at = xin_store::Attachment {
                    name: d.name.clone(),
                    store_id: d.id.clone(),
                    path: path.clone(),
                };
                xin_store::open_attached_unleased(store, &[at])
                    .map_err(|e| e.to_string())
                    .and_then(|v| {
                        v.into_iter()
                            .next()
                            .map(|(_, st)| st)
                            .ok_or_else(|| "not opened".to_owned())
                    })
            }
            _ => Err("not declared in the snapshot's graph".to_owned()),
        };
        Some(Placed {
            name: name.to_owned(),
            path,
            opened,
        })
    }

    /// The `store` line's text: its name and path, and why it can't be read.
    fn text(&self) -> String {
        let mut t = self.name.clone();
        if let Some(p) = &self.path {
            t.push_str(&format!("  {}", style::faint(&shown_path(p, ""))));
        }
        if let Err(e) = &self.opened {
            t.push_str(&format!("  {}", style::heed(&format!("({e})"))));
        }
        t
    }
}

/// Where an output is, and whether it is there now: in the store the job is placed in, else
/// in the project store (through its glue stub, D-10, for a placed job whose store can't be
/// opened).
fn output_at(store: &Store, placed: Option<&Placed>, oh: &Oh) -> (PathBuf, bool) {
    match placed.map(|p| &p.opened) {
        Some(Ok(other)) => (other.object_path(oh), other.has_object(oh)),
        _ => {
            let at = store.object_path(oh);
            // `exists` follows a stub to the object it stands for.
            let present = store.available(oh) && at.exists();
            (at, present)
        }
    }
}

/// An output as JSON: its hash, its path, and whether it is in its store now.
fn output_json(store: &Store, placed: Option<&Placed>, oh: &Oh) -> Value {
    let (at, present) = output_at(store, placed, oh);
    Value::object([
        ("oh", Value::id(*oh)),
        ("path", Value::str(abs_path(&at))),
        ("present", Value::Bool(present)),
    ])
}

/// An output's path for a person, and whether it is gone from its store (D-115, D-151: an
/// ephemeral job's are removed once used; `xin store gc` removes others).
fn output_text(store: &Store, placed: Option<&Placed>, oh: &Oh) -> String {
    let (at, present) = output_at(store, placed, oh);
    let path = style::faint(&shown_path(&at, ""));
    if present {
        path
    } else {
        format!("{path}  {}", style::heed("(not in the store)"))
    }
}

/// The JSON of where a job's outputs are: `store` (its name) and `store_path`.
fn put_store(m: &mut BTreeMap<String, Value>, placed: Option<&Placed>) {
    if let Some(p) = placed {
        m.insert("store".to_owned(), Value::str(&p.name));
        m.insert(
            "store_path".to_owned(),
            p.path
                .as_deref()
                .map_or(Value::Null, |p| Value::str(abs_path(p))),
        );
    }
}

/// The `state` line: the state, why, the snapshot, and whether the job is ephemeral.
fn state_line(j: &Entry, snap: Option<&Snap>, ephemeral: bool) {
    let why = s(j, "why").lines().next().unwrap_or("");
    let snap = snap.map_or_else(
        || "in no snapshot: built for the graph program's reads".to_owned(),
        |s| format!("snapshot {}", snap8(s)),
    );
    row(
        "state",
        &format!(
            "{}{}  {}",
            style::state(s(j, "state")),
            if why.is_empty() {
                String::new()
            } else {
                format!(": {why}")
            },
            style::faint(&format!(
                "({snap}{})",
                if ephemeral { ", ephemeral" } else { "" }
            ))
        ),
    );
}

/// A path for a person: relative to the current directory when it is inside it, else absolute
/// (D-79), with `suffix` appended; a link on a terminal (D-81).
pub(crate) fn shown_path(abs: &Path, suffix: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let abs = if abs.is_absolute() {
        abs.to_path_buf()
    } else {
        cwd.join(abs)
    };
    let shown = abs
        .strip_prefix(&cwd)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| abs.clone());
    crate::style::file_link(&abs, &format!("{}{suffix}", shown.display()))
}

/// Absolute, for `--json`.
pub(crate) fn abs_path(p: &Path) -> String {
    if p.is_absolute() {
        p.display().to_string()
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .join(p)
            .display()
            .to_string()
    }
}

/// The recipe of `job` with entry `j` in the snapshot with graph `graph`.
fn the_recipe(
    store: &Store,
    graph: Option<&xin_graph::Graph>,
    j: &Entry,
    job: &str,
) -> Res<(Ih, BuildJob)> {
    let state = s(j, "state");
    // A fetch has a recipe too, but not a job's.
    if is_leaf(store, graph, j, job) {
        return Err(err!(
            "{job} is a leaf ({state}): no script; `xin job log {}` says where it came from",
            xin_graph::shell_word(job)
        ));
    }
    let ih = parse_id::<Ih>(s(j, "ih"))
        .with_context(|| format!("{job}: no recipe in its snapshot entry (state {state})"))?;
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
    shown_path(&store.root().join(rel), "/")
}

/// An argument as text for a person: as it is when the shell would take it so, else quoted.
pub(crate) fn word(a: &str) -> String {
    let plain = !a.is_empty()
        && a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+@%=,:/-".contains(&b));
    if plain {
        a.to_owned()
    } else {
        xin_graph::shell_word(a)
    }
}

/// How `xin job show` prints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShowAs {
    Text,
    /// Only the script or command, for piping.
    Script,
    Json,
}

/// One reference of a recipe (its base, an input): the object or Nix path, where it is, and
/// the job that has it.
struct Shown {
    r: Ref,
    path: std::path::PathBuf,
    producer: Option<String>,
}

impl Shown {
    fn new(store: &Store, what: &BTreeMap<String, String>, r: &Ref) -> Shown {
        let (key, path) = match r {
            Ref::Object(oh) => (oh.to_string(), store.object_path(oh)),
            Ref::Inside(oh, sub) => (oh.to_string(), store.object_path(oh).join(sub)),
            Ref::Nix(p) => (p.as_str().to_owned(), p.as_path().to_path_buf()),
            Ref::InsideNix(p, sub) => (p.as_str().to_owned(), p.as_path().join(sub)),
        };
        Shown {
            r: r.clone(),
            path,
            producer: what.get(&key).cloned(),
        }
    }

    /// `<job>  <path>`, the job left out when unknown.
    fn text(&self) -> String {
        let path = style::faint(&shown_path(&self.path, ""));
        match &self.producer {
            Some(p) => format!("{}  {path}", style::job(p)),
            None => path,
        }
    }

    fn json(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert(
            "ref".to_owned(),
            match &self.r {
                Ref::Object(oh) => Value::id(*oh),
                Ref::Inside(oh, sub) => Value::str(format!("{oh}/{sub}")),
                Ref::Nix(p) => Value::str(p.as_str()),
                Ref::InsideNix(p, sub) => Value::str(format!("{p}/{sub}")),
            },
        );
        m.insert("path".to_owned(), Value::str(abs_path(&self.path)));
        if let Some(p) = &self.producer {
            m.insert("job".to_owned(), Value::str(p));
        }
        Value::Object(m)
    }
}

/// One of the job's arguments: as the job gets it, and the input it is (or has) a path of.
struct ShownArg {
    value: String,
    /// The input's name, its reference, and the argument with the store path in place of the
    /// sandbox's.
    input: Option<(String, Shown, String)>,
}

/// The job's arguments (D-134), each with the input whose path it has.
fn shown_args(
    store: &Store,
    what: &BTreeMap<String, String>,
    recipe: &BuildJob,
    args: &[Vec<u8>],
) -> Vec<ShownArg> {
    // Each input's paths as the job sees them, longest first (a path inside another's).
    let mut paths: Vec<(String, String, Ref)> = Vec::new();
    for (name, input) in &recipe.inputs {
        let arg = xin_sandbox::Arg(vec![xin_sandbox::ArgPart::Input {
            name: name.clone(),
            sub: None,
        }]);
        for (p, r) in arg.resolve(&recipe.inputs).into_iter().zip(input.refs()) {
            paths.push((name.clone(), String::from_utf8_lossy(&p).into_owned(), r));
        }
    }
    paths.sort_by_key(|(_, p, _)| std::cmp::Reverse(p.len()));
    args.iter()
        .map(|a| {
            let value = String::from_utf8_lossy(a).into_owned();
            let input = paths
                .iter()
                .find(|(_, p, _)| value.contains(p.as_str()))
                .map(|(name, p, r)| {
                    let shown = Shown::new(store, what, r);
                    let at = shown.path.display().to_string();
                    (name.clone(), shown, value.replacen(p.as_str(), &at, 1))
                });
            ShownArg { value, input }
        })
        .collect()
}

/// A script file the job runs (`exec <interpreter> $in_<name>[/<file>] …`, D-63, D-128): its
/// input's name and the path inside it.
fn script_file<'a>(script: &'a str, recipe: &BuildJob) -> Option<(&'a str, Option<&'a str>)> {
    let line = script.trim_end();
    if line.contains('\n') || !line.starts_with("exec ") {
        return None;
    }
    // The last input on the line: the interpreter's comes before it.
    let word = line.split(' ').rfind(|w| w.starts_with("$in_"))?;
    let (name, sub) = match word[4..].split_once('/') {
        Some((n, s)) => (n, Some(s)),
        None => (&word[4..], None),
    };
    matches!(
        recipe.inputs.get(name),
        Some(Input::One(Ref::Object(_) | Ref::Inside(..)))
    )
    .then_some((name, sub))
}

/// An execution record's fields, as an object.
fn records(store: &Store, ih: &Ih) -> Res<Vec<Entry>> {
    let mut runs: Vec<Entry> = store
        .exec_records(ih)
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
    Ok(runs)
}

/// The latest of [`records`] that ran, and its number among them (from 1), the one `xin job
/// log --list` gives it: a copy of the result is listed there too, but nothing ran (D-45).
fn latest(runs: &[Entry]) -> Option<(usize, &Entry)> {
    let i = runs.iter().rposition(|r| !xin_store::is_copy(r))?;
    Some((i + 1, &runs[i]))
}

/// `<time> UTC, <wall>s, <status>[: detail]` of a run.
fn ran_text(r: &Entry) -> String {
    let int = |k: &str| match r.get(k) {
        Some(Value::Int(i)) => *i,
        _ => 0,
    };
    let detail = match r.get("detail") {
        Some(Value::Int(i)) => format!(" {i}"),
        Some(Value::Str(d)) => format!(": {d}"),
        _ => String::new(),
    };
    format!(
        "{} UTC, {:.1}s, {}{detail}",
        crate::format::utc(int("start_ms")),
        int("wall_ms") as f64 / 1000.0,
        style::run_status(s(r, "status")),
    )
}

/// A node xin runs no script for: a fetch, a literal, an ingest, a reference, a Nix path. The
/// snapshot's graph says so, also of one that failed; without it, the entry.
fn is_leaf(store: &Store, graph: Option<&xin_graph::Graph>, j: &Entry, job: &str) -> bool {
    if let Some(n) = graph.and_then(|g| g.nodes.get(job)) {
        return !matches!(n, xin_graph::Node::Build(_));
    }
    if matches!(
        s(j, "state"),
        "resolved" | "fetched" | "ingested" | "written" | "referenced"
    ) {
        return true;
    }
    // A fetch that failed.
    let recipe = parse_id::<Ih>(s(j, "ih")).and_then(|ih| store.recipe(&ih).ok().flatten());
    matches!(recipe, Some(Value::Object(m)) if m.get("kind") == Some(&Value::str("fetch")))
}

/// `xin job show` for a leaf ([`is_leaf`]): where its content came from instead of a recipe.
fn show_leaf(store: &Store, job: &str, snap: &Snap, j: &Entry, how: ShowAs) -> Res<()> {
    let state = s(j, "state");
    let ih = parse_id::<Ih>(s(j, "ih"));
    let runs = match &ih {
        Some(ih) => records(store, ih)?,
        None => Vec::new(),
    };
    let outs = outputs(j);
    // Where the content came from: a fetch's URL (its latest run's), an ingest's path.
    let from = match latest(&runs).map(|(_, r)| s(r, "source")) {
        Some(src) if !src.is_empty() => Some(src.to_owned()),
        _ => outs.values().find_map(|oh| {
            store.producers(oh).ok()?.into_iter().find_map(|p| match p {
                xin_store::Producer::Ingest { path, .. } => {
                    Some(String::from_utf8_lossy(&path).into_owned())
                }
                xin_store::Producer::Job(_) => None,
            })
        }),
    };
    let nix_path = s(j, "nix_path");
    let declared = crate::snapshot::declared_stack(store, snap, job);
    let graph = graph_of(store, snap);
    let changes = changes_of(graph.as_ref(), job);
    let exports = exports_of(graph.as_ref(), job);
    let ephemeral = is_ephemeral(graph.as_ref(), job);
    let placed = Placed::of(store, graph.as_ref(), j);
    if how == ShowAs::Json {
        let strs = |v: &[String]| Value::Array(v.iter().map(Value::str).collect());
        let opt = |v: Option<String>| v.map_or(Value::Null, Value::str);
        let mut m: BTreeMap<String, Value> = BTreeMap::new();
        let mut put = |k: &str, v: Value| {
            m.insert(k.to_owned(), v);
        };
        put("job", Value::str(job));
        put("state", Value::str(state));
        if !s(j, "why").is_empty() {
            put("why", Value::str(s(j, "why")));
        }
        put("snapshot", Value::str(snap.to_string()));
        put("declared", strs(&declared));
        put("changed", changes_json(&changes));
        put(
            "exports",
            Value::Array(exports.iter().map(|(n, _)| Value::str(n)).collect()),
        );
        put("ephemeral", Value::Bool(ephemeral));
        put("ih", ih.map_or(Value::Null, Value::id));
        put("from", opt(from));
        if !nix_path.is_empty() {
            put("nix_path", Value::str(nix_path));
        }
        let outputs = outs
            .iter()
            .map(|(o, oh)| (o.clone(), output_json(store, placed.as_ref(), oh)));
        put("outputs", Value::object(outputs));
        put("runs", Value::Int(runs.len() as i64));
        put(
            "latest_run",
            latest(&runs).map_or(Value::Null, |(_, r)| Value::Object(r.clone())),
        );
        put_store(&mut m, placed.as_ref());
        std::io::Write::write_all(&mut std::io::stdout(), &Value::Object(m).pretty()).pass()?;
        return Ok(());
    }
    row("job", &style::job(job));
    state_line(j, Some(snap), ephemeral);
    let mut col = Column::new();
    let trace = declared.iter().map(String::as_str).collect::<Vec<_>>();
    for l in xin_graph::format::trace_lines(&trace) {
        col.line("trace", &style::trace(&l));
    }
    print_changes(&changes);
    if !exports.is_empty() {
        row("exports", &exports_row(job, &exports));
    }
    if let Some(ih) = &ih {
        row("ih", &style::faint(&ih.to_string()));
        if store.recipe(ih).pass()?.is_some() {
            row(
                "recipe",
                &style::faint(&shown_path(&store.recipe_path(ih), "")),
            );
        }
    }
    if let Some(from) = &from {
        row("from", from);
    }
    if !nix_path.is_empty() {
        row("nix", nix_path);
    }
    if let Some(p) = &placed {
        row("store", &p.text());
    }
    let mut col = Column::new();
    let width = outs.keys().map(String::len).max().unwrap_or(0);
    for (o, oh) in &outs {
        col.line(
            "outputs",
            &format!("{o:<width$}  {}", output_text(store, placed.as_ref(), oh)),
        );
    }
    if let Some((n, r)) = latest(&runs) {
        row(
            "ran",
            &format!("{}  (run {n} of {})", ran_text(r), runs.len()),
        );
    }
    Ok(())
}

/// What changed `job` after it was declared (D-200): field → the lines.
fn changes_of(graph: Option<&xin_graph::Graph>, job: &str) -> BTreeMap<String, Vec<String>> {
    graph
        .and_then(|g| g.changes.get(job).cloned())
        .unwrap_or_default()
}

fn changes_json(changes: &BTreeMap<String, Vec<String>>) -> Value {
    Value::object(changes.iter().map(|(field, by)| {
        let by = by.iter().map(Value::str).collect();
        (field.clone(), Value::Array(by))
    }))
}

/// `changed  cpus  xinfile.py:12`, a line per field.
fn print_changes(changes: &BTreeMap<String, Vec<String>>) {
    let mut col = Column::new();
    let width = changes.keys().map(String::len).max().unwrap_or(0);
    for (field, by) in changes {
        let by = by.iter().map(|l| style::trace(l)).collect::<Vec<_>>();
        col.line("changed", &format!("{field:<width$}  {}", by.join(", ")));
    }
}

/// `label  value` lines, in the column `xin job show` uses.
pub(crate) fn print_lines(lines: &[(&str, String)]) {
    for (head, text) in lines {
        Column::new().line(head, text);
    }
}

/// A `label  value` line: the label padded to the column, dim (D-172).
fn row(head: &str, text: &str) {
    println!("{}{text}", crate::style::label(head, 9));
}

/// Print `head` (padded to the column) before the first line, blanks before the rest.
struct Column {
    first: bool,
}

impl Column {
    fn new() -> Column {
        Column { first: true }
    }

    fn line(&mut self, head: &str, text: &str) {
        let h = if std::mem::take(&mut self.first) {
            head
        } else {
            ""
        };
        row(h, text);
    }
}

/// `xin job show <job>`: what the job is (its recipe, with inputs named by job) and what
/// happened to it.
pub fn show(store: &Store, job: &str, snap: Option<&Snap>, how: ShowAs) -> Res<()> {
    let (snap, j) = match entry(store, job, snap) {
        Ok(x) => x,
        Err(e) => match crate::snapshot::hosts(store, job, snap)? {
            Some(hosts) => return show_hosts(store, job, &hosts, how),
            None => return Err(e),
        },
    };
    if how != ShowAs::Script && is_leaf(store, graph_of(store, &snap).as_ref(), &j, job) {
        return show_leaf(store, job, &snap, &j, how);
    }
    show_entry(store, job, Some(&snap), &j, how)
}

/// `xin job show ih_…` of a job no snapshot has (D-153): built for the graph program's reads
/// before the program failed. Its entry is made from its latest run record: the job id, how it
/// ended, its outputs and kept attempt.
fn show_run(store: &Store, ih: &Ih, how: ShowAs) -> Res<()> {
    let runs = records(store, ih)?;
    let r = latest(&runs)
        .map(|(_, r)| r)
        .or(runs.last())
        .context("no runs")?;
    let job = match s(r, "job_id") {
        "" => format!("ih_{}", crate::format::short(ih)),
        id => id.to_owned(),
    };
    // Data adopted as a netbuild's output (D-159) is its result, as a run's would be.
    let ok = matches!(s(r, "status"), "ok" | "adopted");
    let mut j = Entry::from([
        ("ih".to_owned(), Value::id(*ih)),
        (
            "state".to_owned(),
            Value::str(if ok { "built" } else { "failed" }),
        ),
    ]);
    if !ok {
        let why = match r.get("detail") {
            Some(Value::Int(i)) => format!("{} {i}", s(r, "status")),
            Some(Value::Str(d)) => format!("{}: {d}", s(r, "status")),
            _ => s(r, "status").to_owned(),
        };
        j.insert("why".to_owned(), Value::str(why));
    }
    for (from, to) in [("outputs", "outputs"), ("failed", "kept")] {
        if let Some(v) = r.get(from).filter(|v| **v != Value::Null) {
            j.insert(to.to_owned(), v.clone());
        }
    }
    if how != ShowAs::Script && is_leaf(store, None, &j, &job) {
        return Err(err!(
            "{job} (ih_{}) is a fetch in no snapshot: `xin job log ih_{}` shows its runs",
            crate::format::short(ih),
            crate::format::short(ih)
        ));
    }
    show_entry(store, &job, None, &j, how)
}

/// `xin job show` of job `job` with entry `j`, as snapshot `snap` has it (`None`: no snapshot
/// has it, D-153).
fn show_entry(store: &Store, job: &str, snap: Option<&Snap>, j: &Entry, how: ShowAs) -> Res<()> {
    let graph = snap.and_then(|snap| graph_of(store, snap));
    let (ih, recipe) = the_recipe(store, graph.as_ref(), j, job)?;
    let (script, args) = match xin_sandbox::split_script(&recipe.argv) {
        Some((s, a)) => (Some(String::from_utf8_lossy(s).into_owned()), a.to_vec()),
        None => (None, vec![]),
    };
    let lossy = |a: &Vec<u8>| String::from_utf8_lossy(a).into_owned();
    let command = match &script {
        Some(s) => s.clone(),
        None => recipe.argv.iter().map(lossy).collect::<Vec<_>>().join(" ") + "\n",
    };
    if how == ShowAs::Script {
        print!("{command}");
        return Ok(());
    }
    let what = match snap {
        Some(snap) => producers(store, snap)?,
        None => BTreeMap::new(),
    };
    let changes = changes_of(graph.as_ref(), job);
    let exports = exports_of(graph.as_ref(), job);
    let ephemeral = is_ephemeral(graph.as_ref(), job);
    let placed = Placed::of(store, graph.as_ref(), j);
    let declared_refs = declared_producers(graph.as_ref(), job);
    // Reference `i` of input `name` (the base: of `""`).
    let shown = |name: &str, i: usize, r: &Ref| {
        let mut s = Shown::new(store, &what, r);
        if let Some(Some(p)) = declared_refs.get(name).and_then(|v| v.get(i)) {
            s.producer = Some(p.clone());
        }
        s
    };
    let base = shown("", 0, &recipe.base);
    let args = shown_args(store, &what, &recipe, &args);
    let outs = outputs(j);
    let runs = records(store, &ih)?;
    let kept = s(j, "kept");
    let file = script.as_deref().and_then(|t| script_file(t, &recipe));
    // Where the graph program declared it, outermost call first.
    let declared = snap.map_or_else(Vec::new, |snap| {
        crate::snapshot::declared_stack(store, snap, job)
    });

    if how == ShowAs::Json {
        let strs = |v: &[String]| Value::Array(v.iter().map(Value::str).collect());
        let mut m: BTreeMap<String, Value> = BTreeMap::new();
        let mut put = |k: &str, v: Value| {
            m.insert(k.to_owned(), v);
        };
        put("job", Value::str(job));
        put("state", Value::str(s(j, "state")));
        if !s(j, "why").is_empty() {
            put("why", Value::str(s(j, "why")));
        }
        put(
            "snapshot",
            snap.map_or(Value::Null, |s| Value::str(s.to_string())),
        );
        put("declared", strs(&declared));
        put("changed", changes_json(&changes));
        put(
            "exports",
            Value::Array(exports.iter().map(|(n, _)| Value::str(n)).collect()),
        );
        put("ephemeral", Value::Bool(ephemeral));
        put("ih", Value::id(ih));
        put("recipe", Value::str(abs_path(&store.recipe_path(&ih))));
        put("base", base.json());
        put("path", strs(&recipe.path));
        let inputs = recipe
            .inputs
            .iter()
            .map(|(n, i)| {
                let v = match i {
                    Input::One(r) => shown(n, 0, r).json(),
                    Input::List(rs) => Value::Array(
                        rs.iter()
                            .enumerate()
                            .map(|(i, r)| shown(n, i, r).json())
                            .collect(),
                    ),
                    Input::Labelled(m) => Value::Object(
                        m.iter()
                            .enumerate()
                            .map(|(i, (l, r))| (l.clone(), shown(n, i, r).json()))
                            .collect(),
                    ),
                };
                (n.clone(), v)
            })
            .collect();
        put("inputs", Value::Object(inputs));
        let args = args
            .iter()
            .map(|a| {
                let mut o = BTreeMap::from([("value".to_owned(), Value::str(&a.value))]);
                if let Some((name, r, _)) = &a.input {
                    o.insert("input".to_owned(), Value::str(name));
                    o.insert("path".to_owned(), Value::str(abs_path(&r.path)));
                }
                Value::Object(o)
            })
            .collect();
        put("args", Value::Array(args));
        put(
            "env",
            Value::Object(
                recipe
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::str(String::from_utf8_lossy(v))))
                    .collect(),
            ),
        );
        if !recipe.salt.is_empty() {
            put("salt", Value::str(&recipe.salt));
        }
        if let Some(c) = recipe.cpu {
            put("cpu", Value::str(c.as_str()));
        }
        let outputs = recipe
            .outputs
            .iter()
            .map(|o| {
                let v = outs
                    .get(o)
                    .map_or(Value::Null, |oh| output_json(store, placed.as_ref(), oh));
                (o.clone(), v)
            })
            .collect();
        put("outputs", Value::Object(outputs));
        put("runs", Value::Int(runs.len() as i64));
        put(
            "latest_run",
            latest(&runs).map_or(Value::Null, |(_, r)| Value::Object(r.clone())),
        );
        if !kept.is_empty() {
            let at = store.root().join(kept);
            put(
                "failed",
                Value::object([
                    ("path", Value::str(abs_path(&at))),
                    ("exists", Value::Bool(at.exists())),
                ]),
            );
        }
        match &script {
            Some(t) => put("script", Value::str(t)),
            None => put("script", Value::Null),
        }
        if let Some((name, sub)) = file {
            let Some(Input::One(r)) = recipe.inputs.get(name) else {
                unreachable!("script_file checks it")
            };
            let mut o = shown(name, 0, r).json();
            if let (Value::Object(o), Some(sub)) = (&mut o, sub) {
                o.insert("file".to_owned(), Value::str(sub));
            }
            put("script_file", o);
        }
        put(
            "argv",
            Value::Array(recipe.argv.iter().map(|a| Value::str(lossy(a))).collect()),
        );
        put_store(&mut m, placed.as_ref());
        std::io::Write::write_all(&mut std::io::stdout(), &Value::Object(m).pretty()).pass()?;
        return Ok(());
    }

    row("job", &style::job(job));
    state_line(j, snap, ephemeral);
    let mut col = Column::new();
    let trace = declared.iter().map(String::as_str).collect::<Vec<_>>();
    for l in xin_graph::format::trace_lines(&trace) {
        col.line("trace", &style::trace(&l));
    }
    print_changes(&changes);
    if !exports.is_empty() {
        row("exports", &exports_row(job, &exports));
    }
    row("ih", &style::faint(&ih.to_string()));
    row(
        "recipe",
        &style::faint(&shown_path(&store.recipe_path(&ih), "")),
    );
    if let Some(p) = &placed {
        row("store", &p.text());
    }
    row("base", &base.text());
    let mut col = Column::new();
    let width = recipe.inputs.keys().map(String::len).max().unwrap_or(0);
    for (n, input) in &recipe.inputs {
        let on_path = if recipe.path.contains(n) {
            "  (on PATH)"
        } else {
            ""
        };
        match input {
            Input::One(r) => col.line(
                "inputs",
                &format!("{n:<width$}  {}{on_path}", shown(n, 0, r).text()),
            ),
            Input::List(rs) => {
                col.line(
                    "inputs",
                    &format!("{n:<width$}  (a list of {}){on_path}", rs.len()),
                );
                for (i, r) in rs.iter().enumerate() {
                    col.line("", &format!("  {}", shown(n, i, r).text()));
                }
            }
            Input::Labelled(m) => {
                col.line(
                    "inputs",
                    &format!("{n:<width$}  (labelled, {}){on_path}", m.len()),
                );
                for (i, (l, r)) in m.iter().enumerate() {
                    col.line("", &format!("  {l}: {}", shown(n, i, r).text()));
                }
            }
        }
    }
    let mut col = Column::new();
    for a in &args {
        match &a.input {
            Some((name, r, value)) => {
                let text = if *value == r.path.display().to_string() {
                    style::faint(&shown_path(&r.path, ""))
                } else {
                    word(value)
                };
                col.line(
                    "args",
                    &format!("{text}  {}", style::faint(&format!("({name})"))),
                )
            }
            _ => col.line("args", &word(&a.value)),
        }
    }
    let mut col = Column::new();
    for (k, v) in &recipe.env {
        col.line("env", &format!("{k}={}", String::from_utf8_lossy(v)));
    }
    if !recipe.salt.is_empty() {
        row("salt", &recipe.salt);
    }
    if let Some(c) = recipe.cpu {
        row("cpu", c.as_str());
    }
    let mut col = Column::new();
    let width = recipe.outputs.iter().map(String::len).max().unwrap_or(0);
    for o in &recipe.outputs {
        let at = outs
            .get(o)
            .map_or("-".to_owned(), |oh| output_text(store, placed.as_ref(), oh));
        col.line("outputs", &format!("{o:<width$}  {at}"));
    }
    match latest(&runs) {
        Some((n, r)) => {
            row(
                "ran",
                &format!("{}  (run {n} of {})", ran_text(r), runs.len()),
            );
            let parts = crate::log::usage_parts(r).unwrap_or_default();
            let width = parts.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
            let mut col = Column::new();
            for (k, v) in parts {
                col.line("used", &format!("{k:<width$}  {v}"));
            }
        }
        None => row(
            "ran",
            "never here (its result came from elsewhere: a cache hit from another store or a remote)",
        ),
    }
    // D-79: what the failed run left.
    if !kept.is_empty() {
        match store.root().join(kept).exists() {
            true => row("failed", &kept_dir(store, kept)),
            false => row("failed", &format!("{kept}: {}", style::heed("deleted"))),
        }
    }
    match (&script, file) {
        (Some(_), Some((name, sub))) => {
            let Some(Input::One(r)) = recipe.inputs.get(name) else {
                unreachable!("script_file checks it")
            };
            let r = shown(name, 0, r);
            let path = match sub {
                Some(sub) => r.path.join(sub),
                None => r.path.clone(),
            };
            let job = r.producer.as_deref().unwrap_or("");
            // A long inline script is kept as a literal (D-128): its text, as an inline one's.
            if job.starts_with("xin-scripts/") {
                row("script", &style::faint(&shown_path(&path, "")));
                for line in fs_err::read_to_string(&path).unwrap_or_default().lines() {
                    println!("  {line}");
                }
            } else {
                row(
                    "script",
                    &format!(
                        "{}  {}",
                        style::job(job),
                        style::faint(&shown_path(&path, ""))
                    ),
                );
            }
        }
        (Some(t), None) => {
            row("script", &style::faint("/bin/sh -e -o pipefail -c"));
            for line in t.lines() {
                println!("  {line}");
            }
        }
        (None, _) => row(
            "command",
            &recipe
                .argv
                .iter()
                .map(|a| word(&lossy(a)))
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
    Ok(())
}

/// `xin job show <host>` for a fork host's id (D-91): each of its hosts (one per CPU count),
/// its latest start and the script that runs its prelude.
fn show_hosts(store: &Store, host: &str, ids: &[Ih], how: ShowAs) -> Res<()> {
    let mut hosts = Vec::new();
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
        let cpus = match recipe.get("cpus") {
            Some(Value::Int(n)) => *n,
            _ => 0,
        };
        // Its starts, oldest first.
        let runs: Vec<Entry> = store
            .exec_records(ih)
            .pass()?
            .into_iter()
            .filter_map(|(_, r)| match r {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .collect();
        hosts.push((ih, script, cpus, runs));
    }
    match how {
        ShowAs::Script => {
            for (_, script, _, _) in &hosts {
                print!("{script}");
            }
        }
        ShowAs::Json => {
            let list = hosts
                .iter()
                .map(|(ih, script, cpus, runs)| {
                    Value::object([
                        ("ih", Value::id(**ih)),
                        ("recipe", Value::str(abs_path(&store.recipe_path(ih)))),
                        ("cpus", Value::Int(*cpus)),
                        ("runs", Value::Int(runs.len() as i64)),
                        (
                            "latest_run",
                            runs.last().cloned().map_or(Value::Null, Value::Object),
                        ),
                        ("script", Value::str(script)),
                    ])
                })
                .collect();
            let v = Value::object([("host", Value::str(host)), ("hosts", Value::Array(list))]);
            std::io::Write::write_all(&mut std::io::stdout(), &v.pretty()).pass()?;
        }
        ShowAs::Text => {
            row(
                "host",
                &format!(
                    "{}  (a fork host: its jobs fork from it once their shared prelude ran)",
                    style::job(host)
                ),
            );
            if hosts.is_empty() {
                row("ran", "never: its jobs ran cold (or not here)");
            }
            for (ih, script, cpus, runs) in &hosts {
                row(
                    "ih",
                    &format!("{}  ({cpus} cpu(s))", style::faint(&ih.to_string())),
                );
                row(
                    "recipe",
                    &style::faint(&shown_path(&store.recipe_path(ih), "")),
                );
                match runs.last() {
                    Some(r) => {
                        let ready = match r.get("ready_ms") {
                            Some(Value::Int(ms)) => format!("prelude {:.1}s", *ms as f64 / 1000.0),
                            _ => "its prelude didn't finish".to_owned(),
                        };
                        let forked = match r.get("forked") {
                            Some(Value::Int(n)) => *n,
                            _ => 0,
                        };
                        row(
                            "ran",
                            &format!(
                                "{}; {ready}, {forked} job(s) forked  (start {n} of {n})",
                                ran_text(r),
                                n = runs.len()
                            ),
                        );
                    }
                    None => row("ran", "not yet"),
                }
                row(
                    "script",
                    &format!(
                        "{}  (it runs the prelude, then serves its jobs)",
                        style::faint("/bin/sh -e -o pipefail -c")
                    ),
                );
                for line in script.lines() {
                    println!("  {line}");
                }
            }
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
    snap: Option<&Snap>,
) -> Res<ExitCode> {
    let found = match snap {
        Some(_) => Some(entry(store, what, snap)?),
        None => latest_job(store, what)?,
    };
    if let (None, Some((sn, j))) = (snap, &found) {
        crate::snapshot::warn_unfinished(store, what, (sn, j));
    }
    let status = match found {
        Some((sn, j)) => {
            let (ih, _) = the_recipe(store, graph_of(store, &sn).as_ref(), &j, what)?;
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
            let attempt = crate::failed::resolve_attempt(store, what).wrap(|e| {
                format!(
                    "{what}: not a job of any snapshot, and {e}{}",
                    crate::snapshot::did_you_mean(store, what, None)
                )
            })?;
            xin_sandbox::enter_failed(store, sup, &attempt, None).pass()?
        }
    };
    Ok(ExitCode::from(
        status.code().unwrap_or(1).clamp(0, 255) as u8
    ))
}

/// `xin job image <job> <dir>` (D-211).
fn image(store: &Store, what: &str, snap: Option<&Snap>, dir: &Path, cpus: usize) -> Res<()> {
    let (sn, j) = entry(store, what, snap)?;
    let (ih, job) = the_recipe(store, graph_of(store, &sn).as_ref(), &j, what)?;
    xin_sandbox::image(store, &ih, dir, cpus).wrap(|e| format!("{what}: {e}"))?;
    if let Some(cpu) = job.cpu.map(|c| c.as_str()) {
        eprintln!(
            "xin: {what} names its CPU ({cpu}), which Rewind VM can't show: compare its runs there \
             with each other only"
        );
    }
    let script = dir.join(xin_sandbox::image::CHECK);
    println!("{}", word(&script.display().to_string()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_as_the_shell_takes_them() {
        for plain in ["a", "in/x.txt", "--k=v", "50%", "a,b:c@d"] {
            assert_eq!(word(plain), plain);
        }
        assert_eq!(word("a b"), "'a b'");
        assert_eq!(word("$x"), "'$x'");
        assert_eq!(word(""), "''");
    }

    #[test]
    fn a_run_in_words() {
        let run = |status: &str, detail: Value| {
            ran_text(&Entry::from([
                ("start_ms".to_owned(), Value::Int(1_000)),
                ("wall_ms".to_owned(), Value::Int(2_500)),
                ("status".to_owned(), Value::str(status)),
                ("detail".to_owned(), detail),
            ]))
        };
        let at = "1970-01-01 00:00:01 UTC, 2.5s";
        assert_eq!(run("ok", Value::Null), format!("{at}, ok"));
        assert_eq!(run("exit", Value::Int(3)), format!("{at}, exit 3"));
        assert_eq!(
            run("timeout", Value::str("60s")),
            format!("{at}, timeout: 60s")
        );
    }

    #[test]
    fn the_latest_is_one_that_ran() {
        let r = |kind: &str| Entry::from([("kind".to_owned(), Value::str(kind))]);
        let at = |runs: &[Entry]| latest(runs).map(|(n, _)| n);
        assert_eq!(at(&[]), None);
        assert_eq!(at(&[r("copy")]), None);
        assert_eq!(at(&[r("build"), r("build"), r("copy")]), Some(2));
        assert_eq!(at(&[r("copy"), r("build")]), Some(2));
    }
}
