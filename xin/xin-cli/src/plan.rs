//! `xin build -n` (D-147): what a build of the graph `xin eval` wrote would do, without doing
//! it. The evaluator runs dry (`Context::plan`): nothing runs, nothing is written.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use fs_err as fs;
use xin_graph::eval::Version;
use xin_graph::{Evaluation, Planned, Source, Status};
use xin_store::{Oh, Pass, Store};

use crate::context::{Ctx, LOCK};
use crate::error::Wrap;
use crate::format::{duration, human, plural, status};
use crate::program::load;
use crate::{Res, err, fence, style};

/// `xin build -n [targets…]`.
pub(crate) fn plan(
    cx: &Ctx,
    file: Option<&Path>,
    targets: &[String],
    budget: xin_graph::Budget,
    quiet: bool,
) -> Res<ExitCode> {
    let file = graph_file(file)?;
    let loaded =
        load(None, &file, cx.given.as_deref(), targets, None, false).map_err(|e| e.error)?;
    let (graph, target) = (loaded.graph, loaded.target);
    let dir = match file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let root = fs::canonicalize(dir).pass()?;
    // No project store yet: an empty one, thrown away after (nothing is written, D-147).
    let scratch = match &cx.given {
        Some(_) => None,
        None if root
            .join(".xin/store")
            .join(xin_store::store::HEADER)
            .exists() =>
        {
            None
        }
        None => {
            let dir = tempfile::tempdir().pass()?;
            drop(Store::init(&dir.path().join("store"), Default::default()).pass()?);
            Some(dir)
        }
    };
    let store_dir = match (&cx.given, &scratch) {
        (Some(p), _) => p.clone(),
        (None, Some(d)) => d.path().join("store"),
        (None, None) => root.join(".xin/store"),
    };
    // A thread of its own, which can't write (Landlock), nor can the threads it starts: even
    // a bug writes nothing. This one stays free to remove the scratch store after.
    let run = || -> Res<ExitCode> {
        let fenced = fence::no_writes();
        let store = Store::open_unleased(&store_dir).pass()?;
        let r = dry_run(
            &store, &root, &file, &graph, &target, targets, budget, quiet,
        );
        if let Err(e) = &r
            && fenced
            && xin_store::io_kind(e) == Some(std::io::ErrorKind::PermissionDenied)
        {
            eprintln!(
                "xin: {} permission denied: if xin tried to write there, that is a bug in xin (a dry run writes nothing), please report it",
                style::warning()
            );
        }
        r
    };
    let r = std::thread::scope(|s| s.spawn(run).join());
    drop(scratch);
    r.unwrap_or_else(|p| std::panic::resume_unwind(p))
}

/// Evaluate `graph`'s `target` dry, in `store`, and say what a build would do.
#[allow(clippy::too_many_arguments)]
fn dry_run(
    store: &Store,
    root: &Path,
    file: &Path,
    graph: &xin_graph::Graph,
    target: &xin_graph::Target,
    targets: &[String],
    budget: xin_graph::Budget,
    quiet: bool,
) -> Res<ExitCode> {
    let attached = graph
        .open_stores_unleased(root, store)
        .wrap(|e| format!("{}: {e}", file.display()))?;
    let open: Vec<xin_remote::Remote> = graph
        .open_remotes(&xin_remote::default_marks_dir())
        .into_iter()
        .map(xin_remote::Remote::reading_marks_only)
        .collect();
    let remotes = xin_graph::world::tiers(&open);
    let plan = xin_graph::Plan::new();
    let lock = root.join(LOCK);
    let ecx = xin_graph::Context {
        store,
        sup: &xin_graph::world::Dry,
        root,
        lock: &lock,
        attached: &attached,
        remotes: &remotes,
        hosts: None,
        check: None,
        load: None,
        interrupt: None,
        drain: None,
        plan: Some(&plan),
    };
    let version = Version {
        graph: Arc::new(graph.clone()),
        snapshot: None,
        changed: Default::default(),
        targets: Some(target.jobs.clone()),
        linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
    };
    let mut eval = None;
    xin_graph::eval::evaluate_versions(
        &ecx,
        version,
        budget,
        None,
        &mut |_, _| {},
        &mut |_, _| {},
        &mut |_, e| {
            eval = Some(e);
            Ok(())
        },
    )
    .pass()?;
    let eval = eval.expect("one version, evaluated");
    let ids: Vec<String> = eval.nodes.iter().map(|(id, _)| id.clone()).collect();
    let walls = xin_graph::eval::expected_walls(store, graph, &ids);
    let report = Report::new(store, graph, &eval, &plan.sources(), &walls);
    if !quiet {
        for l in &report.lines {
            println!("{}", style::status(l));
        }
    }
    for (name, m) in &eval.soft_misses {
        eprintln!("xin: remote {name} was down: {}", m.why);
        if !m.jobs.is_empty() {
            eprintln!(
                "xin: would decide without it (it may have them): {}",
                m.jobs.join(" ")
            );
        }
    }
    let what: String = targets.iter().map(|t| format!(" {t}")).collect();
    println!(
        "{}",
        style::header(&format!("--- xin build{what} would (nothing was done):"))
    );
    for l in report.summary() {
        println!("    {l}");
    }
    Ok(ExitCode::from(report.exit_code()))
}

