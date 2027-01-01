//! Evaluating graphs end to end: ingest, nix, builds, caching, early cutoff, failures,
//! the result view. Same requirements as `xin-sandbox/tests/build.rs` (bubblewrap,
//! delegated cgroups, `XIN_BOOTSTRAP`); `XIN_SKIP_SANDBOX_TESTS=1` skips.

use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;
use xin_graph::eval::{Version, Watch, evaluate_versions};
use xin_graph::results::{self, RESULTS_DIR};
use xin_graph::snapshot;
use xin_graph::{Budget, Context, Evaluation, Status, evaluate_with, parse};
use xin_sandbox::{How, Supervisor};
use xin_store::{Ingested, InitOptions, LockFile, Log, Oh, Snap, Store, Value};

fn scoped(name: &str) -> bool {
    if std::env::var_os("XIN_IN_SCOPE").is_some() {
        return true;
    }
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        eprintln!("{name}: skipped (XIN_SKIP_SANDBOX_TESTS)");
        return false;
    }
    let st = Command::new("systemd-run")
        .args(["--user", "--scope", "-p", "Delegate=yes", "-q"])
        .arg(std::env::current_exe().unwrap())
        .args([
            name,
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("XIN_IN_SCOPE", "1")
        .status()
        .expect("systemd-run");
    assert!(st.success(), "{name} failed inside its scope");
    false
}

/// A project directory with a busybox base environment (as a directory to ingest).
struct Project {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    sup: Supervisor,
    attached: Vec<(String, Store)>,
    remotes: Vec<xin_remote::Remote>,
}

fn project() -> Project {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let bin = root.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    let bb = std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP");
    fs::copy(&bb, bin.join("busybox")).unwrap();
    for a in [
        "sh", "echo", "cat", "wc", "ls", "tr", "sleep", "nproc", "wget",
    ] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
    fs::create_dir_all(root.join("data")).unwrap();
    let store = Store::init(&root.join(".xin/store"), InitOptions::default()).unwrap();
    let sup = Supervisor::enter().unwrap();
    Project {
        _tmp: tmp,
        root,
        store,
        sup,
        attached: Vec::new(),
        remotes: Vec::new(),
    }
}

impl Project {
    fn eval(&self, graph: &str, targets: &[&str]) -> Evaluation {
        self.eval_watching(graph, targets, &mut |_, _| {})
    }

    /// [`Project::eval`], assembling the target export's view as jobs settle (as the CLI does,
    /// D-60), then calling `watch` with the job's id and status.
    fn eval_watching(
        &self,
        graph: &str,
        targets: &[&str],
        watch: &mut dyn FnMut(&str, &Status),
    ) -> Evaluation {
        let g = parse(graph).unwrap();
        let remotes = xin_graph::world::tiers(&self.remotes);
        let cx = Context {
            store: &self.store,
            sup: &self.sup,
            root: &self.root,
            lock: &self.root.join("xin.lock"),
            attached: &self.attached,
            remotes: &remotes,
            hosts: None,
            check: None,
            load: None,
            interrupt: None,
            drain: None,
            exit: None,
            plan: None,
            impure: None,
            workers: None,
        };
        let targets: Vec<String> = targets.iter().map(|s| s.to_string()).collect();
        let t = g.target(&targets).unwrap();
        let lock_before = fs::read(self.root.join("xin.lock")).ok();
        let live = results::Live::start(&self.root, &self.store, &t, &[]).unwrap();
        let mut out = None;
        evaluate_versions(
            &cx,
            Version::new(g.clone(), Some(t.jobs.clone())),
            Budget::detect(),
            None,
            &mut |id, st| {
                live.settled(&self.store, id, st).unwrap();
                watch(id, st);
            },
            &mut |_, _| {},
            &mut |_, e| {
                out = Some(e);
                Ok(())
            },
        )
        .unwrap();
        let e = out.unwrap();
        live.finish(&self.store, &e).unwrap();
        let lock_after = fs::read(self.root.join("xin.lock")).ok();
        snapshot::record(
            &self.store,
            &snapshot::SnapshotInput {
                graph: graph.as_bytes(),
                lock_before: lock_before.as_deref(),
                targets: &targets,
                root: &self.root,
                sources: &[],
                leaves: None,
                ephemeral: &[],
            },
            lock_after.as_deref(),
            &e,
        )
        .unwrap();
        e
    }

    fn result(&self, id: &str, file: &str) -> String {
        fs::read_to_string(self.root.join(RESULTS_DIR).join(id).join(file)).unwrap()
    }

    fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.root.join(path)).is_ok()
    }
}

fn status<'a>(e: &'a Evaluation, id: &str) -> &'a Status {
    &e.nodes
        .iter()
        .find(|(n, _)| n == id)
        .unwrap_or_else(|| panic!("{id} not evaluated"))
        .1
}

fn kind(s: &Status) -> &'static str {
    match s {
        Status::Ingested {
            how: Ingested::Copied,
            ..
        } => "ingested",
        Status::Ingested {
            how: Ingested::Cached,
            ..
        } => "ingest-cached",
        Status::Ingested {
            how: Ingested::Glued { .. },
            ..
        } => "ingest-glued",
        Status::Written { new: true, .. } => "written",
        Status::Written { .. } => "unchanged",
        Status::Referenced {
            how: xin_store::Referenced::Pinned,
            ..
        } => "pinned",
        Status::Referenced { .. } => "referenced",
        Status::Resolved { .. } => "resolved",
        Status::Fetched { .. } => "fetched",
        Status::Known { .. } => "known",
        Status::Cached { .. } => "cached",
        Status::Built { .. } => "built",
        Status::Placed { .. } => "placed",
        Status::Failed { .. } => "failed",
        Status::Blocked { .. } => "blocked",
        Status::Differs { .. } => "differs",
        Status::Skipped { .. } => "skipped",
        Status::Superseded { .. } => "superseded",
        Status::Planned { .. } => "planned",
        Status::Unknown { .. } => "unknown",
        Status::Held { .. } => "held",
        Status::Waiting { .. } => "waiting",
    }
}

fn kinds(e: &Evaluation) -> Vec<(String, &'static str)> {
    e.nodes
        .iter()
        .map(|(id, s)| (id.clone(), kind(s)))
        .collect()
}

fn v(pairs: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
    pairs.iter().map(|(a, b)| (a.to_string(), *b)).collect()
}

const PIPELINE: &str = r#"{
  "xin": 1,
  "nodes": {
    "tools/base": {"kind": "ingest", "drv": {"path": "base"}},
    "raw": {"kind": "ingest", "drv": {"path": "data/samples.txt"}},
    "count": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"data": "raw"}, "script": "wc -l < $in_data > n"}},
    "report": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"count": "count"}, "script": "echo lines: $(cat $in_count/n) > report.txt"}}
  }
}"#;

#[test]
fn pipeline_caches_and_cuts_off_early() {
    if !scoped("pipeline_caches_and_cuts_off_early") {
        return;
    }
    let p = project();
    let data = p.root.join("data/samples.txt");
    fs::write(&data, "a\nb\nc\n").unwrap();

    let e = p.eval(PIPELINE, &[]);
    assert!(e.ok());
    assert_eq!(
        kinds(&e),
        v(&[
            ("raw", "ingested"),
            ("tools/base", "ingested"),
            ("count", "built"),
            ("report", "built")
        ])
    );
    assert_eq!(p.result("report", "report.txt"), "lines: 3\n");
    // Without a `default` export, the view holds what nothing uses (D-61), not the intermediates.
    assert!(!p.exists("results/raw") && !p.exists("results/count"));
    // Ingested data knows where it came from.
    let Status::Ingested { oh, .. } = status(&e, "raw") else {
        panic!()
    };
    assert_eq!(
        fs::read_to_string(p.store.object_path(oh)).unwrap(),
        "a\nb\nc\n"
    );
    assert!(
        matches!(&p.store.producers(oh).unwrap()[..], [xin_store::Producer::Ingest { path, .. }] if path.as_slice() == fs::canonicalize(&data).unwrap().as_os_str().as_encoded_bytes())
    );
    // The result link is relative, into the project store.
    let link = fs::read_link(p.root.join(RESULTS_DIR).join("report")).unwrap();
    assert!(
        link.is_relative() && link.starts_with("../.xin/store/o"),
        "{}",
        link.display()
    );
    // Runs are remembered per group (D-53), for estimates of its other members.
    let Status::Built { ih, .. } = status(&e, "count") else {
        panic!()
    };
    let recs = p.store.exec_records(ih).unwrap();
    let Value::Object(rec) = &recs.last().unwrap().1 else {
        panic!()
    };
    let Some(Value::Str(group)) = rec.get("group") else {
        panic!("{rec:?}")
    };
    assert!(group.starts_with("*~"), "{group}");
    let cached: Vec<_> = fs::read_dir(p.store.root().join("cache/estimates"))
        .unwrap()
        .collect();
    assert_eq!(cached.len(), 2, "count and report");

    // Nothing changed: everything is answered from the store.
    let e = p.eval(PIPELINE, &[]);
    for (id, want) in [
        ("raw", "ingest-cached"),
        ("tools/base", "ingest-cached"),
        ("count", "cached"),
        ("report", "cached"),
    ] {
        assert_eq!(kind(status(&e, id)), want, "{id}");
    }

    // Different data, same line count: count reruns, its output is identical, so
    // report is a cache hit (early cutoff).
    fs::write(&data, "x\ny\nz\n").unwrap();
    let e = p.eval(PIPELINE, &[]);
    assert_eq!(
        (
            kind(status(&e, "raw")),
            kind(status(&e, "count")),
            kind(status(&e, "report"))
        ),
        ("ingested", "built", "cached")
    );

    fs::write(&data, "1\n2\n3\n4\n").unwrap();
    let e = p.eval(PIPELINE, &[]);
    assert_eq!(
        (kind(status(&e, "count")), kind(status(&e, "report"))),
        ("built", "built")
    );
    assert_eq!(p.result("report", "report.txt"), "lines: 4\n");
}

const REFERENCE: &str = r#"{
  "xin": 1,
  "nodes": {
    "tools/base": {"kind": "ingest", "drv": {"path": "base"}},
    "raw": {"kind": "reference", "drv": {"path": "data"}},
    "count": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"data": "raw"}, "script": "sleep $(cat $in_data/sleep); cat $in_data/x > n"}}
  }
}"#;

#[test]
fn references_are_pinned_and_checked() {
    // D-62: the data is used where it is; a change is an error until unpinned.
    if !scoped("references_are_pinned_and_checked") {
        return;
    }
    let p = project();
    let data = p.root.join("data");
    fs::write(data.join("x"), "1").unwrap();
    fs::write(data.join("sleep"), "0").unwrap();

    let e = p.eval(REFERENCE, &[]);
    assert_eq!(
        kinds(&e),
        v(&[
            ("raw", "pinned"),
            ("tools/base", "ingested"),
            ("count", "built")
        ])
    );
    assert_eq!(p.result("count", "n"), "1");
    let Status::Referenced { oh, .. } = status(&e, "raw") else {
        panic!()
    };
    let oh = *oh;
    assert!(p.store.is_reference(&oh), "not copied");
    let lock = fs::read_to_string(p.root.join("xin.lock")).unwrap();
    assert!(
        lock.contains("\"reference\"") && lock.contains(&oh.to_string()),
        "{lock}"
    );

    let e = p.eval(REFERENCE, &[]);
    assert_eq!(
        (kind(status(&e, "raw")), kind(status(&e, "count"))),
        ("referenced", "cached")
    );

    // Changed: the node fails, and says how to accept the change.
    fs::write(data.join("x"), "2").unwrap();
    let e = p.eval(REFERENCE, &[]);
    let Status::Failed { why, .. } = status(&e, "raw") else {
        panic!("{:?}", status(&e, "raw"))
    };
    assert!(
        why.contains("1 file (changed: x)") && why.contains("xin lock update 'raw'"),
        "{why}"
    );
    assert_eq!(kind(status(&e, "count")), "skipped");

    // Unpinned (`xin lock update raw`): the new content is pinned and used.
    let mut l = LockFile::load(&p.root.join("xin.lock")).unwrap();
    assert_eq!(l.unpin_job("raw"), 1);
    l.save().unwrap();
    let e = p.eval(REFERENCE, &[]);
    assert_eq!(
        (kind(status(&e, "raw")), kind(status(&e, "count"))),
        ("pinned", "built")
    );
    assert_eq!(p.result("count", "n"), "2");

    // A change while a job reads it fails the job.
    fs::write(data.join("sleep"), "2").unwrap();
    let mut l = LockFile::load(&p.root.join("xin.lock")).unwrap();
    l.unpin_job("raw");
    l.save().unwrap();
    let writer = {
        let x = data.join("x");
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            fs::write(x, "3").unwrap();
        })
    };
    let e = p.eval(REFERENCE, &[]);
    writer.join().unwrap();
    let Status::Failed { why, .. } = status(&e, "count") else {
        panic!("{:?}", status(&e, "count"))
    };
    assert!(
        why.contains("changed while the job ran: 1 file (changed: x)"),
        "{why}"
    );
}

