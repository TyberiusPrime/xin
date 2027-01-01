//! Workers (D-211): the real engine, stores and protocol, a worker at the other end of two pipes,
//! and scripted builds. No sandbox and no ssh, so these run anywhere.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fs_err as fs;
use xin_graph::eval::{Impure, ImpureEvent};
use xin_graph::sim::{Behaviour, Job, SimBuilder};
use xin_graph::worker::{Link, Totals, Worker, Workers, clean, open, serve};
use xin_graph::{Budget, Builder, Context, Evaluation, Graph, Status, evaluate_with, parse};
use xin_sandbox::exec::ExecError;
use xin_sandbox::{BuildJob, Hints, Info, Outcome, Supervisor};
use xin_store::{Oh, Report, Store, Value};

/// A worker's builds: [`SimBuilder`]'s, with a record and logs, and some that wait.
#[derive(Default)]
struct There {
    sim: SimBuilder,
    /// Jobs that run until they are cancelled.
    endless: Mutex<Vec<String>>,
    running: AtomicUsize,
    /// The most that ran at once.
    most: AtomicUsize,
    cpus: Mutex<Vec<usize>>,
}

impl Builder for There {
    fn run_build_into(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
    ) -> Result<Outcome, Report<ExecError>> {
        let id = hints.job_id.clone().unwrap();
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        self.cpus.lock().unwrap().push(hints.limits.cpus.len());
        std::thread::sleep(Duration::from_millis(20));
        let cancelled = || hints.cancel.as_ref().unwrap().load(Ordering::SeqCst);
        while self.endless.lock().unwrap().contains(&id) && !cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut out = self.sim.run_build_into(store, target, job, hints)?;
        out.stdout = store
            .put_log(format!("{id} says hello").as_bytes())
            .unwrap();
        out.stderr = store.put_log(b"").unwrap();
        out.wall = Duration::from_millis(1500);
        let record = Value::object([
            ("v", Value::Int(1)),
            ("job_id", Value::str(&id)),
            ("failed", Value::str("failed/there")),
        ]);
        out.info = hints.holes.as_ref().map(|h| Info {
            status: "exit code 3".into(),
            output: format!("{} path(s) there", h.paths.len()),
        });
        out.record = store.put_exec_record(&out.ih, &record).unwrap();
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(out)
    }

    fn supervisor(&self) -> Option<&Supervisor> {
        None
    }
}

/// A project and a worker with `cpus` CPUs.
struct Setup {
    tmp: tempfile::TempDir,
    store: Store,
    here: SimBuilder,
    there: Arc<There>,
    worker: Worker,
    connections: Arc<AtomicUsize>,
    /// The most jobs that ran, as the evaluator said (before an interrupt).
    load: Mutex<usize>,
    /// What was said of impure jobs.
    told: Mutex<Vec<String>>,
}

fn worker_at(dir: PathBuf, there: Arc<There>, cpus: usize, n: Arc<AtomicUsize>) -> Worker {
    Worker::new("big", move || {
        n.fetch_add(1, Ordering::SeqCst);
        let (r, to_there) = std::io::pipe()?;
        let (from_there, w) = std::io::pipe()?;
        let (dir, there) = (dir.clone(), there.clone());
        std::thread::spawn(move || {
            let store = open(&dir).unwrap();
            let budget = Budget {
                cpus: (0..cpus).collect(),
                memory_bytes: 64 << 30,
            };
            serve(&store, &*there, budget, r, w);
        });
        Ok(Link {
            r: Box::new(from_there),
            w: Box::new(to_there),
            child: None,
        })
    })
}

fn setup(cpus: usize) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let there = Arc::new(There::default());
    let connections = Arc::new(AtomicUsize::new(0));
    Setup {
        store: Store::init(&tmp.path().join("store"), Default::default()).unwrap(),
        here: SimBuilder::default(),
        worker: worker_at(
            tmp.path().join("worker"),
            there.clone(),
            cpus,
            connections.clone(),
        ),
        there,
        connections,
        load: Mutex::default(),
        told: Mutex::default(),
        tmp,
    }
}