/// The graph file to plan with: `--file` (a program's is the `xin.json` next to it), else
/// `xin.json`. The program isn't run (it may build, `await xin.read…`): a program newer than
/// its graph gets a warning.
fn graph_file(file: Option<&Path>) -> Res<PathBuf> {
    let program = Path::new(xin_py::PROGRAM);
    let (json, program) = match file {
        Some(f) if f.extension().is_some_and(|e| e == "py") => {
            (f.with_file_name("xin.json"), Some(f.to_owned()))
        }
        Some(f) => (f.to_owned(), None),
        None if program.exists() => (PathBuf::from("xin.json"), Some(program.to_owned())),
        None => (PathBuf::from("xin.json"), None),
    };
    if !json.exists() {
        return Err(match &program {
            Some(p) => err!(
                "{}: no graph yet; `xin eval` runs {} and writes it",
                json.display(),
                p.display()
            ),
            None => err!(
                "no graph file (`xin.json`) here: `xin eval` writes it, `--file` names another"
            ),
        });
    }
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    if let Some(p) = &program
        && let (Some(prog), Some(graph)) = (modified(p), modified(&json))
        && prog > graph
    {
        eprintln!(
            "xin: {} {} changed after {} was written: this is what a build of that graph would do; `xin eval` first for the program as it is now",
            style::warning(),
            p.display(),
            json.display()
        );
    }
    Ok(json)
}

/// What the dry run found: a line per node that would do something, and the counts.
#[derive(Default)]
struct Report {
    lines: Vec<String>,
    /// Nodes whose result is here, or known and not needed.
    here: usize,
    not_needed: usize,
    /// Per attached store: objects glued in.
    glued: BTreeMap<String, usize>,
    /// Per remote: objects and bytes downloaded.
    downloads: BTreeMap<String, (usize, u64)>,
    /// Jobs run again for outputs that aren't here.
    again: BTreeSet<String>,
    /// Leaves whose content would be copied in or written.
    made: usize,
    run: Vec<String>,
    /// Their time before, in all, and how many have none.
    run_ms: u64,
    run_unknown: usize,
    fetch: usize,
    resolve: usize,
    unknown: usize,
    failed: usize,
    blocked: usize,
    skipped: usize,
}

impl Report {
    fn new(
        store: &Store,
        graph: &xin_graph::Graph,
        eval: &Evaluation,
        sources: &BTreeMap<Oh, Source>,
        walls: &BTreeMap<String, u64>,
    ) -> Report {
        let mut r = Report::default();
        for source in sources.values() {
            match source {
                Source::Glue(name) => *r.glued.entry(name.clone()).or_default() += 1,
                Source::Download { remote, bytes } => {
                    let d = r.downloads.entry(remote.clone()).or_default();
                    d.0 += 1;
                    d.1 += bytes;
                }
                // Counted per node below: a job runs again, a fetch downloads again.
                Source::Again(_) => {}
            }
        }
        for (id, st) in &eval.nodes {
            let fetch = matches!(graph.nodes.get(id), Some(xin_graph::Node::Fetch { .. }));
            if let Some((what, text)) = r.node(store, id, fetch, st, sources, walls) {
                r.lines.push(status(what, &text));
            }
        }
        r
    }