#[test]
fn failures_stop_dependents_only() {
    if !scoped("failures_stop_dependents_only") {
        return;
    }
    let p = project();
    let graph = |flaky: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "flaky": {{"kind": "build", "drv": {{"base": "base", "script": "{flaky}"}}}},
              "after": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"x": "flaky"}}, "script": "cat $in_x/f > f"}}}},
              "other": {{"kind": "build", "drv": {{"base": "base", "script": "echo fine > f"}}}},
              "flaky2": {{"kind": "build", "drv": {{"base": "base", "script": "echo 2; {flaky}"}}}},
              "two": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"a": "flaky", "b": "flaky2"}}, "script": "echo > f"}}}},
              "flaky3": {{"kind": "build", "drv": {{"base": "base", "script": "echo 3; {flaky}"}}}},
              "flaky4": {{"kind": "build", "drv": {{"base": "base", "script": "echo 4; {flaky}"}}}},
              "mixed": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"a": "two", "b": "flaky", "c": "flaky2"}}, "script": "echo > f"}}}},
              "many": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"a": "flaky", "b": "flaky2", "c": "flaky3", "d": "flaky4"}}, "script": "echo > f"}}}}
            }}}}"#
        )
    };
    let e = p.eval(&graph("echo ok > f"), &[]);
    assert!(e.ok());
    assert_eq!(p.result("after", "f"), "ok\n");

    let e = p.eval(&graph("echo partial > f; exit 3"), &[]);
    assert!(!e.ok());
    let Status::Failed { why, kept, .. } = status(&e, "flaky") else {
        panic!()
    };
    assert_eq!(why, "exit code 3");
    assert!(kept.as_deref().is_some_and(|k| k.starts_with("failed/")));
    assert!(
        matches!(status(&e, "after"), Status::Skipped { because } if because == "its input flaky failed")
    );
    // Every input that did not succeed is named, by what happened to it.
    assert!(
        matches!(status(&e, "two"), Status::Skipped { because } if because == "its inputs flaky and flaky2 failed"),
        "{:?}",
        status(&e, "two")
    );
    assert!(
        matches!(status(&e, "mixed"), Status::Skipped { because } if because == "its inputs flaky and flaky2 failed, two was skipped"),
        "{:?}",
        status(&e, "mixed")
    );
    // Two names at most: the rest are counted.
    assert!(
        matches!(status(&e, "many"), Status::Skipped { because } if because == "its inputs flaky, flaky2 and 2 more failed"),
        "{:?}",
        status(&e, "many")
    );
    assert_eq!(kind(status(&e, "other")), "cached");
    // No stale results next to a failure: the view is partial (D-60), without them, and
    // `results/` keeps the last complete one.
    for id in ["flaky", "after"] {
        assert!(!p.exists(&format!("results-partial/{id}")), "{id}");
    }
    assert!(p.exists("results-partial/other/f") && !p.exists("results-live"));
    assert_eq!(p.result("other", "f"), "fine\n");
    assert_eq!(p.result("after", "f"), "ok\n");
    // Complete again: the partial view goes.
    let e = p.eval(&graph("echo ok > f"), &[]);
    assert!(e.ok() && !p.exists("results-partial"));

    // A failure inside a pipe fails the job (pipefail, D-58).
    let e = p.eval(&graph("false | cat > f"), &[]);
    assert!(matches!(status(&e, "flaky"), Status::Failed { why, .. } if why == "exit code 1"));
}

#[test]
fn results_are_linked_as_jobs_settle() {
    if !scoped("results_are_linked_as_jobs_settle") {
        return;
    }
    let p = project();
    let graph = |second: &str| {
        format!(
            r#"{{"xin": 1, "exports": {{"default": {{"first": ["out"], "second": ["out"], "third": ["out"]}}}}, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "first": {{"kind": "build", "drv": {{"base": "base", "script": "echo one > f"}}}},
              "second": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"x": "first"}}, "script": "{second}"}}}},
              "third": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"x": "second"}}, "script": "cat $in_x/f > f"}}}}
            }}}}"#
        )
    };
    let live = p.root.join("results-live");
    let mut seen = Vec::new();
    p.eval_watching(&graph("cat $in_x/f > f"), &[], &mut |id, _| {
        // Every entry of a job settled so far is linked, before the graph is done.
        seen.push(id.to_owned());
        for s in seen.iter().filter(|s| *s != "base") {
            assert!(
                live.join(s).join("f").exists(),
                "{s} not linked when {id} settled"
            );
        }
    });
    assert_eq!(
        fs::read_to_string(p.root.join("results/third/f")).unwrap(),
        "one\n"
    );
    assert!(!live.exists(), "moved into place");

    // A live view starts empty: a failing rebuild never shows the earlier result, nor do
    // the jobs it skips. `results/` keeps the last complete view meanwhile.
    p.eval_watching(&graph("exit 1"), &[], &mut |id, st| {
        assert_eq!(
            fs::read_to_string(p.root.join("results/third/f")).unwrap(),
            "one\n"
        );
        match id {
            "second" | "third" => {
                assert!(!st.ok());
                assert!(!live.join(id).exists(), "{id} is linked");
            }
            "first" => assert!(live.join(id).join("f").exists(), "{id}"),
            _ => {}
        }
    });
    assert!(p.exists("results-partial/first/f") && !p.exists("results-partial/second"));
}

#[test]
fn exports_name_their_views() {
    if !scoped("exports_name_their_views") {
        return;
    }
    let p = project();
    let graph = |plot: &str| {
        format!(
            r#"{{"xin": 1, "exports": {{
              "default": {{"plot": ["pdf"], "qc/a": ["out"], "qc/b": ["out"]}},
              "qc/all": {{"qc/a": ["out"], "qc/b": ["out"]}}
            }}, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "plot": {{"kind": "build", "drv": {{"base": "base", "outputs": ["out", "pdf"], "script": "{plot}"}}}},
              "qc/a": {{"kind": "build", "drv": {{"base": "base", "script": "echo a > report.txt"}}}},
              "qc/b": {{"kind": "build", "drv": {{"base": "base", "script": "echo b > report.txt"}}}},
              "unused": {{"kind": "build", "drv": {{"base": "base", "script": "exit 1"}}}}
            }}}}"#
        )
    };
    let ok = "echo fig > $out_pdf/fig.pdf; echo log > log";
    let e = p.eval(&graph(ok), &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    // Only the default export's jobs are built: not `unused`.
    let ids: Vec<&str> = e.nodes.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(ids, ["base", "plot", "qc/a", "qc/b"]);
    let read = |p: &Project, path: &str| fs::read_to_string(p.root.join(path)).unwrap();
    // `out` alone is linked at the job id, other outputs below it.
    assert_eq!(read(&p, "results/plot/pdf/fig.pdf"), "fig\n");
    assert!(!p.exists("results/plot/out"));
    assert_eq!(read(&p, "results/qc/a/report.txt"), "a\n");
    let link = fs::read_link(p.root.join("results/qc/a")).unwrap();
    assert!(
        link.is_relative() && link.starts_with("../../.xin/store/o"),
        "{}",
        link.display()
    );
    // Results keep their outputs alive (GC roots).
    let Status::Built { outputs, .. } = status(&e, "plot") else {
        panic!()
    };
    assert!(
        results::linked_objects(&p.root)
            .unwrap()
            .contains(&outputs["pdf"])
    );

    // Another export: its own view, named after it.
    p.eval(&graph(ok), &["qc/all"]);
    assert_eq!(read(&p, "results-qc-all/qc/b/report.txt"), "b\n");

    // A failing job: left out, the view is partial; `results/` stays.
    let e = p.eval(&graph("exit 1"), &[]);
    assert!(!e.ok());
    assert!(p.exists("results-partial/qc/a") && !p.exists("results-partial/plot"));
    assert_eq!(read(&p, "results/plot/pdf/fig.pdf"), "fig\n");
    // Complete again: replaces `results/` and removes the partial view.
    p.eval(&graph("echo fig2 > $out_pdf/fig.pdf"), &[]);
    assert_eq!(read(&p, "results/plot/pdf/fig.pdf"), "fig2\n");
    assert!(!p.exists("results-partial") && !p.exists("results-live"));

    // An export and a job id: their union, the job with all its outputs.
    p.eval(&graph(ok), &["qc/all", "plot"]);
    assert_eq!(read(&p, "results-adhoc/qc/a/report.txt"), "a\n");
    assert!(p.exists("results-adhoc/plot/pdf/fig.pdf") && p.exists("results-adhoc/plot/out/log"));
}

#[test]
fn views_of_other_snapshots_are_gc_roots() {
    if !scoped("views_of_other_snapshots_are_gc_roots") {
        return;
    }
    let p = project();
    let graph = |word: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "w": {{"kind": "build", "drv": {{"base": "base", "script": "echo {word} > f"}}}}
            }}}}"#
        )
    };
    let outs = |e: &Evaluation| {
        let Status::Built { outputs, .. } = status(e, "w") else {
            panic!()
        };
        outputs.clone()
    };
    let old = outs(&p.eval(&graph("old"), &[]));
    let new = outs(&p.eval(&graph("new"), &[]));
    let roots = |p: &Project| results::linked_objects(&p.root).unwrap();
    assert!(!roots(&p).contains(&old["out"]));

    let dir = p.root.join(format!("{}old", results::VIEW_PREFIX));
    let jobs = [
        ("w".to_owned(), old.clone()),
        ("gone".to_owned(), new.clone()),
    ]
    .into_iter()
    .collect();
    let upd = results::view(&dir, &p.store, &jobs).unwrap();
    assert_eq!((upd.linked, upd.removed), (2, 0));
    assert_eq!(fs::read_to_string(dir.join("w/out/f")).unwrap(), "old\n");
    assert!(
        roots(&p).contains(&old["out"]),
        "a view in the project root keeps its outputs alive"
    );

    // Updating drops links not in the view any more; the user's own files stay.
    fs::write(dir.join("w/notes.txt"), "mine").unwrap();
    let jobs = [("w".to_owned(), old.clone())].into_iter().collect();
    assert_eq!(results::view(&dir, &p.store, &jobs).unwrap().removed, 1);
    assert!(!dir.join("gone").exists());
    assert_eq!(results::remove_view(&dir).unwrap(), 1);
    assert_eq!(fs::read_to_string(dir.join("w/notes.txt")).unwrap(), "mine");
    assert!(!roots(&p).contains(&old["out"]));
}

#[test]
fn targets_and_removed_nodes() {
    if !scoped("targets_and_removed_nodes") {
        return;
    }
    let p = project();
    let g = r#"{"xin": 1, "nodes": {
      "base": {"kind": "ingest", "drv": {"path": "base"}},
      "a": {"kind": "build", "drv": {"base": "base", "script": "echo a > f"}},
      "b": {"kind": "build", "drv": {"base": "base", "inputs": {"a": "a"}, "script": "cat $in_a/f > f"}},
      "c": {"kind": "build", "drv": {"base": "base", "script": "echo c > f"}}
    }}"#;
    let e = p.eval(g, &["b"]);
    let ids: Vec<&str> = e.nodes.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(ids, ["base", "a", "b"]);
    // Job ids as targets: their union, in its own view (D-61).
    assert!(p.exists("results-adhoc/b/f") && !p.exists("results-adhoc/a"));
    assert!(!p.exists(RESULTS_DIR));

    p.eval(g, &[]);
    assert_eq!(p.result("c", "f"), "c\n");
    // Building a subset keeps the other results.
    p.eval(g, &["a"]);
    assert_eq!(p.result("c", "f"), "c\n");
    // A node removed from the graph loses its result link.
    let without_c = r#"{"xin": 1, "nodes": {
      "base": {"kind": "ingest", "drv": {"path": "base"}},
      "a": {"kind": "build", "drv": {"base": "base", "script": "echo a > f"}},
      "b": {"kind": "build", "drv": {"base": "base", "inputs": {"a": "a"}, "script": "cat $in_a/f > f"}}
    }}"#;
    p.eval(without_c, &[]);
    assert!(!p.root.join(RESULTS_DIR).join("c").exists());
    assert_eq!(p.result("b", "f"), "a\n");
}

const TEST_FLAKE: &str = r#"{
  inputs.bb = { url = "path:@BB@"; flake = false; };
  outputs = { self, bb }: let
    system = "x86_64-linux";
    sh = name: cmd: derivation { inherit name system; builder = "${bb}/bin/busybox"; args = [ "sh" "-c" cmd ]; PATH = "${bb}/bin"; };
  in {
    packages.${system}.default = sh "shout" ''
      busybox mkdir -p $out/bin
      printf '#!/bin/sh\nread x; echo "$x!!"\n' > $out/bin/shout
      busybox chmod +x $out/bin/shout
    '';
  };
}
"#;

