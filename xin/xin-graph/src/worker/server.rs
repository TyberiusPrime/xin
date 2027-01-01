//! The worker's side (D-211): `xin worker serve`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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
use super::{Ended, FailureMsg, Objects, PROTOCOL, Run, WorkerError, closure, safe};
use crate::sched::Budget;
use crate::world::Builder;

type Result<T, E = Report<WorkerError>> = std::result::Result<T, E>;

/// How long the jobs of a lost connection may take to end before the process is ended.
const STUCK: Duration = Duration::from_secs(120);

/// Serve one connection, until it ends: run the jobs that come, in `store`, with `builder`, within
/// `budget`. Returns the objects that were used.
pub fn serve(
    store: &Store,
    builder: &dyn Builder,
    budget: Budget,
    r: impl Read + Send + 'static,
    w: impl Write + Send + 'static,
) -> BTreeSet<Oh> {
    let (mux, opened) = Mux::server(r, w);
    let mux = Arc::new(mux);
    let served = Arc::new(AtomicBool::new(false));
    {
        // A dead network leaves the pipes open, and a thread may be stuck writing to one.
        let (mux, served) = (Arc::downgrade(&mux), served.clone());
        std::thread::spawn(move || {
            while mux.upgrade().is_some_and(|m| m.lost().is_none()) {
                std::thread::sleep(Duration::from_secs(1));
            }
            std::thread::sleep(STUCK);
            if !served.load(Ordering::Relaxed) {
                eprintln!("xin worker: the connection is lost, and its jobs don't end");
                std::process::exit(1);
            }
        });
    }
    let site = Here {
        store,
        builder,
        gate: Gate::new(budget),
        used: Mutex::default(),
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
}

impl Here<'_> {
    /// One channel: a hello, a job, or outputs to bring home.
    fn answer(&self, ch: &Channel) -> Result<()> {
        let (mut r, mut w) = (ch, BufWriter::with_capacity(256 << 10, ch));
        let gone = || PushError::Protocol("the other side hung up".into());
        let next = |r: &mut &Channel| -> Result<BTreeMap<String, Value>> {
            read_msg(r).pass()?.ok_or_else(gone).pass()
        };
        let mut m = next(&mut r)?;
        if m.contains_key("hello") {
            let b = self.gate.budget();
            let hello = Value::object([
                ("v", Value::Int(PROTOCOL)),
                ("cpus", Value::Int(b.cpus.len() as i64)),
                ("memory", Value::Int(safe(b.memory_bytes) as i64)),
                ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ]);
            write_msg(&mut w, &hello).pass()?;
            return w.flush().pass();
        }
        if let Some(get) = m.get("get") {
            let roots: Vec<Oh> = dec(get).pass()?;
            let (objects, nix) = closure(self.store, roots, BTreeSet::new()).pass()?;
            offer(self.store, &objects, &nix, &mut r, &mut w).pass()?;
            write_msg(&mut w, &Value::object([("sent", Value::Bool(true))])).pass()?;
            return w.flush().pass();
        }
        if let Some(holes) = m.get("holes?") {
            // Before its inputs travel: they may be big, and the GPU isn't here.
            let holes: Holes = from_value(holes)
                .map_err(|e| PushError::Protocol(e.to_string()))
                .pass()?;
            holes.open().map_err(WorkerError::Holes)?;
            write_msg(&mut w, &Value::object([("open", Value::Bool(true))])).pass()?;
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
        let run: Run = from_value(run)
            .map_err(|e| PushError::Protocol(e.to_string()))
            .pass()?;
        let job = BuildJob::from_recipe(&run.recipe).pass()?;
        if job.recipe().encode_with_id::<Ih>().1 != run.ih {
            return Err(Report::new(WorkerError::OtherXin(
                env!("CARGO_PKG_VERSION").into(),
            )));
        }
        let (objects, nix) = super::needs(self.store, &job, &Objects::new()).pass()?;
        {
            // A copied Nix path is an object too.
            let copies =
                nix.iter()
                    .filter_map(|p| match self.store.nix_import(p).ok().flatten()?.mode {
                        ImportMode::Copied(oh) => Some(oh),
                        ImportMode::Rooted => None,
                    });
            let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            used.extend(copies.chain(objects));
        }
        write_msg(&mut w, &Value::object([("arrived", Value::Bool(true))])).pass()?;
        w.flush().pass()?;
        let Some(out) = self.run(ch, &run, &job, &mut w)? else {
            return Ok(());
        };
        self.send_back(&out, &mut w)
    }

    /// Run `job` once there is room. `None`: it was cancelled before.
    fn run(
        &self,
        ch: &Channel,
        run: &Run,
        job: &BuildJob,
        w: &mut impl Write,
    ) -> Result<Option<Outcome>> {
        // All that may come now is a cancel, or the end.
        let cancelled = || ch.ready(Duration::ZERO);
        let reserve = (!run.alone).then_some(run.reserve);
        let Some(grant) = self
            .gate
            .enter(run.cpus(), reserve, run.priority, &cancelled)
            .map_err(WorkerError::NoRoom)?
        else {
            return Ok(None);
        };
        let holes = match &run.holes {
            Some(h) => Some(Arc::new(h.open().map_err(WorkerError::Holes)?)),
            None => None,
        };
        let with = holes.iter().flat_map(|h| h.words()).map(Value::str);
        let started = Value::object([("started", Value::Array(with.collect()))]);
        write_msg(w, &started).pass()?;
        w.flush().pass()?;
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
                while !over.load(Ordering::Relaxed) {
                    if ch.ready(Duration::from_millis(20)) {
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
        Ok(Some(out.pass()?))
    }

    /// How it ended, with its logs. Its outputs are fetched from here if they are needed.
    fn send_back(&self, out: &Outcome, w: &mut BufWriter<&Channel>) -> Result<()> {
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
        let ended = Ended {
            outputs: outputs.clone(),
            failure,
            wall_ms: safe(out.wall.as_millis() as u64),
            usage: (&out.usage).into(),
            stdout: out.stdout,
            stderr: out.stderr,
            record,
            captures: out.captures.iter().map(Into::into).collect(),
            captures_total: safe(out.captures_total),
            info: out.info.clone(),
        };
        write_msg(w, &msg("ended", &ended).pass()?).pass()?;
        for (name, log) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            let text = self.store.read_log_bytes(log).unwrap_or_default();
            let head = [
                ("log", Value::str(name)),
                ("bytes", Value::Int(text.len() as i64)),
            ];
            write_msg(w, &Value::object(head)).pass()?;
            w.write_all(&text).pass()?;
        }
        // Before they are known to be here.
        let (objects, _) =
            closure(self.store, outputs.values().copied(), BTreeSet::new()).pass()?;
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        used.extend(objects);
        drop(used);
        w.flush().pass()
    }
}

/// Which objects a worker's store used when (ms), by id: for [`clean`].
const USED: &str = "cache/worker-used.json";

/// After a run (D-211): note that `used` were, then remove what was used longest ago until the
/// objects take at most `cache` bytes, and all that isn't an object: runs, logs, claims and failed
/// attempts are at home. Nothing while another connection uses the store: it will do it. Returns
/// how many objects went.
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
    objects.sort_by_key(|(oh, _)| std::cmp::Reverse(times.get(oh).copied().unwrap_or(0)));
    let mut total = 0;
    let old: BTreeSet<Oh> = objects
        .iter()
        .filter(|(_, bytes)| {
            total += bytes;
            total > cache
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
