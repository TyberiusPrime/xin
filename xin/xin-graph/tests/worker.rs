//! Workers (D-211): the real engine, stores and protocol, a worker at the other end of two pipes,
//! and scripted builds. No sandbox and no ssh, so these run anywhere.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fs_err as fs;
use xin_graph::eval::{Impure, ImpureEvent};
use xin_graph::sim::{Behaviour, Job, SimBuilder};
use xin_graph::worker::{Host, Link, Totals, Worker, Workers, clean, open, serve};
use xin_graph::world::{Need, Room, Site};
use xin_graph::{Budget, Builder, Context, Evaluation, Graph, Node, Status, evaluate_with, parse};
use xin_remote::{FetchError, Fetched};
use xin_sandbox::exec::ExecError;
use xin_sandbox::{BuildJob, Hints, Info, Outcome, Supervisor};
use xin_store::{NixPath, Oh, Report, Store, Value};

/// A worker's builds: [`SimBuilder`]'s, with a record and logs, and some that wait.
#[derive(Default)]
struct There {
    sim: SimBuilder,
    /// Jobs that run until they are cancelled.
    endless: Mutex<Vec<String>>,
    /// Jobs that run out of memory, once.
    oom: Mutex<Vec<String>>,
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
        let mut oom = self.oom.lock().unwrap();
        if oom.contains(&id) {
            oom.retain(|o| *o != id);
            out.status = xin_sandbox::Status::Failed(xin_sandbox::Failure::OutOfMemory);
        }
        drop(oom);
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
    /// New connections fail.
    unreachable: Arc<AtomicBool>,
    /// They take until this is over.
    slow: Arc<AtomicBool>,
    drain: AtomicBool,
    /// xin chooses what runs there, whatever globs say.
    auto: bool,
    /// What the connection is said to take, in bytes a second; 0: as it is.
    speed: u64,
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
    speed: u64,
    /// Runs when it was asked for its room, before that is answered with what was known.
    asked: &'a (dyn Fn() + Sync),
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

    fn learn(&self, store: &Store, cancelled: &dyn Fn() -> bool) {
        self.worker.learn(store, cancelled)
    }

    fn learned(&self) -> bool {
        self.worker.learned()
    }

    fn has(&self, oh: &Oh) -> bool {
        self.worker.has(oh)
    }

    fn size(&self, oh: &Oh) -> Option<u64> {
        self.worker.size(oh)
    }

    fn has_nix(&self, p: &NixPath) -> bool {
        self.worker.has_nix(p)
    }

    fn room(&self) -> Option<Room> {
        let room = self.worker.room();
        (self.asked)();
        room
    }

    fn speed(&self) -> Option<u64> {
        match self.speed {
            0 => self.worker.speed(),
            s => Some(s),
        }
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
    unreachable: Arc<AtomicBool>,
    slow: Arc<AtomicBool>,
) -> Worker {
    Worker::new("big", move || {
        while slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if unreachable.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("no route to host"));
        }
        let (r, to_there) = std::io::pipe()?;
        let (from_there, w) = std::io::pipe()?;
        let (dir, there) = (dir.clone(), there.clone());
        std::thread::spawn(move || {
            let store = open(&dir).unwrap();
            let budget = Budget {
                cpus: (0..cpus).collect(),
                memory_bytes: 64 << 30,
            };
            serve(&store, &*there, budget, Host::default(), r, w);
        });
        let pipe = Arc::new(Mutex::new(Some(to_there)));
        *wire.0.lock().unwrap() = pipe.clone();
        n.fetch_add(1, Ordering::SeqCst);
        Ok(Link {
            r: Box::new(from_there),
            w: Box::new(WireEnd(pipe)),
            child: None,
        })
    })
    // As fast as this one is: what is chosen doesn't depend on a measurement.
    .cpu_speed(1000)
}