#[test]
fn nix_node_with_a_project_local_flake() {
    let bb = std::env::var("XIN_BOOTSTRAP").unwrap_or_default();
    if !bb.starts_with("/nix/store/")
        || !xin_sandbox::nix::available()
        || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
    {
        eprintln!("skipped: needs Nix");
        return;
    }
    if !scoped("nix_node_with_a_project_local_flake") {
        return;
    }
    let p = project();
    let flake = p.root.join("tools/shout");
    fs::create_dir_all(&flake).unwrap();
    let bb_dir = Path::new(&bb).parent().unwrap().parent().unwrap();
    fs::write(
        flake.join("flake.nix"),
        TEST_FLAKE.replace("@BB@", bb_dir.to_str().unwrap()),
    )
    .unwrap();
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
        ])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let g = r#"{"xin": 1, "nodes": {
      "base": {"kind": "ingest", "drv": {"path": "base"}},
      "tools/shout": {"kind": "nix", "drv": {"flake": "./tools/shout"}},
      "loud": {"kind": "build", "drv": {"base": "base", "inputs": {"shout": "tools/shout"}, "path": ["shout"], "script": "echo hey | shout > f"}}
    }}"#;
    let e = p.eval(g, &[]);
    assert!(
        matches!(
            status(&e, "tools/shout"),
            Status::Resolved {
                how: How::Resolved,
                ..
            }
        ),
        "{:?}",
        status(&e, "tools/shout")
    );
    assert_eq!(p.result("loud", "f"), "hey!!\n");

    // Pinned in the project's lock file, keyed by the reference as written.
    let lock = LockFile::load(&p.root.join("xin.lock")).unwrap();
    let (_, entry) = lock.entries().next().unwrap();
    assert!(entry.used_by.contains("tools/shout"));
    assert!(
        fs::read_to_string(p.root.join("xin.lock"))
            .unwrap()
            .contains(r#""flake": "./tools/shout""#)
    );

    let e = p.eval(g, &[]);
    assert!(matches!(
        status(&e, "tools/shout"),
        Status::Resolved {
            how: How::Unchanged,
            ..
        }
    ));
    assert_eq!(kind(status(&e, "loud")), "cached");
}

#[test]
fn flake_expressions_with_inputs() {
    // D-87: a flake node's expression gets store objects as `inputs`, next to the flake.
    let bb = std::env::var("XIN_BOOTSTRAP").unwrap_or_default();
    if !bb.starts_with("/nix/store/")
        || !xin_sandbox::nix::available()
        || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
    {
        eprintln!("skipped: needs Nix");
        return;
    }
    if !scoped("flake_expressions_with_inputs") {
        return;
    }
    let p = project();
    let flake = p.root.join("tools/shout");
    fs::create_dir_all(&flake).unwrap();
    let bb_dir = Path::new(&bb).parent().unwrap().parent().unwrap();
    fs::write(
        flake.join("flake.nix"),
        TEST_FLAKE.replace("@BB@", bb_dir.to_str().unwrap()),
    )
    .unwrap();
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
        ])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    fs::create_dir_all(p.root.join("data/src")).unwrap();
    fs::write(p.root.join("data/src/value.txt"), "hello").unwrap();
    let graph = |inputs: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "src": {{"kind": "ingest", "drv": {{"path": "data/src"}}}},
              "t": {{"kind": "nix", "drv": {{"flake": "./tools/shout", {inputs}
                     "expr": "pkgs: builtins.toFile \"t\" (builtins.readFile \"${{inputs.src}}/value.txt\" + (if pkgs ? default then \" and the flake\" else \"\"))"}}}},
              "use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"t": "t"}}, "script": "cat $in_t > f"}}}}
            }}}}"#
        )
    };
    let with = graph(r#""inputs": {"src": "src"},"#);
    let e = p.eval(&with, &[]);
    assert!(
        matches!(
            status(&e, "t"),
            Status::Resolved {
                how: How::Resolved,
                ..
            }
        ),
        "{:?}",
        status(&e, "t")
    );
    assert_eq!(p.result("use", "f"), "hello and the flake");
    let lock = fs::read_to_string(p.root.join("xin.lock")).unwrap();
    assert!(
        lock.contains(r#""flake": "./tools/shout""#) && lock.contains(r#""inputs""#),
        "{lock}"
    );

    // Unchanged: from the lock. New content in an input: a new key, evaluated again.
    let e = p.eval(&with, &[]);
    assert!(
        matches!(
            status(&e, "t"),
            Status::Resolved {
                how: How::Unchanged,
                ..
            }
        ),
        "{:?}",
        status(&e, "t")
    );
    fs::write(p.root.join("data/src/value.txt"), "bye").unwrap();
    let e = p.eval(&with, &[]);
    assert!(
        matches!(
            status(&e, "t"),
            Status::Resolved {
                how: How::Resolved,
                ..
            }
        ),
        "{:?}",
        status(&e, "t")
    );
    assert_eq!(p.result("use", "f"), "bye and the flake");

    // Without the input, the expression has no `inputs.src`.
    let e = p.eval(&graph(""), &[]);
    let Status::Failed { why, .. } = status(&e, "t") else {
        panic!("{:?}", status(&e, "t"))
    };
    assert!(why.contains("src"), "{why}");
}

/// The job entry of `id` in snapshot `snap`.
fn snap_job(
    p: &Project,
    snap: &xin_store::Snap,
    id: &str,
) -> std::collections::BTreeMap<String, Value> {
    let Value::Object(m) = p.store.snapshot(snap).unwrap() else {
        panic!()
    };
    let Some(Value::Object(jobs)) = m.get("jobs") else {
        panic!()
    };
    match jobs.get(id) {
        Some(Value::Object(j)) => j.clone(),
        other => panic!("{id}: {other:?}"),
    }
}

#[test]
fn every_build_is_a_snapshot() {
    if !scoped("every_build_is_a_snapshot") {
        return;
    }
    let p = project();
    let data = p.root.join("data/samples.txt");
    fs::write(&data, "a\nb\n").unwrap();
    let file = p.root.join("upstream.txt");
    fs::write(&file, "from upstream\n").unwrap();
    let graph = PIPELINE.replace(
        r#""raw": {"kind": "ingest", "drv": {"path": "data/samples.txt"}},"#,
        &format!(
            r#""raw": {{"kind": "ingest", "drv": {{"path": "data/samples.txt"}}}},
               "dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},"#,
            file.display()
        ),
    );
    p.eval(&graph, &[]);
    let failing = graph.replace("wc -l < $in_data > n", "wc -l < $in_data > n; exit 7");
    p.eval(&failing, &[]);
    p.eval(&graph, &["count"]);

    let h = p.store.history().unwrap();
    assert_eq!(h.len(), 3);
    assert_eq!(p.store.head().unwrap(), Some(h[2].snap));
    let [s1, s2, s3] = [h[0].snap, h[1].snap, h[2].snap];
    let Value::Object(m3) = p.store.snapshot(&s3).unwrap() else {
        panic!()
    };
    assert_eq!(m3["parent"], Value::id(s2));
    assert_eq!(m3["targets"], Value::Array(vec![Value::str("count")]));
    assert_eq!(m3["finished"], Value::Bool(true));

    // Written when the graph arrives (D-53): until its result is, it has no jobs. It keeps the
    // files the graph was made from (D-66); one that is gone is `null`.
    fs::write(p.root.join("main.py"), "print('hi')\n").unwrap();
    let (s4, _) = snapshot::begin(
        &p.store,
        &snapshot::SnapshotInput {
            graph: graph.as_bytes(),
            lock_before: None,
            targets: &[],
            root: &p.root,
            sources: &["main.py".into(), "gone.py".into()],
            leaves: None,
            ephemeral: &[],
        },
    )
    .unwrap();
    assert_eq!(p.store.head().unwrap(), Some(s4));
    let Value::Object(m4) = p.store.snapshot(&s4).unwrap() else {
        panic!()
    };
    assert_eq!(
        (m4["finished"].clone(), m4["jobs"].clone()),
        (Value::Bool(false), Value::object::<&str>([]))
    );
    let Value::Object(src) = &m4["sources"] else {
        panic!("no sources: {m4:?}")
    };
    assert_eq!(src["gone.py"], Value::Null);
    let Value::Str(oh) = &src["main.py"] else {
        panic!()
    };
    let oh: xin_store::Oh = oh.parse().unwrap();
    assert_eq!(
        fs::read_to_string(p.store.object_path(&oh)).unwrap(),
        "print('hi')\n"
    );
    // GC keeps them, as it keeps the graph.
    p.store.gc(&Default::default()).unwrap();
    assert!(p.store.object_path(&oh).exists());
    // Results come from the last finished snapshot.
    let latest = xin_graph::locations::latest_results(&p.store).unwrap();
    assert!(latest.contains_key("count"));

    // The failed run is on record with its IH (for `xin job log count`).
    let failed = snap_job(&p, &s2, "count");
    assert_eq!(failed["state"], Value::str("failed"));
    assert!(matches!(&failed["ih"], Value::Str(s) if s.starts_with("ih_")));
    assert_eq!(snap_job(&p, &s2, "report")["state"], Value::str("skipped"));
    // Same recipe as the first run: a cache hit with the same outputs.
    assert_eq!(snap_job(&p, &s3, "count")["state"], Value::str("cached"));
    assert_eq!(
        snap_job(&p, &s3, "count")["outputs"],
        snap_job(&p, &s1, "count")["outputs"]
    );
    // The fetch was pinned in the first run: the lock changed in s1, not after.
    let Value::Object(m1) = p.store.snapshot(&s1).unwrap() else {
        panic!()
    };
    assert_eq!(m1["config_before"], Value::Null);
    assert!(matches!(&m1["config_after"], Value::Str(s) if s.starts_with("oh_")));
    let Value::Object(m2) = p.store.snapshot(&s2).unwrap() else {
        panic!()
    };
    assert_eq!(m2["config_before"], m2["config_after"]);
    assert_eq!(snap_job(&p, &s1, "dl")["state"], Value::str("fetched"));
    assert_eq!(
        fs::read_to_string(p.root.join(RESULTS_DIR).join("dl")).unwrap(),
        "from upstream\n"
    );
}

#[test]
fn nodes_fall_through_to_attached_stores() {
    if !scoped("nodes_fall_through_to_attached_stores") {
        return;
    }
    // The lab builds into a shared store, with a fetched file.
    let mut lab = project();
    lab.store = Store::init(
        &lab.root.join("lab-store"),
        InitOptions {
            shared: true,
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(lab.root.join("data/samples.txt"), "a\nb\n").unwrap();
    let upstream = lab.root.join("upstream.txt");
    fs::write(&upstream, "from upstream\n").unwrap();
    let graph = PIPELINE.replace(
        r#""raw": {"kind": "ingest", "drv": {"path": "data/samples.txt"}},"#,
        &format!(
            r#""raw": {{"kind": "ingest", "drv": {{"path": "data/samples.txt"}}}},
               "dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},"#,
            upstream.display()
        ),
    );
    let e = lab.eval(&graph, &[]);
    assert_eq!(
        (kind(status(&e, "count")), kind(status(&e, "report"))),
        ("built", "built")
    );

    // A project with the same data and lock attaches the lab's store: nothing is built,
    // copied or downloaded.
    let mut p = project();
    fs::write(p.root.join("data/samples.txt"), "a\nb\n").unwrap();
    fs::copy(lab.root.join("xin.lock"), p.root.join("xin.lock")).unwrap();
    p.attached = vec![("lab".into(), Store::open(lab.store.root(), None).unwrap())];
    let e = p.eval(&graph, &[]);
    for id in ["count", "report"] {
        assert!(
            matches!(status(&e, id), Status::Cached { from: Some(s), .. } if s == "lab"),
            "{id}: {:?}",
            status(&e, id)
        );
    }
    assert!(
        matches!(status(&e, "raw"), Status::Ingested { how: Ingested::Glued { from }, .. } if from == "lab")
    );
    assert!(matches!(status(&e, "dl"), Status::Fetched { from: Some(s), .. } if s == "lab"));
    assert_eq!(p.result("report", "report.txt"), "lines: 2\n");
    assert_eq!(
        fs::read_to_string(p.root.join(RESULTS_DIR).join("dl")).unwrap(),
        "from upstream\n"
    );
    let Status::Cached { outputs, .. } = status(&e, "count") else {
        unreachable!()
    };
    let count_out = outputs["out"];
    assert!(p.store.is_glue(&count_out));
    // Glued: count, report, the data, the fetched file and the base environment.
    assert_eq!(
        p.store
            .refresh_root_in(&p.attached[0].1, &p.root, &Default::default())
            .unwrap(),
        5
    );
    // A second run asks the lab again (the claim lives there); the stubs are reused, and
    // the ingest's stat cache answers.
    let e = p.eval(&graph, &[]);
    assert_eq!(kind(status(&e, "raw")), "ingest-cached");
    assert!(
        matches!(status(&e, "count"), Status::Cached { from: Some(_), outputs, .. } if outputs["out"] == count_out)
    );

    // The lab forgets its history; its GC keeps what the project uses.
    fs::remove_dir_all(lab.store.root().join("refs/history")).unwrap();
    fs::remove_file(lab.store.root().join("refs/HEAD")).unwrap();
    lab.store.gc(&xin_store::GcOptions::default()).unwrap();
    assert!(lab.store.has_object(&count_out));

    // Without the project's root it is still in use: the project's process has it open
    // (temp roots). Once that process is gone, it is collected, and the project builds
    // it itself.
    assert!(
        lab.store
            .remove_project_root(&p.store.header().store_id)
            .unwrap()
    );
    let r = lab.store.gc(&xin_store::GcOptions::default()).unwrap();
    assert!(r.deleted.iter().all(|(o, _)| *o != count_out) && r.temp_roots >= 2);
    p.attached.clear();
    let r = lab.store.gc(&xin_store::GcOptions::default()).unwrap();
    assert!(r.deleted.iter().any(|(o, _)| *o == count_out));
    p.attached = vec![("lab".into(), Store::open(lab.store.root(), None).unwrap())];
    let e = p.eval(&graph, &[]);
    assert_eq!(
        (kind(status(&e, "count")), kind(status(&e, "report"))),
        ("built", "built")
    );
    // The lab's GC collected its ingested data too, whose source is unchanged (D-143): the
    // project ingests it again.
    assert_eq!(
        (kind(status(&e, "raw")), kind(status(&e, "dl"))),
        ("ingested", "fetched")
    );
    assert!(matches!(
        status(&e, "dl"),
        Status::Fetched { from: None, .. }
    ));
    assert_eq!(p.result("report", "report.txt"), "lines: 2\n");
}

#[test]
fn builds_are_placed_into_attached_stores() {
    if !scoped("builds_are_placed_into_attached_stores") {
        return;
    }
    let mut p = project();
    fs::write(p.root.join("data/samples.txt"), "a\nb\n").unwrap();
    let lab_dir = p._tmp.path().join("lab-store");
    Store::init(
        &lab_dir,
        InitOptions {
            shared: true,
            ..Default::default()
        },
    )
    .unwrap();
    // `count` goes to the lab; its output names its input (a reference), which is only
    // in the project store until then.
    let graph = PIPELINE
        .replace(
            r#""count": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"data": "raw"}, "script": "wc -l < $in_data > n"}},"#,
            r#""count": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"data": "raw"}, "script": "wc -l < $in_data > n; echo $in_data > data"},
                         "meta": {"store": "lab"}},"#,
        )
        .replace(r#""xin": 1,"#, &format!(r#""xin": 1, "stores": [{{"name": "lab", "path": "{}"}}],"#, lab_dir.display()));
    // The CLI opens the declared stores (`Graph::open_stores`).
    let g = xin_graph::parse(&graph).unwrap();
    assert_eq!(g.open_stores(&p.root, &p.store).unwrap()[0].0, "lab");

    // A declared store that isn't open: the node fails.
    let e = p.eval(&graph, &[]);
    assert!(
        matches!(status(&e, "count"), Status::Failed { why, .. } if why.contains("store lab")),
        "{:?}",
        status(&e, "count")
    );

    p.attached = vec![("lab".into(), Store::open(&lab_dir, None).unwrap())];
    let e = p.eval(&graph, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    let Status::Built {
        ih, outputs, into, ..
    } = status(&e, "count")
    else {
        panic!("{:?}", status(&e, "count"))
    };
    assert_eq!(into.as_deref(), Some("lab"));
    let (ih, count_out) = (*ih, outputs["out"]);
    let lab = &p.attached[0].1;
    // In the lab: the object, what it references, the claim and the recipe.
    assert!(lab.has_object(&count_out));
    let [data] = lab.refs(&count_out).unwrap()[..] else {
        panic!()
    };
    assert!(lab.has_object(&data));
    assert_eq!(lab.lookup(&ih).unwrap().unwrap().outputs, outputs.clone());
    assert!(
        lab.root()
            .join("d")
            .join(format!("{}.json", ih.digest.sharded_path()))
            .exists()
    );
    // In the project: stubs, the execution record and logs; no claim of its own.
    assert!(p.store.is_glue(&count_out) && p.store.available(&count_out));
    assert!(p.store.lookup(&ih).unwrap().is_none());
    assert_eq!(p.result("report", "report.txt"), "lines: 2\n");
    assert_eq!(
        kind(status(&e, "report")),
        "built",
        "not placed: built into the project store"
    );

    // Next time it's found in the lab.
    let e = p.eval(&graph, &[]);
    assert!(matches!(status(&e, "count"), Status::Cached { from: Some(s), .. } if s == "lab"));

    // A failed placed build is kept in the project store, for `xin job enter`.
    let failing = graph.replace("echo $in_data > data", "echo $in_data > data; exit 3");
    let e = p.eval(&failing, &[]);
    let Status::Failed { kept: Some(k), .. } = status(&e, "count") else {
        panic!("{:?}", status(&e, "count"))
    };
    assert!(p.store.root().join(k).join("out/n").exists());
}

#[test]
fn locations_are_verified_and_made_so() {
    if !scoped("locations_are_verified_and_made_so") {
        return;
    }
    use xin_graph::locations::{locations, make_it_so, wanted_in};
    let mut p = project();
    fs::write(p.root.join("data/samples.txt"), "a\nb\n").unwrap();
    let lab_dir = p._tmp.path().join("lab-store");
    Store::init(
        &lab_dir,
        InitOptions {
            shared: true,
            ..Default::default()
        },
    )
    .unwrap();
    let with_lab = PIPELINE.replace(
        r#""xin": 1,"#,
        &format!(
            r#""xin": 1, "stores": [{{"name": "lab", "path": "{}"}}],"#,
            lab_dir.display()
        ),
    );
    let count_in = |store: &str| {
        with_lab.replace(
            r#""count": {"kind": "build", "drv": {"base": "tools/base", "inputs": {"data": "raw"}, "script": "wc -l < $in_data > n"}},"#,
            &format!(r#""count": {{"kind": "build", "drv": {{"base": "tools/base", "inputs": {{"data": "raw"}}, "script": "wc -l < $in_data > n"}}, "meta": {{"store": "{store}"}}}},"#),
        )
    };
    let g = parse(&with_lab).unwrap();
    p.attached = g.open_stores(&p.root, &p.store).unwrap();
    p.eval(&with_lab, &[]);
    let lab = || &p.attached[0].1;
    let where_ = |g: &xin_graph::Graph, job: &str| {
        locations(&p.store, &p.attached, g)
            .unwrap()
            .into_iter()
            .find(|l| l.job == job)
            .unwrap()
    };
    assert!(
        locations(&p.store, &p.attached, &g)
            .unwrap()
            .iter()
            .all(|l| l.placed()),
        "built where wanted"
    );

    // The graph now wants `count` in the lab: misplaced until made so.
    let g = parse(&count_in("lab")).unwrap();
    let l = where_(&g, "count");
    assert!(!l.placed());
    assert_eq!(
        (l.holders.clone(), l.claimed.clone()),
        (vec![None], vec![None])
    );
    let out = l.outputs["out"];

    // Copy up: the lab holds and claims it, logged; the project keeps its copy (no --remove),
    // and its root in the lab keeps the lab's copy alive.
    let done = make_it_so(&p.store, &p.attached, &g, false).unwrap();
    assert!(
        matches!(&done.placed[..], [(j, Status::Placed { from: None, into: Some(s), .. })] if j == "count" && s == "lab")
    );
    let l = where_(&g, "count");
    assert!(l.placed() && lab().has_object(&out) && p.store.has_object(&out));
    assert_eq!(l.extra(), [&None]);
    assert!(wanted_in(&p.store, &g, "lab").unwrap().contains(&out));
    let copies: Vec<_> = p
        .store
        .exec_records(&l.ih)
        .unwrap()
        .into_iter()
        .filter(
            |(_, r)| matches!(r, Value::Object(m) if m.get("kind") == Some(&Value::str("copy"))),
        )
        .collect();
    assert_eq!(copies.len(), 1, "the copy is logged in the project store");
    assert!(
        !lab().exec_records(&l.ih).unwrap().is_empty(),
        "and in the lab"
    );
    // Recorded like a build: the CLI writes a snapshot of `done.placed` (state `placed`).
    let Value::Object(entry) = snapshot::job_entry(&done.placed[0].1) else {
        panic!()
    };
    assert_eq!(
        (&entry["state"], &entry["store"]),
        (&Value::str("placed"), &Value::str("lab"))
    );

    // --remove: nothing to copy, but the project's own copy becomes a stub.
    let done = make_it_so(&p.store, &p.attached, &g, true).unwrap();
    assert!(done.placed.is_empty());
    assert_eq!(done.unglued_local, 1);
    assert!(p.store.is_glue(&out) && p.store.available(&out));
    let e = p.eval(&count_in("lab"), &[]);
    assert_eq!(kind(status(&e, "count")), "cached");
    assert_eq!(p.result("report", "report.txt"), "lines: 2\n");

    // Back down, removing it from the lab: no one else needs it there.
    let g = parse(&count_in("x")).unwrap_err();
    assert!(g.to_string().contains("no store \"x\""));
    let g = parse(&with_lab).unwrap();
    assert!(!where_(&g, "count").placed());
    let done = make_it_so(&p.store, &p.attached, &g, true).unwrap();
    assert!(
        matches!(&done.placed[..], [(_, Status::Placed { from: Some(s), into: None, .. })] if s == "lab")
    );
    assert!(p.store.has_object(&out) && !p.store.is_glue(&out));
    let [(Some(name), Ok(r))] = &done.removed[..] else {
        panic!("{:?}", done.removed)
    };
    assert_eq!(name, "lab");
    assert_eq!(r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(), [out]);
    assert!(!lab().has_object(&out));
    assert!(where_(&g, "count").placed() && where_(&g, "count").extra().is_empty());
}

/// Three jobs of `secs` seconds and a join, with `cpus` for the three.
fn sleepers(cpus: &str, secs: &str, tag: &str) -> String {
    let job = |i: u32| {
        format!(
            r#""s{i}": {{"kind": "build", "drv": {{"base": "base", "script": "sleep {secs}; nproc > n; echo {i} >> n # {tag}"}}, "meta": {{"resources": {{"cpus": {cpus}}}}}}}"#
        )
    };
    format!(
        r#"{{"xin": 1, "nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}}, {}, {}, {},
        "join": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"a": "s1", "b": "s2", "c": "s3"}}, "script": "cat $in_a/n $in_b/n $in_c/n > all"}}}}}}}}"#,
        job(1),
        job(2),
        job(3)
    )
}

