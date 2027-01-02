//! This side of a worker (D-211).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_remote::mux::{Channel, Mux};
use xin_remote::wire::{PushError, Wanted, answer, dec, msg, offer, offered, read_msg, write_msg};
use xin_remote::{FetchError, Fetched};
use xin_sandbox::exec::{ExecError, Status};
use xin_sandbox::{BuildJob, Hints, Outcome, Ref};
use xin_store::{
    Ih, NixPath, Oh, Pass, Report, Store, StoreError, Value, from_value, human, passed_as,
};

use super::{Ended, NixPaths, Objects, PROTOCOL, Run, WorkerError, needs};
use crate::speed::{self, SAME};
use crate::world::{Need, Room, Site};

type Result<T, E = Report<WorkerError>> = std::result::Result<T, E>;

/// Uploads at a time (and downloads, which the evaluator counts): one fills the link, the second
/// lets a small job past a big one.
const TRANSFERS: usize = 2;
/// A worker that couldn't be reached is tried again after this long.
const AGAIN: Duration = Duration::from_secs(30);
/// … and, if no job has to go there, is asked again what it has after this long.
const ASK_AGAIN: Duration = Duration::from_secs(300);
/// … and if it was there before, after this long,
const AGAIN_LOST: Duration = Duration::from_secs(5);
/// for this long, while its jobs wait for it.
const PATIENCE: Duration = Duration::from_secs(600);
/// A job goes over to a new connection this often, if each lasts for less than [`LASTED`].
const TRIES: usize = 5;
const LASTED: Duration = Duration::from_secs(60);

/// A connection to `xin worker serve`: its output and input, and the `ssh` that carries them.
pub struct Link {
    pub r: Box<dyn Read + Send>,
    pub w: Box<dyn Write + Send>,
    pub child: Option<Child>,
}

type Connect = Box<dyn Fn() -> io::Result<Link> + Send + Sync>;
type Say = Box<dyn Fn(&str) + Send + Sync>;

/// A worker, connected once a job goes there.
pub struct Worker {
    name: String,
    connect: Connect,
    /// Hears what happens to the connection.
    say: Say,
    patience: Duration,
    /// This one among the builds that use the worker.
    build: String,
    /// The id of the store we build for: the worker keeps results for it.
    home: OnceLock<String>,
    conn: Mutex<Conn>,
    /// Somebody asks what is there; and it was said, or it can't be reached.
    asking: AtomicBool,
    learned: AtomicBool,
    /// Since when it can't be reached, if it can't.
    failed: Mutex<Option<Instant>>,
    /// What it has for its jobs, unless it can't be reached.
    /// Of its CPUs, if the user said so.
    speed: Option<u32>,
    /// How fast this machine measured itself, and whether that was now.
    score: OnceLock<(u64, bool)>,
    room: Mutex<Option<Room>>,
    /// Its jobs run here if it can't be reached.
    optional: bool,
    /// Since when the connection is lost, if it is.
    lost: Mutex<Option<Instant>>,
    /// The last run of each job (by its recipe's hash) there whose result is here, and the outputs
    /// that are to come.
    had: Mutex<BTreeMap<Ih, (String, Vec<Oh>)>>,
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
    hello: Hello,
    /// Nix paths it said it has: they may not all be usable, so they are offered all the same.
    nix: NixPaths,
}

/// What the worker said at first.
#[derive(Default)]
struct Hello {
    ends_with_login: bool,
    room: Option<Room>,
    /// How fast it measured itself, and whether that was now.
    score: Option<(u64, bool)>,
    /// Jobs of earlier connections, with their outputs if they ended.
    left: BTreeMap<Ih, Option<Vec<Oh>>>,
}

/// What the worker has, for this connection, which keeps it there: what it said it has, what was
/// offered and arrived there, or is on its way.
#[derive(Default)]
struct There {
    objects: Objects,
    /// Of those it said it has, or made.
    sizes: BTreeMap<Oh, u64>,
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

