//! The worker's side (D-211): `xin worker serve`.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use fs_err as fs;
use xin_remote::mux::{Channel, Mux};
use xin_remote::wire::{PushError, Wanted, dec, msg, offer, read_msg, write_msg};
use xin_sandbox::exec::Status;
use xin_sandbox::holes::Holes;
use xin_sandbox::{BuildJob, Hints, Limits, Outcome};
use xin_store::{
    Forbidden, GcOptions, Ih, ImportMode, Oh, Pass, Report, Store, StoreError, Value, from_value,
    io_kind, passed, to_value,
};

use super::gate::Gate;
use super::left::{self, Finished, Left, Starter, Theirs};
use super::{Ended, FailureMsg, Objects, PROTOCOL, Run, WorkerError, closure, safe};
use crate::eval::size;
use crate::sched::Budget;
use crate::world::Builder;

type Result<T, E = Report<WorkerError>> = std::result::Result<T, E>;

/// How long the jobs of a lost connection that don't go on may take to end before the process is
/// ended.
const STUCK: Duration = Duration::from_secs(120);
/// How often a job looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(50);
/// Objects named in one message.
const NAMED: usize = 10_000;

/// What the worker's process knows of its machine.
#[derive(Default)]
pub struct Host {
    /// This user's processes end with the last login, so a job can't outlive the connection.
    pub ends_with_login: bool,
    /// Called once the connection is lost: nobody reads what we print any more.
    pub lost: Option<Box<dyn FnOnce() + Send>>,
}

/// Serve one connection, until it ends: run the jobs that come, in `store`, with `builder`, within
/// `budget`. Jobs that run as it is lost go on, and are waited for. Returns the objects that were
/// used.
pub fn serve(
    store: &Store,
    builder: &dyn Builder,
    budget: Budget,
    host: Host,
    r: impl Read + Send + 'static,
    w: impl Write + Send + 'static,
) -> BTreeSet<Oh> {
    let (mux, opened) = Mux::server(r, w);
    let mux = Arc::new(mux);
    let served = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicUsize::new(0));
    {
        // A dead network leaves the pipes open, and a thread may be stuck writing to one.
        let (mux, served, running) = (Arc::downgrade(&mux), served.clone(), running.clone());
        let lost = host.lost;
        std::thread::spawn(move || {
            while mux.upgrade().is_some_and(|m| m.lost().is_none()) {
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Some(f) = lost {
                f();
            }
            let mut idle = Instant::now();
            while idle.elapsed() < STUCK && !served.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                if running.load(Ordering::Relaxed) > 0 {
                    idle = Instant::now();
                }
            }
            if !served.load(Ordering::Relaxed) {
                std::process::exit(1);
            }
        });
    }
    let site = Here {
        store,
        builder,
        gate: Gate::new(budget),
        used: Mutex::default(),
        ends_with_login: host.ends_with_login,
        session: OnceLock::new(),
        running,
    };
    std::thread::scope(|s| {
        for ch in opened {
            let site = &site;
            s.spawn(move || {
                if let Err(e) = site.answer(&ch) {
                    // If it is still there to hear it.
                    let why = Value::object([("error", Value::str(e.to_string()))]);
                    let _ = write_msg(&mut BufWriter::new(&ch), &why);
                }
            });
        }
    });
    served.store(true, Ordering::Relaxed);
    site.used.into_inner().unwrap_or_else(|e| e.into_inner())
}

struct Here<'a> {
    store: &'a Store,
    builder: &'a dyn Builder,
    gate: Gate,
    used: Mutex<Objects>,
    ends_with_login: bool,
    session: OnceLock<Session<'a>>,
    /// Jobs that run.
    running: Arc<AtomicUsize>,
}

/// Who is at the other end.
struct Session<'a> {
    left: Left<'a>,
    /// The build: its other connections have the same.
    build: String,
}

/// What the other side said while its job runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Heard {
    Nothing,
    Cancel,
    Lost,
}

/// All that may come while a job runs is a cancel, or the end.
fn heard(ch: &Channel, timeout: Duration) -> Heard {
    if !ch.ready(timeout) {
        return Heard::Nothing;
    }
    match read_msg(&mut &*ch) {
        Err(_) if ch.lost() => Heard::Lost,
        _ => Heard::Cancel,
    }
}