#[test]
fn independent_jobs_run_in_parallel() {
    if !scoped("independent_jobs_run_in_parallel") {
        return;
    }
    let budget = Budget::detect().limited(Some(3), None);
    if budget.cpus.len() < 3 {
        eprintln!("needs 3 CPUs: skipped");
        return;
    }
    let p = project();
    let run = |graph: &str| {
        let g = parse(graph).unwrap();
        let cx = Context {
            store: &p.store,
            sup: &p.sup,
            root: &p.root,
            lock: &p.root.join("xin.lock"),
            attached: &p.attached,
            remotes: &[],
            hosts: None,
            check: None,
            load: None,
            interrupt: None,
            drain: None,
            exit: None,
            plan: None,
            impure: None,
            workers: None,
        };
        let t = std::time::Instant::now();
        let mut finished = vec![];
        let e = evaluate_with(&cx, &g, &[], budget.clone(), &mut |id, _| {
            finished.push(id.to_owned())
        })
        .unwrap();
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(finished.last().map(String::as_str), Some("join"));
        assert_eq!(
            e.nodes.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["base", "s1", "s2", "s3", "join"],
            "in graph order"
        );
        (t.elapsed(), e)
    };
    // One CPU each: the three overlap, on different CPUs. By their records: how long it takes in
    // all depends on what else runs on the machine.
    let (_, e) = run(&sleepers("1", "1", "a"));
    let mut cpus = vec![];
    let (mut last_start, mut first_end) = (i64::MIN, i64::MAX);
    for j in ["s1", "s2", "s3"] {
        let Status::Built { ih, .. } = status(&e, j) else {
            panic!()
        };
        let recs = p.store.exec_records(ih).unwrap();
        let Value::Object(r) = &recs[0].1 else {
            panic!()
        };
        let Value::Object(res) = &r["resources"] else {
            panic!()
        };
        let Value::Object(req) = &res["requested"] else {
            panic!()
        };
        cpus.push(req["cpus"].clone());
        let (Value::Int(start), Value::Int(wall)) = (&r["start_ms"], &r["wall_ms"]) else {
            panic!()
        };
        last_start = last_start.max(*start);
        first_end = first_end.min(start + wall);
    }
    assert!(last_start < first_end, "{last_start} {first_end}");
    cpus.sort_by_key(|c| format!("{c:?}"));
    cpus.dedup();
    assert_eq!(cpus.len(), 3, "disjoint CPUs: {cpus:?}");
    // `exclusive`: one at a time, each seeing every CPU. (Shorter jobs: only a lower bound.)
    let (took, e) = run(&sleepers("\"exclusive\"", "0.3", "b"));
    assert!(
        took >= std::time::Duration::from_millis(900),
        "took {took:?}"
    );
    let Status::Built { outputs, .. } = status(&e, "join") else {
        panic!()
    };
    let all = p.store.object_path(&outputs["out"]).join("all");
    assert_eq!(fs::read_to_string(all).unwrap(), "3\n1\n3\n2\n3\n3\n");
    // A count beyond the budget fails that job only.
    let ok = parse(&sleepers("4", "1", "c")).unwrap();
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: None,
        interrupt: None,
        drain: None,
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let e = evaluate_with(&cx, &ok, &[], budget.clone(), &mut |_, _| {}).unwrap();
    assert!(
        matches!(status(&e, "s1"), Status::Failed { why, .. } if why.contains("requests 4 cpus, but only 3"))
    );
    assert!(matches!(status(&e, "join"), Status::Skipped { .. }));
    assert!(matches!(status(&e, "base"), Status::Ingested { .. }));
}