    fn open(link: Link, home: &str, build: &str, measure: bool) -> Result<Arc<Connection>> {
        let mut conn = Connection {
            mux: Some(Mux::client(link.r, link.w)),
            child: Mutex::new(link.child),
            there: Mutex::default(),
            moved: Condvar::new(),
            up: Slots::new(TRANSFERS),
            hello: Hello::default(),
            nix: NixPaths::new(),
        };
        let ch = conn.mux().open().pass()?;
        let hello = Value::object([
            ("hello", Value::Int(PROTOCOL)),
            ("home", Value::str(home)),
            ("build", Value::str(build)),
            ("measure", Value::Bool(measure)),
        ]);
        write_msg(&mut BufWriter::new(&ch), &hello).pass()?;
        let m = answer(&mut &ch).pass()?;
        match m.get("v") {
            Some(Value::Int(v)) if *v == PROTOCOL => {}
            _ => return Err(Report::new(WorkerError::OtherXin(version(&m)))),
        }
        conn.hello = Hello {
            ends_with_login: m.get("ends_with_login") == Some(&Value::Bool(true)),
            room: match (m.get("cpus"), m.get("memory")) {
                (Some(Value::Int(c)), Some(Value::Int(m))) => Some(Room {
                    cpus: *c as usize,
                    memory_bytes: *m as u64,
                    speed: SAME,
                }),
                _ => None,
            },
            score: match m.get("score") {
                Some(Value::Int(n)) => {
                    Some((*n as u64, m.get("measured") == Some(&Value::Bool(true))))
                }
                _ => None,
            },
            left: m
                .get("left")
                .map(dec)
                .transpose()
                .pass()?
                .unwrap_or_default(),
        };
        let mut sizes: BTreeMap<Oh, u64> = BTreeMap::new();
        loop {
            let m = answer(&mut &ch).pass()?;
            if let Some(o) = m.get("objects") {
                sizes.append(&mut dec(o).pass()?);
            } else if let Some(n) = m.get("nix") {
                conn.nix.append(&mut dec(n).pass()?);
            } else if m.contains_key("all") {
                break;
            } else {
                return Err(unexpected(&m)).pass();
            }
        }
        conn.there = Mutex::new(There {
            objects: sizes.keys().copied().collect(),
            sizes,
            ..There::default()
        });
        let conn = Arc::new(conn);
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

/// Where it is noted that a job (by its recipe's hash) started at a worker, until how it ended is
/// known: if this process dies, the next one looks for it there (D-211).
fn note_path(store: &Store, ih: &Ih) -> PathBuf {
    store.root().join("cache/away").join(ih.digest.to_hex())
}

/// The worker where `ih` was left running, as far as is known.
pub(crate) fn left_at(store: &Store, ih: &Ih) -> Option<String> {
    fs::read_to_string(note_path(store, ih)).ok()
}

/// … which doesn't matter any more.
pub(crate) fn not_left(store: &Store, ih: &Ih) {
    let _ = fs::remove_file(note_path(store, ih));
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
            say: Box::new(|_| {}),
            patience: PATIENCE,
            build: xin_store::store::new_uuid(),
            home: OnceLock::new(),
            conn: Mutex::new(Conn::No),
            asking: AtomicBool::new(false),
            learned: AtomicBool::new(false),
            failed: Mutex::default(),
            room: Mutex::default(),
            speed: None,
            score: OnceLock::new(),
            optional: false,
            lost: Mutex::default(),
            had: Mutex::default(),
            latest: Mutex::default(),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            jobs: AtomicU64::new(0),
        }
    }

    /// `say` hears that the connection was lost, and what becomes of it.
    pub fn telling(mut self, say: impl Fn(&str) + Send + Sync + 'static) -> Worker {
        self.say = Box::new(say);
        self
    }

    /// Jobs may go there, and none has to: that it can't be reached is no failure, and is said.
    pub fn optional(mut self) -> Worker {
        self.optional = true;
        self
    }

    /// A CPU there is `thousandths` of one here: it isn't measured.
    pub fn cpu_speed(mut self, thousandths: u32) -> Worker {
        self.speed = Some(thousandths);
        self
    }

    /// What is known once it is connected to, or asked; nothing of it waits for the connection.
    fn ready(&self, store: &Store) {
        self.home.get_or_init(|| store.header().store_id.clone());
        if self.speed.is_none() {
            self.score.get_or_init(|| speed::here(store));
        }
    }

