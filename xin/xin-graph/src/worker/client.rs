//! This side of a worker (D-211).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufWriter, Read, Write};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use xin_remote::mux::{Channel, Mux};
use xin_remote::wire::{PushError, Wanted, answer, msg, offer, offered, read_msg, write_msg};
use xin_remote::{FetchError, Fetched};
use xin_sandbox::exec::{ExecError, Status};
use xin_sandbox::{BuildJob, Hints, Outcome, Ref};
use xin_store::{
    Ih, NixPath, Oh, Pass, Report, Store, StoreError, Value, from_value, human, passed_as,
};

use super::{Ended, NixPaths, Objects, PROTOCOL, Run, WorkerError, needs};
use crate::world::{Need, Site};

type Result<T, E = Report<WorkerError>> = std::result::Result<T, E>;

/// Uploads at a time (and downloads, which the evaluator counts): one fills the link, the second
/// lets a small job past a big one.
const TRANSFERS: usize = 2;
/// A worker that couldn't be reached is tried again after this long.
const AGAIN: Duration = Duration::from_secs(30);

/// A connection to `xin worker serve`: its output and input, and the `ssh` that carries them.
pub struct Link {
    pub r: Box<dyn Read + Send>,
    pub w: Box<dyn Write + Send>,
    pub child: Option<Child>,
}

type Connect = Box<dyn Fn() -> io::Result<Link> + Send + Sync>;

/// A worker, connected once a job goes there.
pub struct Worker {
    name: String,
    connect: Connect,
    conn: Mutex<Conn>,
    /// The latest connection: `conn` is locked as long as a new one is made.
    latest: Mutex<Weak<Connection>>,
    sent: AtomicU64,
    received: AtomicU64,
    jobs: AtomicU64,
}

/// What went to and came from a worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Jobs that ran there.
    pub jobs: u64,
    pub sent: u64,
    pub received: u64,
}

enum Conn {
    No,
    Up(Arc<Connection>),
    Failed(Instant, String),
}

struct Connection {
    /// `None` only while it is dropped.
    mux: Option<Mux>,
    child: Mutex<Option<Child>>,
    there: Mutex<There>,
    moved: Condvar,
    up: Slots,
}

/// What the worker has, for this connection: what was offered and arrived there, or is on its way.
#[derive(Default)]
struct There {
    objects: Objects,
    nix: NixPaths,
    objects_going: Objects,
    nix_going: NixPaths,
    /// On their way here.
    coming: Objects,
}

/// So many at a time.
struct Slots {
    free: Mutex<usize>,
    changed: Condvar,
}

struct Slot<'a>(&'a Slots);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Slots {
    fn new(n: usize) -> Slots {
        Slots {
            free: Mutex::new(n),
            changed: Condvar::new(),
        }
    }

    fn take(&self) -> Slot<'_> {
        let mut free = self
            .changed
            .wait_while(lock(&self.free), |n| *n == 0)
            .unwrap_or_else(|e| e.into_inner());
        *free -= 1;
        Slot(self)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *lock(&self.0.free) += 1;
        self.0.changed.notify_one();
    }
}

/// Objects on their way here, until it is dropped.
struct Coming<'a> {
    conn: &'a Connection,
    objects: Objects,
}

impl Drop for Coming<'_> {
    fn drop(&mut self) {
        let mut t = lock(&self.conn.there);
        t.coming.retain(|oh| !self.objects.contains(oh));
        self.conn.moved.notify_all();
    }
}

/// What a job sends: on its way until it is dropped, there if it `arrived`.
struct Going<'a> {
    conn: &'a Connection,
    objects: Objects,
    nix: NixPaths,
    arrived: bool,
}

impl Drop for Going<'_> {
    fn drop(&mut self) {
        let mut t = lock(&self.conn.there);
        for oh in &self.objects {
            t.objects_going.remove(oh);
        }
        for p in &self.nix {
            t.nix_going.remove(p);
        }
        if self.arrived {
            t.objects.append(&mut self.objects);
            t.nix.append(&mut self.nix);
        }
        self.conn.moved.notify_all();
    }
}

impl Connection {
    fn mux(&self) -> &Mux {
        self.mux.as_ref().expect("until it is dropped")
    }