/// Counted until it is dropped.
struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn new(n: &'a AtomicUsize) -> Counted<'a> {
        n.fetch_add(1, Ordering::Relaxed);
        Counted(n)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn yes(key: &str) -> Value {
    Value::object([(key, Value::Bool(true))])
}

impl<'a> Here<'a> {
    /// One channel: a hello, a job, outputs to bring home, or a goodbye.
    fn answer(&self, ch: &Channel) -> Result<()> {
        let (mut r, mut w) = (ch, BufWriter::with_capacity(256 << 10, ch));
        let gone = || PushError::Protocol("the other side hung up".into());
        let next = |r: &mut &Channel| -> Result<BTreeMap<String, Value>> {
            read_msg(r).pass()?.ok_or_else(gone).pass()
        };
        let mut m = next(&mut r)?;
        if m.contains_key("hello") {
            return self.hello(&m, &mut w);
        }
        if let Some(get) = m.get("get") {
            let roots: Vec<Oh> = dec(get).pass()?;
            let (objects, nix) = closure(self.store, roots, BTreeSet::new()).pass()?;
            offer(self.store, &objects, &nix, &mut r, &mut w).pass()?;
            write_msg(&mut w, &yes("sent")).pass()?;
            return w.flush().pass();
        }
        if let Some(ihs) = m.get("forget") {
            let ihs: Vec<Ih> = dec(ihs).pass()?;
            self.session()?.left.forget(&ihs)?;
            write_msg(&mut w, &yes("forgot")).pass()?;
            return w.flush().pass();
        }
        if let Some(run) = m.get("attach") {
            let run: Run = dec(run).pass()?;
            if let Some(t) = self.session()?.left.find(&run.ask())? {
                return self.follow(ch, t, &run, &mut w);
            }
            write_msg(&mut w, &yes("none")).pass()?;
            w.flush().pass()?;
            m = next(&mut r)?;
        }
        if let Some(holes) = m.get("holes?") {
            // Before its inputs travel: they may be big, and the GPU isn't here.
            let holes: Holes = dec(holes).pass()?;
            holes.open().map_err(WorkerError::Holes)?;
            write_msg(&mut w, &yes("open")).pass()?;
            w.flush().pass()?;
            m = next(&mut r)?;
        }
        if let Some(have) = m.get("have?") {
            let wanted = Wanted::answer(self.store, have, &mut w).pass()?;
            loop {
                m = next(&mut r)?;
                if wanted.take(self.store, &m, &mut r).pass()?.is_none() {
                    break;
                }
            }
        }
        let Some(run) = m.get("run") else {
            return Err(PushError::Protocol("expected a job to run".into())).pass();
        };
        let run: Run = dec(run).pass()?;
        let job = BuildJob::from_recipe(&run.recipe).pass()?;
        if job.recipe().encode_with_id::<Ih>().1 != run.ih {
            return Err(Report::new(WorkerError::OtherXin(
                env!("CARGO_PKG_VERSION").into(),
            )));
        }
        let (objects, nix) = super::needs(self.store, &job, &Objects::new()).pass()?;
        // A copied Nix path is an object too.
        let copies =
            nix.iter()
                .filter_map(|p| match self.store.nix_import(p).ok().flatten()?.mode {
                    ImportMode::Copied(oh) => Some(oh),
                    ImportMode::Rooted => None,
                });
        self.uses(copies.chain(objects));
        write_msg(&mut w, &yes("arrived")).pass()?;
        w.flush().pass()?;
        self.run(ch, &run, &job, &mut w)
    }

    fn uses(&self, objects: impl IntoIterator<Item = Oh>) {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        used.extend(objects);
    }

    fn session(&self) -> Result<&Session<'a>> {
        let none = || PushError::Protocol("it didn't say hello".into());
        self.session.get().ok_or_else(none).pass()
    }

    /// Who we are, and what is here: nothing is removed while the connection lasts.
    fn hello(&self, m: &BTreeMap<String, Value>, w: &mut impl Write) -> Result<()> {
        let b = self.gate.budget();
        let mut hello = BTreeMap::from([
            ("v".to_owned(), Value::Int(PROTOCOL)),
            ("cpus".into(), Value::Int(b.cpus.len() as i64)),
            ("memory".into(), Value::Int(safe(b.memory_bytes) as i64)),
            ("xin".into(), Value::str(env!("CARGO_PKG_VERSION"))),
            ("ends_with_login".into(), Value::Bool(self.ends_with_login)),
        ]);
        // Jobs of another build may run: that is allowed for.
        if m.get("measure") == Some(&Value::Bool(true)) {
            let (score, new) = crate::speed::measured(self.store, &b.cpus);
            hello.insert("score".into(), Value::Int(safe(score) as i64));
            hello.insert("measured".into(), Value::Bool(new));
        }
        // Another version's hello may have neither.
        if let (Some(Value::Str(home)), Some(Value::Str(build))) = (m.get("home"), m.get("build")) {
            let left = Left::new(self.store, home)?;
            let list = to_value(&left.list()?).pass::<StoreError>().pass()?;
            hello.insert("left".into(), list);
            let build = build.clone();
            let _ = self.session.set(Session { left, build });
        }
        write_msg(w, &Value::Object(hello)).pass()?;
        // Another connection may just be storing one: without its manifest, it isn't whole.
        let mut objects = self.store.objects();
        objects.retain(|oh| self.store.has_object(oh));
        for some in objects.chunks(NAMED) {
            let sizes = some
                .iter()
                .map(|oh| Ok((*oh, size(self.store, oh).pass()?)));
            let sizes: BTreeMap<Oh, u64> = sizes.collect::<Result<_>>()?;
            write_msg(w, &msg("objects", &sizes).pass()?).pass()?;
        }
        let mut nix = self.store.nix_paths();
        nix.retain(|p| self.store.nix_available(p));
        for some in nix.chunks(NAMED) {
            write_msg(w, &msg("nix", &some).pass()?).pass()?;
        }
        write_msg(w, &yes("all")).pass()?;
        w.flush().pass()
    }

    fn started(&self, run: &str, with: &[String], w: &mut impl Write) -> Result<()> {
        let started = Value::object([
            (
                "started",
                Value::Array(with.iter().map(Value::str).collect()),
            ),
            ("run", Value::str(run)),
        ]);
        write_msg(w, &started).pass()?;
        w.flush().pass()
    }

    /// Run `job` once there is room, and say how it ended.
    fn run(
        &self,
        ch: &Channel,
        run: &Run,
        job: &BuildJob,
        w: &mut BufWriter<&Channel>,
    ) -> Result<()> {
        // It didn't start yet: also if the connection is lost, it just doesn't.
        let cancelled = || ch.ready(Duration::ZERO);
        let reserve = (!run.alone).then_some(run.reserve);
        let Some(grant) = self
            .gate
            .enter(run.cpus(), reserve, run.priority, &cancelled)
            .map_err(WorkerError::NoRoom)?
        else {
            return Ok(());
        };
        let holes = match &run.holes {
            Some(h) => Some(Arc::new(h.open().map_err(WorkerError::Holes)?)),
            None => None,
        };
        let with: Vec<String> = holes.iter().flat_map(|h| h.words()).collect();
        let session = self.session()?;
        // A check compares runs: each is one of its own, and ends with the connection.
        let ours = match run.check {
            Some(_) => None,
            None => match session.left.start(&run.ask(), with.clone())? {
                left::Start::Ours(o) => Some(o),
                left::Start::Theirs(t) => {
                    drop(grant);
                    return self.follow(ch, t, run, w);
                }
            },
        };
        let _running = Counted::new(&self.running);
        let id = ours.as_ref().map_or("", |o| &o.about.run);
        // If the connection was lost just now, another one may wait for it already: it goes on.
        let _ = self.started(id, &with, w);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut forbidden = run.forbidden();
        if let Some(home) = std::env::var_os("HOME").filter(|h| h.len() > 1) {
            forbidden.push(Forbidden::new("$HOME", home.as_encoded_bytes()));
        }
        let hints = Hints {
            job_id: run.job_id.clone(),
            group: run.group.clone(),
            limits: Limits {
                cpus: grant.cpus.clone(),
                memory_bytes: run.memory_bytes,
                pids: run.pids,
            },
            timeout: run.timeout_ms.map(Duration::from_millis),
            forbidden,
            snapshot: run.snapshot,
            cancel: Some(cancel.clone()),
            trace: run.trace,
            check: run.check.clone(),
            holes,
            ..Hints::default()
        };
        let over = AtomicBool::new(false);
        let out = std::thread::scope(|s| {
            s.spawn(|| {
                let mut starter = Starter::Waits;
                while !over.load(Ordering::Relaxed) {
                    match starter {
                        Starter::Waits => match heard(ch, LOOK) {
                            Heard::Nothing => {}
                            Heard::Cancel => starter = Starter::Cancelled,
                            Heard::Lost => starter = Starter::Lost,
                        },
                        _ => std::thread::sleep(LOOK),
                    }
                    let kill = match &ours {
                        // What can't be read is no reason to kill it.
                        Some(o) => o.unwanted(starter, &session.build).unwrap_or(false),
                        None => starter != Starter::Waits,
                    };
                    if kill {
                        cancel.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            });
            let out = self
                .builder
                .run_build_into(self.store, self.store, job, &hints);
            over.store(true, Ordering::Relaxed);
            out
        });
        drop(grant);
        let f = match out.pass().and_then(|out| self.finished(&out)) {
            Ok(f) => f,
            Err(e) => {
                if let Some(o) = ours {
                    o.failed(&e.to_string());
                }
                return Err(e);
            }
        };
        if let Some(mut o) = ours
            && !matches!(f.ended.failure, Some(FailureMsg::Cancelled))
            // Before it is sent: it may not arrive. A full disk is no reason not to send it.
            && let Err(e) = o.done(&f)
        {
            o.failed(&e.to_string());
        }
        self.send_back(&f, w)
    }

    /// Wait for a job another connection started, and say how it ended.
    fn follow(
        &self,
        ch: &Channel,
        mut t: Theirs,
        run: &Run,
        w: &mut BufWriter<&Channel>,
    ) -> Result<()> {
        self.started(&t.about.run, &t.about.with, w)?;
        let end = Cell::new(None);
        let ended = || {
            if end.get().is_none() {
                end.set(match heard(ch, Duration::ZERO) {
                    Heard::Nothing if t.over().unwrap_or(false) => Some(Heard::Nothing),
                    Heard::Nothing => None,
                    h => Some(h),
                });
            }
            end.get().is_some()
        };
        // It takes its room here too: the other process's jobs are none of this one's.
        let reserve = (!run.alone).then_some(run.reserve);
        let _room = self.gate.enter(run.cpus(), reserve, u64::MAX, &ended);
        while !ended() {
            std::thread::sleep(LOOK);
        }
        match end.get() {
            Some(Heard::Lost) => return Ok(()),
            Some(Heard::Cancel) => {
                t.cancel(&self.session()?.build)?;
                // It is killed in a moment, unless another build waits for it.
                let start = Instant::now();
                while !t.over()? && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(LOOK);
                }
                return Ok(());
            }
            _ => {}
        }
        let Some(f) = t.finished()? else {
            return Err(Report::new(WorkerError::Ended {
                ends_with_login: self.ends_with_login,
            }));
        };
        self.send_back(&f, w)
    }

    fn finished(&self, out: &Outcome) -> Result<Finished> {
        let (outputs, failure) = match &out.status {
            Status::Built { outputs, .. } => (outputs.clone(), None),
            Status::Failed(f) => (BTreeMap::new(), Some(FailureMsg::from(f))),
        };
        // The simulator's builds have none.
        let record = match out.record.as_str() {
            "" => Value::Null,
            p => {
                let bytes = fs::read(self.store.root().join(p)).pass()?;
                Value::decode_lenient(&bytes).pass::<StoreError>().pass()?
            }
        };
        let text = |log| self.store.read_log_bytes(log).unwrap_or_default();
        let sizes = outputs
            .values()
            .map(|oh| Ok((*oh, size(self.store, oh).pass()?)));
        Ok(Finished {
            ended: Ended {
                sizes: sizes.collect::<Result<_>>()?,
                outputs,
                failure,
                wall_ms: safe(out.wall.as_millis() as u64),
                usage: (&out.usage).into(),
                stdout: out.stdout,
                stderr: out.stderr,
                record,
                captures: out.captures.iter().map(Into::into).collect(),
                captures_total: safe(out.captures_total),
                info: out.info.clone(),
            },
            stdout: text(&out.stdout),
            stderr: text(&out.stderr),
        })
    }

    /// How it ended, with its logs. Its outputs are fetched from here if they are needed.
    fn send_back(&self, f: &Finished, w: &mut BufWriter<&Channel>) -> Result<()> {
        let outputs = f.ended.outputs.values().copied();
        let (objects, _) = closure(self.store, outputs, BTreeSet::new()).pass()?;
        // Before they are known to be here.
        self.uses(objects);
        write_msg(w, &msg("ended", &f.ended).pass()?).pass()?;
        for (name, text) in [("stdout", &f.stdout), ("stderr", &f.stderr)] {
            let head = [
                ("log", Value::str(name)),
                ("bytes", Value::Int(text.len() as i64)),
            ];
            write_msg(w, &Value::object(head)).pass()?;
            w.write_all(text).pass()?;
        }
        w.flush().pass()
    }
}

/// Which objects a worker's store used when (ms), by id: for [`clean`].
const USED: &str = "cache/worker-used.json";

/// After a run (D-211): note that `used` were, then remove what was used longest ago until the
/// objects take at most `cache` bytes, and all that isn't an object: runs, logs, claims and failed
/// attempts are at home. Results that wait for the next build stay. Nothing while another connection
/// uses the store: it will do it. Returns how many objects went.
pub fn clean(store: &Store, used: &BTreeSet<Oh>, cache: u64) -> Result<usize> {
    let _lock = match store.lock_exclusive() {
        Ok(l) => l,
        Err(e) if matches!(e.current_context(), StoreError::InUse(_)) => {
            note(store, used)?;
            return Ok(0);
        }
        Err(e) => return Err(passed(e)),
    };
    let times = note(store, used)?;
    let waited_for = left::clean(store)?;
    for d in ["d", "r", "p", "x", "l", "failed"] {
        for e in fs::read_dir(store.root().join(d)).pass()? {
            xin_store::store::force_remove(&e.pass()?.path()).pass()?;
        }
    }
    // Nothing is a root here: a dry GC names every object, with its size.
    let all = GcOptions {
        dry_run: true,
        ..GcOptions::default()
    };
    let mut objects = store.gc(&all).pass()?.deleted;
    objects.sort_by_key(|(oh, _)| {
        let last = times.get(oh).copied().unwrap_or(0);
        std::cmp::Reverse((waited_for.contains(oh), last))
    });
    let mut total = 0;
    let old: BTreeSet<Oh> = objects
        .iter()
        .filter(|(oh, bytes)| {
            total += bytes;
            total > cache && !waited_for.contains(oh)
        })
        .map(|(oh, _)| *oh)
        .collect();
    let kept = store.forget(&old, false, true).pass()?;
    Ok(kept.values().filter(|by| by.is_empty()).count())
}

/// `used` are used now; returns when each object was last, as far as is known.
fn note(store: &Store, used: &BTreeSet<Oh>) -> Result<BTreeMap<Oh, i64>> {
    let path = store.root().join(USED);
    let old = match fs::read(&path) {
        Ok(b) => Value::decode_lenient(&b)
            .ok()
            .and_then(|v| from_value(&v).ok())
            .unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(passed(e)),
    };
    let mut times: BTreeMap<Oh, i64> = old;
    times.retain(|oh, _| store.has_object(oh));
    let now = jiff::Timestamp::now().as_millisecond();
    times.extend(used.iter().map(|oh| (*oh, now)));
    let v = to_value(&times).pass::<StoreError>().pass()?;
    store.write_cache_entry(&path, &v.pretty()).pass()?;
    Ok(times)
}

/// A file that says that a store is a worker's: what [`clean`] empties must not be anyone's store.
const MARK: &str = "xin-worker";

/// Open the worker's store in `dir`, or make it.
pub fn open(dir: &Path) -> Result<Store> {
    let mark = dir.join(MARK);
    let there = match fs::read_dir(dir) {
        Ok(mut it) => it.next().is_some(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(passed(e)),
    };
    if !there {
        match Store::init(dir, Default::default()) {
            Ok(s) => {
                fs::write(
                    &mark,
                    "This store is a xin worker's: a cache, which xin empties.\n",
                )
                .pass()?;
                return Ok(s);
            }
            // Another connection just made it.
            Err(e) if io_kind(&e).is_none() => {}
            Err(e) => return Err(passed(e)),
        }
    }
    // A moment for that other one to say so.
    for _ in 0..50 {
        if mark.exists() {
            return Store::open(dir, None).pass();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(Report::new(WorkerError::NotAWorkers(dir.to_owned())))
}
