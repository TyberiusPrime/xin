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
use xin_graph::world::{Need, Site};
use xin_graph::{Budget, Builder, Context, Evaluation, Graph, Node, Status, evaluate_with, parse};
use xin_remote::{FetchError, Fetched};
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
    wire: Wire,
    drain: AtomicBool,
    /// The most jobs that ran, as the evaluator said (before an interrupt).
    load: Mutex<usize>,
    /// What was said of impure jobs.
    told: Mutex<Vec<String>>,
}

type Pipe = Arc<Mutex<Option<std::io::PipeWriter>>>;

/// What the latest connection writes to the worker, until it is cut.
#[derive(Clone, Default)]
struct Wire(Arc<Mutex<Pipe>>);

struct WireEnd(Pipe);

impl std::io::Write for WireEnd {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut *self.0.lock().unwrap() {
            Some(w) => w.write(buf),
            None => Err(std::io::Error::other("cut")),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Wire {
    fn cut(&self) {
        self.0.lock().unwrap().lock().unwrap().take();
    }
}

/// The worker, with something done before it runs a job or an output is brought.
struct Via<'a> {
    worker: &'a Worker,
    run: &'a (dyn Fn(&Store, &BuildJob, &Hints) + Sync),
    fetch: &'a (dyn Fn(Oh, &dyn Fn() -> bool) + Sync),
}

impl Site for Via<'_> {
    fn name(&self) -> &str {
        self.worker.name()
    }

    fn run(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
        need: &Need,
        started: &dyn Fn(Vec<String>),
    ) -> Result<Outcome, Report<ExecError>> {
        (self.run)(store, job, hints);
        self.worker.run(store, target, job, hints, need, started)
    }

    fn has(&self, oh: &Oh) -> bool {
        self.worker.has(oh)
    }

    fn fetch(
        &self,
        store: &Store,
        oh: Oh,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Fetched, Report<FetchError>> {
        (self.fetch)(oh, cancelled);
        self.worker.fetch(store, oh, cancelled)
    }
}

/// Wait for something that comes soon, if it comes.
fn wait_for(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if is() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no {what} after 10 s");
}

fn worker_at(
    dir: PathBuf,
    there: Arc<There>,
    cpus: usize,
    n: Arc<AtomicUsize>,
    wire: Wire,
) -> Worker {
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
        let pipe = Arc::new(Mutex::new(Some(to_there)));
        *wire.0.lock().unwrap() = pipe.clone();
        Ok(Link {
            r: Box::new(from_there),
            w: Box::new(WireEnd(pipe)),
            child: None,
        })
    })
}

fn setup(cpus: usize) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let there = Arc::new(There::default());
    let connections = Arc::new(AtomicUsize::new(0));
    let wire = Wire::default();
    Setup {
        store: Store::init(&tmp.path().join("store"), Default::default()).unwrap(),
        here: SimBuilder::default(),
        worker: worker_at(
            tmp.path().join("worker"),
            there.clone(),
            cpus,
            connections.clone(),
            wire.clone(),
        ),
        wire,
        drain: AtomicBool::new(false),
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
        self.run_at(&self.worker, g, on, interrupt)
    }

    /// …with something done on the way.
    fn via(
        &self,
        g: &Graph,
        run: &(dyn Fn(&Store, &BuildJob, &Hints) + Sync),
        fetch: &(dyn Fn(Oh, &dyn Fn() -> bool) + Sync),
    ) -> Evaluation {
        let worker = &self.worker;
        let via = Via { worker, run, fetch };
        self.run_at(&via, g, "w/*", &AtomicBool::new(false))
    }

    fn run_at(&self, site: &dyn Site, g: &Graph, on: &str, interrupt: &AtomicBool) -> Evaluation {
        let workers = Workers {
            sites: vec![site],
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
            drain: Some(&self.drain),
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

/// `g` with the jobs `ids` ephemeral.
fn ephemeral(mut g: Graph, ids: &[&str]) -> Graph {
    for id in ids {
        let Some(Node::Build(b)) = g.nodes.get_mut(*id) else {
            panic!("{id}")
        };
        b.ephemeral = true;
    }
    g
}

fn status<'a>(e: &'a Evaluation, id: &str) -> &'a Status {
    &e.nodes.iter().find(|(i, _)| i == id).expect(id).1
}