/// D-146, resolution spec O-6: a pinned fetch whose content isn't here comes from our remote
/// before upstream, which bitrots: here upstream is gone.
#[test]
fn a_pinned_fetch_comes_from_our_remote_before_upstream() {
    if !scoped("a_pinned_fetch_comes_from_our_remote_before_upstream") {
        return;
    }
    use std::sync::Arc;
    use xin_remote::{Remote, SecretKey, Server};
    let a = project();
    let upstream = a.root.join("upstream.txt");
    fs::write(&upstream, "from upstream\n").unwrap();
    let graph = format!(
        r#"{{"xin": 1, "nodes": {{
            "tools/base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
            "dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},
            "use": {{"kind": "build", "drv": {{"base": "tools/base", "inputs": {{"d": "dl"}}, "script": "cat $in_d > f"}}}}
        }}}}"#,
        upstream.display()
    );
    let e = a.eval(&graph, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    let key = SecretKey::generate("lab-1").unwrap();
    let public = key.public();
    let server = Arc::new(
        Server::bind(
            "127.0.0.1:0",
            Store::open(a.store.root(), None).unwrap(),
            key,
            2,
        )
        .unwrap(),
    );
    let url = format!("http://{}", server.addr().unwrap());
    let running = std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });

    // B has A's pin, and upstream is gone. `use` is a remote hit, so `dl`'s bytes aren't
    // needed: it is known on the remote (D-146).
    fs::remove_file(&upstream).unwrap();
    let mut b = project();
    fs::copy(a.root.join("xin.lock"), b.root.join("xin.lock")).unwrap();
    b.remotes.push(
        Remote::new("lab", &url, vec![public], &a.root.join("marks"))
            .with_lookup_timeout(std::time::Duration::from_secs(2)),
    );
    let e = b.eval(&graph, &["use"]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert!(
        matches!(status(&e, "dl"), Status::Known { from: Some(f), .. } if f == "lab"),
        "{:?}",
        status(&e, "dl")
    );
    assert_eq!(
        fs::read_to_string(b.root.join("results-adhoc/use/f")).unwrap(),
        "from upstream\n"
    );

    // `use` changes and must run: `dl`'s bytes come from the remote, not upstream (O-6).
    let changed = graph.replace("cat $in_d > f", "cat $in_d $in_d > f");
    let e = b.eval(&changed, &["use"]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(kind(status(&e, "use")), "built");
    assert!(
        matches!(status(&e, "dl"), Status::Cached { from: Some(f), .. } if f == "lab"),
        "{:?}",
        status(&e, "dl")
    );
    assert_eq!(
        fs::read_to_string(b.root.join("results-adhoc/use/f")).unwrap(),
        "from upstream\nfrom upstream\n"
    );

    // Here now, and known here: with the remote away too, what uses it still runs.
    let remotes = std::mem::take(&mut b.remotes);
    let e = b.eval(&graph.replace("cat $in_d > f", "cat $in_d > g"), &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(b.result("use", "g"), "from upstream\n");
    assert!(
        matches!(
            status(&e, "dl"),
            Status::Fetched {
                from: None,
                download: None,
                ..
            }
        ),
        "{:?}",
        status(&e, "dl")
    );
    b.remotes = remotes;

    // Named since (D-182): the remote has only the bare file, which is stored under the name.
    let mut d = project();
    fs::copy(a.root.join("xin.lock"), d.root.join("xin.lock")).unwrap();
    std::mem::swap(&mut d.remotes, &mut b.remotes);
    let named = graph
        .replace("upstream.txt\"", "upstream.txt\", \"name\": \"up.txt\"")
        .replace("\"d\": \"dl\"", "\"d\": \"dl:out/up.txt\"")
        .replace("cat $in_d > f", "echo ${in_d##*/} > f; cat $in_d >> f");
    let e = d.eval(&named, &["use"]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(
        fs::read_to_string(d.root.join("results-adhoc/use/f")).unwrap(),
        "up.txt\nfrom upstream\n"
    );

    // Without the remote, and upstream gone, the fetch fails.
    let mut c = project();
    fs::copy(a.root.join("xin.lock"), c.root.join("xin.lock")).unwrap();
    c.remotes.clear();
    let e = c.eval(&graph, &["use"]);
    assert_eq!(kind(status(&e, "dl")), "failed");
    server.stop();
    running.join().unwrap();
}

/// D-146: a pinned fetch whose bytes GC collected is known; it is downloaded again only when
/// a job that runs needs it (no remote here: from upstream, checked against its pin).
#[test]
fn a_collected_fetch_is_downloaded_again_only_when_needed() {
    if !scoped("a_collected_fetch_is_downloaded_again_only_when_needed") {
        return;
    }
    let p = project();
    let upstream = p.root.join("upstream.txt");
    fs::write(&upstream, "data\n").unwrap();
    let graph = format!(
        r#"{{"xin": 1, "nodes": {{
            "tools/base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
            "dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},
            "use": {{"kind": "build", "drv": {{"base": "tools/base", "inputs": {{"d": "dl"}}, "script": "cat $in_d > f"}}}}
        }}}}"#,
        upstream.display()
    );
    let e = p.eval(&graph, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    let Status::Fetched { oh, .. } = status(&e, "dl") else {
        panic!("{:?}", status(&e, "dl"))
    };
    let oh = *oh;
    assert!(p.store.trash(&oh).unwrap());

    // Nothing needs it: known, not downloaded.
    let e = p.eval(&graph, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(kind(status(&e, "dl")), "known");
    assert!(!p.store.available(&oh));

    // `use` must run: `dl` is downloaded again first.
    let changed = graph.replace("cat $in_d > f", "cat $in_d $in_d > f");
    let e = p.eval(&changed, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(kind(status(&e, "use")), "built");
    assert!(p.store.available(&oh));
    assert_eq!(p.result("use", "f"), "data\ndata\n");

    // Collected again, and upstream changed: the download isn't its pin, `use` fails.
    assert!(p.store.trash(&oh).unwrap());
    fs::write(&upstream, "other\n").unwrap();
    let e = p.eval(&graph.replace("cat $in_d > f", "cat $in_d > g"), &[]);
    let Status::Failed { why, .. } = status(&e, "use") else {
        panic!("{:?}", status(&e, "use"))
    };
    assert!(why.contains("its input dl had to run again"), "{why}");
}

#[test]
fn remote_hits_build_without_the_bytes() {
    if !scoped("remote_hits_build_without_the_bytes") {
        return;
    }
    use std::sync::Arc;
    use xin_remote::{Remote, SecretKey, Server};
    // A builds the pipeline and serves its store.
    let a = project();
    fs::write(a.root.join("data/samples.txt"), "a\nb\nc\n").unwrap();
    assert!(a.eval(PIPELINE, &[]).ok());
    let key = SecretKey::generate("lab-1").unwrap();
    let public = key.public();
    let server = Arc::new(
        Server::bind(
            "127.0.0.1:0",
            Store::open(a.store.root(), None).unwrap(),
            key,
            2,
        )
        .unwrap(),
    );
    let url = format!("http://{}", server.addr().unwrap());
    let running = std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let marks = a.root.join("marks");
    let client = |p: &mut Project| {
        fs::write(p.root.join("data/samples.txt"), "a\nb\nc\n").unwrap();
        let r = Remote::new("lab", &url, vec![public.clone()], &marks)
            .with_lookup_timeout(std::time::Duration::from_secs(2));
        p.remotes.push(r);
    };
    let out = |e: &Evaluation, id: &str| match status(e, id) {
        Status::Cached { outputs, .. }
        | Status::Known { outputs, .. }
        | Status::Built { outputs, .. } => outputs["out"],
        s => panic!("{id}: {s:?}"),
    };

    // B has the same inputs: both builds are remote hits. Only the end of the graph is
    // downloaded; `count` stays on the remote.
    let mut b = project();
    client(&mut b);
    let e = b.eval(PIPELINE, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert!(
        matches!(status(&e, "count"), Status::Known { from: Some(f), .. } if f == "lab"),
        "count: {:?}",
        status(&e, "count")
    );
    assert!(
        matches!(status(&e, "report"), Status::Cached { from: Some(f), .. } if f == "lab"),
        "report: {:?}",
        status(&e, "report")
    );
    assert_eq!(b.result("report", "report.txt"), "lines: 3\n");
    assert!(!b.store.available(&out(&e, "count")), "not needed here");
    assert!(!b.root.join(RESULTS_DIR).join("count").exists());
    assert_eq!(e.transfers["lab"].objects, 1);
    assert!(e.soft_misses.is_empty());

    // A changed report needs count's output to run: it is downloaded first.
    let changed = PIPELINE.replace("echo lines:", "echo n:");
    let e = b.eval(&changed, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(kind(status(&e, "count")), "cached");
    assert_eq!(kind(status(&e, "report")), "built");
    assert!(b.store.available(&out(&e, "count")));
    assert_eq!(b.result("report", "report.txt"), "n: 3\n");
    assert_eq!(e.transfers["lab"].objects, 1);

    // Named as a target, an intermediate result is downloaded too.
    let mut c = project();
    client(&mut c);
    let e = c.eval(PIPELINE, &["count"]);
    assert!(e.ok() && c.store.available(&out(&e, "count")));
    assert_eq!(
        fs::read_to_string(c.root.join("results-adhoc/count/n"))
            .unwrap()
            .trim(),
        "3"
    );

    // With the server gone, D builds everything itself, and says the remote was down. (Its
    // socket is closed: connections are refused at once, without waiting for the timeout.)
    server.stop();
    running.join().unwrap();
    drop(server);
    let mut d = project();
    client(&mut d);
    let e = d.eval(PIPELINE, &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(
        (kind(status(&e, "count")), kind(status(&e, "report"))),
        ("built", "built")
    );
    let m = &e.soft_misses["lab"];
    assert_eq!(m.jobs, ["count", "report"]);
    assert!(
        m.why.contains("marked down"),
        "the second wave doesn't ask: {}",
        m.why
    );
}

/// Versions handed over by the test, as `xin watch` hands over the graph file's changes.
struct Feed(std::sync::Mutex<std::sync::mpsc::Receiver<Version>>);

impl Watch for Feed {
    fn next(&mut self, stop: &std::sync::atomic::AtomicBool) -> Option<Version> {
        let rx = self.0.get_mut().unwrap();
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(v) => return Some(v),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    if !stop.load(std::sync::atomic::Ordering::Relaxed) => {}
                Err(_) => return None,
            }
        }
    }
}

fn watched(nodes: &str) -> String {
    format!(r#"{{"xin":1,"nodes":{{"base":{{"kind":"ingest","drv":{{"path":"base"}}}},{nodes}}}}}"#)
}

#[test]
fn a_new_version_keeps_what_is_unchanged_and_cancels_the_rest() {
    if !scoped("a_new_version_keeps_what_is_unchanged_and_cancels_the_rest") {
        return;
    }
    let budget = Budget::detect().limited(Some(3), None);
    if budget.cpus.len() < 3 {
        eprintln!("needs 3 CPUs: skipped");
        return;
    }
    let p = project();
    let keep = r#""keep":{"kind":"build","drv":{"base":"base","script":"sleep 2; echo k > k"}}"#;
    let slow = r#""slow":{"kind":"build","drv":{"base":"base","script":"sleep 60; echo s > s"}}"#;
    let quick = |v: &str| {
        format!(r#""quick":{{"kind":"build","drv":{{"base":"base","script":"echo {v} > q"}}}}"#)
    };
    let after = r#""after":{"kind":"build","drv":{"base":"base","inputs":{"k":"keep"},"script":"cat $in_k/k > a"}}"#;
    let v1 = parse(&watched(&[keep, slow, &quick("1")].join(","))).unwrap();
    let v2 = parse(&watched(&[keep, &quick("2"), after].join(","))).unwrap();
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: None,
        interrupt: None,
        drain: None,
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let (feed, versions) = std::sync::mpsc::channel();
    let (events, seen) = std::sync::mpsc::channel::<String>();
    let mut watch = Feed(std::sync::Mutex::new(versions));
    let mut done: Vec<(Option<xin_store::Snap>, Evaluation)> = vec![];
    let t = std::time::Instant::now();
    std::thread::scope(|s| {
        let evaluator = s.spawn(|| {
            let mut v1 = Version::new(v1, None);
            v1.snapshot = Some(Snap::new(xin_store::Digest::of(b"v1")));
            let ev = events.clone();
            evaluate_versions(
                &cx,
                v1,
                budget.clone(),
                Some(&mut watch),
                &mut |id, _| ev.send(id.to_owned()).unwrap(),
                &mut |_, _| {},
                &mut |v, e| {
                    done.push((v.snapshot, e));
                    events.send("#done".into()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
        });
        // `quick` is done; `keep` and `slow` run.
        while seen.recv().unwrap() != "quick" {}
        std::thread::sleep(std::time::Duration::from_millis(300));
        feed.send(Version::new(v2.clone(), None)).unwrap();
        // v1 superseded, then v2 done.
        let mut after_v2 = vec![];
        for _ in 0..2 {
            loop {
                let e = seen.recv().unwrap();
                if e == "#done" {
                    break;
                }
                after_v2.push(e);
            }
        }
        assert!(after_v2.contains(&"after".to_owned()), "{after_v2:?}");
        // The same again: everything carries over, nothing is evaluated.
        feed.send(Version::new(v2.clone(), None)).unwrap();
        assert_eq!(seen.recv().unwrap(), "#done");
        // The same, but `base`'s source changed (as the watcher says): evaluated anew.
        let mut v4 = Version::new(v2.clone(), None);
        v4.changed = ["base".to_owned()].into();
        feed.send(v4).unwrap();
        let mut again: Vec<String> = seen.iter().take_while(|e| e != "#done").collect();
        again.sort();
        assert_eq!(again, ["after", "base", "keep", "quick"]);
        drop(feed);
        evaluator.join().unwrap();
    });
    assert!(
        t.elapsed() < std::time::Duration::from_secs(30),
        "slow was cancelled: {:?}",
        t.elapsed()
    );
    assert_eq!(
        done.len(),
        4,
        "{:?}",
        done.iter().map(|(_, e)| &e.nodes).collect::<Vec<_>>()
    );

    // The first version: superseded, `slow` cancelled, `keep` handed over.
    let (snap, e1) = &done[0];
    assert!(e1.superseded && snap.is_some());
    assert_eq!(e1.cancelled, ["slow"]);
    assert!(matches!(
        status(e1, "keep"),
        Status::Superseded { ih: Some(_) }
    ));
    assert_eq!(kind(status(e1, "quick")), "built");
    // `slow` was killed: its record says so, and names the snapshot it was started for.
    let Status::Superseded { ih: Some(slow_ih) } = status(e1, "slow") else {
        panic!()
    };
    let recs = p.store.exec_records(slow_ih).unwrap();
    let Value::Object(r) = &recs[0].1 else {
        panic!()
    };
    assert_eq!(
        (r["status"].clone(), r["snapshot"].clone()),
        (Value::str("cancelled"), Value::id(snap.unwrap()))
    );

    // The second: `keep` finished into it (built once), the rest new or carried.
    let e2 = &done[1].1;
    assert!(!e2.superseded && e2.ok(), "{:?}", e2.nodes);
    assert_eq!(
        kinds(e2),
        v(&[
            ("base", "ingest-cached"),
            ("keep", "built"),
            ("after", "built"),
            ("quick", "built")
        ])
    );
    let Status::Built { ih, .. } = status(e2, "keep") else {
        panic!()
    };
    assert_eq!(p.store.exec_records(ih).unwrap().len(), 1, "keep ran once");

    // The third, unchanged: everything carried over, nothing run.
    let e3 = &done[2].1;
    assert_eq!(
        kinds(e3),
        v(&[
            ("base", "ingest-cached"),
            ("keep", "cached"),
            ("after", "cached"),
            ("quick", "cached")
        ])
    );
    assert_eq!(kinds(e3), kinds(&done[3].1));
}

#[test]
fn trace_reruns_a_cached_job_once() {
    if !scoped("trace_reruns_a_cached_job_once") {
        return;
    }
    let p = project();
    fs::write(p.root.join("data/samples.txt"), "a\nb\n").unwrap();
    let e = p.eval(PIPELINE, &[]);
    assert_eq!(kind(status(&e, "count")), "built");

    // meta.trace on a job that is in the store: it runs once more, traced (D-57), and
    // its dependents stay cached (same output).
    let traced = PIPELINE.replace(
        r#""script": "wc -l < $in_data > n"}"#,
        r#""script": "wc -l < $in_data > n"}, "meta": {"trace": true}"#,
    );
    assert_ne!(traced, PIPELINE);
    let e = p.eval(&traced, &[]);
    assert_eq!(
        (kind(status(&e, "count")), kind(status(&e, "report"))),
        ("built", "cached")
    );
    let Status::Built { ih, .. } = status(&e, "count") else {
        panic!()
    };
    let recs = p.store.exec_records(ih).unwrap();
    let accessed: Vec<bool> = recs
        .iter()
        .map(|(_, r)| matches!(r, Value::Object(m) if matches!(m["accessed"], Value::Object(_))))
        .collect();
    assert_eq!(accessed.iter().filter(|a| **a).count(), 1, "{recs:?}");

    // Traced once is enough.
    let e = p.eval(&traced, &[]);
    assert_eq!(kind(status(&e, "count")), "cached");
}

/// An HTTP server on the host's loopback answering every request with what `body` holds.
fn serve(body: std::sync::Arc<std::sync::Mutex<String>>) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { return };
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf);
            let b = body.lock().unwrap().clone();
            let _ = write!(
                c,
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{b}",
                b.len()
            );
        }
    });
    port
}

/// An HTTP server on the host's loopback that answers each request after a while, and counts
/// the most requests it had open at once.
fn serve_slowly() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (open, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let most2 = most.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { return };
            let (open, most) = (open.clone(), most2.clone());
            std::thread::spawn(move || {
                most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
                std::thread::sleep(std::time::Duration::from_millis(300));
                open.fetch_sub(1, Ordering::SeqCst);
                let _ = write!(c, "HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nhi\n");
            });
        }
    });
    (port, most)
}