fn setup(cpus: usize) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let there = Arc::new(There::default());
    let connections = Arc::new(AtomicUsize::new(0));
    let wire = Wire::default();
    let unreachable = Arc::new(AtomicBool::new(false));
    let slow = Arc::new(AtomicBool::new(false));
    Setup {
        store: Store::init(&tmp.path().join("store"), Default::default()).unwrap(),
        here: SimBuilder::default(),
        worker: worker_at(
            tmp.path().join("worker"),
            there.clone(),
            cpus,
            connections.clone(),
            wire.clone(),
            unreachable.clone(),
            slow.clone(),
        ),
        wire,
        unreachable,
        slow,
        drain: AtomicBool::new(false),
        auto: false,
        speed: 0,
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
        let via = Via {
            worker: &self.worker,
            speed: self.speed,
            asked: &|| {},
            run: &|_, _, _| {},
            fetch: &|_, _| {},
        };
        self.run_at(&via, g, on, interrupt)
    }

    /// …with something done on the way.
    fn via(
        &self,
        g: &Graph,
        run: &(dyn Fn(&Store, &BuildJob, &Hints) + Sync),
        fetch: &(dyn Fn(Oh, &dyn Fn() -> bool) + Sync),
    ) -> Evaluation {
        let via = Via {
            worker: &self.worker,
            speed: self.speed,
            asked: &|| {},
            run,
            fetch,
        };
        self.run_at(&via, g, "w/*", &AtomicBool::new(false))
    }

    fn run_at(&self, site: &dyn Site, g: &Graph, on: &str, interrupt: &AtomicBool) -> Evaluation {
        let workers = Workers {
            sites: vec![site],
            on: match self.auto {
                true => vec![],
                false => vec![(xin_graph::glob::glob_matcher(on).unwrap(), 0)],
            },
            auto: if self.auto { vec![0] } else { vec![] },
            ..Workers::default()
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
        // One CPU here: what runs there doesn't take it. Less memory than a job is taken to use.
        let budget = Budget {
            cpus: vec![0],
            memory_bytes: 1 << 29,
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

/// Build `g` as `w/a` runs endlessly there; `then` is called once it does.
fn while_it_runs(
    s: &Setup,
    g: &Graph,
    stop: &AtomicBool,
    then: impl FnOnce() + Send,
) -> Evaluation {
    s.there.endless.lock().unwrap().push("w/a".into());
    std::thread::scope(|t| {
        t.spawn(|| {
            wait_for("w/a", || s.there.running.load(Ordering::SeqCst) > 0);
            then();
        });
        s.run(g, "w/*", stop)
    })
}

fn let_it_end(s: &Setup) {
    s.there.endless.lock().unwrap().clear();
}

fn connected(s: &Setup, n: usize) {
    wait_for("connection", || s.connections.load(Ordering::SeqCst) >= n);
}

/// What the worker keeps for the next build.
fn left(s: &Setup) -> usize {
    let dir = s.tmp.path().join("worker/cache/left");
    let dirs = fs::read_dir(dir).unwrap();
    dirs.filter(|e| e.as_ref().unwrap().path().is_dir()).count()
}

/// xin is started again: another build, the same worker.
fn again(s: &mut Setup) {
    let dir = s.tmp.path().join("worker");
    let (there, n, wire) = (s.there.clone(), s.connections.clone(), s.wire.clone());
    s.worker = worker_at(
        dir,
        there,
        4,
        n,
        wire,
        s.unreachable.clone(),
        s.slow.clone(),
    );
}

fn why<'a>(e: &'a Evaluation, id: &str) -> &'a str {
    match status(e, id) {
        Status::Failed { why, .. } => why,
        s => panic!("{id}: {s:?}"),
    }
}

/// D-211: a job goes on without the connection, and the build gets it back.
#[test]
fn a_job_outlives_its_connection() {
    let s = setup(4);
    let never = AtomicBool::new(false);
    let e = while_it_runs(&s, &graph(10, &ABC), &never, || {
        s.wire.cut();
        connected(&s, 2);
        std::thread::sleep(Duration::from_millis(100));
        // Once more, now that it is followed.
        s.wire.cut();
        connected(&s, 3);
        let_it_end(&s);
    });
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
    assert_eq!(s.worker.totals().jobs, 2);
    let Status::Built { ih, .. } = status(&e, "w/a") else {
        panic!()
    };
    assert_eq!(s.store.exec_records(ih).unwrap().len(), 1);
    let log = xin_store::Log::new(xin_store::Digest::of(b"w/a says hello"));
    assert_eq!(s.store.read_log(&log).as_deref(), Some("w/a says hello"));

    // The build is over: nothing waits for another one.
    assert_eq!(left(&s), 2);
    s.worker.bye(&s.store);
    assert_eq!(left(&s), 0);
}

/// A build that ended, or was killed, as its job ran: the next one gets the result, whether the
/// job still runs or not. It is never removed to make room.
#[test]
fn the_next_build_gets_the_result() {
    for ended in [false, true] {
        let mut s = setup(4);
        s.worker = s.worker.patience(Duration::ZERO);
        let g = graph(10, &ABC);
        let never = AtomicBool::new(false);
        let s2 = &s;
        let e = while_it_runs(s2, &g, &never, || {
            s2.unreachable.store(true, Ordering::SeqCst);
            s2.wire.cut();
        });
        let w = why(&e, "w/a");
        assert!(
            w.contains("the job goes on: the next build gets its result"),
            "{w}"
        );
        assert_eq!(s.there.running.load(Ordering::SeqCst), 1);
        s.unreachable.store(false, Ordering::SeqCst);
        if ended {
            let_it_end(&s);
            let store = Store::open(&s.tmp.path().join("worker"), None).unwrap();
            wait_for("end", || s.there.running.load(Ordering::SeqCst) == 0);
            wait_for("only its output", || {
                clean(&store, &Default::default(), 0).unwrap();
                store.object_count() == 1
            });
        }
        again(&mut s);
        let e = std::thread::scope(|t| {
            t.spawn(|| {
                connected(&s, 2);
                let_it_end(&s);
            });
            s.build(&g, "w/*")
        });
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(ran(&s.there.sim), ["w/a", "w/b"], "{ended}");
        s.worker.bye(&s.store);
        assert_eq!(left(&s), 0);
    }
}

/// A cancel over the new connection reaches the job the old one started.
#[test]
fn a_job_is_cancelled_over_another_connection() {
    let s = setup(1);
    let stop = AtomicBool::new(false);
    let e = while_it_runs(&s, &graph(1, &[("w/a", &[], "")]), &stop, || {
        s.wire.cut();
        connected(&s, 2);
        std::thread::sleep(Duration::from_millis(100));
        stop.store(true, Ordering::SeqCst);
    });
    assert!(e.interrupted);
    wait_for("end", || s.there.running.load(Ordering::SeqCst) == 0);
    wait_for("nothing left", || left(&s) == 0);
}

/// Two builds of a project want the same job: it runs once, and ends only if neither wants it.
#[test]
fn two_builds_share_a_job() {
    let s = setup(4);
    let g = graph(1, &[("w/a", &[], "")]);
    let stop = AtomicBool::new(false);
    let mut other = setup(4);
    other.worker = worker_at(
        s.tmp.path().join("worker"),
        s.there.clone(),
        4,
        other.connections.clone(),
        other.wire.clone(),
        other.unreachable.clone(),
        other.slow.clone(),
    );
    other.store = Store::open(&s.tmp.path().join("store"), None).unwrap();
    let (first, second) = std::thread::scope(|t| {
        let second = t.spawn(|| {
            wait_for("w/a", || s.there.running.load(Ordering::SeqCst) > 0);
            other.build(&g, "w/*")
        });
        let first = while_it_runs(&s, &g, &stop, || {
            wait_for("the other one", || other.worker.totals().jobs == 1);
            stop.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(s.there.running.load(Ordering::SeqCst), 1);
            let_it_end(&s);
        });
        (first, second.join().unwrap())
    });
    assert!(first.interrupted && second.ok(), "{:?}", second.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a"]);
}

/// The worker was restarted: its jobs are gone, and nobody waits for them.
#[test]
fn a_job_that_is_gone_fails() {
    let s = setup(1);
    let never = AtomicBool::new(false);
    let g = graph(1, &[("w/a", &[], "")]);
    let e = while_it_runs(&s, &g, &never, || {
        fs::remove_dir_all(s.tmp.path().join("worker/cache/left")).unwrap();
        s.wire.cut();
    });
    assert_eq!(
        why(&e, "w/a"),
        "on worker big: the connection was lost, and its job with it: was the worker restarted?"
    );
    let_it_end(&s);
    assert!(s.build(&g, "w/*").ok());
}

/// An object is there once it is whole, not as it is being stored.
#[test]
fn half_an_object_is_not_there() {
    let s = setup(1);
    let g = graph(10, &[("h", &[], ""), ("w/a", &["h"], "")]);
    let e = s.build(&g, "nothing");
    let h = output(&e, "h").digest.to_hex();
    drop(open(&s.tmp.path().join("worker")).unwrap());
    fs::create_dir_all(s.tmp.path().join("worker/o").join(&h[..2]).join(&h)).unwrap();
    s.worker.learn(&s.store, &|| false);
    assert!(!s.worker.has(&output(&e, "h")));
}

/// As the workers are asked what they have, all goes on that doesn't need it, and Ctrl-C works.
#[test]
fn nothing_waits_for_the_workers_answer() {
    let mut s = setup(4);
    let g = ephemeral(graph(10, &ABC), &["w/a"]);
    assert!(s.build(&g, "w/*").ok());
    again(&mut s);
    let mut nodes = ABC.to_vec();
    nodes.extend([("d", &["w/a"][..], ""), ("h", &[], ""), ("h2", &["h"], "")]);
    let g = ephemeral(graph(10, &nodes), &["w/a"]);
    let ran_here = |id: &str| s.here.runs().iter().any(|r| r.id == id);

    s.slow.store(true, Ordering::SeqCst);
    let stop = AtomicBool::new(false);
    std::thread::scope(|t| {
        // As `xin build` does.
        t.spawn(|| s.worker.learn(&s.store, &|| false));
        std::thread::sleep(Duration::from_millis(50));
        t.spawn(|| {
            wait_for("h2", || ran_here("h2"));
            stop.store(true, Ordering::SeqCst);
        });
        let e = s.run(&g, "w/*", &stop);
        assert!(e.interrupted && !ran_here("d"));
        assert!(!s.worker.learned());

        t.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            s.slow.store(false, Ordering::SeqCst);
        });
        let e = s.build(&g, "w/*");
        assert!(e.ok(), "{:?}", e.nodes);
    });
    assert!(ran_here("d"));
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
}