fn output(e: &Evaluation, id: &str) -> Oh {
    match status(e, id) {
        Status::Built { outputs, .. }
        | Status::Cached { outputs, .. }
        | Status::Known { outputs, .. } => outputs["out"],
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

const ABC: [(&str, &[&str], &str); 3] =
    [("w/a", &[], ""), ("w/b", &["w/a"], ""), ("c", &["w/b"], "")];

fn size(s: &Store, oh: &Oh) -> u64 {
    s.tree(oh).unwrap().total_size()
}

fn has_run(s: &Setup, id: &str) -> bool {
    s.there.sim.runs().iter().any(|r| r.id == id)
}

/// D-211: a chain on one worker doesn't wait for the link.
#[test]
fn a_job_starts_before_its_input_is_home() {
    let s = setup(4);
    let brought = Mutex::new(vec![]);
    let e = s.via(&graph(10, &ABC), &|_, _, _| {}, &|oh, _| {
        // No output comes until the whole chain there has run.
        wait_for("w/b", || has_run(&s, "w/b"));
        brought.lock().unwrap().push(oh);
    });
    assert!(e.ok(), "{:?}", e.nodes);
    let mut want = [output(&e, "w/a"), output(&e, "w/b")];
    want.sort();
    let mut brought = brought.into_inner().unwrap();
    brought.sort();
    assert_eq!(brought, want);
    for id in ["w/a", "w/b", "c"] {
        assert!(matches!(status(&e, id), Status::Built { .. }), "{id}");
        assert!(s.store.has_object(&output(&e, id)), "{id}");
    }
    assert!(s.here.runs()[0].absent.is_empty());
}

#[test]
fn an_ephemeral_output_stays_there() {
    let s = setup(4);
    let g = ephemeral(graph(10, &ABC), &["w/a"]);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    let (a, b) = (output(&e, "w/a"), output(&e, "w/b"));
    assert!(!s.store.has_object(&a) && s.store.has_object(&b));
    assert_eq!(s.worker.totals().received, size(&s.store, &b));

    // Nothing to do, though it isn't here.
    let e = s.build(&g, "w/*");
    assert!(matches!(status(&e, "w/a"), Status::Known { .. }));
    assert!(matches!(status(&e, "c"), Status::Cached { .. }));
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);

    // A new job here needs it: it is made again.
    let mut nodes = ABC.to_vec();
    nodes.push(("d", &["w/a"], ""));
    let g = ephemeral(graph(10, &nodes), &["w/a"]);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a", "w/a", "w/b"]);
    assert_eq!(output(&e, "w/a"), a);
}

#[test]
fn an_ephemeral_output_comes_if_a_job_here_needs_it() {
    let s = setup(4);
    let mut nodes = ABC.to_vec();
    nodes.push(("d", &["w/a"], ""));
    let g = ephemeral(graph(10, &nodes), &["w/a"]);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert!(s.store.has_object(&output(&e, "w/a")));
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
    assert!(s.here.runs().iter().all(|r| r.absent.is_empty()));
}

/// The worker still has what it made when the connection is there again.
#[test]
fn outputs_survive_a_lost_connection() {
    for emptied in [false, true] {
        let s = setup(4);
        let cut = AtomicBool::new(false);
        let g = graph(10, &[("w/a", &[], ""), ("c", &["w/a"], "")]);
        let e = s.via(&g, &|_, _, _| {}, &|_, _| {
            if cut.swap(true, Ordering::SeqCst) {
                return;
            }
            s.wire.cut();
            if emptied {
                let store = Store::open(&s.tmp.path().join("worker"), None).unwrap();
                wait_for("end of the worker", || {
                    clean(&store, &Default::default(), 0).unwrap() > 0
                });
            }
        });
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(s.connections.load(Ordering::SeqCst), 2);
        // Gone, it is made again, which is the same result.
        let runs: &[&str] = if emptied { &["w/a", "w/a"] } else { &["w/a"] };
        assert_eq!(ran(&s.there.sim), runs);
        assert!(s.store.has_object(&output(&e, "w/a")));
    }
}

/// D-22: nothing uses a result that differs from the one there is, also not at the worker.
#[test]
fn a_conflict_blocks_the_jobs_there_too() {
    let s = setup(4);
    let e = s.via(
        &graph(10, &ABC),
        &|store, job, hints| {
            if hints.job_id.as_deref() == Some("w/a") {
                let other = [("out".to_owned(), *job.base.object().as_ref().unwrap())].into();
                let ih = job.recipe().encode_with_id::<xin_store::Ih>().1;
                store.claim(&ih, &other, None).unwrap();
            }
        },
        &|_, _| {},
    );
    let Status::Skipped { because } = status(&e, "w/b") else {
        panic!("{:?}", e.nodes)
    };
    assert_eq!(because, "its input w/a is conflicted");
    assert_eq!(ran(&s.there.sim), ["w/a"]);
}

/// Both refer to w/a's output, which is brought once, whichever needs it first.
#[test]
fn what_outputs_share_comes_once() {
    let s = setup(4);
    for id in ["w/b", "w/c", "w/d"] {
        let refs = Job {
            refs: vec!["i0".into()],
            behaviour: Behaviour::Ok,
        };
        s.there.sim.script(id, refs);
    }
    let g = graph(
        10,
        &[
            ("w/a", &[], ""),
            ("w/b", &["w/a"], ""),
            ("w/c", &["w/a"], ""),
            ("w/d", &["w/a"], ""),
        ],
    );
    let e = s.build(&ephemeral(g, &["w/a"]), "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    let all: u64 = ["w/a", "w/b", "w/c", "w/d"]
        .iter()
        .map(|id| size(&s.store, &output(&e, id)))
        .sum();
    assert_eq!(s.worker.totals().received, all);
}

#[test]
fn an_interrupt_stops_what_is_brought() {
    let s = setup(4);
    let stop = AtomicBool::new(false);
    let g = graph(10, &[("w/a", &[], "")]);
    let via = Via {
        worker: &s.worker,
        run: &|_, _, _| {},
        fetch: &|_, cancelled| {
            stop.store(true, Ordering::SeqCst);
            wait_for("cancel", cancelled);
        },
    };
    let e = s.run_at(&via, &g, "w/*", &stop);
    assert!(e.interrupted);
    assert_eq!(e.cancelled, ["w/a"]);
    // The next build finds it known, and its bytes nowhere.
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert!(s.store.has_object(&output(&e, "w/a")));
}

/// D-122: `x` lets the jobs that run finish, and that is with their outputs here.
#[test]
fn a_drain_waits_for_the_outputs() {
    let s = setup(4);
    let g = graph(10, &ABC);
    let e = s.via(
        &g,
        &|_, _, _| s.drain.store(true, Ordering::SeqCst),
        &|_, _| {},
    );
    assert!(e.drained);
    assert!(matches!(status(&e, "w/a"), Status::Built { .. }));
    assert!(s.store.has_object(&output(&e, "w/a")));
    assert!(ran(&s.here).is_empty());
}

/// Random graphs, placements and lost connections: everything gets built, each job with its
/// inputs, and what isn't ephemeral is here at the end.
#[test]
fn random_graphs_are_built() {
    for seed in 0..25u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut nodes: Vec<(String, Vec<String>)> = vec![];
        for i in 0..12 {
            let id = match roll(3) {
                0 => format!("h{i}"),
                _ => format!("w/{i}"),
            };
            let n = roll(3).min(i);
            let mut deps: Vec<String> = (0..n).map(|_| nodes[roll(i) as usize].0.clone()).collect();
            deps.sort();
            deps.dedup();
            nodes.push((id, deps));
        }
        let deps: Vec<Vec<&str>> = nodes
            .iter()
            .map(|(_, d)| d.iter().map(String::as_str).collect())
            .collect();
        let g: Vec<(&str, &[&str], &str)> = nodes
            .iter()
            .zip(&deps)
            .map(|((id, _), d)| (id.as_str(), d.as_slice(), ""))
            .collect();
        let eph: Vec<&str> = g.iter().map(|n| n.0).filter(|_| roll(3) == 0).collect();
        let g = ephemeral(graph(1000, &g), &eph);
        let s = setup(3);
        for (id, d) in &nodes {
            let refs = Job {
                refs: (0..d.len())
                    .filter(|_| roll(2) == 0)
                    .map(|i| format!("i{i}"))
                    .collect(),
                behaviour: Behaviour::Ok,
            };
            s.there.sim.script(id, refs);
        }
        // Cut as an output is to be brought: what runs there then fails, as nothing else may.
        let cut_at = (seed % 2 == 1).then(|| roll(4) as usize);
        let fetches = AtomicUsize::new(0);
        let mut e = s.via(&g, &|_, _, _| {}, &|_, _| {
            if Some(fetches.fetch_add(1, Ordering::SeqCst)) == cut_at {
                s.wire.cut();
            }
        });
        if cut_at.is_some() {
            e = s.build(&g, "w/*");
        }
        assert!(e.ok(), "seed {seed}: {:?}", e.nodes);
        for r in s.here.runs().iter().chain(&s.there.sim.runs()) {
            assert!(r.absent.is_empty(), "seed {seed}: {r:?}");
        }
        for (id, _) in &nodes {
            let here = s.store.has_object(&output(&e, id));
            assert!(here || eph.contains(&id.as_str()), "seed {seed}: {id}");
        }
    }
}