/// A netbuild that names its server waits for that server's fetches and netbuilds, as a fetch
/// does: one at a time, or as many as `fetch.hosts` allows (D-121).
#[test]
fn netbuilds_take_turns_at_their_server() {
    if !scoped("netbuilds_take_turns_at_their_server") {
        return;
    }
    for (fetch, want) in [
        ("", 1),
        (
            r#""fetch": {"hosts": {"127.0.0.1": {"concurrent": 2}}},"#,
            2,
        ),
    ] {
        let p = project();
        let (port, most) = serve_slowly();
        let nodes: Vec<String> = (0..4)
            .map(|i| {
                format!(
                    r#""get{i}": {{"kind": "netbuild", "drv": {{"base": "tools/base", "script": "wget -q -O got http://127.0.0.1:{port}/{i}"}}, "meta": {{"hosts": ["127.0.0.1"]}}}}"#
                )
            })
            .collect();
        let graph = format!(
            r#"{{"xin": 1, {fetch} "nodes": {{
              "tools/base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              {}
            }}}}"#,
            nodes.join(",\n")
        );
        let e = p.eval(&graph, &[]);
        for i in 0..4 {
            assert_eq!(kind(status(&e, &format!("get{i}"))), "built");
        }
        assert_eq!(
            most.load(std::sync::atomic::Ordering::SeqCst),
            want,
            "{fetch}"
        );
    }
}

#[test]
fn netbuilds_are_pinned_by_their_output() {
    // D-83: user code with network, identified by its output; the lock pins it per recipe.
    if !scoped("netbuilds_are_pinned_by_their_output") {
        return;
    }
    let p = project();
    let upstream = std::sync::Arc::new(std::sync::Mutex::new("v1".to_owned()));
    let port = serve(upstream.clone());
    let graph = |script: &str, oh: Option<&str>| {
        let oh = oh.map_or(String::new(), |o| format!(r#", "oh": "{o}""#));
        format!(
            r#"{{"xin": 1, "nodes": {{
              "tools/base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "resolve": {{"kind": "netbuild", "drv": {{"base": "tools/base", "script": "wget -q -O got http://127.0.0.1:{port}/ {script}"{oh}}}}},
              "use": {{"kind": "build", "drv": {{"base": "tools/base", "inputs": {{"r": "resolve"}}, "script": "cat $in_r/got > used"}}}}
            }}}}"#
        )
    };

    let e = p.eval(&graph("", None), &[]);
    assert_eq!(
        kinds(&e),
        v(&[
            ("tools/base", "ingested"),
            ("resolve", "built"),
            ("use", "built")
        ])
    );
    assert_eq!(p.result("use", "used"), "v1");
    let Status::Built { ih, outputs, .. } = status(&e, "resolve") else {
        panic!()
    };
    let oh = outputs["out"];
    assert_eq!(*ih, xin_sandbox::JobKind::Netbuild.ih(&oh));
    let lock = fs::read_to_string(p.root.join("xin.lock")).unwrap();
    assert!(
        lock.contains("\"netbuild\"") && lock.contains(&oh.to_string()),
        "{lock}"
    );
    // The recipe is still at hand, for `xin job enter`.
    assert!(xin_sandbox::stored_job(&p.store, ih).unwrap().kind == xin_sandbox::JobKind::Netbuild);

    // Pinned and present: not run again, whatever upstream says now.
    *upstream.lock().unwrap() = "v2".into();
    let e = p.eval(&graph("", None), &[]);
    assert_eq!(
        (kind(status(&e, "resolve")), kind(status(&e, "use"))),
        ("cached", "cached")
    );

    // Another recipe is a new resolution; the same answer changes nothing downstream.
    *upstream.lock().unwrap() = "v1".into();
    let e = p.eval(&graph("# reworded", None), &[]);
    assert_eq!(
        (kind(status(&e, "resolve")), kind(status(&e, "use"))),
        ("built", "cached")
    );

    // Upstream changed under a pin whose result is gone: a mismatch, which names the way out.
    let other = Oh::new(xin_store::Digest::of(b"other"));
    let lock = fs::read_to_string(p.root.join("xin.lock")).unwrap();
    fs::write(
        p.root.join("xin.lock"),
        lock.replace(&oh.to_string(), &other.to_string()),
    )
    .unwrap();
    let e = p.eval(&graph("", None), &[]);
    let Status::Failed { why, .. } = status(&e, "resolve") else {
        panic!("{:?}", status(&e, "resolve"))
    };
    assert!(
        why.contains("not the expected one") && why.contains("xin lock update 'resolve'"),
        "{why}"
    );
    assert_eq!(kind(status(&e, "use")), "skipped");

    // The output written into the graph: a cache hit for any recipe that names it.
    let e = p.eval(&graph("# third", Some(&oh.to_string())), &[]);
    assert_eq!(
        (kind(status(&e, "resolve")), kind(status(&e, "use"))),
        ("cached", "cached")
    );
}