/// A failure is told once: the next build tries again.
#[test]
fn a_failure_is_told_once() {
    let mut s = setup(1);
    let fails = Job {
        behaviour: Behaviour::Fails,
        refs: vec![],
    };
    s.there.sim.script("w/a", fails);
    s.worker = s.worker.patience(Duration::ZERO);
    let g = graph(1, &[("w/a", &[], "")]);
    let never = AtomicBool::new(false);
    let s2 = &s;
    while_it_runs(s2, &g, &never, || {
        s2.unreachable.store(true, Ordering::SeqCst);
        s2.wire.cut();
    });
    let_it_end(&s);
    s.unreachable.store(false, Ordering::SeqCst);
    for runs in [1, 2, 3] {
        // The third in a build that had it already.
        if runs < 3 {
            again(&mut s);
        }
        let e = s.build(&g, "w/*");
        assert_eq!(why(&e, "w/a"), "exit code 1");
        assert_eq!(ran(&s.there.sim).len(), runs);
        if runs == 1 {
            s.worker.bye(&s.store);
        }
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

    // A new job here needs it: the worker has it, also for another xin.
    let mut s = s;
    again(&mut s);
    let mut nodes = ABC.to_vec();
    nodes.push(("d", &["w/a"], ""));
    let g = ephemeral(graph(10, &nodes), &["w/a"]);
    let e = s.build(&g, "w/*");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a", "w/b"]);
    assert_eq!(s.worker.totals().received, size(&s.store, &a));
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
                let dir = s.tmp.path().join("worker");
                fs::remove_dir_all(dir.join("cache/left")).unwrap();
                let store = Store::open(&dir, None).unwrap();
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
        speed: 0,
        asked: &|| {},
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
        let mut s = setup(3);
        // xin chooses, over a link where it matters what goes over it.
        s.auto = seed % 4 >= 2;
        if s.auto {
            s.speed = 1 << roll(12);
            let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
            s.worker = worker.cpu_speed(250 << roll(5));
        }
        for (id, d) in &nodes {
            let refs = Job {
                refs: (0..d.len())
                    .filter(|_| roll(2) == 0)
                    .map(|i| format!("i{i}"))
                    .collect(),
                behaviour: Behaviour::Ok,
            };
            s.there.sim.script(id, refs.clone());
            if s.auto {
                s.here.script(id, refs);
            }
        }
        // Cut now and then, as an output is to be brought or any time.
        let cut_at = (seed % 2 == 1).then(|| roll(4) as usize);
        let fetches = AtomicUsize::new(0);
        let waits: Vec<u64> = (0..seed % 3).map(|_| roll(60)).collect();
        let e = std::thread::scope(|t| {
            t.spawn(|| {
                for ms in waits {
                    std::thread::sleep(Duration::from_millis(ms));
                    // A worker that was never there isn't waited for.
                    if s.there.running.load(Ordering::SeqCst) > 0 || !s.there.sim.runs().is_empty()
                    {
                        s.wire.cut();
                    }
                }
            });
            s.via(&g, &|_, _, _| {}, &|_, _| {
                if Some(fetches.fetch_add(1, Ordering::SeqCst)) == cut_at {
                    s.wire.cut();
                }
            })
        });
        assert!(e.ok(), "seed {seed}: {:?}", e.nodes);
        for r in s.here.runs().iter().chain(&s.there.sim.runs()) {
            assert!(r.absent.is_empty(), "seed {seed}: {r:?}");
        }
        for (id, _) in &nodes {
            let here = s.store.has_object(&output(&e, id));
            assert!(here || eph.contains(&id.as_str()), "seed {seed}: {id}");
        }
        let there = s.there.sim.runs().len();
        let distinct: std::collections::BTreeSet<String> =
            s.there.sim.runs().into_iter().map(|r| r.id).collect();
        assert_eq!(there, distinct.len(), "seed {seed}: one ran twice");
    }
}