    /// The line for node `id` (`fetch`: a fetch node), if it would do something; counts it.
    fn node(
        &mut self,
        store: &Store,
        id: &str,
        fetch: bool,
        st: &Status,
        sources: &BTreeMap<Oh, Source>,
        walls: &BTreeMap<String, u64>,
    ) -> Option<(&'static str, String)> {
        let outputs: Vec<Oh> = match st {
            Status::Cached { outputs, .. } | Status::Known { outputs, .. } => {
                outputs.values().copied().collect()
            }
            Status::Fetched { oh, .. } => vec![*oh],
            Status::Ingested { oh, .. }
            | Status::Written { oh, .. }
            | Status::Referenced { oh, .. } => vec![*oh],
            _ => vec![],
        };
        // How its outputs would come, if they would.
        let brought: Vec<&Source> = outputs.iter().filter_map(|oh| sources.get(oh)).collect();
        if let Some(first) = brought.first() {
            return Some(match first {
                Source::Glue(name) => ("glue", format!("{id}  from store {name}")),
                Source::Download { remote, .. } => {
                    let bytes: u64 = brought
                        .iter()
                        .map(|s| match s {
                            Source::Download { bytes, .. } => *bytes,
                            _ => 0,
                        })
                        .sum();
                    (
                        "download",
                        format!("{id}  from remote {remote}, {}", human(bytes)),
                    )
                }
                Source::Again(_) => match fetch {
                    true => {
                        self.fetch += 1;
                        (
                            "fetch",
                            format!(
                                "{id}  again (known, its content isn't here and no remote has it)"
                            ),
                        )
                    }
                    false => {
                        self.again.insert(id.to_owned());
                        (
                            "run again",
                            format!("{id}  (its outputs aren't here, and no remote has them)"),
                        )
                    }
                },
            });
        }
        match st {
            Status::Known { .. } => {
                self.not_needed += 1;
                None
            }
            Status::Ingested { oh, how } => {
                if let xin_store::Ingested::Glued { from } = how {
                    return Some(("glue", format!("{id}  from store {from}")));
                }
                if store.available(oh) {
                    self.here += 1;
                    return None;
                }
                self.made += 1;
                Some(("ingest", format!("{id}  (new content)")))
            }
            Status::Written { oh, .. } => {
                if store.available(oh) {
                    self.here += 1;
                    return None;
                }
                self.made += 1;
                Some(("write", id.to_owned()))
            }
            Status::Planned { what, .. } => Some(match what {
                Planned::Run => {
                    self.run.push(id.to_owned());
                    let before = match walls.get(id) {
                        Some(ms) => {
                            self.run_ms += ms;
                            format!("  (took {} before)", duration(Duration::from_millis(*ms)))
                        }
                        None => {
                            self.run_unknown += 1;
                            String::new()
                        }
                    };
                    ("run", format!("{id}{before}"))
                }
                Planned::Fetch => {
                    self.fetch += 1;
                    ("fetch", id.to_owned())
                }
                Planned::Resolve => {
                    self.resolve += 1;
                    (
                        "resolve",
                        format!("{id}  (not pinned, or its flake changed)"),
                    )
                }
            }),
            Status::Unknown { .. } => {
                self.unknown += 1;
                None
            }
            Status::Failed { why, .. } => {
                self.failed += 1;
                Some(("FAILED", format!("{id}: {}", why.trim_end())))
            }
            Status::Blocked { .. } => {
                self.blocked += 1;
                Some((
                    "BLOCKED",
                    format!(
                        "{id}: conflicting realisations (builds of the same inputs gave different outputs)"
                    ),
                ))
            }
            Status::Skipped { because } => {
                self.skipped += 1;
                Some(("skipped", format!("{id}: {because}")))
            }
            _ => {
                self.here += 1;
                None
            }
        }
    }

    /// The summary, one line each, only what applies.
    fn summary(&self) -> Vec<String> {
        let mut out = vec![];
        let nodes = |n| plural(n, "node", "nodes");
        let jobs = |n| plural(n, "job", "jobs");
        let objects = |n| plural(n, "object", "objects");
        if self.here > 0 {
            out.push(format!("have {} here", nodes(self.here)));
        }
        if self.not_needed > 0 {
            out.push(format!(
                "know {} without their bytes, which nothing needs",
                nodes(self.not_needed)
            ));
        }
        if self.made > 0 {
            out.push(format!("ingest or write {}", nodes(self.made)));
        }
        for (name, n) in &self.glued {
            out.push(format!("glue {} from store {name}", objects(*n)));
        }
        for (name, (n, bytes)) in &self.downloads {
            out.push(format!(
                "download {}, {}, from remote {name}",
                objects(*n),
                human(*bytes)
            ));
        }
        if !self.again.is_empty() {
            out.push(format!(
                "run {} again for outputs that aren't here",
                jobs(self.again.len())
            ));
        }
        if !self.run.is_empty() {
            let before = match (self.run_ms, self.run_unknown) {
                (0, _) => String::new(),
                (ms, 0) => format!(
                    " (they took {} before, in all)",
                    duration(Duration::from_millis(ms))
                ),
                (ms, n) => format!(
                    " (they took {} before, in all; {n} never ran)",
                    duration(Duration::from_millis(ms))
                ),
            };
            out.push(format!("run {}{before}", jobs(self.run.len())));
        }
        if self.fetch > 0 {
            out.push(format!("fetch {}", nodes(self.fetch)));
        }
        if self.resolve > 0 {
            out.push(format!("resolve {} with Nix", nodes(self.resolve)));
        }
        if self.unknown > 0 {
            let wait = if self.unknown == 1 { "waits" } else { "wait" };
            out.push(format!(
                "only then know the rest: {} {wait} for those",
                nodes(self.unknown)
            ));
        }
        if self.failed > 0 {
            out.push(format!("fail at {}", nodes(self.failed)));
        }
        if self.blocked > 0 {
            out.push(format!(
                "be blocked at {} by conflicting results",
                nodes(self.blocked)
            ));
        }
        if self.skipped > 0 {
            out.push(format!("skip {}", nodes(self.skipped)));
        }
        if out.is_empty() {
            out.push("do nothing".to_owned());
        }
        out
    }

    /// 1: something would fail; 2: something would be done; 0: nothing.
    fn exit_code(&self) -> u8 {
        if self.failed + self.blocked + self.skipped > 0 {
            1
        } else if self.made
            + self.glued.len()
            + self.downloads.len()
            + self.again.len()
            + self.run.len()
            + self.fetch
            + self.resolve
            + self.unknown
            > 0
        {
            2
        } else {
            0
        }
    }
}