#[test]
fn nix_expressions_over_store_objects() {
    // D-84: a plain expression, evaluated purely, with xin objects and Nix paths as inputs.
    if !xin_sandbox::nix::available() || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some() {
        eprintln!("skipped: needs Nix");
        return;
    }
    if !scoped("nix_expressions_over_store_objects") {
        return;
    }
    let p = project();
    fs::create_dir_all(p.root.join("data/ws")).unwrap();
    fs::write(p.root.join("data/ws/value.txt"), "hello").unwrap();
    let graph = |b_expr: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "ws": {{"kind": "ingest", "drv": {{"path": "data/ws"}}}},
              "a": {{"kind": "nix", "drv": {{"inputs": {{"ws": "ws"}},
                     "expr": "{{ ws, system }}: builtins.toFile \"a\" (builtins.readFile \"${{ws}}/value.txt\" + \" from \" + system)"}}}},
              "b": {{"kind": "nix", "drv": {{"inputs": {{"a": "a"}}, "expr": "{b_expr}"}}}},
              "use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"b": "b"}}, "script": "cat $in_b > f"}}}}
            }}}}"#
        )
    };
    let b = r#"{ a, ... }: builtins.toFile \"b\" (builtins.readFile a + \"!\")"#;
    let e = p.eval(&graph(b), &[]);
    assert!(
        matches!(
            status(&e, "a"),
            Status::Resolved {
                how: How::Resolved,
                ..
            }
        ),
        "{:?}",
        status(&e, "a")
    );
    assert!(
        matches!(
            status(&e, "b"),
            Status::Resolved {
                how: How::Resolved,
                ..
            }
        ),
        "{:?}",
        status(&e, "b")
    );
    assert_eq!(
        p.result("use", "f"),
        format!("hello from {}!", xin_sandbox::exec::PLATFORM)
    );
    assert!(
        fs::read_to_string(p.root.join("xin.lock"))
            .unwrap()
            .contains("\"inputs\"")
    );

    // The same inputs: answered from the lock, without evaluating.
    let e = p.eval(&graph(b), &[]);
    assert!(matches!(
        status(&e, "a"),
        Status::Resolved {
            how: How::Pinned,
            ..
        }
    ));
    assert_eq!(kind(status(&e, "use")), "cached");

    // New data is a new object: a new key, evaluated again.
    fs::write(p.root.join("data/ws/value.txt"), "bye").unwrap();
    let e = p.eval(&graph(b), &[]);
    assert!(matches!(
        status(&e, "a"),
        Status::Resolved {
            how: How::Resolved,
            ..
        }
    ));
    assert_eq!(
        p.result("use", "f"),
        format!("bye from {}!", xin_sandbox::exec::PLATFORM)
    );

    // Pure: no search path.
    let e = p.eval(&graph(r#"{ a, ... }: import <nixpkgs> {}"#), &[]);
    let Status::Failed { why, .. } = status(&e, "b") else {
        panic!("{:?}", status(&e, "b"))
    };
    assert!(why.contains("pure evaluation mode"), "{why}");
    assert_eq!(kind(status(&e, "use")), "skipped");
}

#[test]
fn literals_are_files_from_the_graph() {
    // D-85: a directory of files whose text is in the graph, identified by its content.
    if !scoped("literals_are_files_from_the_graph") {
        return;
    }
    let p = project();
    let graph = |text: &str| {
        format!(
            r##"{{"xin": 1, "nodes": {{
              "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
              "spec": {{"kind": "literal", "drv": {{"files": {{"pyproject.toml": "{text}", "bin/run me": "#!/bin/sh\necho ran\n"}},
                        "executable": ["bin/run me"]}}}},
              "use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"s": "spec"}},
                       "script": "cat $in_s/pyproject.toml > f; \"$in_s/bin/run me\" >> f"}}}}
            }}}}"##
        )
    };
    let e = p.eval(&graph("[project]\\n"), &[]);
    assert_eq!(
        kinds(&e),
        v(&[("base", "ingested"), ("spec", "written"), ("use", "built")])
    );
    assert_eq!(p.result("use", "f"), "[project]\nran\n");

    let e = p.eval(&graph("[project]\\n"), &[]);
    assert_eq!(
        (kind(status(&e, "spec")), kind(status(&e, "use"))),
        ("unchanged", "cached")
    );

    let e = p.eval(&graph("[tool]\\n"), &[]);
    assert_eq!(
        (kind(status(&e, "spec")), kind(status(&e, "use"))),
        ("written", "built")
    );
    assert_eq!(p.result("use", "f"), "[tool]\nran\n");
}

/// Fork hosts (D-91): jobs that share a prelude and are ready together fork from one host,
/// started once (one line); their results are those of cold runs. A lone job runs cold. The
/// host is recorded under its identity when the evaluation ends.
#[test]
fn jobs_with_a_prelude_share_a_host() {
    use xin_graph::hosts::{HostEvent, HostWhat};
    use xin_sandbox::fork::{Fork, HostSpec, Part};
    let Some(python) = std::env::var("PYO3_PYTHON")
        .ok()
        .filter(|p| p.starts_with("/nix/store/"))
    else {
        eprintln!("skipped: needs PYO3_PYTHON in /nix/store");
        return;
    };
    if !xin_sandbox::nix::available() || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some() {
        eprintln!("skipped: needs Nix");
        return;
    }
    if !scoped("jobs_with_a_prelude_share_a_host") {
        return;
    }
    let p = project();
    let py =
        xin_store::NixPath::new(&python.split('/').take(4).collect::<Vec<_>>().join("/")).unwrap();
    xin_sandbox::nix::import_rooted(&p.store, std::slice::from_ref(&py)).unwrap();
    for (name, text) in [
        ("index", "IDX"),
        ("r1", "one"),
        ("r2", "two"),
        ("r3", "three"),
    ] {
        fs::create_dir_all(p.root.join("data").join(name)).unwrap();
        fs::write(p.root.join("data").join(name).join("d"), text).unwrap();
    }
    let prelude = "import json, sys\nprint('prelude ran', file=sys.stderr)\nINDEX = open(json.load(open('/etc/xin/inputs.json'))['index']['path'] + '/d').read()\n";
    let fork = |body: &str| Fork {
        host: "py/pre".into(),
        lang: "python".into(),
        interpreter: "$in_py/bin/python3".into(),
        prelude: vec![Part::Text(prelude.into())],
        body: Part::Text(body.into()),
        args: true,
        inputs: vec!["index".into(), "py".into()],
        env: vec![],
    };
    let body = "import sys\nopen('f', 'w').write(INDEX + ':' + open(sys.argv[1] + '/d').read())\n";
    let graph = |bodies: [&str; 3]| {
        let mut nodes = serde_json::json!({
            "base": {"kind": "ingest", "drv": {"path": "base"}},
            "index": {"kind": "ingest", "drv": {"path": "data/index"}},
        });
        for (i, b) in bodies.iter().enumerate() {
            let n = i + 1;
            nodes[format!("r{n}")] =
                serde_json::json!({"kind": "ingest", "drv": {"path": format!("data/r{n}")}});
            nodes[format!("job{n}")] = serde_json::json!({
                "kind": "build",
                "drv": {"base": "base", "script": fork(b).script(true),
                        "inputs": {"py": py.as_str(), "index": "index", "reads": format!("r{n}")},
                        "args": [{"input": "reads"}]},
                "meta": {"fork": {"host": "py/pre", "lang": "python", "interpreter": "$in_py/bin/python3",
                    "prelude": [{"text": prelude}], "body": {"text": b}, "inputs": ["index", "py"]}},
            });
        }
        parse(&serde_json::json!({"xin": 1, "nodes": nodes}).to_string()).unwrap()
    };
    let events = std::sync::Mutex::new(Vec::<HostEvent>::new());
    let on_host = |e: &HostEvent| events.lock().unwrap().push(e.clone());
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: Some(&on_host),
        check: None,
        load: None,
        interrupt: None,
        drain: None,
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let budget = Budget {
        cpus: vec![0, 1],
        memory_bytes: 8 << 30,
    };
    // Statuses of the last evaluation, by id.
    let last = std::cell::RefCell::new(Evaluation::default());
    let status_of = |id: &str| {
        last.borrow()
            .nodes
            .iter()
            .find(|(n, _)| n == id)
            .unwrap()
            .1
            .clone()
    };
    let out = |id: &str| -> String {
        let Status::Built { outputs, .. } = status_of(id) else {
            panic!("{:?}", status_of(id))
        };
        fs::read_to_string(p.store.object_path(&outputs["out"]).join("f")).unwrap()
    };
    let fork_of = |id: &str| -> String {
        let Status::Built { ih, .. } = status_of(id) else {
            panic!("{:?}", status_of(id))
        };
        let (_, rec) = p.store.exec_records(&ih).unwrap().pop().unwrap();
        let Value::Object(m) = rec else { panic!() };
        let Some(Value::Object(f)) = m.get("fork") else {
            panic!("{m:?}")
        };
        let Some(Value::Str(o)) = f.get("outcome") else {
            panic!()
        };
        o.clone()
    };

    let g = graph([body, body, body]);
    *last.borrow_mut() = evaluate_with(&cx, &g, &[], budget.clone(), &mut |_, _| {}).unwrap();
    assert!(last.borrow().ok(), "{:?}", last.borrow().nodes);
    for (n, r) in [(1, "one"), (2, "two"), (3, "three")] {
        assert_eq!(out(&format!("job{n}")), format!("IDX:{r}"));
        assert_eq!(fork_of(&format!("job{n}")), "forked");
    }
    let ev = events.lock().unwrap().clone();
    assert!(
        matches!(ev.as_slice(), [HostEvent { id, cpus: 1, what: HostWhat::Started(_) }] if id == "py/pre"),
        "{ev:?}"
    );
    // The prelude ran once, in the host: its output is in the host's log, not the jobs'.
    let xin_graph::Node::Build(b) = &g.nodes["job1"] else {
        panic!()
    };
    let job = xin_sandbox::stored_job(
        &p.store,
        &match status_of("job1") {
            Status::Built { ih, .. } => ih,
            _ => panic!(),
        },
    )
    .unwrap();
    let ih = HostSpec::of(&job, b.fork.as_ref().unwrap(), 1).identity();
    let recs = p.store.exec_records(&ih).unwrap();
    let [(_, Value::Object(h))] = recs.as_slice() else {
        panic!("{recs:?}")
    };
    assert_eq!(h.get("status"), Some(&Value::str("ok")));
    assert_eq!(h.get("forked"), Some(&Value::Int(3)));
    let log = |rec: &std::collections::BTreeMap<String, Value>| {
        let Some(Value::Object(l)) = rec.get("logs") else {
            panic!()
        };
        let Some(Value::Str(id)) = l.get("stderr") else {
            panic!()
        };
        let id = Log::new(xin_store::Digest::from_hex(id.trim_prefix("log_")).unwrap());
        p.store.read_log(&id).unwrap()
    };
    assert_eq!(log(h), "prelude ran\n");
    let (_, Value::Object(j)) = p
        .store
        .exec_records(&job.recipe().encode_with_id::<xin_store::Ih>().1)
        .unwrap()
        .pop()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        log(&j),
        "",
        "a forked job's log doesn't have the prelude's output"
    );

    // One changed job, built alone (a target): the last of its host to run, so cold.
    let other = "import sys\nopen('f', 'w').write(INDEX + '/' + open(sys.argv[1] + '/d').read())\n";
    events.lock().unwrap().clear();
    *last.borrow_mut() = evaluate_with(
        &cx,
        &graph([body, other, body]),
        &["job2".into()],
        budget,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(out("job2"), "IDX/two");
    assert_eq!(
        fork_of("job2"),
        "cold: it was the last job of its host to run"
    );
    assert!(events.lock().unwrap().is_empty());

    // An idle host's memory goes to a job that needs it: `big` fits beside `slow` only without
    // the host, and `slow` runs until `big` is done.
    let third = "import sys\nopen('f', 'w').write(INDEX + '-' + open(sys.argv[1] + '/d').read())\n";
    let mut g = graph([third; 3]);
    let more = parse(
        r#"{"xin": 1, "nodes": {
        "base": {"kind": "ingest", "drv": {"path": "base"}},
        "job1": {"kind": "ingest", "drv": {"path": "base"}},
        "job2": {"kind": "ingest", "drv": {"path": "base"}},
        "job3": {"kind": "ingest", "drv": {"path": "base"}},
        "slow": {"kind": "build", "drv": {"base": "base", "script": "sleep 30; echo > f"},
                 "meta": {"resources": {"memory": "1G"}}},
        "big": {"kind": "build", "drv": {"base": "base", "script": "echo > f",
                 "inputs": {"a": "job1", "b": "job2", "c": "job3"}},
                 "meta": {"resources": {"memory": "7G"}}}}}"#,
    )
    .unwrap();
    for id in ["slow", "big"] {
        g.nodes.insert(id.into(), more.nodes[id].clone());
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    let cx = Context {
        interrupt: Some(&stop),
        ..cx
    };
    let budget = Budget {
        cpus: vec![0, 1, 2],
        memory_bytes: 8 << 30,
    };
    *last.borrow_mut() = evaluate_with(&cx, &g, &[], budget, &mut |id, _| {
        if id == "big" {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(fork_of("job3"), "forked");
    assert_eq!(kind(&status_of("big")), "built");
    assert!(
        matches!(status_of("slow"), Status::Superseded { .. }),
        "big ran only after slow: {:?}",
        status_of("slow")
    );
}

#[test]
fn an_interrupt_cancels_what_runs_and_reports_the_version() {
    if !scoped("an_interrupt_cancels_what_runs_and_reports_the_version") {
        return;
    }
    let p = project();
    let quick = r#""quick":{"kind":"build","drv":{"base":"base","script":"echo q > q"}}"#;
    let slow = r#""slow":{"kind":"build","drv":{"base":"base","script":"sleep 60; echo s > s"}}"#;
    let after = r#""after":{"kind":"build","drv":{"base":"base","inputs":{"s":"slow"},"script":"cat $in_s/s > a"}}"#;
    let g = parse(&watched(&[quick, slow, after].join(","))).unwrap();
    let interrupt = std::sync::atomic::AtomicBool::new(false);
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: None,
        interrupt: Some(&interrupt),
        drain: None,
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let (_feed, versions) = std::sync::mpsc::channel();
    let mut watch = Feed(std::sync::Mutex::new(versions));
    let (events, seen) = std::sync::mpsc::channel::<String>();
    let mut done: Vec<Evaluation> = vec![];
    let t = std::time::Instant::now();
    std::thread::scope(|s| {
        let evaluator = s.spawn(|| {
            let mut v = Version::new(g, None);
            v.snapshot = Some(Snap::new(xin_store::Digest::of(b"v")));
            // Watching: without the interrupt, it would wait for versions for ever.
            evaluate_versions(
                &cx,
                v,
                Budget::detect(),
                Some(&mut watch),
                &mut |id, _| events.send(id.to_owned()).unwrap(),
                &mut |_, _| {},
                &mut |_, e| {
                    done.push(e);
                    Ok(())
                },
            )
            .unwrap();
        });
        while seen.recv().unwrap() != "quick" {}
        std::thread::sleep(std::time::Duration::from_millis(300));
        interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
        evaluator.join().unwrap();
    });
    assert!(
        t.elapsed() < std::time::Duration::from_secs(30),
        "slow was cancelled: {:?}",
        t.elapsed()
    );
    let [e] = &done[..] else {
        panic!("one evaluation: {}", done.len())
    };
    assert!(e.interrupted && !e.superseded);
    assert_eq!(e.cancelled, ["slow"]);
    assert_eq!(kind(status(e, "quick")), "built");
    assert!(matches!(status(e, "slow"), Status::Superseded { .. }));
    assert!(matches!(status(e, "after"), Status::Superseded { .. }));
}

/// `x` (D-122): what runs finishes, nothing new starts, the version is reported as interrupted
/// with nothing cancelled. A watcher's next version is evaluated as usual.
#[test]
fn a_drain_finishes_what_runs_and_starts_nothing() {
    if !scoped("a_drain_finishes_what_runs_and_starts_nothing") {
        return;
    }
    let p = project();
    let quick = r#""quick":{"kind":"build","drv":{"base":"base","script":"echo q > q"}}"#;
    let slow = r#""slow":{"kind":"build","drv":{"base":"base","script":"sleep 2; echo s > s"}}"#;
    let after = r#""after":{"kind":"build","drv":{"base":"base","inputs":{"s":"slow"},"script":"cat $in_s/s > a"}}"#;
    let g = parse(&watched(&[quick, slow, after].join(","))).unwrap();
    let drain = std::sync::atomic::AtomicBool::new(false);
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: None,
        interrupt: None,
        drain: Some(&drain),
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let snapshot = |n: &[u8]| Some(Snap::new(xin_store::Digest::of(n)));
    let (feed, versions) = std::sync::mpsc::channel();
    let mut watch = Feed(std::sync::Mutex::new(versions));
    let (events, seen) = std::sync::mpsc::channel::<String>();
    let (done_tx, done) = std::sync::mpsc::channel::<Evaluation>();
    std::thread::scope(|s| {
        let evaluator = s.spawn(|| {
            let mut v = Version::new(g.clone(), None);
            v.snapshot = snapshot(b"v1");
            evaluate_versions(
                &cx,
                v,
                Budget::detect(),
                Some(&mut watch),
                &mut |id, _| events.send(id.to_owned()).unwrap(),
                &mut |_, _| {},
                &mut |_, e| {
                    done_tx.send(e).unwrap();
                    Ok(())
                },
            )
            .unwrap();
        });
        while seen.recv().unwrap() != "quick" {}
        std::thread::sleep(std::time::Duration::from_millis(300));
        drain.store(true, std::sync::atomic::Ordering::Relaxed);
        let e = done.recv().unwrap();
        assert!(e.interrupted && e.drained && !e.superseded);
        assert!(e.cancelled.is_empty());
        assert_eq!(kind(status(&e, "slow")), "built");
        assert!(matches!(status(&e, "after"), Status::Superseded { .. }));
        // Watching: it waits for the next version, which runs to the end.
        let mut v = Version::new(g.clone(), None);
        v.snapshot = snapshot(b"v2");
        feed.send(v).unwrap();
        let e = done.recv().unwrap();
        assert!(!e.interrupted && !e.drained, "{:?}", kinds(&e));
        assert_eq!(kind(status(&e, "after")), "built");
        assert!(!drain.load(std::sync::atomic::Ordering::Relaxed));
        drop(feed);
        evaluator.join().unwrap();
    });
    // Without a watcher, the evaluation ends.
    drain.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut v = Version::new(g, None);
    v.snapshot = snapshot(b"v3");
    let mut evals = vec![];
    evaluate_versions(
        &cx,
        v,
        Budget::detect(),
        None,
        &mut |_, _| {},
        &mut |_, _| {},
        &mut |_, e| {
            evals.push(e);
            Ok(())
        },
    )
    .unwrap();
    let [e] = &evals[..] else {
        panic!("one evaluation: {}", evals.len())
    };
    assert!(e.drained);
}

/// `x` again (D-169): lifted before the version stopped, the work goes on to the end. `q`
/// (`exit`): a watched evaluation ends once the version is done, though versions could come.
#[test]
fn a_lifted_drain_carries_on_and_exit_ends_a_watch() {
    if !scoped("a_lifted_drain_carries_on_and_exit_ends_a_watch") {
        return;
    }
    let p = project();
    let quick = r#""quick":{"kind":"build","drv":{"base":"base","script":"echo q > q"}}"#;
    let slow = r#""slow":{"kind":"build","drv":{"base":"base","script":"sleep 2; echo s > s"}}"#;
    let after = r#""after":{"kind":"build","drv":{"base":"base","inputs":{"s":"slow"},"script":"cat $in_s/s > a"}}"#;
    let g = parse(&watched(&[quick, slow, after].join(","))).unwrap();
    let drain = std::sync::atomic::AtomicBool::new(false);
    let exit = std::sync::atomic::AtomicBool::new(false);
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: None,
        interrupt: None,
        drain: Some(&drain),
        exit: Some(&exit),
        plan: None,
        impure: None,
        workers: None,
    };
    let (_feed, versions) = std::sync::mpsc::channel();
    let mut watch = Feed(std::sync::Mutex::new(versions));
    let (events, seen) = std::sync::mpsc::channel::<String>();
    let (done_tx, done) = std::sync::mpsc::channel::<Evaluation>();
    std::thread::scope(|s| {
        let evaluator = s.spawn(|| {
            let mut v = Version::new(g.clone(), None);
            v.snapshot = Some(Snap::new(xin_store::Digest::of(b"v1")));
            evaluate_versions(
                &cx,
                v,
                Budget::detect(),
                Some(&mut watch),
                &mut |id, _| events.send(id.to_owned()).unwrap(),
                &mut |_, _| {},
                &mut |_, e| {
                    done_tx.send(e).unwrap();
                    Ok(())
                },
            )
            .unwrap();
        });
        while seen.recv().unwrap() != "quick" {}
        drain.store(true, std::sync::atomic::Ordering::Relaxed);
        exit.store(true, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        drain.store(false, std::sync::atomic::Ordering::Relaxed);
        let e = done.recv().unwrap();
        assert!(!e.interrupted && !e.drained, "{:?}", kinds(&e));
        assert_eq!(kind(status(&e, "after")), "built");
        // The feed is still open: only `exit` ends it.
        evaluator.join().unwrap();
    });
}

/// D-115, resolution spec O-1: an ephemeral job made again gives other outputs. The job that
/// needed it fails; so does a job that needs it later in the same version (here: after a
/// slow input), instead of waiting forever for a remake that won't come again.
#[test]
fn a_failed_remake_fails_later_users_too() {
    if !scoped("a_failed_remake_fails_later_users_too") {
        return;
    }
    let p = project();
    fs_err::os::unix::fs::symlink("busybox", p.root.join("base/bin/od")).unwrap();
    fs::write(p.root.join("data/r.txt"), "r\n").unwrap();
    let graph = |v: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
  "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
  "r1": {{"kind": "ingest", "drv": {{"path": "data"}}}},
  "mid": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "r1"}}, "script": "od -An -N16 -tx1 /dev/urandom > big"}}, "meta": {{"ephemeral": true}}}},
  "slow": {{"kind": "build", "drv": {{"base": "base", "script": "sleep 2; echo {v} > f"}}}},
  "top1": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid"}}, "script": "cat $in_r/big > f; echo {v} >> f"}}}},
  "top2": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid", "s": "slow"}}, "script": "cat $in_r/big > f; echo {v} >> f"}}}}
}}}}"#
        )
    };
    let e = p.eval(&graph("v1"), &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    let Status::Built { outputs, .. } = status(&e, "mid") else {
        panic!("{:?}", status(&e, "mid"))
    };
    // GC collects an ephemeral job's outputs.
    for oh in outputs.values() {
        assert!(p.store.trash(oh).unwrap());
    }

    // Both users change and must run: mid is made again, and differs.
    let e = p.eval(&graph("v2"), &[]);
    let why = |id: &str| match status(&e, id) {
        Status::Failed { why, .. } => why.clone(),
        s => panic!("{id}: {s:?}"),
    };
    for id in ["top1", "top2"] {
        assert!(
            why(id).contains("its input mid had to run again"),
            "{id}: {}",
            why(id)
        );
    }
    assert_eq!(kind(status(&e, "slow")), "built");
}

