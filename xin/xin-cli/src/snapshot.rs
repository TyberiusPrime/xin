//! `xin snapshot list|show|failed|times|diff|link|clone|bookmark` and `xin job history` (§4.7, D-38, D-55, D-72).

use crate::err;
use crate::error::{Context, Wrap};
use crate::format::snap8;
use crate::style;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use fs_err as fs;
use xin_store::{HistoryEntry, Ih, Oh, Pass, Snap, Store, TypedId, Value};

use crate::context::Ctx;
use crate::format::{duration, id_cell, id_width, utc};
use crate::{Res, complete};

pub(crate) type Jobs = BTreeMap<String, BTreeMap<String, Value>>;

#[derive(Subcommand)]
pub(crate) enum SnapshotCmd {
    // D-37
    /// The dated history of builds (snapshots), newest last.
    ///
    /// A job's history: `xin job history <job>`.
    List {
        /// How many snapshots to look at.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Show a snapshot: its jobs, their states and outputs, and the files it keeps.
    ///
    /// The files are the graph and the sources it was made from: print them with `--graph`
    /// and `--source`.
    Show {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        snapshot: String,
        /// Print this source file as it was (e.g. `main.py`).
        #[arg(long, value_name = "PATH", conflicts_with = "graph")]
        source: Option<String>,
        /// Print the graph.
        #[arg(long)]
        graph: bool,
    },
    // D-170, D-174
    /// The jobs that failed in a build, also while it is still running.
    ///
    /// Default: the latest build (HEAD), finished or not. Each failed job's FAILED block, as
    /// the build printed it: its error, the end of its stderr, where its outputs are and the
    /// commands to look further. Skipped and blocked jobs are only counted.
    #[command(visible_alias = "errors")]
    Failed {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        snapshot: String,
        /// Print JSON: the failed jobs' entries, as the snapshot records them.
        #[arg(long)]
        json: bool,
    },
    // D-183
    /// When each job of a build was built and how long it took, also while it is still running.
    ///
    /// Default: the latest build (HEAD), finished or not. A line per job, the last one started at
    /// the bottom. A cached job's line is about the run that made its result, in whichever build
    /// that was. Jobs without a run on record (skipped, or their result came from elsewhere) have
    /// no time; inputs that took no run are only counted. Piped, the table is tab-separated, with
    /// the time taken in seconds.
    Times {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        snapshot: String,
        /// What to sort by; the latest or the slowest is at the bottom.
        #[arg(long, value_enum, value_name = "BY", default_value_t = TimesSort::Started)]
        sort: TimesSort,
        /// Print JSON: each job's state, ih, start and wall time (in milliseconds) and run record.
        #[arg(long)]
        json: bool,
    },
    // D-68
    /// Make a new working directory from a snapshot, to rebuild or branch off from it.
    ///
    /// It gets the snapshot's sources, `xin.json` and `xin.lock`, its ingested data and its results
    /// (links), over the same project store, so everything it built is there. It has its own
    /// history, starting at the snapshot; bookmarks are shared. `dir` must not exist; it may be
    /// inside the project. Delete it with `rm -rf`.
    Clone {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: String,
        dir: PathBuf,
    },
    // D-55, D-60
    /// Link a snapshot's results into a directory, laid out like that build's view.
    ///
    /// Default directory: `results@<bookmark>` or `results@<hash>` in the project root;
    /// those keep their outputs alive in `xin store gc`. Entries no longer in the store are listed. Run
    /// again to update it: stale links are replaced, while files and directories you added there
    /// are left alone.
    Link {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: String,
        dir: Option<PathBuf>,
        /// Every job's outputs at `<job id>/<output>` instead.
        #[arg(long)]
        jobs: bool,
    },
    /// Compare two snapshots by job id.
    ///
    /// The header says when each was built and what names it has (HEAD, `HEAD~n`, bookmarks).
    Diff {
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        from: String,
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        to: String,
    },
    // D-55
    /// Name a snapshot (default: HEAD); without arguments, list bookmarks.
    ///
    /// An existing name is only moved with `--force`. In a project, the bookmark's outputs are
    /// linked in `results@<name>/`; deleting the bookmark removes that view.
    Bookmark {
        name: Option<String>,
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: Option<String>,
        /// Delete the bookmark instead.
        #[arg(short, long)]
        delete: bool,
        /// Move an existing bookmark to this snapshot (otherwise that is an error).
        #[arg(short, long, conflicts_with = "delete")]
        force: bool,
    },
}

/// `xin snapshot times --sort`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimesSort {
    /// When the job started.
    Started,
    /// How long it took.
    Took,
}