/// A project whose worker has 4 CPUs; here is one. xin chooses what runs there.
fn choosing() -> Setup {
    let mut s = setup(4);
    s.auto = true;
    s
}

/// … and knows what it has: jobs here take no time.
fn known() -> Setup {
    let s = choosing();
    s.worker.learn(&s.store, &|| false);
    s
}

fn named(ids: &[String]) -> Vec<(&str, &[&str], &str)> {
    ids.iter().map(|id| (id.as_str(), &[][..], "")).collect()
}

#[test]
fn what_finds_no_room_here_runs_there() {
    let s = known();
    let ids: Vec<String> = (0..6).map(|i| format!("j{i}")).collect();
    let e = s.build(&graph(10, &named(&ids)), "");
    assert!(e.ok(), "{:?}", e.nodes);
    // All were ready at once: one starts here and four there. The last one has to wait on either.
    assert_eq!(ran(&s.here).len(), 2);
    assert_eq!(ran(&s.there.sim).len(), 4);
    for id in &ids {
        assert!(s.store.has_object(&output(&e, id)), "{id}");
    }
}

/// The jobs are known to be short: sending them would take longer than waiting.
#[test]
fn short_jobs_wait_here() {
    let s = choosing();
    let ids: Vec<String> = (0..6).map(|i| format!("j{i}")).collect();
    s.unreachable.store(true, Ordering::SeqCst);
    assert!(s.build(&graph(10, &named(&ids)), "").ok());
    assert_eq!(ran(&s.here).len(), 6, "it can't be reached");

    let mut s = s;
    again(&mut s);
    s.unreachable.store(false, Ordering::SeqCst);
    let worker = &s.worker;
    worker.learn(&s.store, &|| false);
    assert!(s.build(&graph(11, &named(&ids)), "").ok());
    assert_eq!(ran(&s.here).len(), 12);
    assert!(s.there.sim.runs().is_empty());
}