/// §5.2: an output that holds the project's path is refused, as it wouldn't mean the same
/// elsewhere. And what a dry run says a job takes is what it took (D-147).
#[test]
fn the_projects_path_is_not_for_outputs() {
    if !scoped("the_projects_path_is_not_for_outputs") {
        return;
    }
    let p = project();
    let graph = |script: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
            "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
            "a": {{"kind": "build", "drv": {{"base": "base", "script": "{script}"}}}}}}}}"#
        )
    };
    let root = fs::canonicalize(&p.root).unwrap();
    let e = p.eval(&graph(&format!("echo {}/data > f", root.display())), &[]);
    let Status::Failed { why, .. } = status(&e, "a") else {
        panic!("{:?}", status(&e, "a"))
    };
    assert!(why.contains("project root"), "{why}");

    let fine = graph("sleep 0.3; echo data > f");
    assert!(p.eval(&fine, &[]).ok());
    let g = parse(&fine).unwrap();
    let ids: Vec<String> = g.nodes.keys().cloned().collect();
    let walls = xin_graph::eval::expected_walls(&p.store, &g, &ids);
    assert_eq!(walls.keys().collect::<Vec<_>>(), ["a"]);
    assert!((300..60_000).contains(&walls["a"]), "{walls:?}");
}

/// What runs again to bring back collected bytes (D-115, D-146) is running or fetching like
/// any other work: not a cancelled job of an earlier version.
#[test]
fn work_done_again_is_shown_as_running() {
    if !scoped("work_done_again_is_shown_as_running") {
        return;
    }
    let p = project();
    let upstream = p.root.join("upstream.txt");
    fs::write(&upstream, "data\n").unwrap();
    let graph = |v: &str| {
        format!(
            r#"{{"xin": 1, "nodes": {{
  "base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
  "dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},
  "mid": {{"kind": "build", "drv": {{"base": "base", "script": "sleep 0.3; echo m > f"}}, "meta": {{"ephemeral": true}}}},
  "top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"d": "dl", "m": "mid"}}, "script": "cat $in_d $in_m/f > f; echo {v} >> f"}}}}
}}}}"#,
            upstream.display()
        )
    };
    let e = p.eval(&graph("v1"), &[]);
    assert!(e.ok(), "{:?}", e.nodes);
    let Status::Built { outputs, .. } = status(&e, "mid") else {
        panic!("{:?}", status(&e, "mid"))
    };
    let Status::Fetched { oh, .. } = status(&e, "dl") else {
        panic!("{:?}", status(&e, "dl"))
    };
    for oh in outputs.values().chain([oh]) {
        assert!(p.store.trash(oh).unwrap());
    }

    let seen = std::sync::Mutex::new(vec![]);
    let load = |l: &xin_graph::eval::Load| seen.lock().unwrap().push(l.clone());
    let g = parse(&graph("v2")).unwrap();
    let cx = Context {
        store: &p.store,
        sup: &p.sup,
        root: &p.root,
        lock: &p.root.join("xin.lock"),
        attached: &p.attached,
        remotes: &[],
        hosts: None,
        check: None,
        load: Some(&load),
        interrupt: None,
        drain: None,
        exit: None,
        plan: None,
        impure: None,
        workers: None,
    };
    let e = evaluate_with(&cx, &g, &[], Budget::detect(), &mut |_, _| {}).unwrap();
    assert!(e.ok(), "{:?}", e.nodes);
    let seen = seen.into_inner().unwrap();
    assert!(seen.iter().all(|l| l.stopping == 0), "{seen:?}");
    let task = |id: &str| {
        seen.iter()
            .find_map(|l| Some((l, l.jobs.iter().find(|t| t.id == id)?)))
            .unwrap_or_else(|| panic!("{id} never ran: {seen:?}"))
    };
    let (l, mid) = task("mid");
    assert!(l.running > 0 && !mid.network, "{l:?}");
    // As long as its last run.
    let expected = mid.expected.unwrap().as_millis();
    assert!((300..60_000).contains(&expected), "{expected}");
    let (l, dl) = task("dl");
    assert!(l.fetching > 0 && dl.network, "{l:?}");
    assert_eq!(dl.expected, None);
}