    fn open(link: Link) -> Result<Arc<Connection>> {
        let conn = Arc::new(Connection {
            mux: Some(Mux::client(link.r, link.w)),
            child: Mutex::new(link.child),
            there: Mutex::default(),
            moved: Condvar::new(),
            up: Slots::new(TRANSFERS),
        });
        let ch = conn.mux().open().pass()?;
        let hello = Value::object([("hello", Value::Int(PROTOCOL))]);
        write_msg(&mut BufWriter::new(&ch), &hello).pass()?;
        let m = answer(&mut &ch).pass()?;
        match m.get("v") {
            Some(Value::Int(v)) if *v == PROTOCOL => {}
            _ => return Err(Report::new(WorkerError::OtherXin(version(&m)))),
        }
        let weak = Arc::downgrade(&conn);
        std::thread::spawn(move || end_lost(&weak));
        Ok(conn)
    }

    /// What of `objects` and `nix` has to be sent, once what another job is sending of them has
    /// arrived: jobs that start together often share their biggest input.
    fn going(&self, objects: &Objects, nix: &NixPaths) -> Going<'_> {
        let busy =
            |t: &mut There| !t.objects_going.is_disjoint(objects) || !t.nix_going.is_disjoint(nix);
        let mut t = self
            .moved
            .wait_while(lock(&self.there), busy)
            .unwrap_or_else(|e| e.into_inner());
        let objects: Objects = objects.difference(&t.objects).copied().collect();
        let nix: BTreeSet<NixPath> = nix.difference(&t.nix).cloned().collect();
        t.objects_going.extend(&objects);
        t.nix_going.extend(nix.iter().cloned());
        Going {
            conn: self,
            objects,
            nix,
            arrived: false,
        }
    }

    /// Those of `objects` that `store` lacks come now, once none of them is on its way for
    /// another output: outputs may share what they refer to.
    fn coming(&self, store: &Store, mut objects: Objects) -> Coming<'_> {
        let busy = |t: &mut There| {
            objects.retain(|oh| !store.available(oh));
            !t.coming.is_disjoint(&objects)
        };
        let mut t = self
            .moved
            .wait_while(lock(&self.there), busy)
            .unwrap_or_else(|e| e.into_inner());
        t.coming.extend(&objects);
        Coming {
            conn: self,
            objects,
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The worker reads the end of its input, and cleans up; that needn't be waited for.
        self.mux = None;
        if let Some(mut c) = lock(&self.child).take() {
            let start = Instant::now();
            while matches!(c.try_wait(), Ok(None)) && start.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// Once the connection is lost: end its `ssh`, in whose pipe a thread may be stuck.
fn end_lost(conn: &Weak<Connection>) {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some(c) = conn.upgrade() else { return };
        if c.mux().lost().is_some() {
            if let Some(child) = lock(&c.child).as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
    }
}

/// The version of xin a hello names.
fn version(m: &BTreeMap<String, Value>) -> String {
    match m.get("xin") {
        Some(Value::Str(s)) => s.clone(),
        _ => "?".into(),
    }
}

impl Worker {
    /// `connect` starts `xin worker serve` there.
    pub fn new(
        name: impl Into<String>,
        connect: impl Fn() -> io::Result<Link> + Send + Sync + 'static,
    ) -> Worker {
        Worker {
            name: name.into(),
            connect: Box::new(connect),
            conn: Mutex::new(Conn::No),
            latest: Mutex::default(),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            jobs: AtomicU64::new(0),
        }
    }

    pub fn totals(&self) -> Totals {
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Totals {
            jobs: n(&self.jobs),
            sent: n(&self.sent),
            received: n(&self.received),
        }
    }

    /// The connection: a new one if there is none, or it was lost.
    fn connection(&self) -> Result<Arc<Connection>> {
        let mut conn = lock(&self.conn);
        match &*conn {
            Conn::Up(c) if c.mux().lost().is_none() => return Ok(c.clone()),
            Conn::Failed(at, why) if at.elapsed() < AGAIN => {
                return Err(Report::new(WorkerError::Unreachable(why.clone())));
            }
            _ => {}
        }
        let opened = (self.connect)().pass().and_then(Connection::open);
        match opened {
            Ok(c) => {
                *lock(&self.latest) = Arc::downgrade(&c);
                *conn = Conn::Up(c.clone());
                Ok(c)
            }
            Err(e) => {
                let why = e.to_string();
                *conn = Conn::Failed(Instant::now(), why.clone());
                Err(e.change_context(WorkerError::Unreachable(why)))
            }
        }
    }

    fn run_there(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
        need: &Need,
        started: &dyn Fn(Vec<String>),
    ) -> Result<Outcome> {
        let ih = store.put_recipe(&job.recipe()).pass()?;
        let conn = self.connection()?;
        let ch = conn.mux().open().pass()?;
        let (mut r, mut w) = (&ch, BufWriter::with_capacity(256 << 10, &ch));
        let cancelled = || {
            let c = hints.cancel.as_ref();
            c.is_some_and(|c| c.load(Ordering::Relaxed))
        };

        if let Some(h) = &hints.holes {
            write_msg(&mut w, &Value::object([("holes?", h.holes.value())])).pass()?;
            w.flush().pass()?;
            let m = answer(&mut r).pass()?;
            if !m.contains_key("open") {
                return Err(unexpected(&m)).pass();
            }
        }
        // What was made there and isn't here: all it needs is there too.
        let mut only_there = Objects::new();
        for oh in job.all_refs().iter().filter_map(Ref::object) {
            if !store.available(&oh) {
                if !lock(&conn.there).objects.contains(&oh) {
                    return Err(Report::new(WorkerError::Gone(oh)));
                }
                only_there.insert(oh);
            }
        }
        let (objects, nix) = needs(store, job, &only_there).pass()?;
        let mut going = Some(conn.going(&objects, &nix));
        let mut sent = 0;
        if let Some(g) = &going
            && !(g.objects.is_empty() && g.nix.is_empty())
        {
            let _slot = conn.up.take();
            if cancelled() {
                return Ok(never_ran(ih));
            }
            let mut w = Cancellable {
                inner: &mut w,
                cancelled: &cancelled,
            };
            match offer(store, &g.objects, &g.nix, &mut r, &mut w) {
                Ok(s) => sent = s.bytes,
                Err(_) if cancelled() => return Ok(never_ran(ih)),
                // It stopped taking, and said why.
                Err(e) => {
                    return match said(&mut r) {
                        Some(why) => Err(e.change_context(PushError::Refused(why))).pass(),
                        None => Err(e).pass(),
                    };
                }
            }
            self.sent.fetch_add(sent, Ordering::Relaxed);
        }
        let run = Run::new(ih, job.recipe(), hints, need);
        write_msg(&mut w, &msg("run", &run).pass()?).pass()?;
        w.flush().pass()?;

        let mut asked = false;
        let mut next = |r: &mut &Channel, w: &mut BufWriter<&Channel>| {
            while !ch.ready(Duration::from_millis(50)) {
                if !asked && cancelled() {
                    asked = true;
                    write_msg(w, &Value::object([("cancel", Value::Bool(true))])).pass()?;
                    w.flush().pass()?;
                }
            }
            match read_msg(r).pass()? {
                // Cancelled before it started: it just ends.
                None if asked => Ok(None),
                None => Err(PushError::Protocol("the worker hung up".into())).pass(),
                Some(m) => match m.get("error") {
                    Some(Value::Str(why)) => Err(PushError::Refused(why.clone())).pass(),
                    _ => Ok(Some(m)),
                },
            }
        };
        let ended: Ended = loop {
            let Some(m) = next(&mut r, &mut w)? else {
                return Ok(never_ran(ih));
            };
            if m.contains_key("arrived") {
                if let Some(mut g) = going.take() {
                    g.arrived = true;
                }
            } else if let Some(Value::Array(with)) = m.get("started") {
                self.jobs.fetch_add(1, Ordering::Relaxed);
                let words = with.iter().filter_map(|v| match v {
                    Value::Str(s) => Some(s.clone()),
                    _ => None,
                });
                started(words.collect());
            } else if let Some(e) = m.get("ended") {
                break from_value(e)
                    .map_err(|e| PushError::Protocol(e.to_string()))
                    .pass()?;
            } else {
                return Err(unexpected(&m)).pass();
            }
        };
        for (name, log) in [("stdout", ended.stdout), ("stderr", ended.stderr)] {
            let m = answer(&mut r).pass()?;
            let (Some(Value::Str(n)), Some(Value::Int(bytes))) = (m.get("log"), m.get("bytes"))
            else {
                return Err(unexpected(&m)).pass();
            };
            let mut text = vec![];
            (&mut r).take(*bytes as u64).read_to_end(&mut text).pass()?;
            if n != name || store.put_log(&text).pass()? != log {
                return Err(PushError::Protocol(format!("{name} came damaged"))).pass();
            }
        }

        lock(&conn.there).objects.extend(ended.outputs.values());
        if need.bring {
            for oh in ended.outputs.values() {
                match self.bring(target, *oh, &cancelled) {
                    Err(_) if cancelled() => return Ok(never_ran(ih)),
                    r => r?,
                };
            }
        }
        self.settle(store, target, job, ih, ended, sent, need.bring)
    }

    /// Bring `oh` here with its closure. If the connection is lost, it may still be in the
    /// worker's cache: once more, on a new one.
    fn bring(&self, store: &Store, oh: Oh, cancelled: &dyn Fn() -> bool) -> Result<Fetched> {
        let conn = self.connection()?;
        match self.bring_on(&conn, store, oh, cancelled) {
            Err(_) if conn.mux().lost().is_some() && !cancelled() => {
                self.bring_on(&*self.connection()?, store, oh, cancelled)
            }
            r => r,
        }
    }

    fn bring_on(
        &self,
        conn: &Connection,
        store: &Store,
        oh: Oh,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Fetched> {
        let ch = conn.mux().open().pass()?;
        let mut w = BufWriter::new(&ch);
        let mut r = CancellableRead { ch: &ch, cancelled };
        write_msg(&mut w, &msg("get", &[oh]).pass()?).pass()?;
        w.flush().pass()?;
        let m = answer(&mut r).pass()?;
        let Some(have) = m.get("have?") else {
            return Err(unexpected(&m)).pass();
        };
        let _coming = conn.coming(store, offered(have).pass()?);
        let wanted = Wanted::answer(store, have, &mut w).pass()?;
        let mut got = Fetched::default();
        loop {
            let m = answer(&mut r).pass()?;
            match wanted.take(store, &m, &mut r).pass()? {
                Some(bytes) => {
                    got.objects += 1;
                    got.bytes += bytes;
                    self.received.fetch_add(bytes, Ordering::Relaxed);
                }
                None if m.contains_key("sent") => break,
                None => return Err(unexpected(&m)).pass(),
            }
        }
        if !store.available(&oh) {
            return Err(PushError::Protocol(format!("the output {oh} didn't come"))).pass();
        }
        Ok(got)
    }

    /// Record the run and claim its result, as the sandbox does for a run here; `here`: are its
    /// outputs?
    #[allow(clippy::too_many_arguments)]
    fn settle(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        ih: Ih,
        ended: Ended,
        sent: u64,
        here: bool,
    ) -> Result<Outcome> {
        // An impure job is identified by its output (D-197).
        let identity = match ended.outputs.get("out") {
            Some(out) if job.kind.by_output() => Some(job.kind.identity(out)),
            _ => None,
        };
        let ih = match &identity {
            Some(i) => store.put_recipe(i).pass()?,
            None => ih,
        };
        let record = match ended.record {
            Value::Object(mut m) => {
                let n = |b: u64| Value::Int(super::safe(b) as i64);
                // What a failed job left there is gone.
                if m.contains_key("failed") {
                    m.insert("failed".into(), Value::Null);
                }
                let worker = [("name", Value::str(&self.name)), ("sent_bytes", n(sent))];
                m.insert("worker".into(), Value::object(worker));
                store.put_exec_record(&ih, &Value::Object(m)).pass()?
            }
            _ => String::new(),
        };
        let status = match ended.failure {
            Some(f) => Status::Failed(f.into()),
            None => {
                debug_assert!(here || std::ptr::eq(store, target));
                let placed = target.header().store_id != store.header().store_id;
                let outputs = ended.outputs;
                let claim = if placed {
                    for r in std::iter::once(&job.recipe()).chain(&identity) {
                        target.put_recipe(r).pass()?;
                    }
                    let claim = target.claim(&ih, &outputs, None).pass()?;
                    let outs: Vec<Oh> = outputs.values().copied().collect();
                    if !store.glue_closure(target, &outs).pass()? {
                        return Err(StoreError::Invalid("the placed outputs vanished".into()))
                            .pass();
                    }
                    claim
                } else {
                    let by = (!record.is_empty()).then_some(record.as_str());
                    match here {
                        true => store.claim(&ih, &outputs, by).pass()?,
                        false => store.claim_known(&ih, &outputs, by).pass()?,
                    }
                };
                Status::Built { outputs, claim }
            }
        };
        Ok(Outcome {
            ih,
            status,
            usage: ended.usage.into(),
            wall: Duration::from_millis(ended.wall_ms),
            record,
            stdout: ended.stdout,
            stderr: ended.stderr,
            failed: None,
            captures: ended.captures.into_iter().map(Into::into).collect(),
            captures_total: ended.captures_total,
            info: ended.info,
            fork: None,
        })
    }
}

/// A writer that stops once the job is cancelled: an input may take long to send.
struct Cancellable<'a, W> {
    inner: W,
    cancelled: &'a dyn Fn() -> bool,
}

impl<W: Write> Write for Cancellable<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("cancelled"));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A reader that stops once what it reads is no longer wanted.
struct CancellableRead<'a> {
    ch: &'a Channel,
    cancelled: &'a dyn Fn() -> bool,
}