/// `xin snapshot …`.
pub(crate) fn run(cx: &Ctx, cmd: SnapshotCmd) -> Res<ExitCode> {
    let s = match &cmd {
        SnapshotCmd::List { .. }
        | SnapshotCmd::Show { .. }
        | SnapshotCmd::Failed { .. }
        | SnapshotCmd::Times { .. }
        | SnapshotCmd::Diff { .. }
        | SnapshotCmd::Bookmark { name: None, .. } => cx.open_to_read()?,
        // `link` only reads the store, but a GC must not delete what it is linking.
        SnapshotCmd::Clone { .. } | SnapshotCmd::Link { .. } | SnapshotCmd::Bookmark { .. } => {
            cx.open()?
        }
    };
    match cmd {
        SnapshotCmd::List { limit } => history(&s, None, limit)?,
        SnapshotCmd::Show {
            snapshot,
            source,
            graph,
        } => {
            let snap = resolve_snap(&s, &snapshot)?;
            if graph || source.is_some() {
                show_file(&s, &snap, source.as_deref())?;
            } else {
                show(&s, &snap)?;
            }
        }
        SnapshotCmd::Failed { snapshot, json } => {
            let snap = resolve_snap(&s, &snapshot)?;
            failed(&s, &snap, json)?;
        }
        SnapshotCmd::Times {
            snapshot,
            sort,
            json,
        } => {
            let snap = resolve_snap(&s, &snapshot)?;
            times(&s, &snap, sort, json)?;
        }
        SnapshotCmd::Clone { snapshot, dir } => {
            let snap = resolve_snap(&s, &snapshot)?;
            if cx.root().is_none() || s.header().shared {
                return Err(err!(
                    "not a project store (<project>/.xin/store): `xin snapshot clone` clones a project"
                ));
            }
            clone(&s, &snap, &dir)?;
        }
        SnapshotCmd::Link {
            snapshot,
            dir,
            jobs,
        } => {
            let snap = resolve_snap(&s, &snapshot)?;
            let project = cx.root();
            let dir = match (dir, &project) {
                (Some(d), _) => d,
                (None, Some(root)) => {
                    let name = match s.bookmark(&snapshot) {
                        Ok(Some(_)) => snapshot.clone(),
                        _ => snap8(&snap),
                    };
                    root.join(format!("{}{name}", xin_graph::results::VIEW_PREFIX))
                }
                (None, None) => {
                    return Err(err!(
                        "not a project store (<project>/.xin/store): name the directory"
                    ));
                }
            };
            view(&s, &snap, &dir, project.as_deref(), jobs)?;
        }
        SnapshotCmd::Diff { from, to } => diff(
            &s,
            (&resolve_snap(&s, &from)?, &from),
            (&resolve_snap(&s, &to)?, &to),
        )?,
        SnapshotCmd::Bookmark {
            name,
            snapshot,
            delete,
            force,
        } => bookmark(cx, &s, name, snapshot, delete, force)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin snapshot bookmark` (D-55): list them, delete one, or set one.
fn bookmark(
    cx: &Ctx,
    s: &Store,
    name: Option<String>,
    snapshot: Option<String>,
    delete: bool,
    force: bool,
) -> Res<()> {
    match (name, delete) {
        (None, _) => {
            let b = s.bookmarks().pass()?;
            if b.is_empty() {
                println!("no bookmarks");
                return Ok(());
            }
            // The first time it appeared in any working directory (D-68).
            let mut built = std::collections::HashMap::new();
            for e in s.all_history().pass()? {
                built.entry(e.snap).or_insert(e.time_ms);
            }
            let when = |ms: Option<i64>| ms.map_or_else(|| "?".to_owned(), utc);
            let mut rows = Vec::new();
            for (n, id) in b {
                rows.push(vec![
                    n.clone(),
                    when(s.bookmark_time_ms(&n).pass()?),
                    snap8(&id),
                    when(built.get(&id).copied()),
                ]);
            }
            table(&["NAME", "SET (UTC)", "SNAPSHOT", "BUILT (UTC)"], &rows);
        }
        (Some(n), true) => {
            if !s.delete_bookmark(&n).pass()? {
                return Err(err!("no bookmark {n:?}"));
            }
            println!("deleted bookmark {n}");
            if let Some(root) = cx.root() {
                let dir = root.join(format!("{}{n}", xin_graph::results::VIEW_PREFIX));
                if dir.exists() {
                    xin_graph::results::remove_view(&dir).pass()?;
                    println!("removed its view {}", dir.display());
                }
            }
        }
        (Some(n), false) => {
            let id = resolve_snap(s, snapshot.as_deref().unwrap_or("HEAD"))?;
            // Setting it to where it already points is a no-op, not a clash.
            let old = s.bookmark(&n).pass()?;
            if let Some(old) = old
                && old != id
                && !force
            {
                return Err(err!(
                    "bookmark {n} already exists (→ {}); use -f/--force to move it",
                    snap8(&old)
                ));
            }
            // Left alone when unchanged, so its time stays when it was set.
            if old != Some(id) {
                s.set_bookmark(&n, &id).pass()?;
            }
            println!("{n} → {}", snap8(&id));
            if let Some(root) = cx.root() {
                let dir = root.join(format!("{}{n}", xin_graph::results::VIEW_PREFIX));
                view(s, &id, &dir, Some(&root), false)?;
            }
        }
    }
    Ok(())
}

/// A snapshot given on the command line (`--snap`), resolved.
pub fn resolve_given(store: &Store, given: Option<&str>) -> Res<Option<Snap>> {
    given.map(|r| resolve_snap(store, r)).transpose()
}

/// `HEAD`, `HEAD~n` (n entries back in the history), a bookmark, or a snapshot hash
/// prefix (`snap_…` or bare hex).
pub fn resolve_snap(store: &Store, what: &str) -> Res<Snap> {
    // `HEADroom` is a bookmark's name: none has a `~`, and none is `HEAD`.
    let back = match what.strip_prefix("HEAD~") {
        Some(n) => Some(
            n.parse::<usize>()
                .ok()
                .with_context(|| format!("bad snapshot {what:?}"))?,
        ),
        None => (what == "HEAD").then_some(0),
    };
    if let Some(n) = back {
        let h = store.history().pass()?;
        return h
            .iter()
            .rev()
            .nth(n)
            .map(|e| e.snap)
            .ok_or_else(|| err!("{what}: the history has only {} entries", h.len()));
    }
    if let Ok(Some(id)) = store.bookmark(what) {
        return Ok(id);
    }
    let prefix = what
        .strip_prefix("snap_")
        .unwrap_or(what)
        .to_ascii_lowercase();
    if prefix.len() >= 4 && prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        // Any working directory's snapshot (D-68): a hash names it wherever it was built.
        let mut found: Vec<Snap> = store
            .all_history()
            .pass()?
            .into_iter()
            .map(|e| e.snap)
            .filter(|s| s.digest.to_hex().starts_with(&prefix))
            .collect();
        found.sort();
        found.dedup();
        match &found[..] {
            [id] => return Ok(*id),
            [] => {}
            _ => return Err(err!("{what:?} is ambiguous")),
        }
    }
    Err(err!("no snapshot, bookmark or HEAD~n matches {what:?}"))
}

fn obj(v: &Value) -> Option<&BTreeMap<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn s<'a>(m: &'a BTreeMap<String, Value>, k: &str) -> &'a str {
    match m.get(k) {
        Some(Value::Str(x)) => x,
        _ => "",
    }
}

fn short(id_str: &str) -> String {
    match id_str.split_once('_') {
        Some((k, h)) if h.len() > 12 => format!("{k}_{}", &h[..12]),
        _ => id_str.to_owned(),
    }
}

pub fn jobs(store: &Store, snap: &Snap) -> Res<(BTreeMap<String, Value>, Jobs)> {
    let v = store.snapshot(snap).pass()?;
    let m = obj(&v).context("snapshot is not an object")?.clone();
    let jobs = m
        .get("jobs")
        .and_then(obj)
        .map(|j| {
            j.iter()
                .filter_map(|(k, v)| Some((k.clone(), obj(v)?.clone())))
                .collect()
        })
        .unwrap_or_default();
    Ok((m, jobs))
}

/// Has the build a result (as [`Store::snapshot`] says)? Without one (it still runs, or xin was
/// killed) its jobs and the lock after it aren't known: not to be taken for none.
fn has_result(m: &BTreeMap<String, Value>) -> bool {
    m.get("finished") == Some(&Value::Bool(true))
}

/// The latest build that has a result: what a command works on when it isn't told which build.
/// Of one still running, or killed, no jobs are known.
pub fn latest_with_result(store: &Store) -> Res<Option<Snap>> {
    for e in store.history().pass()?.iter().rev() {
        if store.snapshot_result(&e.snap).pass()?.is_some() {
            return Ok(Some(e.snap));
        }
    }
    Ok(None)
}

/// An error if `snap` (its record: `m`) has no result.
pub fn need_result(snap: &Snap, m: &BTreeMap<String, Value>) -> Res<()> {
    match has_result(m) {
        true => Ok(()),
        false => Err(err!(
            "snapshot {} has no result (xin was killed, or is still running)",
            snap8(snap)
        )),
    }
}

/// The lock file's object as far as it is known: after the run, or, without a result, before it.
fn lock_of(m: &BTreeMap<String, Value>) -> &str {
    s(
        m,
        match has_result(m) {
            true => "config_after",
            false => "config_before",
        },
    )
}

/// Link the outputs of `snap` into `dir` (D-55) and say what couldn't be linked: laid out like
/// that build's view (its graph's target export, D-61), or with `per_job` every job at
/// `<job id>/<output>`.
pub fn view(
    store: &Store,
    snap: &Snap,
    dir: &Path,
    project: Option<&Path>,
    per_job: bool,
) -> Res<()> {
    let (m, jobs) = jobs(store, snap)?;
    need_result(snap, &m)?;
    let target = match per_job {
        true => None,
        false => Some(snapshot_target(store, &m).wrap(|e| {
            format!(
                "snapshot {}: {e} (`xin snapshot link --jobs` lays it out per job)",
                snap8(snap)
            )
        })?),
    };
    match target {
        Some(t) => {
            let values = jobs
                .iter()
                .map(|(id, job)| {
                    let outs = job.get("outputs").and_then(obj).map(|o| {
                        o.iter()
                            .filter_map(|(k, v)| match v {
                                Value::Str(x) => Some((k.clone(), Oh::parse(x).ok()?)),
                                _ => None,
                            })
                            .collect()
                    });
                    let v = match (outs, xin_store::NixPath::new(s(job, "nix_path"))) {
                        (Some(o), _) => Ok(xin_graph::results::JobValue::Outputs(o)),
                        (None, Ok(p)) => Ok(xin_graph::results::JobValue::Nix(p)),
                        (None, Err(_)) => Err(s(job, "state").to_owned()),
                    };
                    (id.clone(), v)
                })
                .collect();
            let out = xin_graph::results::assemble(dir, store, &t.leaves, &values).pass()?;
            println!(
                "{}/: {} entr{} of snapshot {}",
                dir.display(),
                out.linked,
                if out.linked == 1 { "y" } else { "ies" },
                snap8(snap)
            );
            if !out.missing.is_empty() {
                println!("left out:");
                for (at, why) in &out.missing {
                    println!("  {at}: {why}");
                }
            }
        }
        None => {
            let mut outputs = BTreeMap::new();
            let mut without = Vec::new();
            for (id, job) in &jobs {
                match job.get("outputs").and_then(obj) {
                    Some(o) => {
                        let o: BTreeMap<String, Oh> = o
                            .iter()
                            .filter_map(|(k, v)| match v {
                                Value::Str(x) => Some((k.clone(), Oh::parse(x).ok()?)),
                                _ => None,
                            })
                            .collect();
                        outputs.insert(id.clone(), o);
                    }
                    None if s(job, "state") != "resolved" => {
                        without.push(format!("{id} ({})", s(job, "state")))
                    }
                    None => {}
                }
            }
            let upd = xin_graph::results::view(dir, store, &outputs).pass()?;
            println!(
                "{}/: {} link(s) to snapshot {}{}",
                dir.display(),
                upd.linked,
                snap8(snap),
                if upd.removed > 0 {
                    format!(", {} old link(s) removed", upd.removed)
                } else {
                    String::new()
                }
            );
            if !upd.missing.is_empty() {
                println!(
                    "not in the store any more (collected, or only on a remote or another store): {}",
                    upd.missing.join(" ")
                );
            }
            if !without.is_empty() {
                println!("no outputs in that snapshot: {}", without.join(" "));
            }
        }
    }
    // Only views in the project root are known to `xin store gc`.
    let protected = project.is_some_and(|root| {
        let canon = |p: &Path| fs::canonicalize(p).ok();
        dir.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(xin_graph::results::is_view_name)
            && dir
                .parent()
                .map(|p| {
                    if p.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        p
                    }
                })
                .and_then(canon)
                == canon(root)
    });
    if protected {
        println!("protected: `xin store gc` keeps what it links to (a view in the project root)");
    } else {
        println!(
            "not protected: `xin store gc` doesn't know this directory, so what it links to can be collected \
             (views it keeps: <project>/{r}/, {r}-*/ and {r}@*/)",
            r = xin_graph::results::RESULTS_DIR
        );
    }
    Ok(())
}

/// The graph of snapshot `snap`, parsed again.
fn graph_of(store: &Store, snap: &Snap) -> Option<xin_graph::Graph> {
    let (m, _) = jobs(store, snap).ok()?;
    let graph = Oh::parse(s(&m, "graph")).ok()?;
    let text = fs::read_to_string(store.object_path(&graph)).ok()?;
    xin_graph::parse(&text).ok()
}

/// Where the graph of snapshot `snap` declared `job` (see `Graph::declared`).
pub fn declared(store: &Store, snap: &Snap, job: &str) -> Option<String> {
    graph_of(store, snap)?.declared(job)
}

/// Where the graph of snapshot `snap` declared `job`: its call stack, outermost call first
/// (see `Graph::declared_stack`).
pub fn declared_stack(store: &Store, snap: &Snap, job: &str) -> Vec<String> {
    graph_of(store, snap)
        .and_then(|g| {
            g.declared_stack(job)
                .map(|s| s.into_iter().map(str::to_owned).collect())
        })
        .unwrap_or_default()
}

/// The view a snapshot's build targeted: its graph and targets, parsed again.
fn snapshot_target(store: &Store, m: &BTreeMap<String, Value>) -> Res<xin_graph::Target> {
    let graph = Oh::parse(s(m, "graph")).pass()?;
    let text = fs::read_to_string(store.object_path(&graph)).wrap(|e| format!("its graph: {e}"))?;
    let g = xin_graph::parse(&text).wrap(|e| format!("its graph doesn't parse any more: {e}"))?;
    let targets: Vec<String> = match m.get("targets") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Str(x) => Some(x.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    };
    g.target(&targets).pass()
}

fn outputs_str(job: &BTreeMap<String, Value>) -> String {
    match job.get("outputs").and_then(obj) {
        Some(o) => o
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    short(match v {
                        Value::Str(x) => x,
                        _ => "?",
                    })
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
        None => String::new(),
    }
}

/// How wide a [`job_line`] usually is: its state, IH and one output.
const JOB_LINE: usize = 44;

/// The columns of a table of jobs' lines (D-173): as wide as the longest state, and an IH
/// column if any job has one.
#[derive(Clone, Copy)]
struct Cols {
    state: usize,
    ih: bool,
}

impl Cols {
    fn of<'a>(jobs: impl IntoIterator<Item = &'a BTreeMap<String, Value>>) -> Cols {
        let mut c = Cols {
            state: 0,
            ih: false,
        };
        for j in jobs {
            c.state = c.state.max(s(j, "state").len());
            c.ih |= !s(j, "ih").is_empty();
        }
        c
    }
}

/// A job's line in a table of jobs with columns `cols`; a job without an IH (a leaf) leaves
/// its cell blank, so that outputs line up.
fn job_line(job: &BTreeMap<String, Value>, cols: Cols) -> String {
    let mut parts = vec![style::pad(s(job, "state"), cols.state, style::state)];
    if !s(job, "ih").is_empty() {
        parts.push(style::faint(&short(s(job, "ih"))));
    } else if cols.ih {
        // `ih_` and 12 digits.
        parts.push(" ".repeat(15));
    }
    let outs = outputs_str(job);
    if !outs.is_empty() {
        parts.push(style::faint(&outs));
    }
    if !s(job, "nix_path").is_empty() {
        parts.push(style::faint(s(job, "nix_path")));
    }
    if !s(job, "store").is_empty() {
        parts.push(format!("[store {}]", s(job, "store")));
    }
    if !s(job, "why").is_empty() {
        parts.push(format!("({})", s(job, "why").lines().next().unwrap_or("")));
    }
    if job.get("conflict") == Some(&Value::Bool(true)) {
        parts.push(style::paint(style::Stream::Out, style::FAILED, "CONFLICT"));
    }
    parts.join("  ")
}

fn markers(store: &Store, snap: &Snap, head: Option<Snap>) -> Res<String> {
    let mut m = Vec::new();
    if head == Some(*snap) {
        m.push("HEAD".to_owned());
    }
    for (name, id) in store.bookmarks().pass()? {
        if id == *snap {
            m.push(format!("bookmark {name}"));
        }
    }
    Ok(if m.is_empty() {
        String::new()
    } else {
        format!("  [{}]", style::job(&m.join(", ")))
    })
}

fn vcs_str(m: &BTreeMap<String, Value>) -> String {
    let cut = |t: &str, n: usize| t[..t.len().min(n)].to_owned();
    match m.get("project_vcs").and_then(obj) {
        // jj (D-66): the working-copy commit, which has exactly the files of that moment.
        Some(v) if v.contains_key("jj") => {
            let j = v.get("jj").and_then(obj).cloned().unwrap_or_default();
            format!(
                "jj {} {}",
                cut(s(&j, "change"), 8),
                cut(s(&j, "commit"), 10)
            )
        }
        Some(v) => format!(
            "git {}{}",
            cut(s(v, "git"), 10),
            if v.get("dirty") == Some(&Value::Bool(true)) {
                " (dirty)"
            } else {
                ""
            }
        ),
        None => String::new(),
    }
}

/// The jj operation of a snapshot (D-66), for `xin snapshot show`.
fn jj_op(m: &BTreeMap<String, Value>) -> Option<String> {
    let j = m
        .get("project_vcs")
        .and_then(obj)?
        .get("jj")
        .and_then(obj)?;
    Some(s(j, "op").chars().take(12).collect())
}

/// The locks of nested projects (D-205) after a snapshot's build, by folder.
pub(crate) fn nested_locks(m: &BTreeMap<String, Value>) -> BTreeMap<String, Oh> {
    m.get("nested_locks")
        .and_then(obj)
        .into_iter()
        .flatten()
        .filter_map(|(project, oh)| match oh {
            Value::Str(oh) => Some((project.clone(), Oh::parse(oh).ok()?)),
            _ => None,
        })
        .collect()
}

/// The sources recorded in a snapshot (D-66): path → oh, `None` if the file was gone.
fn sources(m: &BTreeMap<String, Value>) -> BTreeMap<String, Option<Oh>> {
    m.get("sources")
        .and_then(obj)
        .into_iter()
        .flatten()
        .map(|(p, v)| {
            let id = match v {
                Value::Str(t) => Oh::parse(t).ok(),
                _ => None,
            };
            (p.clone(), id)
        })
        .collect()
}

/// `xin snapshot clone <snapshot> <dir>` (D-68): the snapshot's run directory, as a new working
/// directory over the same project store: sources (copies), `xin.json`, `xin.lock`, ingested
/// data (links to the snapshot's objects), its result view (links), and a history that
/// starts at the snapshot.
pub fn clone(store: &Store, snap: &Snap, dir: &Path) -> Res<()> {
    let m = store.snapshot(snap).pass()?;
    let m = obj(&m).context("bad snapshot record")?;
    if fs::symlink_metadata(dir).is_ok() {
        return Err(err!(
            "{}: exists; `xin snapshot clone` only makes a new directory",
            dir.display()
        ));
    }
    // The path in the clone (`./x` is `x`), `None` if it isn't one inside the project.
    let inside = |p: &str| -> Option<PathBuf> {
        let mut rel = PathBuf::new();
        for c in Path::new(p).components() {
            match c {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(n) => rel.push(n),
                _ => return None,
            }
        }
        Some(rel).filter(|r| !r.as_os_str().is_empty())
    };
    let object = |field: &str| -> Res<Option<Vec<u8>>> {
        match Oh::parse(s(m, field)) {
            Ok(oh) => Ok(Some(fs::read(store.object_path(&oh)).pass()?)),
            Err(_) => Ok(None),
        }
    };
    // Everything is checked and read before the directory is made.
    let graph = object("graph")?.context("the snapshot has no graph")?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let (mut gone, mut skipped) = (Vec::new(), Vec::new());
    let mut all = sources(m);
    let no_sources = all.is_empty();
    // A nested project's lock (D-205) is a source as it was before the build; after it, it has
    // the pins that build made.
    all.extend(
        nested_locks(m)
            .into_iter()
            .map(|(p, oh)| (format!("{p}/xin.lock"), Some(oh))),
    );
    for (path, oh) in all {
        match oh {
            // Written below, from the graph and the lock of the snapshot.
            _ if path == "xin.json" || path == "xin.lock" => {}
            _ if inside(&path).is_none() => skipped.push(path),
            // A nested project (D-205) that pins nothing.
            None if path.ends_with("/xin.lock") => {}
            None => gone.push(path),
            Some(oh) => files.push((path, fs::read(store.object_path(&oh)).pass()?)),
        }
    }
    let n_sources = files.len();
    // The lock after the run has every pin it used; one that never finished has only the one before.
    let lock = match object("config_after")? {
        Some(l) => Some(l),
        None => object("config_before")?,
    };
    // Ingested data: the object that snapshot ingested, at the node's path.
    let jobs = m.get("jobs").and_then(obj).cloned().unwrap_or_default();
    let (mut data, mut no_data, mut not_used) = (Vec::new(), Vec::new(), Vec::new());
    let g = Value::decode_lenient(&graph).wrap(|e| format!("the snapshot's graph: {e}"))?;
    for (id, node) in obj(&g)
        .and_then(|g| g.get("nodes"))
        .and_then(obj)
        .into_iter()
        .flatten()
    {
        let Some(node) = obj(node).filter(|n| s(n, "kind") == "ingest") else {
            continue;
        };
        let drv = node.get("drv").and_then(obj);
        let path = drv.map(|d| s(d, "path").to_owned()).unwrap_or_default();
        // D-181: a file ingested under a name is that file in its object.
        let name = drv
            .map(|d| s(d, "name").to_owned())
            .filter(|n| !n.is_empty());
        let Some(at) = inside(&path) else {
            continue; // outside the project: still where it was
        };
        let out = jobs
            .get(id)
            .and_then(obj)
            .and_then(|j| j.get("outputs"))
            .and_then(obj)
            .map(|o| s(o, "out").to_owned());
        match out.and_then(|o| Oh::parse(&o).ok()) {
            Some(oh) if store.available(&oh) => data.push((at, oh, name)),
            Some(_) => no_data.push(path),
            // No job of that build used it, or it never got there.
            None => not_used.push(path),
        }
    }

    fs::create_dir_all(dir.join(".xin")).pass()?;
    let dir = fs::canonicalize(dir).pass()?;
    for (path, bytes) in files
        .iter()
        .chain([("xin.json".to_owned(), graph)].iter())
        .chain(
            lock.iter()
                .map(|l| ("xin.lock".to_owned(), l.clone()))
                .collect::<Vec<_>>()
                .iter(),
        )
    {
        let p = dir.join(path);
        fs::create_dir_all(p.parent().expect("in dir")).pass()?;
        fs::write(&p, bytes).pass()?;
    }
    // One store: `.xin/store` leads to the project's (relative, so a repository holding both
    // can move), with our own HEAD and history.
    let project_store = fs::canonicalize(store.root()).pass()?;
    fs_err::os::unix::fs::symlink(
        xin_graph::results::relative_to(&project_store, &dir.join(".xin")),
        dir.join(".xin/store"),
    )
    .pass()?;
    fs::write(
        dir.join(".xin/.gitignore"),
        "# Written by xin: everything here is generated.\n*\n",
    )
    .pass()?;
    let id = store.new_worktree(&dir).pass()?;
    fs::write(
        dir.join(".xin").join(xin_store::history::WORKTREE_FILE),
        format!("{id}\n"),
    )
    .pass()?;
    let ours = Store::open(&dir.join(".xin/store"), None).pass()?;
    ours.advance_head(snap).pass()?;
    // Ingested paths may overlap. Outer ones first: their link has what is inside them.
    data.sort_by_key(|(at, ..)| at.components().count());
    let (mut linked, mut not_there) = (0, Vec::new());
    for (path, oh, name) in &data {
        let link = dir.join(path);
        let mut object = store.object_path(oh);
        object.extend(name);
        let there = fs::symlink_metadata(&link).is_ok();
        // In a directory linked already: that is in the store, so nothing is made there.
        if path.ancestors().skip(1).any(|a| dir.join(a).is_symlink()) {
            match there {
                true => linked += 1,
                false => not_there.push(path.display().to_string()),
            }
            continue;
        }
        if there {
            // Our own sources, or linked already.
            let mut from = store.mount_source(oh).pass()?;
            from.extend(name);
            fill(&from, &link)?;
            linked += 1;
            continue;
        }
        let parent = link.parent().expect("in dir");
        fs::create_dir_all(parent).pass()?;
        let rel = object
            .strip_prefix(store.root())
            .map_err(|_| err!("object outside the store"))?;
        fs_err::os::unix::fs::symlink(
            xin_graph::results::relative_to(&dir.join(".xin/store").join(rel), parent),
            &link,
        )
        .pass()?;
        linked += 1;
    }
    println!(
        "{}/: snapshot {}: {n_sources} source file(s), xin.json{}, {} ingested input(s) linked",
        dir.display(),
        snap8(snap),
        if lock.is_some() { ", xin.lock" } else { "" },
        linked
    );
    if no_sources {
        println!(
            "no sources recorded (a hand-written graph has none, and older snapshots don't): xin.json is what there is"
        );
    }
    if !gone.is_empty() {
        println!("gone when the snapshot was made: {}", gone.join(" "));
    }
    if !skipped.is_empty() {
        println!(
            "left out (not a path inside the project): {}",
            skipped.join(" ")
        );
    }
    if !no_data.is_empty() {
        println!(
            "ingested data no longer in the store (a build there ingests it again, if it's there): {}",
            no_data.join(" ")
        );
    }
    if !not_used.is_empty() {
        println!(
            "not ingested by that build (a build there does, if it's there): {}",
            not_used.join(" ")
        );
    }
    if !not_there.is_empty() {
        println!(
            "left out (in an ingested directory that didn't have it): {}",
            not_there.join(" ")
        );
    }
    // Its result view, where its build put it.
    let view_dir = m
        .get("view")
        .and_then(obj)
        .map(|v| s(v, "dir").to_owned())
        .filter(|d| !d.is_empty());
    let view_dir = view_dir.unwrap_or_else(|| xin_graph::format::RESULTS_DIR.to_owned());
    if let Err(e) = view(&ours, snap, &dir.join(view_dir), Some(&dir), false) {
        println!("no results linked: {e}");
    }
    println!(
        "its own history: `xin snapshot list` there starts at {}; the store is the project's",
        snap8(snap)
    );
    Ok(())
}

/// Copy into directory `to` what `from` has and it lacks: a clone's sources in an ingested
/// directory stay files of their own, and ingesting it again gives the same object (links
/// into the store wouldn't: a tree's links are kept as links). Anything else is left alone.
fn fill(from: &Path, to: &Path) -> Res<()> {
    let real_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !real_dir(from) || !real_dir(to) {
        return Ok(());
    }
    for e in fs::read_dir(from).pass()? {
        let e = e.pass()?;
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let kind = e.file_type().pass()?;
        if kind.is_dir() {
            if fs::symlink_metadata(&dst).is_err() {
                fs::create_dir(&dst).pass()?;
            }
            fill(&src, &dst)?;
        } else if fs::symlink_metadata(&dst).is_ok() {
        } else if kind.is_symlink() {
            fs_err::os::unix::fs::symlink(fs::read_link(&src).pass()?, &dst).pass()?;
        } else {
            fs::copy(&src, &dst).pass()?;
            // The store's files are read-only.
            let mut mode = fs::metadata(&dst).pass()?.permissions();
            mode.set_mode(mode.mode() | 0o200);
            fs::set_permissions(&dst, mode).pass()?;
        }
    }
    Ok(())
}

/// The states `xin snapshot failed` lists (D-170): a job that ran and failed, or whose
/// result broke a rule (an ephemeral job that gave other outputs).
const FAILED: [&str; 2] = ["failed", "differs"];

/// The jobs of `snap` and whether it is finished: from its result, or from its journal while
/// it has none (D-170).
fn settled(store: &Store, snap: &Snap) -> Res<(bool, Vec<(String, Value)>)> {
    Ok(match store.snapshot_result(snap).pass()? {
        Some(r) => {
            let jobs = obj(&r)
                .and_then(|m| m.get("jobs"))
                .and_then(obj)
                .map(|j| j.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            (true, jobs)
        }
        None => (
            false,
            store
                .snapshot_journal_entries(snap)
                .pass()?
                .unwrap_or_default(),
        ),
    })
}

/// The line above a report on a build: on a terminal it goes with the report; piped, the
/// report alone is on stdout.
fn build_header(store: &Store, snap: &Snap, how: &str) -> Res<()> {
    let marks = markers(store, snap, store.head().pass()?)?.replacen("  ", " ", 1);
    let build = format!("build {}", snap8(snap));
    match tty() {
        true => println!("{}{marks}: {how}", style::header(&build)),
        false => eprintln!("{build}{marks}: {how}"),
    }
    Ok(())
}

/// The states of a job that ran in the build itself.
const RAN: [&str; 3] = ["built", "failed", "differs"];

/// The run behind a job's entry in `snap` (D-183): the one the entry names, else the last one
/// started for `snap`, else, for a job with a result, the last successful one from before
/// `until` (the build's end): what a cached job's result was made by. Copies between stores and
/// `xin check`'s runs made no result.
pub(crate) fn run_behind(
    store: &Store,
    snap: &Snap,
    job: &BTreeMap<String, Value>,
    until: i64,
) -> Res<Option<crate::log::Run>> {
    let Some(ih) = parse_id::<Ih>(s(job, "ih")) else {
        return Ok(None);
    };
    let mut runs = crate::log::runs_of(store, &[ih])?;
    let named = s(job, "record");
    let of_snap = snap.to_string();
    let at = runs
        .iter()
        .rposition(|r| !named.is_empty() && r.rel == named)
        .or_else(|| {
            runs.retain(|r| !xin_store::is_copy(&r.rec) && r.str("check").is_empty());
            runs.iter().rposition(|r| r.str("snapshot") == of_snap)
        })
        .or_else(|| {
            job.contains_key("outputs")
                .then(|| {
                    runs.iter()
                        .rposition(|r| r.str("status") == "ok" && r.int("start_ms") <= until)
                })
                .flatten()
        });
    Ok(at.map(|i| runs.swap_remove(i)))
}

/// Milliseconds as text: `4m05s`.
fn took(ms: i64) -> String {
    duration(std::time::Duration::from_millis(ms.max(0) as u64))
}

/// A run's wall time in a [`table`]: piped, seconds as a plain number.
fn took_cell(ms: i64) -> String {
    match tty() {
        true => took(ms),
        false => format!("{:.3}", ms as f64 / 1000.0),
    }
}

/// `xin snapshot times` (D-183): when each job of `snap` ran and how long it took.
fn times(store: &Store, snap: &Snap, sort: TimesSort, json: bool) -> Res<()> {
    let (finished, jobs) = settled(store, snap)?;
    let v = store.snapshot(snap).pass()?;
    let ms = |k: &str| match obj(&v).and_then(|m| m.get(k)) {
        Some(Value::Int(i)) => Some(*i),
        _ => None,
    };
    let end = ms("end_ms");
    struct Row<'a> {
        id: &'a str,
        state: &'a str,
        ih: &'a str,
        /// Start, wall time (ms) and record.
        run: Option<(i64, i64, String)>,
    }
    let mut rows = Vec::new();
    let mut inputs = 0;
    for (id, e) in &jobs {
        let Some(m) = obj(e) else { continue };
        let run = run_behind(store, snap, m, end.unwrap_or(i64::MAX))?
            .map(|r| (r.int("start_ms"), r.int("wall_ms"), r.rel));
        let state = s(m, "state");
        if run.is_none() && LEAVES.contains(&state) {
            inputs += 1;
            continue;
        }
        rows.push(Row {
            id,
            state,
            ih: s(m, "ih"),
            run,
        });
    }
    // Those without a time first: the last lines are next to the prompt.
    rows.sort_by_key(|r| {
        let key = r.run.as_ref().map(|(start, wall, _)| match sort {
            TimesSort::Started => (*start, *wall),
            TimesSort::Took => (*wall, *start),
        });
        (key, r.id)
    });
    if json {
        let int = |i: Option<i64>| i.map_or(Value::Null, Value::Int);
        let text = |t: &str| match t {
            "" => Value::Null,
            t => Value::str(t),
        };
        let v = Value::object([
            ("snapshot", Value::id(*snap)),
            ("finished", Value::Bool(finished)),
            ("start_ms", int(ms("time_ms"))),
            ("end_ms", int(end)),
            (
                "jobs",
                Value::object(rows.iter().map(|r| {
                    let run = r.run.as_ref();
                    let e = Value::object([
                        ("state", Value::str(r.state)),
                        ("ih", text(r.ih)),
                        ("start_ms", int(run.map(|r| r.0))),
                        ("wall_ms", int(run.map(|r| r.1))),
                        ("record", text(run.map_or("", |r| &r.2))),
                    ]);
                    (r.id.to_owned(), e)
                })),
            ),
        ]);
        std::io::Write::write_all(&mut std::io::stdout().lock(), &v.pretty()).pass()?;
        return Ok(());
    }
    let ran: Vec<i64> = rows
        .iter()
        .filter(|r| RAN.contains(&r.state))
        .filter_map(|r| Some(r.run.as_ref()?.1))
        .collect();
    let mut how = match (finished, ms("time_ms"), end) {
        (true, Some(a), Some(b)) => format!("finished in {}", took(b - a)),
        (true, ..) => "finished".to_owned(),
        (false, ..) => format!(
            "no result yet (still running, or xin was killed), {} node(s) settled so far",
            jobs.len()
        ),
    };
    how += &format!(": {} job(s) ran", ran.len());
    if !ran.is_empty() {
        how += &format!(", {} in all", took(ran.iter().sum()));
    }
    if inputs > 0 {
        how += &format!(" ({inputs} input(s) not shown)");
    }
    build_header(store, snap, &how)?;
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let (start, wall) = match &r.run {
                Some((start, wall, _)) => (utc(*start), took_cell(*wall)),
                None => Default::default(),
            };
            vec![
                start,
                wall,
                r.state.to_owned(),
                r.id.to_owned(),
                short(r.ih),
            ]
        })
        .collect();
    table(&["STARTED (UTC)", "TOOK", "STATE", "JOB", "IH"], &cells);
    Ok(())
}

/// `xin snapshot failed` (D-170): the failed jobs of `snap`, from its result, or from its
/// journal while it has none.
fn failed(store: &Store, snap: &Snap, json: bool) -> Res<()> {
    let (finished, jobs) = settled(store, snap)?;
    let state = |e: &Value| obj(e).map_or("", |m| s(m, "state")).to_owned();
    let count = |st: &str| jobs.iter().filter(|(_, e)| state(e) == st).count();
    let (skipped, blocked) = (count("skipped"), count("blocked"));
    let bad: Vec<&(String, Value)> = jobs
        .iter()
        .filter(|(_, e)| FAILED.contains(&state(e).as_str()))
        .collect();
    if json {
        let v = Value::object([
            ("snapshot", Value::id(*snap)),
            ("finished", Value::Bool(finished)),
            ("settled", Value::Int(jobs.len() as i64)),
            ("skipped", Value::Int(skipped as i64)),
            ("blocked", Value::Int(blocked as i64)),
            (
                "failed",
                Value::object(bad.iter().map(|(id, e)| (id.clone(), e.clone()))),
            ),
        ]);
        std::io::Write::write_all(&mut std::io::stdout().lock(), &v.pretty()).pass()?;
        return Ok(());
    }
    let mut also: Vec<String> = Vec::new();
    for (n, what) in [(skipped, "skipped"), (blocked, "blocked")] {
        if n > 0 {
            also.push(format!("{n} {what}"));
        }
    }
    let also = match also.is_empty() {
        true => String::new(),
        false => format!(" ({})", also.join(", ")),
    };
    let how = match finished {
        true => format!(
            "finished, {} of {} node(s) failed{also}",
            bad.len(),
            jobs.len()
        ),
        false => format!(
            "no result yet (still running, or xin was killed): {} failed of the {} node(s) settled so far{also}",
            bad.len(),
            jobs.len()
        ),
    };
    build_header(store, snap, &how)?;
    // Each failed job as the build said it (D-174).
    for (id, e) in &bad {
        let m = obj(e);
        let get = |k: &str| m.map_or("", |m| s(m, k));
        let ih = Ih::parse(get("ih")).ok();
        let opt = |k: &str| Some(get(k)).filter(|v| !v.is_empty());
        let block = match get("state") {
            "differs" => {
                crate::format::status("DIFFERS", &format!("{id}: gave other outputs than before"))
            }
            _ => {
                let wall = get("wall")
                    .strip_suffix('s')
                    .and_then(|w| w.parse::<f64>().ok())
                    .map_or(
                        std::time::Duration::ZERO,
                        std::time::Duration::from_secs_f64,
                    );
                let stack = declared_stack(store, snap, id);
                let trace = (!stack.is_empty()).then(|| {
                    let stack: Vec<&str> = stack.iter().map(String::as_str).collect();
                    xin_graph::format::trace_lines(&stack).join("\n")
                });
                crate::build::failed_block(
                    store,
                    id,
                    get("why"),
                    ih.as_ref(),
                    opt("kept"),
                    opt("record"),
                    wall,
                    trace,
                )
            }
        };
        println!("{}", style::status(&block));
    }
    Ok(())
}

/// `xin snapshot show --source <path>` / `--graph`: a file the snapshot keeps, to stdout.
pub fn show_file(store: &Store, snap: &Snap, source: Option<&str>) -> Res<()> {
    let m = store.snapshot(snap).pass()?;
    let m = obj(&m).context("bad snapshot record")?;
    let oh = match source {
        None => Oh::parse(s(m, "graph")).pass()?,
        Some(path) => {
            let all = sources(m);
            if all.is_empty() {
                return Err(err!(
                    "{}: no sources recorded (a hand-written graph has none, and older snapshots don't: see --graph)",
                    snap8(snap)
                ));
            }
            match all.get(path) {
                Some(Some(oh)) => *oh,
                Some(None) => return Err(err!("{path} was gone when the snapshot was made")),
                None => {
                    let known: Vec<&str> = all.keys().map(String::as_str).collect();
                    return Err(err!(
                        "no source {path:?} in this snapshot (sources: {})",
                        known.join(", ")
                    ));
                }
            }
        }
    };
    let bytes = fs::read(store.object_path(&oh)).pass()?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), &bytes).pass()?;
    Ok(())
}

/// `HEAD` and the bookmarks on `snap`, for a table column.
fn refs(store: &Store, snap: &Snap, head: Option<Snap>) -> Res<String> {
    let mut m = Vec::new();
    if head == Some(*snap) {
        m.push("HEAD".to_owned());
    }
    for (name, id) in store.bookmarks().pass()? {
        if id == *snap {
            m.push(name);
        }
    }
    Ok(m.join(", "))
}

/// Job states, in the order of `xin snapshot list`'s columns: what ran, then what didn't.
/// `interrupted`, `held` and `waiting` last: piped tables keep their columns where they were.
const STATES: [&str; 11] = [
    "built",
    "cached",
    "known",
    "placed",
    "failed",
    "blocked",
    "skipped",
    "superseded",
    "interrupted",
    "held",
    "waiting",
];

/// The states of inputs (leaves): `xin snapshot list` counts those that changed, not all of them.
const LEAVES: [&str; 5] = ["ingested", "referenced", "written", "fetched", "resolved"];

/// Input (leaf) job id → what it is in a snapshot: its outputs, a Nix node's store path.
fn inputs(jobs: &Jobs) -> BTreeMap<String, (Option<Value>, Option<Value>)> {
    jobs.iter()
        .filter(|(_, j)| LEAVES.contains(&s(j, "state")))
        .map(|(id, j)| {
            let what = (j.get("outputs").cloned(), j.get("nix_path").cloned());
            (id.clone(), what)
        })
        .collect()
}

/// Is stdout a terminal? If not, tables are tab-separated and notes go to stderr.
pub fn tty() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// Print rows under a header, columns padded to their widest cell (the last one isn't).
pub fn table(header: &[&str], rows: &[Vec<String>]) {
    table_with(header, rows, usize::MAX, None, &[]);
}

/// [`table`], leaving out columns that are empty in every row; the columns from `right` on
/// are right-aligned (counts), and those from `group.0` on have a line above them with the
/// label `group.1`. `notes` are lines between the rows: `(i, text)` goes before row `i` (on
/// stderr when piped, so the rows stay a clean table).
fn table_with(
    header: &[&str],
    rows: &[Vec<String>],
    right: usize,
    group: Option<(usize, &str)>,
    notes: &[(usize, String)],
) {
    if !tty() {
        for (_, n) in notes {
            eprintln!("{n}");
        }
        // For `cut -f`, `awk -F'\t'`, spreadsheets: tab-separated, every column (so their
        // positions don't depend on the rows), no decoration, counts as numbers.
        let clean = |c: &str| c.replace(['\t', '\n'], " ");
        println!(
            "{}",
            header
                .iter()
                .map(|h| clean(h))
                .collect::<Vec<_>>()
                .join("\t")
        );
        for r in rows {
            let cells = (0..header.len()).map(|i| match r.get(i).map(String::as_str) {
                Some("") | None if i >= right => "0".to_owned(),
                c => clean(c.unwrap_or("")),
            });
            println!("{}", cells.collect::<Vec<_>>().join("\t"));
        }
        return;
    }
    for l in table_lines(header, rows, right, group, notes) {
        println!("{l}");
    }
}

/// The lines of [`table_with`] on a terminal.
fn table_lines(
    header: &[&str],
    rows: &[Vec<String>],
    right: usize,
    group: Option<(usize, &str)>,
    notes: &[(usize, String)],
) -> Vec<String> {
    let mut lines = Vec::new();
    // Columns empty in every row go (with a header only, there's nothing to show).
    let keep: Vec<usize> = (0..header.len())
        .filter(|&i| {
            rows.is_empty() || rows.iter().any(|r| r.get(i).is_some_and(|c| !c.is_empty()))
        })
        .collect();
    let header: Vec<&str> = keep.iter().map(|&i| header[i]).collect();
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            keep.iter()
                .map(|&i| r.get(i).cloned().unwrap_or_default())
                .collect()
        })
        .collect();
    let right = keep.iter().take_while(|&&i| i < right).count();
    let group = group.map(|(g, label)| (keep.iter().take_while(|&&i| i < g).count(), label));
    let (header, rows) = (&header[..], &rows[..]);
    let mut width: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (w, c) in width.iter_mut().zip(r) {
            *w = (*w).max(c.chars().count());
        }
    }
    let right = |i: usize| i >= right;
    let line = |cells: &mut dyn Iterator<Item = &str>| {
        let mut out = String::new();
        for (i, c) in cells.enumerate() {
            let pad = width[i].saturating_sub(c.chars().count());
            if right(i) {
                out.extend(std::iter::repeat_n(' ', pad));
                out.push_str(c);
                out.push_str("  ");
            } else {
                out.push_str(c);
                out.extend(std::iter::repeat_n(' ', pad + 2));
            }
        }
        out.truncate(out.trim_end().len());
        out
    };
    if let Some((g, label)) = group
        && g < width.len()
    {
        // `── JOBS ──` over the sub-table's columns.
        let indent: usize = width[..g].iter().map(|w| w + 2).sum();
        let span: usize = width[g..].iter().map(|w| w + 2).sum::<usize>() - 2;
        let label = format!(" {label} ");
        let fill = span.saturating_sub(label.chars().count());
        lines.push(format!(
            "{}{}{label}{}",
            " ".repeat(indent),
            "─".repeat(fill / 2),
            "─".repeat(fill - fill / 2)
        ));
    }
    lines.push(line(&mut header.iter().copied()));
    for (i, r) in rows.iter().enumerate() {
        for (_, n) in notes.iter().filter(|(at, _)| *at == i) {
            lines.push(n.clone());
        }
        lines.push(line(&mut r.iter().map(String::as_str)));
    }
    for (_, n) in notes.iter().filter(|(at, _)| *at >= rows.len()) {
        lines.push(n.clone());
    }
    lines
}

/// Where snapshots were pruned (D-105), as notes for a history table: merged where nothing
/// is left between them, and only those after `after_ms` (the snapshot before what is shown).
/// `row_times` are the times of the table's rows, oldest first.
fn prune_notes(
    store: &Store,
    all: &[HistoryEntry],
    after_ms: i64,
    row_times: &[i64],
) -> Res<Vec<(usize, String)>> {
    let mut merged: Vec<xin_store::PruneMarker> = vec![];
    for m in store.prune_markers().pass()? {
        if let Some(last) = merged.last_mut()
            && !all
                .iter()
                .any(|e| e.time_ms > last.last_ms && e.time_ms < m.first_ms)
        {
            last.first_ms = last.first_ms.min(m.first_ms);
            last.last_ms = last.last_ms.max(m.last_ms);
            last.count += m.count;
            last.at_ms = last.at_ms.max(m.at_ms);
            continue;
        }
        merged.push(m);
    }
    Ok(merged
        .into_iter()
        .filter(|m| m.last_ms > after_ms)
        .map(|m| {
            let at = row_times.iter().take_while(|t| **t < m.first_ms).count();
            let day = |ms: i64| utc(ms).split(' ').next().unwrap_or("").to_owned();
            let made = if m.first_ms == m.last_ms {
                utc(m.first_ms)
            } else {
                format!("{} to {}", utc(m.first_ms), utc(m.last_ms))
            };
            let n = if m.count == 1 {
                "1 snapshot".to_owned()
            } else {
                format!("{} snapshots", m.count)
            };
            let text = format!("┄┄ {n} pruned on {}, made {made} UTC ┄┄", day(m.at_ms));
            (
                at,
                crate::style::paint(crate::style::Stream::Out, crate::style::DIM, &text),
            )
        })
        .collect())
}

/// `xin snapshot list` / `xin job history <job>`: a table, newest last (next to the prompt).
pub fn history(store: &Store, job: Option<&str>, limit: usize) -> Res<()> {
    let all = store.history().pass()?;
    let total = all.len();
    let entries: Vec<HistoryEntry> = all.iter().rev().take(limit).cloned().collect();
    // When the snapshot before the window was made.
    let before_ms = all
        .len()
        .checked_sub(entries.len() + 1)
        .map_or(i64::MIN, |i| all[i].time_ms);
    if entries.is_empty() {
        println!("no history yet (run `xin build`)");
        return Ok(());
    }
    // There's more than the window shows: say how much, and how to see it.
    let older = total - entries.len();
    let more = || {
        if older > 0 {
            let cmd = job.map_or_else(
                || "snapshot list".to_owned(),
                |j| format!("job history {}", xin_graph::shell_word(j)),
            );
            let hint = format!("… {older} older snapshot(s) not shown: `xin {cmd} -n {total}`");
            if tty() {
                println!("{hint}");
            } else {
                eprintln!("{hint}");
            }
        }
    };
    let head = store.head().pass()?;
    match job {
        None => {
            let mut rows = Vec::new();
            let mut counts: Vec<BTreeMap<String, usize>> = Vec::new();
            // Those of the last build with a result: without one, they aren't known.
            let mut prev_inputs = BTreeMap::new();
            for e in all[..older].iter().rev() {
                let (m, jobs) = jobs(store, &e.snap)?;
                if has_result(&m) {
                    prev_inputs = inputs(&jobs);
                    break;
                }
            }
            for e in entries.iter().rev() {
                let (m, jobs) = jobs(store, &e.snap)?;
                let mut c: BTreeMap<String, usize> = BTreeMap::new();
                for j in jobs.values() {
                    let st = s(j, "state");
                    if !LEAVES.contains(&st) {
                        *c.entry(st.to_owned()).or_default() += 1;
                    }
                }
                counts.push(c);
                // Inputs whose content differs from the snapshot before (or that are new).
                let now = inputs(&jobs);
                let changed = now
                    .iter()
                    .filter(|(id, o)| prev_inputs.get(*id) != Some(*o))
                    .count();
                if has_result(&m) {
                    prev_inputs = now;
                }
                let targets = match m.get("targets") {
                    Some(Value::Array(t)) if !t.is_empty() => t
                        .iter()
                        .filter_map(|x| match x {
                            Value::Str(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => "default".to_owned(),
                };
                rows.push(vec![
                    utc(e.time_ms),
                    snap8(&e.snap),
                    refs(store, &e.snap, head)?,
                    targets,
                    vcs_str(&m),
                    if changed > 0 {
                        changed.to_string()
                    } else {
                        String::new()
                    },
                ]);
            }
            // The job counts as a sub-table: a column per state that occurs, in a fixed order
            // (then any state this version doesn't know), counts right-aligned, zero blank.
            let mut states: Vec<String> = STATES.iter().map(|&st| st.to_owned()).collect();
            for k in counts.iter().flat_map(|c| c.keys()) {
                if !states.contains(k) {
                    states.push(k.clone());
                }
            }
            // On a terminal, the states that occur; piped, all of them (stable columns).
            if tty() {
                states.retain(|st| counts.iter().any(|c| c.contains_key(st)));
            }
            for (row, c) in rows.iter_mut().zip(&counts) {
                row.extend(
                    states
                        .iter()
                        .map(|st| c.get(st).map_or_else(String::new, usize::to_string)),
                );
            }
            let mut header = vec![
                "BUILD STARTED (UTC)",
                "SNAPSHOT",
                "REFS",
                "TARGETS",
                "SOURCE",
                "INPUTS",
            ];
            let first = header.len();
            let upper: Vec<String> = states.iter().map(|st| st.to_uppercase()).collect();
            header.extend(upper.iter().map(String::as_str));
            // Oldest first: the newest is next to the prompt, as in a shell's `history`.
            more();
            let times: Vec<i64> = entries.iter().rev().map(|e| e.time_ms).collect();
            let notes = prune_notes(store, &all, before_ms, &times)?;
            table_with(&header, &rows, first - 1, Some((first, "JOBS")), &notes);
            if tty() && rows.iter().any(|r| !r[first - 1].is_empty()) {
                println!(
                    "(INPUTS = inputs whose content changed since the row above, or that are new)"
                );
            }
        }
        Some(job) => {
            // A glob (`'align/*'`) shows every matching job, with a JOB column.
            let many = xin_graph::glob::is_glob(job);
            let glob = xin_graph::glob::glob_matcher(job).pass()?;
            // Oldest first, as printed: each row's CHANGED compares it with the job's row above.
            let mut rows = Vec::new();
            let mut row_times = Vec::new();
            let mut prev: BTreeMap<String, String> = BTreeMap::new();
            for e in entries.iter().rev() {
                let (m, jobs) = jobs(store, &e.snap)?;
                let end = match m.get("end_ms") {
                    Some(Value::Int(i)) => *i,
                    _ => i64::MAX,
                };
                for (id, j) in &jobs {
                    if !(if many { glob.is_match(id) } else { id == job }) {
                        continue;
                    }
                    let result = format!("{}{}", outputs_str(j), s(j, "nix_path"));
                    let changed = prev
                        .get(id)
                        .is_some_and(|p| *p != result && !result.is_empty());
                    if !result.is_empty() {
                        prev.insert(id.clone(), result.clone());
                    }
                    let mut note = Vec::new();
                    if !s(j, "store").is_empty() {
                        note.push(format!("store {}", s(j, "store")));
                    }
                    if !s(j, "why").is_empty() {
                        note.push(s(j, "why").lines().next().unwrap_or("").to_owned());
                    }
                    if j.get("conflict") == Some(&Value::Bool(true)) {
                        note.push("CONFLICT".into());
                    }
                    let mut row = vec![utc(e.time_ms), snap8(&e.snap), refs(store, &e.snap, head)?];
                    if many {
                        row.push(id.clone());
                    }
                    let took = run_behind(store, &e.snap, j, end)?
                        .map_or_else(String::new, |r| took_cell(r.int("wall_ms")));
                    row.extend([
                        s(j, "state").to_owned(),
                        took,
                        if changed { "*" } else { "" }.to_owned(),
                        short(s(j, "ih")),
                        result,
                        note.join("; "),
                    ]);
                    rows.push(row);
                    row_times.push(e.time_ms);
                }
            }
            if rows.is_empty() {
                more();
                let what = if many { "no job matches" } else { "not" };
                println!(
                    "{job}: {what} in the last {} snapshot(s){}",
                    entries.len(),
                    did_you_mean(store, job, None)
                );
                return Ok(());
            }
            more();
            let mut header = vec!["BUILD STARTED (UTC)", "SNAPSHOT", "REFS"];
            if many {
                header.push("JOB");
            }
            header.extend(["STATE", "TOOK", "CHANGED", "IH", "OUTPUTS", "NOTE"]);
            let notes = prune_notes(store, &all, before_ms, &row_times)?;
            table_with(&header, &rows, usize::MAX, None, &notes);
            if tty() {
                println!(
                    "(TOOK of a cached job = the run that made its result; CHANGED * = outputs differ from the row above)"
                );
            }
        }
    }
    Ok(())
}

/// `xin snapshot show [snap]`.
pub fn show(store: &Store, snap: &Snap) -> Res<()> {
    let (m, jobs) = jobs(store, snap)?;
    let time = match m.get("time_ms") {
        Some(Value::Int(t)) => format!("{} UTC", utc(*t)),
        _ => "?".into(),
    };
    // `  label   value` rows (D-172): the label dim, ids and hints dim.
    let row = |head: &str, text: &str| println!("  {}{text}", style::label(head, 8));
    println!(
        "{}{}{}",
        style::label("snapshot", 9),
        style::snap_id(&snap.to_string()),
        markers(store, snap, store.head().pass()?)?
    );
    row("time", &time);
    if let Some(Value::Str(p)) = m.get("parent") {
        row("parent", &short(p));
    }
    let vcs = vcs_str(&m);
    if !vcs.is_empty() {
        match jj_op(&m) {
            Some(op) => row(
                "vcs",
                &format!("{vcs}  {}", style::faint(&format!("(op {op})"))),
            ),
            None => row("vcs", &vcs),
        }
    }
    row(
        "graph",
        &format!(
            "{}  {}",
            style::faint(&short(s(&m, "graph"))),
            style::faint("(--graph prints it)")
        ),
    );
    // One source a line, the first with the hint.
    let mut first = true;
    for (p, id) in sources(&m) {
        let gone = match id {
            Some(_) => String::new(),
            None => format!(" {}", style::heed("(gone)")),
        };
        let hint = match std::mem::take(&mut first) {
            true => format!("  {}", style::faint("(--source <path> prints one)")),
            false => String::new(),
        };
        let head = if hint.is_empty() { "" } else { "sources" };
        row(head, &format!("{p}{gone}{hint}"));
    }
    let (before, lock) = (s(&m, "config_before"), lock_of(&m));
    row(
        "lock",
        &format!(
            "{}{}",
            if lock.is_empty() {
                "(none)".to_owned()
            } else {
                style::faint(&short(lock))
            },
            if before != lock {
                format!(
                    "  {}",
                    style::faint("(changed by this run: pinned on first use)")
                )
            } else {
                String::new()
            }
        ),
    );
    // The result view the build assembled (D-60).
    if let Some(v) = m.get("view").and_then(obj) {
        let linked = match v.get("linked") {
            Some(Value::Int(n)) => *n,
            _ => 0,
        };
        row(
            "view",
            &format!(
                "{}/  {linked} entr{}",
                s(v, "dir"),
                if linked == 1 { "y" } else { "ies" }
            ),
        );
        for (at, why) in v.get("missing").and_then(obj).into_iter().flatten() {
            let why = match why {
                Value::Str(w) => w.as_str(),
                _ => "?",
            };
            row("", &format!("{}: {at}  ({why})", style::heed("left out")));
        }
    }
    // The jobs, apart from the head.
    println!();
    if !has_result(&m) {
        println!(
            "no result yet (still running, or xin was killed): `xin snapshot times {}` lists what settled",
            snap8(snap)
        );
    }
    let w = id_width(jobs.keys().map(String::as_str), 2, JOB_LINE);
    let cols = Cols::of(jobs.values());
    for (id, j) in &jobs {
        println!("{}{}", id_cell("  ", id, w), job_line(j, cols));
    }
    Ok(())
}

/// What changed for one job between two snapshots: its state, outputs, recipe, Nix path.
fn changes(x: &BTreeMap<String, Value>, y: &BTreeMap<String, Value>) -> Vec<String> {
    let mut what = Vec::new();
    if s(x, "state") != s(y, "state") && !(is_ok(x) && is_ok(y)) {
        what.push(format!("{} → {}", s(x, "state"), s(y, "state")));
    }
    let (ox, oy) = (outputs_str(x), outputs_str(y));
    if ox != oy && !oy.is_empty() && !ox.is_empty() {
        what.push(format!("outputs {ox} → {oy}"));
    } else if ox == oy
        && !ox.is_empty()
        && s(x, "ih") != s(y, "ih")
        && !s(y, "ih").is_empty()
        && !s(x, "ih").is_empty()
    {
        what.push("recipe changed, same outputs (early cutoff)".into());
    }
    if s(x, "nix_path") != s(y, "nix_path") {
        what.push(format!("{} → {}", s(x, "nix_path"), s(y, "nix_path")));
    }
    what
}

/// `xin snapshot diff a b`: by job id (§4.7); a job whose id changed and whose recipe didn't
/// is shown once, renamed.
/// `given` is how each was named on the command line.
pub fn diff(store: &Store, (a, a_given): (&Snap, &str), (b, b_given): (&Snap, &str)) -> Res<()> {
    let (ma, ja) = jobs(store, a)?;
    let (mb, jb) = jobs(store, b)?;
    let (la, lb) = (
        diff_header(store, a, a_given)?,
        diff_header(store, b, b_given)?,
    );
    // The times line up, then the refs.
    let w = la.0.len().max(lb.0.len());
    for (sign, snap, (when, names)) in [("---", a, la), ("+++", b, lb)] {
        let names = if names.is_empty() {
            String::new()
        } else {
            format!("  {names}")
        };
        println!("{sign} {}{when:<w$}{names}", snap8(snap));
    }
    if s(&ma, "graph") != s(&mb, "graph") {
        println!("~ the graph changed");
    }
    if lock_of(&ma) != lock_of(&mb) {
        println!("~ the lock file changed");
    }
    let (na, nb) = (nested_locks(&ma), nested_locks(&mb));
    for (project, _) in nb
        .iter()
        .filter(|(p, oh)| na.get(*p).is_some_and(|a| a != *oh))
    {
        println!("~ {project}/xin.lock changed");
    }
    let open: Vec<String> = [(a, &ma), (b, &mb)]
        .iter()
        .filter(|(_, m)| !has_result(m))
        .map(|(snap, _)| snap8(snap))
        .collect();
    if !open.is_empty() {
        println!(
            "no result yet (still running, or xin was killed): {}; the jobs can't be compared",
            open.join(", ")
        );
        return Ok(());
    }
    // A job gone from `a` and one new in `b` with the same IH, the only such pair for that IH:
    // renamed (its result is found by IH, so it ran nothing).
    let gone: Vec<&String> = ja.keys().filter(|id| !jb.contains_key(*id)).collect();
    let new: Vec<&String> = jb.keys().filter(|id| !ja.contains_key(*id)).collect();
    let mut by_ih: BTreeMap<&str, (Vec<&String>, Vec<&String>)> = BTreeMap::new();
    for id in &gone {
        by_ih.entry(s(&ja[*id], "ih")).or_default().0.push(id);
    }
    for id in &new {
        by_ih.entry(s(&jb[*id], "ih")).or_default().1.push(id);
    }
    let renamed: BTreeMap<&String, &String> = by_ih
        .into_iter()
        .filter_map(|(ih, (g, n))| {
            (!ih.is_empty() && g.len() == 1 && n.len() == 1).then(|| (n[0], g[0]))
        })
        .collect();
    let was: std::collections::BTreeSet<&String> = renamed.values().copied().collect();

    let mut same = 0;
    let ids: std::collections::BTreeSet<&String> = ja.keys().chain(jb.keys()).collect();
    let w = id_width(ids.iter().map(|id| id.as_str()), 2, JOB_LINE);
    let cols = Cols::of(ja.values().chain(jb.values()));
    for id in ids {
        match (ja.get(id), jb.get(id)) {
            (Some(_), None) if was.contains(id) => {}
            (None, Some(y)) if renamed.contains_key(id) => {
                let old = renamed[id];
                let mut what = vec![format!("renamed from {old}")];
                what.extend(changes(&ja[old], y));
                println!("{}{}", id_cell("~ ", id, w), what.join("; "));
            }
            (None, Some(j)) => println!("{}{}", id_cell("+ ", id, w), job_line(j, cols)),
            (Some(j), None) => println!("{}{}", id_cell("- ", id, w), job_line(j, cols)),
            (Some(x), Some(y)) => {
                let what = changes(x, y);
                if what.is_empty() {
                    same += 1;
                } else {
                    println!("{}{}", id_cell("~ ", id, w), what.join("; "));
                }
            }
            (None, None) => unreachable!(),
        }
    }
    println!("({same} job(s) unchanged)");
    Ok(())
}

/// A side of `xin snapshot diff`'s header (D-72): when the snapshot was built (first and
/// latest appearance in any working directory's history, D-68), and its names: `HEAD`, the
/// `HEAD~n` it was given as, and its bookmarks with when each was set.
fn diff_header(store: &Store, snap: &Snap, given: &str) -> Res<(String, String)> {
    let times: Vec<i64> = store
        .all_history()
        .pass()?
        .iter()
        .filter(|e| e.snap == *snap)
        .map(|e| e.time_ms)
        .collect();
    let when = match (times.first(), times.last()) {
        (Some(&f), Some(&l)) if times.len() > 1 => format!(
            " built {} UTC (also {} UTC, {} builds)",
            utc(f),
            utc(l),
            times.len()
        ),
        (Some(&f), _) => format!(" built {} UTC", utc(f)),
        _ => " (not in any history)".to_owned(),
    };
    let mut names = Vec::new();
    if store.head().pass()? == Some(*snap) {
        names.push("HEAD".to_owned());
    }
    if given.starts_with("HEAD~") {
        names.push(given.to_owned());
    }
    for (name, id) in store.bookmarks().pass()? {
        if id == *snap {
            let set = store
                .bookmark_time_ms(&name)
                .pass()?
                .map_or_else(|| "?".to_owned(), |ms| format!("{} UTC", utc(ms)));
            names.push(format!("{name} (set {set})"));
        }
    }
    Ok((when, names.join(", ")))
}

/// Did the job succeed?
fn is_ok(j: &BTreeMap<String, Value>) -> bool {
    let state = s(j, "state");
    LEAVES.contains(&state) || matches!(state, "built" | "cached" | "known" | "placed")
}

/// What jobs gave the last time they gave something, in the finished builds of the history:
/// so that `xin build` can say when a job ran again and its outputs came out the same (an early
/// cutoff, seen as it happens). Each snapshot is read once.
pub struct Before<'s> {
    store: &'s Store,
    /// Newest first; read again by `refresh` (a new version in `xin watch`).
    history: Vec<Snap>,
    /// Per finished snapshot: job id → its outputs (name → `oh_…`), for jobs that had some.
    read: std::collections::HashMap<Snap, BTreeMap<String, BTreeMap<String, String>>>,
}

impl<'s> Before<'s> {
    pub fn new(store: &'s Store) -> Self {
        let mut b = Before {
            store,
            history: Vec::new(),
            read: Default::default(),
        };
        b.refresh();
        b
    }

    /// Take the builds finished since: the next version's "before" includes the last one.
    pub fn refresh(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        self.history = self
            .store
            .history()
            .map(|h| {
                h.iter()
                    .rev()
                    .map(|e| e.snap)
                    .filter(|s| seen.insert(*s))
                    .collect()
            })
            .unwrap_or_default();
    }

    /// `job`'s outputs in the latest finished build in which it had outputs. A snapshot that
    /// can't be read is passed over: this is a remark, never an error.
    pub fn outputs(&mut self, job: &str) -> Option<&BTreeMap<String, String>> {
        for i in 0..self.history.len() {
            let snap = self.history[i];
            if !self.read.contains_key(&snap) {
                let Ok(v) = self.store.snapshot(&snap) else {
                    continue;
                };
                // Unfinished (the build being run, or one that died): its jobs aren't known.
                if !matches!(
                    obj(&v).and_then(|m| m.get("finished")),
                    Some(Value::Bool(true))
                ) {
                    continue;
                }
                let jobs = obj(&v).and_then(|m| m.get("jobs")).and_then(obj);
                let outs = jobs
                    .into_iter()
                    .flatten()
                    .filter_map(|(id, j)| {
                        let o: BTreeMap<String, String> = obj(j)?
                            .get("outputs")
                            .and_then(obj)?
                            .iter()
                            .filter_map(|(n, oh)| match oh {
                                Value::Str(s) => Some((n.clone(), s.clone())),
                                _ => None,
                            })
                            .collect();
                        (!o.is_empty()).then(|| (id.clone(), o))
                    })
                    .collect();
                self.read.insert(snap, outs);
            }
            if self.read[&snap].contains_key(job) {
                return self.read[&snap].get(job);
            }
        }
        None
    }
}

/// For a message saying `job` is not a job: the job ids of snapshot `snap` (default: the
/// latest build with a result) that look like it, as `"\n  did you mean: …?"`, or nothing.
pub fn did_you_mean(store: &Store, job: &str, snap: Option<&Snap>) -> String {
    let snap = match snap {
        Some(s) => Some(*s),
        None => latest_with_result(store).ok().flatten(),
    };
    let Some((_, jobs)) = snap.and_then(|s| jobs(store, &s).ok()) else {
        return String::new();
    };
    crate::suggest::did_you_mean(job, jobs.keys().map(String::as_str))
}

/// The most recent snapshot entry for `job`: (snapshot, entry).
pub fn latest_job(store: &Store, job: &str) -> Res<Option<(Snap, BTreeMap<String, Value>)>> {
    let mut seen = std::collections::BTreeSet::new();
    for e in store.history().pass()?.iter().rev() {
        if !seen.insert(e.snap) {
            continue;
        }
        let (_, jobs) = jobs(store, &e.snap)?;
        if let Some(j) = jobs.get(job) {
            return Ok(Some((e.snap, j.clone())));
        }
    }
    Ok(None)
}

/// A build without a result yet (still running, or killed) that has `job`, newer than `shown`,
/// the snapshot whose entry for it is shown (`None`: none has one): its snapshot, and whether
/// that entry may not be what it builds (D-158). It may not when the entry didn't succeed
/// (superseded, interrupted, failed: the build may run it with other inputs), or when the job
/// or a job it depends on is another in that build's graph. Data the graph only names (an
/// ingest's files) isn't compared.
pub fn unfinished_with(
    store: &Store,
    job: &str,
    shown: Option<(&Snap, &BTreeMap<String, Value>)>,
) -> Option<(Snap, bool)> {
    let history = store.history().ok()?;
    let newer = history
        .iter()
        .rev()
        .take_while(|e| shown.is_none_or(|(s, _)| e.snap != *s));
    for e in newer {
        let finished = store
            .snapshot_result(&e.snap)
            .ok()
            .is_some_and(|r| r.is_some());
        if finished {
            continue;
        }
        let Some(now) = graph_of(store, &e.snap) else {
            continue;
        };
        if !now.nodes.contains_key(job) {
            continue;
        }
        let Some((snap, entry)) = shown else {
            return Some((e.snap, true));
        };
        let same = is_ok(entry)
            && graph_of(store, snap).is_some_and(|then| {
                let mut todo = vec![job];
                let mut seen = std::collections::BTreeSet::new();
                while let Some(id) = todo.pop() {
                    if !seen.insert(id) {
                        continue;
                    }
                    match (now.nodes.get(id), then.nodes.get(id)) {
                        (Some(a), Some(b)) if a.same_recipe(b) => todo.extend(a.deps()),
                        _ => return false,
                    }
                }
                true
            });
        return Some((e.snap, !same));
    }
    None
}

/// Warn when the entry shown for `job` (from snapshot `shown`) may not be what a build without
/// a result yet builds (D-158).
pub fn warn_unfinished(store: &Store, job: &str, shown: (&Snap, &BTreeMap<String, Value>)) {
    let Some((running, true)) = unfinished_with(store, job, Some(shown)) else {
        return;
    };
    eprintln!(
        "xin: {} build {} has {job} but no result yet (still running, or killed); shown is \
         {job} as build {} left it ({}): what it runs and reads may have changed since",
        crate::style::warning(),
        snap8(&running),
        snap8(shown.0),
        s(shown.1, "state"),
    );
}

pub fn parse_id<K: TypedId>(s: &str) -> Option<K> {
    s.parse().ok()
}

/// The fork hosts (D-91) with id `host` in snapshot `snap` (default: the latest build
/// with a result): the identities its jobs' latest runs name (one per CPU count). `None`: no job of that
/// snapshot's graph has a host of that id.
pub fn hosts(store: &Store, host: &str, snap: Option<&Snap>) -> Res<Option<Vec<Ih>>> {
    let snap = match snap {
        Some(s) => *s,
        None => match latest_with_result(store)? {
            Some(s) => s,
            None => return Ok(None),
        },
    };
    let (m, jobs) = jobs(store, &snap)?;
    let Ok(graph) = Oh::parse(s(&m, "graph")) else {
        return Ok(None);
    };
    let Ok(text) = fs::read_to_string(store.object_path(&graph)) else {
        return Ok(None);
    };
    let Ok(g) = xin_graph::parse(&text) else {
        return Ok(None);
    };
    let mut found = false;
    let mut ids = std::collections::BTreeSet::new();
    for (id, node) in &g.nodes {
        let xin_graph::Node::Build(b) = node else {
            continue;
        };
        if b.fork.as_ref().is_none_or(|f| f.host != host) {
            continue;
        }
        found = true;
        let Some(ih) = jobs.get(id).and_then(|j| parse_id::<Ih>(s(j, "ih"))) else {
            continue;
        };
        let latest = store
            .exec_records(&ih)
            .pass()?
            .into_iter()
            .rev()
            .find_map(|(_, r)| match r {
                Value::Object(r) => match r.get("fork") {
                    Some(Value::Object(f)) => match f.get("host") {
                        Some(Value::Str(h)) => parse_id::<Ih>(h),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            });
        ids.extend(latest);
    }
    Ok(found.then(|| ids.into_iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where snapshots were pruned: one note for what nothing is left between, before the
    /// first row made after it, and none from before what is shown.
    #[test]
    fn notes_where_snapshots_were_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let dir = store.root().join("refs/history");
        fs::create_dir_all(&dir).unwrap();
        const DAY: i64 = 86_400_000;
        let markers = [(1, 1, 1, 20), (3, 4, 2, 30), (5, 6, 3, 21), (9, 9, 1, 30)];
        for (first, last, count, at) in markers {
            fs::write(
                dir.join(format!("{first:015}-pruned-{last}.json")),
                Value::object([
                    ("v", Value::Int(1)),
                    ("first_ms", Value::Int(first * DAY)),
                    ("last_ms", Value::Int(last * DAY)),
                    ("count", Value::Int(count)),
                    ("at_ms", Value::Int(at * DAY)),
                ])
                .pretty(),
            )
            .unwrap();
        }
        let rows = [2 * DAY, 7 * DAY, 8 * DAY];
        let all: Vec<HistoryEntry> = rows
            .iter()
            .map(|&time_ms| HistoryEntry {
                time_ms,
                snap: Snap::new(xin_store::Digest::from_hex(&"ab".repeat(32)).unwrap()),
            })
            .collect();
        let notes = |after: i64, rows: &[i64]| prune_notes(&store, &all, after, rows).unwrap();
        let wanted = [
            (
                0,
                "1 snapshot pruned on 1970-01-21, made 1970-01-02 00:00:00 UTC",
            ),
            (
                1,
                "5 snapshots pruned on 1970-01-31, made 1970-01-04 00:00:00 to 1970-01-07 00:00:00 UTC",
            ),
            (
                3,
                "1 snapshot pruned on 1970-01-31, made 1970-01-10 00:00:00 UTC",
            ),
        ];
        let check = |got: Vec<(usize, String)>, wanted: &[(usize, &str)]| {
            assert_eq!(got.len(), wanted.len(), "{got:?}");
            for ((at, text), (want_at, want)) in got.iter().zip(wanted) {
                assert!(at == want_at && text.contains(want), "{got:?}");
            }
        };
        check(notes(i64::MIN, &rows), &wanted);
        // Only the rows from the second on: what was pruned between the first and it too.
        check(
            notes(2 * DAY, &rows[1..]),
            &[(0, wanted[1].1), (2, wanted[2].1)],
        );
        check(notes(6 * DAY, &rows[1..]), &[(2, wanted[2].1)]);
        // A row of the very time of a marker is after it.
        check(notes(7 * DAY, &[9 * DAY]), &[(0, wanted[2].1)]);
    }

    /// Which way a job succeeded is no change; that it did or didn't is one.
    #[test]
    fn what_changed_for_a_job() {
        let job = |state: &str, out: &str, ih: &str| -> BTreeMap<String, Value> {
            let outputs = match out {
                "" => Value::Null,
                out => Value::object([("out", Value::str(out))]),
            };
            [
                ("state", Value::str(state)),
                ("ih", Value::str(ih)),
                ("outputs", outputs),
            ]
            .map(|(k, v)| (k.to_owned(), v))
            .into()
        };
        for ok in ["placed", "known", "built", "written"] {
            let none: [&str; 0] = [];
            assert_eq!(
                changes(&job(ok, "a", "i"), &job("cached", "a", "i")),
                none,
                "{ok}"
            );
            assert_eq!(
                changes(&job(ok, "a", "i"), &job("failed", "", "i")),
                [format!("{ok} → failed")]
            );
        }
        let built = job("built", "a", "i");
        assert_eq!(
            changes(&built, &job("built", "b", "j")),
            ["outputs out=a → out=b"]
        );
        assert_eq!(
            changes(&built, &job("built", "a", "j")),
            ["recipe changed, same outputs (early cutoff)"]
        );
    }

    fn entry(fields: &[(&str, &str)]) -> BTreeMap<String, Value> {
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), Value::str(*v)))
            .collect()
    }

    fn parsed(json: &str) -> BTreeMap<String, Value> {
        obj(&Value::decode_lenient(json.as_bytes()).unwrap())
            .unwrap()
            .clone()
    }

    #[test]
    fn a_jobs_line() {
        assert_eq!(short("oh_123456789012"), "oh_123456789012");
        assert_eq!(short("oh_1234567890123"), "oh_123456789012");
        assert_eq!(short("odd"), "odd");
        let ih = "ih_0123456789abcdef";
        let mut built = parsed(r#"{"outputs": {"out": "oh_aa", "log": "oh_bb"}}"#);
        built.extend(entry(&[("state", "built"), ("ih", ih), ("store", "lab")]));
        built.insert("conflict".into(), Value::Bool(true));
        let leaf = entry(&[("state", "resolved"), ("nix_path", "/nix/store/x")]);
        let failed = entry(&[("state", "failed"), ("ih", ih), ("why", "exit 1\nmore")]);
        let cols = Cols::of([&built, &leaf, &failed]);
        assert_eq!(
            [&built, &leaf, &failed].map(|j| job_line(j, cols)),
            [
                "built     ih_0123456789ab  log=oh_bb out=oh_aa  [store lab]  CONFLICT",
                "resolved                   /nix/store/x",
                "failed    ih_0123456789ab  (exit 1)",
            ]
        );
        // Without a recipe among them, no column for one.
        assert_eq!(job_line(&leaf, Cols::of([&leaf])), "resolved  /nix/store/x");
    }

    #[test]
    fn the_version_control_a_snapshot_names() {
        let jj = parsed(
            r#"{"project_vcs": {"jj": {"change": "abcdefghijkl", "commit": "0123456789abcdef",
                "op": "fedcba98765432"}}}"#,
        );
        assert_eq!(vcs_str(&jj), "jj abcdefgh 0123456789");
        assert_eq!(jj_op(&jj).as_deref(), Some("fedcba987654"));
        let git = |dirty| {
            parsed(&format!(
                r#"{{"project_vcs": {{"git": "0123456789abcdef", "dirty": {dirty}}}}}"#
            ))
        };
        assert_eq!(vcs_str(&git(false)), "git 0123456789");
        assert_eq!(vcs_str(&git(true)), "git 0123456789 (dirty)");
        assert_eq!(jj_op(&git(true)), None);
        assert_eq!(vcs_str(&parsed("{}")), "");
    }

    /// On a terminal: no empty columns, counts to the right under their label, notes between.
    #[test]
    fn a_table_on_a_terminal() {
        let rows = [
            ["mon", "", "x", "1", "", ""],
            ["tuesday", "", "", "20", "", "3"],
        ]
        .map(|r| r.map(str::to_owned).to_vec());
        let notes = [(1, "-- pruned".to_owned()), (2, "-- end".to_owned())];
        assert_eq!(
            table_lines(
                &["WHEN", "REFS", "TAG", "BUILT", "CACHED", "FAILED"],
                &rows,
                3,
                Some((3, "J")),
                &notes
            ),
            [
                "              ───── J ─────",
                "WHEN     TAG  BUILT  FAILED",
                "mon      x        1",
                "-- pruned",
                "tuesday          20       3",
                "-- end",
            ]
        );
        assert_eq!(table_lines(&["A", "B"], &[], 9, None, &[]), ["A  B"]);
        // The group's columns are all empty: no label over nothing.
        let row = ["a", ""].map(str::to_owned).to_vec();
        assert_eq!(
            table_lines(&["A", "B"], &[row], 1, Some((1, "J")), &[]),
            ["A", "a"]
        );
    }

    /// A clone's directory gets what it lacks, as files of its own that can be written, and
    /// nothing goes through a link in it.
    #[test]
    fn a_directory_is_filled_not_what_it_links_to() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        let elsewhere = tmp.path().join("elsewhere");
        for d in ["from/sub", "from/linked", "to/sub", "elsewhere"] {
            fs::create_dir_all(tmp.path().join(d)).unwrap();
        }
        for f in ["ro", "rw", "both", "sub/f", "linked/f"] {
            fs::write(from.join(f), "store").unwrap();
        }
        fs::set_permissions(from.join("ro"), std::fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(from.join("rw"), std::fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(to.join("both"), "own").unwrap();
        fs_err::os::unix::fs::symlink(&elsewhere, to.join("linked")).unwrap();
        fill(&from, &to).unwrap();
        for (f, text) in [
            ("ro", "store"),
            ("rw", "store"),
            ("both", "own"),
            ("sub/f", "store"),
        ] {
            let p = to.join(f);
            assert_eq!(fs::read_to_string(&p).unwrap(), text, "{f}");
            let mode = fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o200, 0o200, "{f}: {mode:o}");
        }
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}