impl Setup {
    /// Evaluate `g`, with the jobs `on` matches on the worker. All impure jobs may run.
    fn run(&self, g: &Graph, on: &str, interrupt: &AtomicBool) -> Evaluation {
        let workers = Workers {
            sites: vec![&self.worker],
            on: vec![(xin_graph::glob::glob_matcher(on).unwrap(), 0)],
        };
        let on = |id: &str, e: ImpureEvent| {
            let text = match e {
                ImpureEvent::Runs { with, on } => format!("{id} {with:?} on {on:?}"),
                ImpureEvent::InfoFailed(i) => format!("{id} info: {} {}", i.status, i.output),
            };
            self.told.lock().unwrap().push(text);
        };
        let impure = Impure {
            may: &|_, _| true,
            on: &on,
        };
        let cx = Context {
            store: &self.store,
            sup: &self.here,
            root: self.tmp.path(),
            lock: &self.tmp.path().join("xin.lock"),
            attached: &[],
            remotes: &[],
            hosts: None,
            check: None,
            load: Some(&|l| {
                if !interrupt.load(Ordering::SeqCst) {
                    let mut most = self.load.lock().unwrap();
                    *most = (*most).max(l.running);
                }
            }),
            interrupt: Some(interrupt),
            drain: None,
            exit: None,
            plan: None,
            workers: Some(&workers),
            impure: Some(&impure),
        };
        // One CPU here: what runs there doesn't take it.
        let budget = Budget {
            cpus: vec![0],
            memory_bytes: 1 << 30,
        };
        evaluate_with(&cx, g, &[], budget, &mut |_, _| {}).unwrap()
    }

    fn build(&self, g: &Graph, on: &str) -> Evaluation {
        self.run(g, on, &AtomicBool::new(false))
    }
}

/// Builds over the literal `base` (with `bytes` of data), each `id: (inputs, resources)`.
fn graph(bytes: usize, nodes: &[(&str, &[&str], &str)]) -> Graph {
    let data = "x".repeat(bytes);
    let mut text = format!(
        r#"{{"xin": 1, "nodes": {{"base": {{"kind": "literal", "drv": {{"files": {{"f": "{data}"}}}}}}"#
    );
    for (id, inputs, resources) in nodes {
        let inputs: Vec<String> = inputs
            .iter()
            .enumerate()
            .map(|(i, x)| format!(r#""i{i}": "{x}""#))
            .collect();
        text.push_str(&format!(
            r#", "{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{}}}, "script": "{id}"}}, "meta": {{"resources": {{{resources}}}}}}}"#,
            inputs.join(", ")
        ));
    }
    text.push_str("}}");
    parse(&text).unwrap()
}

fn status<'a>(e: &'a Evaluation, id: &str) -> &'a Status {
    &e.nodes.iter().find(|(i, _)| i == id).expect(id).1
}

fn output(e: &Evaluation, id: &str) -> Oh {
    match status(e, id) {
        Status::Built { outputs, .. } | Status::Cached { outputs, .. } => outputs["out"],
        s => panic!("{id}: {s:?}"),
    }
}

fn ran(b: &SimBuilder) -> Vec<String> {
    let mut ids: Vec<String> = b.runs().into_iter().map(|r| r.id).collect();
    ids.sort();
    ids
}