impl Read for CancellableRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if (self.cancelled)() {
                return Err(io::Error::other("cancelled"));
            }
            if self.ch.ready(Duration::from_millis(50)) {
                return (&mut &*self.ch).read(buf);
            }
        }
    }
}

/// The `error` the other side ended the channel with, if it did.
fn said(r: &mut &Channel) -> Option<String> {
    if !r.ready(Duration::from_secs(1)) {
        return None;
    }
    match read_msg(r).ok()??.get("error")? {
        Value::Str(why) => Some(why.clone()),
        _ => None,
    }
}

fn unexpected(m: &BTreeMap<String, Value>) -> PushError {
    PushError::Protocol(format!("unexpected: {:?}", m.keys().collect::<Vec<_>>()))
}

/// Cancelled before it ran, or before its outputs were here.
fn never_ran(ih: Ih) -> Outcome {
    let empty = xin_store::Log::new(xin_store::Digest::of(b""));
    Outcome {
        ih,
        status: Status::Failed(xin_sandbox::Failure::Cancelled),
        usage: Default::default(),
        wall: Duration::ZERO,
        record: String::new(),
        stdout: empty,
        stderr: empty,
        failed: None,
        captures: vec![],
        captures_total: 0,
        info: None,
        fork: None,
    }
}

impl Site for Worker {
    fn name(&self) -> &str {
        &self.name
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
        self.run_there(store, target, job, hints, need, started)
            .map_err(|e| {
                // Its own words, without who said them: the line names the worker.
                let why = match e.downcast_ref::<PushError>() {
                    Some(PushError::Refused(why)) => why.clone(),
                    _ => e.to_string(),
                };
                e.change_context(ExecError::Invalid(format!(
                    "on worker {}: {why}",
                    self.name
                )))
            })
    }

    fn has(&self, oh: &Oh) -> bool {
        let latest = lock(&self.latest).upgrade();
        latest.is_some_and(|c| c.mux().lost().is_none() && lock(&c.there).objects.contains(oh))
    }

    fn fetch(
        &self,
        store: &Store,
        oh: Oh,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Fetched, Report<FetchError>> {
        self.bring(store, oh, cancelled).map_err(|e| {
            // Our own store's errors (a full disk) are no reason to make it again.
            if e.downcast_ref::<StoreError>().is_some() {
                return passed_as::<StoreError, _, _>(e);
            }
            let why = e.to_string();
            e.change_context(FetchError::Remote {
                name: self.name.clone(),
                why,
            })
        })
    }
}

impl std::fmt::Display for Totals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} job(s), sent {}, received {}",
            self.jobs,
            human(self.sent),
            human(self.received)
        )
    }
}