#[test]
fn what_takes_long_to_send_waits_here() {
    // 1000 bytes: 100 s or 10, and a job of which nothing is known is taken for a minute.
    for (speed, there) in [(10, 0), (100, 1)] {
        let mut s = known();
        s.speed = speed;
        let e = s.build(&graph(1000, &[("a", &[], ""), ("b", &[], "")]), "");
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(s.there.sim.runs().len(), there);
    }
}

#[test]
fn what_is_too_big_for_here_runs_there() {
    let s = choosing();
    let nodes: &[(&str, &[&str], &str)] = &[
        ("cpus", &[], r#""cpus": 3"#),
        ("memory", &[], r#""memory": "2G""#),
        ("small", &[], ""),
    ];
    // Also if it is slow to say what it has.
    s.slow.store(true, Ordering::SeqCst);
    let e = std::thread::scope(|t| {
        t.spawn(|| {
            wait_for("small", || ran(&s.here) == ["small"]);
            s.slow.store(false, Ordering::SeqCst);
        });
        s.build(&graph(10, nodes), "")
    });
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["cpus", "memory"]);
    assert_eq!(ran(&s.here), ["small"]);

    // Nobody has them.
    let e = s.build(&graph(10, &[("huge", &[], r#""cpus": 9"#)]), "");
    assert_eq!(
        why(&e, "huge"),
        "requests 9 cpus, but only 1 are available here, and no worker has them"
    );
}

#[test]
fn a_job_follows_its_data() {
    // What `a` makes is there, and would take minutes to come; what `b` makes is as big.
    let nodes: &[(&str, &[&str], &str)] = &[("a", &[], r#""cpus": 3"#), ("b", &["a"], "")];
    let g = |n| ephemeral(graph(n, nodes), &["a", "b"]);
    for (speed, there) in [(1, &["a", "b"][..]), (1_000_000, &["a"])] {
        let mut s = choosing();
        s.speed = speed;
        let e = s.build(&g(10), "");
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(ran(&s.there.sim), there);
        assert_eq!(s.store.has_object(&output(&e, "a")), there.len() == 1);
        assert!(s.here.runs().iter().all(|r| r.absent.is_empty()));
    }
}

#[test]
fn a_lost_workers_jobs_run_here() {
    let ids: Vec<String> = (0..4).map(|i| format!("j{i}")).collect();
    // Before they start there, or after.
    for late in [false, true] {
        let mut s = choosing();
        let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
        s.worker = worker.patience(Duration::from_millis(300));
        // Else more than one may run here before it has answered.
        s.worker.learn(&s.store, &|| false);
        if late {
            s.there.endless.lock().unwrap().extend(ids.clone());
        }
        let lose = || {
            s.unreachable.store(true, Ordering::SeqCst);
            s.wire.cut();
        };
        let e = std::thread::scope(|t| {
            if late {
                t.spawn(|| {
                    wait_for("job there", || s.there.running.load(Ordering::SeqCst) == 3);
                    lose();
                });
            }
            s.via(
                &graph(10, &named(&ids)),
                &|_, _, _| {
                    if !late {
                        lose();
                    }
                },
                &|_, _| {},
            )
        });
        assert!(e.ok(), "late {late}: {:?}", e.nodes);
        assert_eq!(ran(&s.here), ids, "late {late}");
        s.there.endless.lock().unwrap().clear();
    }
}

#[test]
fn what_ran_out_of_memory_runs_where_more_is() {
    let s = choosing();
    s.there.oom.lock().unwrap().push("a".into());
    let g = graph(10, &[("a", &[], r#""cpus": 3"#)]);
    let e = s.build(&g, "");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["a", "a"]);
}

/// All is done here before the worker answers: nobody waits for it.
#[test]
fn a_build_ends_without_the_workers_answer() {
    let s = choosing();
    s.slow.store(true, Ordering::SeqCst);
    std::thread::scope(|t| {
        // As `xin build` does.
        t.spawn(|| s.worker.learn(&s.store, &|| false));
        std::thread::sleep(Duration::from_millis(50));
        let e = s.build(&graph(10, &ABC), "");
        assert!(e.ok(), "{:?}", e.nodes);
        assert!(!s.worker.learned());
        s.slow.store(false, Ordering::SeqCst);
    });
    assert_eq!(ran(&s.here), ["c", "w/a", "w/b"]);
}

/// Impure jobs and fetches go only where they are named.
#[test]
fn an_impure_job_is_not_sent_unasked() {
    let s = choosing();
    let g = impure_graph(&["a", "b"], "");
    let e = s.build(&g, "");
    assert!(s.there.sim.runs().is_empty(), "{:?}", e.nodes);
}

/// xin died (or gave up) while a job ran there: it is not run here beside that, though here is
/// room, and the worker didn't say yet what it has.
#[test]
fn a_job_that_was_left_there_is_looked_for() {
    let mut s = setup(4);
    s.worker = s.worker.patience(Duration::ZERO);
    let g = graph(10, &[("w/a", &[], "")]);
    let s2 = &s;
    let e = while_it_runs(s2, &g, &AtomicBool::new(false), || {
        s2.unreachable.store(true, Ordering::SeqCst);
        s2.wire.cut();
    });
    assert!(why(&e, "w/a").contains("the job goes on"));

    s.unreachable.store(false, Ordering::SeqCst);
    again(&mut s);
    s.auto = true;
    let e = std::thread::scope(|t| {
        t.spawn(|| {
            connected(&s, 2);
            let_it_end(&s);
        });
        s.build(&g, "")
    });
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.there.sim), ["w/a"]);
    assert!(s.here.runs().is_empty());

    // Once it is known how it ended, no more.
    let e = s.build(&graph(11, &[("w/a", &[], "")]), "");
    assert!(e.ok(), "{:?}", e.nodes);
    assert_eq!(ran(&s.here), ["w/a"]);
    let notes = s.tmp.path().join("store/cache/away");
    assert_eq!(fs::read_dir(notes).unwrap().count(), 0);
}

/// The worker's answer comes between any two looks at what it has: the job is neither given up
/// nor forgotten.
#[test]
fn an_answer_may_come_at_any_time() {
    for n in 0..6 {
        let s = choosing();
        let looks = AtomicUsize::new(0);
        let via = Via {
            worker: &s.worker,
            speed: 0,
            asked: &|| {
                if looks.fetch_add(1, Ordering::SeqCst) == n {
                    s.worker.learn(&s.store, &|| false);
                }
            },
            run: &|_, _, _| {},
            fetch: &|_, _| {},
        };
        let g = graph(10, &[("a", &[], r#""cpus": 3"#)]);
        let e = s.run_at(&via, &g, "", &AtomicBool::new(false));
        assert!(e.ok(), "{n}: {:?}", e.nodes);
        assert_eq!(ran(&s.there.sim), ["a"]);
    }
}

/// What is known of jobs comes from a run here: `id` took `wall_ms`, with one CPU.
fn took(s: &Setup, id: &str, wall_ms: u64) {
    let digest = xin_store::Digest::of(id.as_bytes()).to_hex();
    let run = format!(r#"{{"job": "{id}", "wall_ms": {wall_ms}, "cpus": 1, "speed": 1000}}"#);
    let path = s.tmp.path().join("store/cache/job-estimates");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join(format!("{digest}.json")), run).unwrap();
}

/// The worker's CPUs are `speed` as fast: who runs `a`, for which there is room here?
fn who_runs(speed: u32, wall_ms: u64, resources: &str) -> &'static str {
    let mut s = choosing();
    let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
    s.worker = worker.cpu_speed(speed);
    s.worker.learn(&s.store, &|| false);
    took(&s, "a", wall_ms);
    let e = s.build(&graph(10, &[("a", &[], resources)]), "");
    assert!(e.ok(), "{:?}", e.nodes);
    match s.here.runs().len() {
        1 => "here",
        _ => "there",
    }
}

#[test]
fn a_faster_machine_gets_what_takes_long() {
    // 60 s here, 30 there.
    assert_eq!(who_runs(2000, 60_000, ""), "there");
    // 1 s less is what the way costs.
    assert_eq!(who_runs(2000, 2_000, ""), "here");
    // 5% is less than is known.
    assert_eq!(who_runs(1050, 600_000, ""), "here");
    assert_eq!(who_runs(1000, 600_000, ""), "here");
    assert_eq!(who_runs(500, 600_000, ""), "here");
    // All CPUs: 4 there are 3.5 times as fast as the one here, unless they are slow.
    let all = r#""cpus": "all""#;
    assert_eq!(who_runs(1000, 60_000, all), "there");
    assert_eq!(who_runs(250, 60_000, all), "here");
}

/// There it would take so much longer that it waits here.
#[test]
fn a_slow_machine_gets_only_what_waits_for_long() {
    for (speed, there) in [(500, 1), (100, 0)] {
        let mut s = choosing();
        let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
        s.worker = worker.cpu_speed(speed);
        s.worker.learn(&s.store, &|| false);
        let ids = ["a", "b", "c"].map(String::from);
        for id in &ids {
            took(&s, id, 60_000);
        }
        // The third waits for 2 minutes here; it takes 2 minutes there, or 10.
        let e = s.build(&graph(10, &named(&ids)), "");
        assert!(e.ok(), "{:?}", e.nodes);
        assert_eq!(s.there.sim.runs().len(), there, "{speed}");
    }
}

#[test]
fn what_ran_there_is_noted_as_such() {
    let mut s = setup(4);
    let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
    s.worker = worker.cpu_speed(1500);
    let nodes: &[(&str, &[&str], &str)] = &[("w/a", &[], r#""cpus": "all""#), ("b", &[], "")];
    assert!(s.build(&graph(10, nodes), "w/*").ok());
    for (id, cpus, speed) in [("w/a", 4, 1500), ("b", 1, 1000)] {
        let digest = xin_store::Digest::of(id.as_bytes()).to_hex();
        let path = format!("store/cache/job-estimates/{digest}.json");
        let run = fs::read_to_string(s.tmp.path().join(path)).unwrap();
        assert!(run.contains(&format!("\"cpus\": {cpus}")), "{run}");
        assert!(run.contains(&format!("\"speed\": {speed}")), "{run}");
    }
}

/// Nobody said how fast it is: both measure themselves, and it is said once.
#[test]
fn a_worker_is_measured_once() {
    use std::io::{Error, pipe};
    let s = setup(1);
    let said = Arc::new(Mutex::new(vec![]));
    let worker = || {
        let (dir, said) = (s.tmp.path().join("worker"), said.clone());
        Worker::new("big", move || {
            let (r, to_there) = pipe()?;
            let (from_there, w) = pipe()?;
            let store = open(&dir).map_err(|e| Error::other(e.to_string()))?;
            std::thread::spawn(move || {
                let budget = Budget {
                    cpus: vec![0],
                    memory_bytes: 1 << 30,
                };
                serve(&store, &There::default(), budget, Host::default(), r, w);
            });
            Ok(Link {
                r: Box::new(from_there),
                w: Box::new(to_there),
                child: None,
            })
        })
        .telling(move |l| said.lock().unwrap().push(l.to_owned()))
    };
    let first = worker();
    first.learn(&s.store, &|| false);
    let speed = first.room().unwrap().speed;
    // The same machine, next to itself; others' tests run meanwhile.
    assert!((300..3000).contains(&speed), "{speed}");
    let again = worker();
    again.learn(&s.store, &|| false);
    assert_eq!(again.room().unwrap().speed, speed);
    let said = said.lock().unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("measured: a CPU there is "), "{said:?}");
}

/// It takes a while to connect: what takes long waits for that, a little.
#[test]
fn a_long_job_waits_for_the_first_answer() {
    // How long it takes here, when the worker answers, and who runs it.
    for (wall_ms, answer_ms, there) in [
        (600_000, Some(300), true),
        // Not worth it.
        (2_000, Some(600), false),
        // Never: it starts after a tenth of its time.
        (5_000, None, false),
    ] {
        let mut s = choosing();
        let worker = std::mem::replace(&mut s.worker, Worker::new("none", || unreachable!()));
        s.worker = worker.cpu_speed(3000);
        took(&s, "a", wall_ms);
        s.slow.store(true, Ordering::SeqCst);
        std::thread::scope(|t| {
            t.spawn(|| {
                match answer_ms {
                    Some(ms) => std::thread::sleep(Duration::from_millis(ms)),
                    None => wait_for("a", || !s.here.runs().is_empty()),
                }
                s.slow.store(false, Ordering::SeqCst);
            });
            let e = s.build(&graph(10, &[("a", &[], "")]), "");
            assert!(e.ok(), "{wall_ms}: {:?}", e.nodes);
        });
        assert_eq!(s.there.sim.runs().len(), usize::from(there), "{wall_ms}");
    }
}