#[test]
fn results_come_home() {
    let s = setup(4);
    let g = graph(
        100_000,
        &[("w/a", &[], ""), ("w/b", &["w/a"], ""), ("c", &["w/b"], "")],
    );
    let refs = Job {
        refs: vec!["i0".into()],
        behaviour: Behaviour::Ok,
    };
    s.there.sim.script("w/b", refs);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
    assert_eq!(ran(&s.here), ["c"]);
    assert!(s.here.runs()[0].absent.is_empty());
    for id in ["w/a", "w/b", "c"] {
        assert!(s.store.has_object(&output(&e, id)), "{id}");
    }
    assert_eq!(
        s.store.refs(&output(&e, "w/b")).unwrap(),
        [output(&e, "w/a")]
    );

    // The run is recorded at home, with its log.
    let Status::Built { ih, wall, .. } = status(&e, "w/b") else {
        panic!()
    };
    assert_eq!(*wall, Duration::from_millis(1500));
    let (_, record) = s.store.exec_records(ih).unwrap().remove(0);
    let text = String::from_utf8(record.pretty()).unwrap();
    assert!(text.contains(r#""name": "big""#), "{text}");
    assert!(text.contains(r#""failed": null"#), "{text}");
    let log = xin_store::Log::new(xin_store::Digest::of(b"w/b says hello"));
    assert_eq!(s.store.read_log(&log).as_deref(), Some("w/b says hello"));

    // The base went once: for w/b, all it needs was there.
    let Totals {
        jobs,
        sent,
        received,
    } = s.worker.totals();
    assert_eq!((jobs, sent), (2, 100_000));
    assert!(received > 0);

    // Nothing to do: nobody is asked.
    let e = s.build(&g, "w/*");
    assert!(matches!(status(&e, "w/b"), Status::Cached { .. }));
    assert_eq!(s.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn jobs_share_a_connection_and_their_inputs() {
    let s = setup(3);
    let ids: Vec<String> = (0..30).map(|i| format!("w/{i}")).collect();
    let nodes: Vec<(&str, &[&str], &str)> = ids.iter().map(|i| (i.as_str(), &[][..], "")).collect();
    let e = s.build(&graph(500_000, &nodes), "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(s.connections.load(Ordering::SeqCst), 1);
    // All started at once, and need the same base: one of them sent it.
    assert_eq!(s.worker.totals().sent, 500_000);
    // As many at a time as the worker has CPUs, though there is one here.
    assert_eq!(s.there.most.load(Ordering::SeqCst), 3);
}

#[test]
fn the_worker_has_cpus_of_its_own() {
    let s = setup(6);
    let g = graph(
        1,
        &[
            ("w/five", &[], r#""cpus": 5"#),
            ("w/all", &[], r#""cpus": "all""#),
            ("w/seven", &[], r#""cpus": 7"#),
        ],
    );
    let e = s.build(&g, "w/*");
    assert!(status(&e, "w/five").ok() && status(&e, "w/all").ok());
    let mut cpus = s.there.cpus.lock().unwrap().clone();
    cpus.sort();
    assert_eq!(cpus, [5, 6]);
    let Status::Failed { why, .. } = status(&e, "w/seven") else {
        panic!()
    };
    assert_eq!(
        why,
        "on worker big: requests 7 cpus, but only 6 are available"
    );
}

#[test]
fn a_failed_job_is_recorded_at_home() {
    let s = setup(1);
    let fails = Job {
        behaviour: Behaviour::Fails,
        refs: vec![],
    };
    s.there.sim.script("w/a", fails);
    let e = s.build(&graph(1, &[("w/a", &[], ""), ("w/b", &["w/a"], "")]), "w/*");
    let Status::Failed {
        why, record, kept, ..
    } = status(&e, "w/a")
    else {
        panic!()
    };
    assert_eq!((why.as_str(), kept), ("exit code 1", &None));
    let record = s.store.root().join(record.as_ref().unwrap());
    assert!(record.exists());
    assert!(matches!(status(&e, "w/b"), Status::Skipped { .. }));
}

#[test]
fn an_interrupt_kills_the_jobs_there() {
    let s = setup(1);
    // One runs, one waits for the CPU.
    s.there
        .endless
        .lock()
        .unwrap()
        .extend(["w/a".into(), "w/b".into()]);
    let g = graph(1, &[("w/a", &[], ""), ("w/b", &[], "")]);
    let stop = AtomicBool::new(false);
    let e = std::thread::scope(|t| {
        t.spawn(|| {
            while s.there.running.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.store(true, Ordering::SeqCst);
        });
        s.run(&g, "w/*", &stop)
    });
    assert!(e.interrupted);
    assert_eq!(e.cancelled, ["w/a", "w/b"]);
    assert_eq!(*s.load.lock().unwrap(), 1, "the other one waited");
    assert_eq!(s.there.running.load(Ordering::SeqCst), 0);
    // The connection is as good as before.
    s.there.endless.lock().unwrap().clear();
    assert!(s.build(&g, "w/*").ok());
    assert_eq!(s.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_worker_that_cannot_be_reached_fails_its_jobs_only() {
    let mut s = setup(1);
    let tries = Arc::new(AtomicUsize::new(0));
    let n = tries.clone();
    s.worker = Worker::new("gone", move || {
        n.fetch_add(1, Ordering::SeqCst);
        // What `ssh` to a host that isn't there gives: it ends.
        Ok(Link {
            r: Box::new(std::io::empty()),
            w: Box::new(std::io::sink()),
            child: None,
        })
    });
    let g = graph(1, &[("w/a", &[], ""), ("w/b", &[], ""), ("c", &[], "")]);
    let e = s.build(&g, "w/*");
    assert!(status(&e, "c").ok());
    for id in ["w/a", "w/b"] {
        let Status::Failed { why, .. } = status(&e, id) else {
            panic!()
        };
        assert_eq!(
            why,
            "on worker gone: could not connect: the connection is lost: the other side ended it"
        );
    }
    assert_eq!(tries.load(Ordering::SeqCst), 1, "it is not tried per job");
}

#[test]
fn a_lost_connection_kills_the_jobs_there() {
    let s = setup(1);
    s.there.endless.lock().unwrap().push("w/a".into());
    let g = graph(1, &[("w/a", &[], "")]);
    // The worker's end of it: it stops when what it reads ends.
    let dir = s.tmp.path().join("other");
    let (r, to_there) = std::io::pipe().unwrap();
    let (from_there, w) = std::io::pipe().unwrap();
    let there = s.there.clone();
    let serving = std::thread::spawn(move || {
        let store = open(&dir).unwrap();
        let budget = Budget {
            cpus: vec![0],
            memory_bytes: 1 << 30,
        };
        serve(&store, &*there, budget, r, w);
    });
    let link = Mutex::new(Some(Link {
        r: Box::new(from_there),
        w: Box::new(Cut {
            w: Some(to_there),
            there: s.there.clone(),
        }),
        child: None,
    }));
    let mut s = s;
    s.worker = Worker::new("cut", move || {
        link.lock()
            .unwrap()
            .take()
            .ok_or_else(|| std::io::Error::other("once"))
    });
    // Nothing more is written once the job runs, but a cancel.
    let stop = AtomicBool::new(false);
    let there = s.there.clone();
    let e = std::thread::scope(|t| {
        t.spawn(|| {
            while there.running.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.store(true, Ordering::SeqCst);
        });
        s.run(&g, "w/*", &stop)
    });
    assert!(!e.ok());
    serving.join().unwrap();
    assert_eq!(s.there.running.load(Ordering::SeqCst), 0);
}

/// A connection that breaks at the first write after a job started.
struct Cut {
    w: Option<std::io::PipeWriter>,
    there: Arc<There>,
}

impl std::io::Write for Cut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.there.running.load(Ordering::SeqCst) > 0 {
            self.w = None;
        }
        match &mut self.w {
            Some(w) => w.write(buf),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn object(s: &Store, text: &str) -> Oh {
    let st = s.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    fs::write(st.payload().join("f"), text).unwrap();
    s.commit(&st, &Default::default()).unwrap().oh
}

fn objects(dir: &Path) -> usize {
    Store::open(dir, None).unwrap().object_count()
}

#[test]
fn the_cache_keeps_what_was_used_last() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    let s = open(&dir).unwrap();
    let ohs: Vec<Oh> = ["one", "two", "six"]
        .iter()
        .map(|t| object(&s, t))
        .collect();
    for i in [1, 0, 2] {
        clean(&s, &[ohs[i]].into(), 1000).unwrap();
        std::thread::sleep(Duration::from_millis(3));
    }
    let record = s
        .put_recipe(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    // Two of them fit.
    assert_eq!(clean(&s, &Default::default(), 6).unwrap(), 1);
    let left: Vec<bool> = ohs.iter().map(|oh| s.has_object(oh)).collect();
    assert_eq!(left, [true, false, true]);
    assert!(s.recipe(&record).unwrap().is_none(), "runs are at home");
    // Another connection uses it: nothing goes.
    let other = open(&dir).unwrap();
    assert_eq!(clean(&s, &Default::default(), 0).unwrap(), 0);
    drop(other);
    assert_eq!(clean(&s, &Default::default(), 0).unwrap(), 2);
    drop(s);
    assert_eq!(objects(&dir), 0);
}

#[test]
fn only_a_workers_store_is_taken() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("results");
    drop(Store::init(&dir, Default::default()).unwrap());
    let e = open(&dir).err().unwrap().to_string();
    assert!(e.contains("is not a worker's directory"), "{e}");
}

/// Impure jobs (D-197): `ids`, each with the holes `meta`.
fn impure_graph(ids: &[&str], meta: &str) -> Graph {
    let data = "x".repeat(1000);
    let mut text = format!(
        r#"{{"xin": 1, "nodes": {{"base": {{"kind": "literal", "drv": {{"files": {{"f": "{data}"}}}}}}"#
    );
    for id in ids {
        text.push_str(&format!(
            r#", "{id}": {{"kind": "impure", "drv": {{"base": "base", "script": "{id}"}}, "meta": {{{meta}}}}}"#,
        ));
    }
    text.push_str("}}");
    parse(&text).unwrap()
}

/// D-197: the holes are the worker's, one runs at a time there, and the result is pinned here.
#[test]
fn impure_jobs_get_the_holes_of_the_worker() {
    let s = setup(4);
    let g = impure_graph(&["w/a", "w/b"], r#""host_paths": ["/dev/kms*"]"#);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
    assert_eq!(s.there.most.load(Ordering::SeqCst), 1);
    let mut told = s.told.lock().unwrap().clone();
    told.sort();
    assert_eq!(
        told,
        [
            r#"w/a ["/dev/kmsg"] on Some("big")"#,
            "w/a info: exit code 3 1 path(s) there",
            r#"w/b ["/dev/kmsg"] on Some("big")"#,
            "w/b info: exit code 3 1 path(s) there",
        ]
    );
    // Identified by its output, and pinned.
    let Status::Built { ih, .. } = status(&e, "w/a") else {
        panic!()
    };
    let out = output(&e, "w/a");
    assert_eq!(*ih, xin_sandbox::JobKind::Impure.ih(&out));
    assert!(s.store.has_object(&out));
    let e = s.build(&g, "nothing");
    assert!(matches!(status(&e, "w/a"), Status::Cached { .. }));
    assert_eq!(output(&e, "w/a"), out);
    assert!(ran(&s.here).is_empty());
}

#[test]
fn a_worker_without_the_holes_is_sent_nothing() {
    let s = setup(1);
    let g = impure_graph(&["w/a"], r#""host_paths": ["/dev/no-such-gpu*"]"#);
    let e = s.build(&g, "w/*");
    let Status::Failed { why, .. } = status(&e, "w/a") else {
        panic!()
    };
    assert_eq!(
        why,
        "on worker big: host_paths /dev/no-such-gpu*: nothing here matches"
    );
    assert_eq!(s.worker.totals(), Totals::default());
    assert!(s.told.lock().unwrap().is_empty());
}