    /// What it has, with the speed of its CPUs.
    fn room_of(&self, hello: &Hello) -> Option<Room> {
        let mut room = hello.room?;
        if let Some(s) = self.speed {
            room.speed = s;
        } else if let (Some((there, new)), Some((here, new_here))) = (hello.score, self.score.get())
        {
            room.speed = speed::relative(there, *here);
            if new || *new_here {
                (self.say)(&format!(
                    "measured: a CPU there is {:.2} times as fast as one here",
                    f64::from(room.speed) / f64::from(SAME)
                ));
            }
        }
        Some(room)
    }

    /// Jobs wait this long for a lost connection (default: 10 minutes).
    pub fn patience(mut self, patience: Duration) -> Worker {
        self.patience = patience;
        self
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
            Conn::Up(c) => match c.mux().lost() {
                None => return Ok(c.clone()),
                Some(why) => {
                    *lock(&self.lost) = Some(Instant::now());
                    (self.say)(&format!("the connection is lost: {why}; connecting again"));
                }
            },
            Conn::Failed(at, why) => {
                let again = match *lock(&self.lost) {
                    Some(_) => AGAIN_LOST,
                    None => AGAIN,
                };
                if at.elapsed() < again {
                    return Err(Report::new(WorkerError::Unreachable(why.clone())));
                }
            }
            Conn::No => {}
        }
        let home = self.home.get().expect("known before we connect");
        let opened = (self.connect)()
            .pass()
            .and_then(|link| Connection::open(link, home, &self.build, self.speed.is_none()));
        let out = match opened {
            Ok(c) => {
                if lock(&self.lost).take().is_some() {
                    (self.say)("connected again");
                }
                *lock(&self.latest) = Arc::downgrade(&c);
                *lock(&self.room) = self.room_of(&c.hello);
                *lock(&self.failed) = None;
                *conn = Conn::Up(c.clone());
                Ok(c)
            }
            Err(e) => {
                let why = e.to_string();
                *lock(&self.room) = None;
                *lock(&self.failed) = Some(Instant::now());
                *conn = Conn::Failed(Instant::now(), why.clone());
                Err(e.change_context(WorkerError::Unreachable(why)))
            }
        };
        self.learned.store(true, Ordering::Release);
        out
    }

    /// The connection, if there is one.
    fn up(&self) -> Option<Arc<Connection>> {
        let latest = lock(&self.latest).upgrade();
        latest.filter(|c| c.mux().lost().is_none())
    }

    /// Whether a lost connection may come back.
    fn may_come_back(&self) -> bool {
        lock(&self.lost).is_some_and(|t| t.elapsed() < self.patience)
    }

    /// `f`, again on each new connection if the one it has is lost; `waits`: for one that isn't
    /// there at once.
    fn persist<T>(
        &self,
        store: &Store,
        cancelled: &dyn Fn() -> bool,
        waits: &dyn Fn() -> bool,
        mut f: impl FnMut(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.ready(store);
        let mut tries = 0;
        loop {
            let conn = match self.connection() {
                Ok(c) => c,
                Err(_) if self.may_come_back() && waits() && !cancelled() => {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let since = Instant::now();
            match f(&conn) {
                Err(e) if conn.mux().lost().is_some() && !cancelled() => {
                    if since.elapsed() > LASTED {
                        tries = 0;
                    }
                    tries += 1;
                    if tries > TRIES {
                        return Err(e);
                    }
                }
                r => return r,
            }
        }
    }

    /// At the end of a build: what was kept there for `store` and is here needn't be any more.
    pub fn bye(&self, store: &Store) {
        let conn = lock(&self.latest).upgrade();
        let Some(conn) = conn.filter(|c| c.mux().lost().is_none()) else {
            return;
        };
        let here = |outs: &[Oh]| outs.iter().all(|oh| store.available(oh));
        let had = lock(&self.had);
        let had = had.iter().filter(|(_, (_, outs))| here(outs));
        // Of earlier builds; a failure is still to be told.
        let left = conn.hello.left.iter().filter(|(_, outs)| {
            outs.as_ref()
                .is_some_and(|outs| !outs.is_empty() && here(outs))
        });
        let ihs: BTreeSet<Ih> = had.map(|h| *h.0).chain(left.map(|l| *l.0)).collect();
        if ihs.is_empty() {
            return;
        }
        let forget = || -> Result<()> {
            let ch = conn.mux().open().pass()?;
            write_msg(&mut BufWriter::new(&ch), &msg("forget", &ihs).pass()?).pass()?;
            let end = Instant::now() + Duration::from_secs(5);
            let late = || Instant::now() > end;
            let mut r = CancellableRead {
                ch: &ch,
                cancelled: &late,
            };
            answer(&mut r).pass()?;
            Ok(())
        };
        // Else it is kept for a while.
        let _ = forget();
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
        let cancelled = || {
            let c = hints.cancel.as_ref();
            c.is_some_and(|c| c.load(Ordering::Relaxed))
        };
        let begun = Cell::new(false);
        let once = |with| {
            if !begun.replace(true) {
                // Without it, the next build may run the job here.
                let _ = store.write_cache_entry(&note_path(store, &ih), self.name.as_bytes());
                if self.jobs.fetch_add(1, Ordering::Relaxed) == 0
                    && let Some(c) = lock(&self.latest).upgrade()
                    && c.hello.ends_with_login
                {
                    (self.say)(
                        "jobs there end if the connection is lost: run \"loginctl enable-linger\" \
                         there once, and they go on",
                    );
                }
                started(with);
            }
        };
        let waits = || begun.get() || !need.either;
        let got = self.persist(store, &cancelled, &waits, |conn| {
            self.run_on(conn, store, target, job, ih, hints, need, &begun, &once)
        });
        match got {
            Err(_) if cancelled() => {
                let conn = lock(&self.latest).upgrade();
                if !begun.get() || conn.is_some_and(|c| c.mux().lost().is_none()) {
                    not_left(store, &ih);
                } else {
                    let id = hints.job_id.as_deref().unwrap_or("a job");
                    (self.say)(&format!("not connected, so {id} isn't stopped there"));
                }
                Ok(never_ran(ih))
            }
            Err(e) if begun.get() && matches!(e.current_context(), WorkerError::Unreachable(_)) => {
                let why = e.to_string();
                Err(e.change_context(WorkerError::GoesOn(why)))
            }
            r => {
                not_left(store, &ih);
                r
            }
        }
    }

    /// … on one connection. `begun`: it started, perhaps on an earlier one; `started`: to call
    /// when it does.
    #[allow(clippy::too_many_arguments)]
    fn run_on(
        &self,
        conn: &Connection,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        ih: Ih,
        hints: &Hints,
        need: &Need,
        begun: &Cell<bool>,
        started: &dyn Fn(Vec<String>),
    ) -> Result<Outcome> {
        let ch = conn.mux().open().pass()?;
        let (mut r, mut w) = (&ch, BufWriter::with_capacity(256 << 10, &ch));
        let cancelled = || {
            let c = hints.cancel.as_ref();
            c.is_some_and(|c| c.load(Ordering::Relaxed))
        };

        let had = lock(&self.had).get(&ih).map(|(run, _)| run.clone());
        let run = Run::new(ih, job.recipe(), hints, need, had);
        // It ran there, or does, and the connection was lost.
        let mut going = None;
        let mut sent = 0;
        let mut there = None;
        if begun.get() || conn.hello.left.contains_key(&ih) {
            write_msg(&mut w, &msg("attach", &run).pass()?).pass()?;
            w.flush().pass()?;
            there = Some(answer(&mut r).pass()?).filter(|m| !m.contains_key("none"));
            // A check's runs aren't kept: it starts again.
            if there.is_none() && begun.get() && hints.check.is_none() {
                return Err(Report::new(WorkerError::Ended {
                    ends_with_login: conn.hello.ends_with_login,
                }));
            }
        }
        if there.is_none() {
            (going, sent) = match self.send_job(conn, store, job, hints, &run, &cancelled, &ch)? {
                Some((g, sent)) => (Some(g), sent),
                None => return Ok(never_ran(ih)),
            };
        }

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
        let mut this = String::new();
        let ended: Ended = loop {
            let m = match there.take() {
                Some(m) => m,
                None => match next(&mut r, &mut w)? {
                    Some(m) => m,
                    None => return Ok(never_ran(ih)),
                },
            };
            if m.contains_key("arrived") {
                if let Some(mut g) = going.take() {
                    g.arrived = true;
                }
            } else if let Some(Value::Array(with)) = m.get("started") {
                if let Some(Value::Str(run)) = m.get("run") {
                    this.clone_from(run);
                }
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

        {
            let mut t = lock(&conn.there);
            t.objects.extend(ended.outputs.values());
            t.sizes.extend(&ended.sizes);
        }
        let outputs: Vec<Oh> = match need.stays {
            true => vec![],
            false => ended.outputs.values().copied().collect(),
        };
        if need.bring {
            for oh in ended.outputs.values() {
                match self.bring(target, *oh, &cancelled) {
                    Err(_) if cancelled() => return Ok(never_ran(ih)),
                    r => r?,
                };
            }
        }
        let out = self.settle(store, target, job, ih, ended, sent, need.bring)?;
        lock(&self.had).insert(ih, (this, outputs));
        Ok(out)
    }

    /// Send a job with what it needs: what is on its way until it arrived, and its bytes. `None`:
    /// it was cancelled.
    #[allow(clippy::too_many_arguments)]
    fn send_job<'a>(
        &self,
        conn: &'a Connection,
        store: &Store,
        job: &BuildJob,
        hints: &Hints,
        run: &Run,
        cancelled: &dyn Fn() -> bool,
        ch: &Channel,
    ) -> Result<Option<(Going<'a>, u64)>> {
        let (mut r, mut w) = (ch, BufWriter::with_capacity(256 << 10, ch));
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
        let going = conn.going(&objects, &nix);
        let mut sent = 0;
        if !(going.objects.is_empty() && going.nix.is_empty()) {
            let _slot = conn.up.take();
            if cancelled() {
                return Ok(None);
            }
            let mut w = Cancellable {
                inner: &mut w,
                cancelled,
            };
            match offer(store, &going.objects, &going.nix, &mut r, &mut w) {
                Ok(s) => sent = s.bytes,
                Err(_) if cancelled() => return Ok(None),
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
        write_msg(&mut w, &msg("run", run).pass()?).pass()?;
        w.flush().pass()?;
        Ok(Some((going, sent)))
    }

    /// Bring `oh` here with its closure. If the connection is lost, the worker keeps it.
    fn bring(&self, store: &Store, oh: Oh, cancelled: &dyn Fn() -> bool) -> Result<Fetched> {
        self.persist(store, cancelled, &|| true, |conn| {
            self.bring_on(conn, store, oh, cancelled)
        })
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

    fn learn(&self, store: &Store, cancelled: &dyn Fn() -> bool) {
        self.ready(store);
        while !self.learned() && !cancelled() {
            if self.asking.swap(true, Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            // If it can't be reached, it has nothing.
            if let (Err(e), true) = (self.connection(), self.optional) {
                (self.say)(&format!("{e}; what it might have run runs here"));
            }
            self.asking.store(false, Ordering::Relaxed);
        }
    }

    fn learned(&self) -> bool {
        let again = lock(&self.failed).is_some_and(|t| t.elapsed() > ASK_AGAIN);
        self.learned.load(Ordering::Acquire) && !again
    }

    fn has(&self, oh: &Oh) -> bool {
        self.up()
            .is_some_and(|c| lock(&c.there).objects.contains(oh))
    }

    fn size(&self, oh: &Oh) -> Option<u64> {
        let c = self.up()?;
        let t = lock(&c.there);
        t.sizes.get(oh).copied().filter(|_| t.objects.contains(oh))
    }

    fn has_nix(&self, p: &NixPath) -> bool {
        self.up()
            .is_some_and(|c| c.nix.contains(p) || lock(&c.there).nix.contains(p))
    }

    fn room(&self) -> Option<Room> {
        *lock(&self.room)
    }

    fn speed(&self) -> Option<u64> {
        self.up()?.mux().speed()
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
