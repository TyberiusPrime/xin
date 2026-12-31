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
use crate::format::{duration, human, plural, status};
use crate::impure::{Allowed, waiting_line};
use crate::program::load;
use crate::{Res, err, fence, style};

/// `xin build -n [targets…]`.
pub(crate) fn plan(
    cx: &Ctx,
    file: Option<&Path>,
    targets: &[String],
    budget: xin_graph::Budget,
    quiet: bool,
    allowed: &Allowed,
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
    allowed.check(&graph)?;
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
        let store = Store::open_unleased(&store_dir, None).pass()?;
        let r = dry_run(
            &store, &root, &graph, &target, targets, budget, quiet, allowed,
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
    graph: &xin_graph::Graph,
    target: &xin_graph::Target,
    targets: &[String],
    budget: xin_graph::Budget,
    quiet: bool,
    allowed: &Allowed,
) -> Res<ExitCode> {
    let attached = graph.open_stores_unleased(root, store).pass()?;
    let open: Vec<xin_remote::Remote> = graph
        .open_remotes(&xin_remote::default_marks_dir())
        .into_iter()
        .map(xin_remote::Remote::reading_marks_only)
        .collect();
    let remotes = xin_graph::world::tiers(&open);
    let plan = xin_graph::Plan::new();
    let lock = root.join(LOCK);
    let may = |g: &xin_graph::Graph, id: &str| allowed.may(root, g, id);
    let impure = xin_graph::eval::Impure {
        may: &may,
        on: &|_, _| {},
    };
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
        exit: None,
        plan: Some(&plan),
        impure: Some(&impure),
    };
    let version = Version {
        graph: Arc::new(graph.clone()),
        snapshot: None,
        changed: Default::default(),
        targets: Some(target.jobs.clone()),
        linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
        held: Default::default(),
        starts_nothing: false,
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
    /// Impure jobs without a result, and the nodes that need them (D-197).
    waiting: usize,
    held: usize,
    /// The runs of impure jobs going on in the store.
    running: Vec<xin_store::Running>,
}

impl Report {
    fn new(
        store: &Store,
        graph: &xin_graph::Graph,
        eval: &Evaluation,
        sources: &BTreeMap<Oh, Source>,
        walls: &BTreeMap<String, u64>,
    ) -> Report {
        let mut r = Report {
            running: store.running().unwrap_or_default(),
            ..Report::default()
        };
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
            Status::Waiting { ih, gone } => {
                self.waiting += 1;
                Some((
                    "waiting",
                    waiting_line(&self.running, id, ih, gone.as_ref()),
                ))
            }
            Status::Held { .. } => {
                self.held += 1;
                None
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
        if self.waiting > 0 {
            let behind = match self.held {
                0 => String::new(),
                n if self.waiting == 1 => format!(", and {} behind it", nodes(n)),
                n => format!(", and {} behind them", nodes(n)),
            };
            out.push(format!(
                "leave {} without a result{behind}",
                plural(self.waiting, "impure job", "impure jobs")
            ));
        }
        if out.is_empty() {
            out.push("do nothing".to_owned());
        }
        out
    }

    /// 1: something would fail; 2: something would be done; 3: only impure jobs wait; 0: nothing.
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
        } else if self.waiting > 0 {
            crate::build::ONLY_WAITING
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use xin_store::{Digest, Ih, Ingested, Referenced};

    use super::*;

    fn oh(s: &str) -> Oh {
        Oh::new(Digest::of(s.as_bytes()))
    }

    /// The report on nodes `(id, status)`, whose missing outputs come from `sources`; `f…` are
    /// fetches.
    fn report(
        nodes: Vec<(&str, Status)>,
        sources: &[(&str, Source)],
        walls: &[(&str, u64)],
    ) -> Report {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let fetches: Vec<String> = nodes
            .iter()
            .filter(|(id, _)| id.starts_with('f'))
            .map(|(id, _)| {
                format!(
                    r#""{id}": {{"kind": "fetch", "drv": {{"url": "https://example.org/{id}"}}}}"#
                )
            })
            .collect();
        let graph = xin_graph::parse(&format!(
            r#"{{"xin": 1, "nodes": {{{}}}}}"#,
            fetches.join(", ")
        ))
        .unwrap();
        let eval = Evaluation {
            nodes: nodes
                .into_iter()
                .map(|(id, st)| (id.to_owned(), st))
                .collect(),
            ..Evaluation::default()
        };
        let sources = sources.iter().map(|(s, x)| (oh(s), x.clone())).collect();
        let walls = walls.iter().map(|(s, ms)| ((*s).to_owned(), *ms)).collect();
        Report::new(&store, &graph, &eval, &sources, &walls)
    }

    /// Anything that would fail counts before what would be done, and each kind counts.
    #[test]
    fn exit_codes() {
        let code = |f: &dyn Fn(&mut Report)| {
            let mut r = Report::default();
            f(&mut r);
            r.exit_code()
        };
        assert_eq!(code(&|r| (r.here, r.not_needed) = (3, 2)), 0);
        assert_eq!(code(&|r| r.failed = 1), 1);
        assert_eq!(code(&|r| r.blocked = 1), 1);
        assert_eq!(code(&|r| r.skipped = 1), 1);
        assert_eq!(code(&|r| (r.failed, r.blocked, r.made) = (1, 1, 1)), 1);
        assert_eq!(code(&|r| (r.blocked, r.skipped) = (1, 1)), 1);
        let glued = |r: &mut Report| _ = r.glued.insert("lab".into(), 1);
        let again = |r: &mut Report| _ = r.again.insert("j".into());
        let downloads = |r: &mut Report| _ = r.downloads.insert("r".into(), (1, 1));
        let todo: [&dyn Fn(&mut Report); 8] = [
            &|r| r.made = 1,
            &glued,
            &downloads,
            &again,
            &|r| r.run.push("j".into()),
            &|r| r.fetch = 1,
            &|r| r.resolve = 1,
            &|r| r.unknown = 1,
        ];
        for a in todo {
            assert_eq!(code(a), 2);
            for b in todo {
                let both = |r: &mut Report| {
                    a(r);
                    b(r);
                };
                assert_eq!(code(&both), 2);
            }
        }
    }

    fn known(outputs: &[&str]) -> Status {
        Status::Known {
            ih: Ih::new(Digest::of(b"x")),
            outputs: outputs.iter().map(|o| ((*o).to_owned(), oh(o))).collect(),
            from: None,
            into: None,
        }
    }

    fn cached(output: &str) -> Status {
        Status::Cached {
            ih: Ih::new(Digest::of(b"x")),
            outputs: [("out".to_owned(), oh(output))].into(),
            from: None,
            into: None,
        }
    }

    fn fetched(output: &str) -> Status {
        Status::Fetched {
            oh: oh(output),
            ih: Ih::new(Digest::of(b"x")),
            how: xin_sandbox::fetch::How::Cached,
            pin: "p".into(),
            from: None,
            into: None,
            download: None,
        }
    }

    fn planned(what: Planned) -> Status {
        Status::Planned { ih: None, what }
    }

    /// Two of each, so that a count is neither 0 nor 1.
    fn twice(st: impl Fn() -> Status) -> Vec<(&'static str, Status)> {
        vec![("a", st()), ("b", st())]
    }

    /// Each kind of status alone: its line, its line in the summary, the exit status.
    #[test]
    fn each_status_is_counted() {
        let check = |nodes, line: Option<&str>, summary: &str, code: u8| {
            let r = report(nodes, &[], &[]);
            match line {
                Some(l) => assert!(r.lines.len() == 2 && r.lines[1] == l, "{:?}", r.lines),
                None => assert!(r.lines.is_empty(), "{:?}", r.lines),
            }
            assert_eq!(r.summary(), [summary]);
            assert_eq!(r.exit_code(), code, "{summary}");
        };
        check(vec![], None, "do nothing", 0);
        check(twice(|| cached("x")), None, "have 2 nodes here", 0);
        let reference = || Status::Referenced {
            oh: oh("x"),
            how: Referenced::Unchanged,
        };
        check(twice(reference), None, "have 2 nodes here", 0);
        check(
            twice(|| known(&["x"])),
            None,
            "know 2 nodes without their bytes, which nothing needs",
            0,
        );
        let ingested = || Status::Ingested {
            oh: oh("x"),
            how: Ingested::Copied,
        };
        check(
            twice(ingested),
            Some("ingest    b  (new content)"),
            "ingest or write 2 nodes",
            2,
        );
        let written = || Status::Written {
            oh: oh("x"),
            new: true,
        };
        check(
            twice(written),
            Some("write     b"),
            "ingest or write 2 nodes",
            2,
        );
        check(
            twice(|| planned(Planned::Run)),
            Some("run       b"),
            "run 2 jobs",
            2,
        );
        check(
            twice(|| planned(Planned::Fetch)),
            Some("fetch     b"),
            "fetch 2 nodes",
            2,
        );
        check(
            twice(|| planned(Planned::Resolve)),
            Some("resolve   b  (not pinned, or its flake changed)"),
            "resolve 2 nodes with Nix",
            2,
        );
        let unknown = || Status::Unknown {
            behind: Default::default(),
        };
        check(
            twice(unknown),
            None,
            "only then know the rest: 2 nodes wait for those",
            2,
        );
        check(
            vec![("a", unknown())],
            None,
            "only then know the rest: 1 node waits for those",
            2,
        );
        let failed = || Status::Failed {
            why: "no such file\n".into(),
            ih: None,
            record: None,
            kept: None,
            wall: Duration::ZERO,
        };
        check(
            twice(failed),
            Some("FAILED    b: no such file"),
            "fail at 2 nodes",
            1,
        );
        let blocked = || Status::Blocked {
            ih: Ih::new(Digest::of(b"x")),
        };
        check(
            twice(blocked),
            Some(
                "BLOCKED   b: conflicting realisations (builds of the same inputs gave different outputs)",
            ),
            "be blocked at 2 nodes by conflicting results",
            1,
        );
        let skipped = || Status::Skipped {
            because: "its input x failed".into(),
        };
        check(
            twice(skipped),
            Some("skipped   b: its input x failed"),
            "skip 2 nodes",
            1,
        );
        let waiting = || Status::Waiting {
            ih: Ih::new(Digest::of(b"x")),
            gone: None,
        };
        let line = waiting_line(&[], "b", &Ih::new(Digest::of(b"x")), None);
        let line = format!("waiting   {line}");
        check(
            twice(waiting),
            Some(&line),
            "leave 2 impure jobs without a result",
            3,
        );
        let held = Status::Held {
            by: ["a".to_owned()].into(),
        };
        let r = report(vec![("a", waiting()), ("b", held.clone())], &[], &[]);
        assert_eq!(r.lines.len(), 1, "{:?}", r.lines);
        assert_eq!(
            r.summary(),
            ["leave 1 impure job without a result, and 1 node behind it"]
        );
        assert_eq!(r.exit_code(), 3);
        // The lowest code that applies: something to do, something wrong.
        for (other, code) in [(planned(Planned::Run), 2), (skipped(), 1)] {
            let nodes = vec![("a", waiting()), ("b", held.clone()), ("c", other)];
            assert_eq!(report(nodes, &[], &[]).exit_code(), code);
        }
    }

    /// Where outputs that aren't here would come from.
    #[test]
    fn what_would_be_brought() {
        let download = |bytes| Source::Download {
            remote: "hub".into(),
            bytes,
        };
        let r = report(
            vec![
                ("glued", cached("g")),
                ("two", known(&["d1", "d2"])),
                ("f/got", fetched("d3")),
                ("f/again", fetched("again1")),
                ("job", cached("again2")),
                ("here", cached("here")),
            ],
            &[
                ("g", Source::Glue("lab".into())),
                ("d1", download(1024)),
                ("d2", download(2048)),
                ("d3", download(4096)),
                ("again1", Source::Again("f/again".into())),
                ("again2", Source::Again("job".into())),
            ],
            &[],
        );
        assert_eq!(
            r.lines,
            [
                "glue      glued  from store lab".to_owned(),
                format!("download  two  from remote hub, {}", human(3072)),
                format!("download  f/got  from remote hub, {}", human(4096)),
                "fetch     f/again  again (known, its content isn't here and no remote has it)"
                    .to_owned(),
                "run again job  (its outputs aren't here, and no remote has them)".to_owned(),
            ]
        );
        assert_eq!(
            r.summary(),
            [
                "have 1 node here".to_owned(),
                "glue 1 object from store lab".to_owned(),
                format!("download 3 objects, {}, from remote hub", human(7168)),
                "run 1 job again for outputs that aren't here".to_owned(),
                "fetch 1 node".to_owned(),
            ]
        );
        assert_eq!(r.exit_code(), 2);
    }

    /// How long the jobs took before, if they ran before.
    #[test]
    fn how_long_jobs_took() {
        let run = || planned(Planned::Run);
        let r = report(twice(run), &[], &[("a", 60_000), ("b", 65_000)]);
        assert_eq!(
            r.lines,
            [
                format!(
                    "run       a  (took {} before)",
                    duration(Duration::from_secs(60))
                ),
                format!(
                    "run       b  (took {} before)",
                    duration(Duration::from_secs(65))
                ),
            ]
        );
        assert_eq!(
            r.summary(),
            [format!(
                "run 2 jobs (they took {} before, in all)",
                duration(Duration::from_secs(125))
            )]
        );
        let mut nodes = twice(run);
        nodes.push(("c", run()));
        let r = report(nodes, &[], &[("a", 60_000)]);
        assert_eq!(
            r.summary(),
            [format!(
                "run 3 jobs (they took {} before, in all; 2 never ran)",
                duration(Duration::from_secs(60))
            )]
        );
    }
}
