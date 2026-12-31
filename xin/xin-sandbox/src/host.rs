//! Fork hosts (design doc D-91): a sandbox that has run a prelude, and forks a child for each
//! job of its identity. [`Host::start`] starts one; jobs run in it through
//! [`crate::exec::run_build_into`] with a [`crate::exec::ForkHint`]; [`Host::stop`] ends it and
//! records it (`x/<identity>/`, like a job's attempt, with its logs: the prelude's output).

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use fs_err as fs;
use jiff::Timestamp;
use serde::Serialize;
use xin_store::{Ih, Log, Pass, Stage, Store, Value, to_value};

use crate::bwrap::{self, Mount};
use crate::cgroup::{JobCgroup, Limits, Supervisor, Usage};
use crate::cpu;
use crate::exec::{Prepared, Result, dir_stage, io_ctx, prepare, random_hex};
use crate::fork::{Conn, HOST_FD, HOST_VAR, HostSpec, SERVER};

/// Where the server is in a host's sandbox.
const SERVER_PATH: &str = "/etc/xin/fork-host.py";

/// Where a host is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The prelude runs.
    Starting,
    /// It serves jobs.
    Ready,
    /// It may not fork (D-82): threads alive at the fork (their names), or a deadlock in a
    /// forked job.
    Unsafe(String),
    /// It has ended: its prelude failed, it died, or it was stopped.
    Gone(String),
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Phase::Starting => write!(f, "its prelude is still running"),
            Phase::Ready => write!(f, "ready"),
            Phase::Unsafe(w) => write!(f, "it may not fork: {w}"),
            Phase::Gone(w) => write!(f, "it is gone: {w}"),
        }
    }
}

/// What the deadlock of a forked job makes its host (D-82): unsafe, but not because of its
/// prelude.
const POISONED: &str = "a forked job deadlocked";

/// What a host says about one job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The child is set up: the job's code runs.
    Started,
    /// The child's setup failed: nothing of the job ran.
    Failed(String),
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// The host is gone (or may no longer fork): whatever the child did is unknown.
    Gone(String),
}

#[derive(Debug)]
struct State {
    phase: Phase,
    ready_after: Option<Duration>,
    jobs: HashMap<u64, Sender<Event>>,
    forked: u64,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn set(&self, phase: Phase) {
        let mut st = self.state.lock().expect("not poisoned");
        if matches!(st.phase, Phase::Starting | Phase::Ready) {
            if phase == Phase::Ready {
                st.phase = Phase::Ready;
            } else {
                let why = match &phase {
                    Phase::Unsafe(w) | Phase::Gone(w) => w.clone(),
                    _ => String::new(),
                };
                st.phase = phase;
                for (_, tx) in st.jobs.drain() {
                    let _ = tx.send(Event::Gone(why.clone()));
                }
            }
        }
        self.changed.notify_all();
    }
}

/// A running fork host.
#[derive(Debug)]
pub struct Host {
    spec: HostSpec,
    identity: Ih,
    nonce: String,
    /// What its children bind from: host directory → index (`<root>/.host/<i>`).
    exposed: Vec<(PathBuf, bool)>,
    conn: Mutex<Conn>,
    shared: Arc<Shared>,
    child: Mutex<Child>,
    cg: JobCgroup,
    start: Instant,
    start_wall: Timestamp,
    next: AtomicU64,
    logs: Stage,
    stopped: Mutex<Option<HostRecord>>,
    _prep: Prepared,
}

/// What [`Host::stop`] recorded.
#[derive(Clone, Debug)]
pub struct HostRecord {
    /// Store-relative path of the execution record.
    pub record: String,
    pub outcome: Phase,
    pub ready_after: Option<Duration>,
    pub forked: u64,
    pub stdout: Log,
    pub stderr: Log,
}

impl Host {
    /// Start a host for `spec` in `store`, with `limits` for its own cgroup. Returns at once;
    /// [`Host::wait_ready`] waits for the prelude.
    pub fn start(store: &Store, sup: &Supervisor, spec: HostSpec, limits: &Limits) -> Result<Host> {
        let identity = store.put_recipe(&spec.recipe()).pass()?;
        let shown = spec.job.shown()?;
        let nonce = random_hex(8);
        let exposed = vec![
            (PathBuf::from("/nix/store"), false),
            (store.root().join("o"), false),
            (store.root().join("tmp"), true),
        ];
        let argv = spec
            .job
            .argv
            .iter()
            .map(|a| OsString::from_vec(a.clone()))
            .collect();
        let mut prep = prepare(store, &spec.job, &nonce, vec![], limits, argv, false)?;
        prep.spec.fork_host = Some(exposed.clone());
        prep.spec.env.push((HOST_VAR.into(), SERVER_PATH.into()));
        fs::write(prep.spec.etc.join("xin/fork-host.py"), SERVER).pass()?;

        let mut limits = limits.clone();
        if let Some(shown) = shown {
            prep.show(store, shown)?;
            // Its children are shown the same CPU: the supervisor traces them too (D-210).
            limits.pids = limits.pids.map(|n| n + 1);
        }

        let logs = dir_stage(store)?;
        let open_log = |name: &str| -> Result<std::fs::File> {
            Ok(fs::File::create(logs.payload().join(name))
                .pass()?
                .into_file())
        };
        let cg = sup.job(&format!("host-{nonce}"), &limits).pass()?;
        let (conn, theirs) = Conn::pair().pass()?;
        let mut cmd = Command::new("bwrap");
        // Its own process group, as a cold job's: the terminal's Ctrl-C is for xin.
        cmd.args(bwrap::args(&prep.spec))
            .stdin(Stdio::null())
            .stdout(open_log("stdout")?)
            .stderr(open_log("stderr")?)
            .process_group(0);
        let mut hook = cg.pre_exec_hook().pass()?;
        let mut show = shown.map(cpu::pre_exec_hook);
        let fd = theirs.as_raw_fd();
        // SAFETY: write(2), sched_setaffinity(2), the system calls of `cpu` and dup2(2). The
        // supervisor closes its descriptors: only the host has the connection.
        unsafe {
            cmd.pre_exec(move || {
                hook()?;
                if let Some(show) = &mut show {
                    show()?;
                }
                if libc::dup2(fd, HOST_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        let start_wall = Timestamp::now();
        let start = Instant::now();
        let child = cmd
            .spawn()
            .map_err(io_ctx("spawning bwrap for a fork host"))?;
        drop(theirs);

        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                phase: Phase::Starting,
                ready_after: None,
                jobs: HashMap::new(),
                forked: 0,
            }),
            changed: Condvar::new(),
        });
        let mut reader = conn.try_clone().pass()?;
        let sh = shared.clone();
        std::thread::spawn(move || read_events(&mut reader, &sh, start));
        Ok(Host {
            spec,
            identity,
            nonce,
            exposed,
            conn: Mutex::new(conn),
            shared,
            child: Mutex::new(child),
            cg,
            start,
            start_wall,
            next: AtomicU64::new(1),
            logs,
            stopped: Mutex::new(None),
            _prep: prep,
        })
    }

    pub fn identity(&self) -> Ih {
        self.identity
    }

    pub fn spec(&self) -> &HostSpec {
        &self.spec
    }

    /// The `/xin-<nonce>` its children see their objects under.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn phase(&self) -> Phase {
        self.check_alive();
        self.shared
            .state
            .lock()
            .expect("not poisoned")
            .phase
            .clone()
    }

    /// Wait until the prelude has run (or failed), at most `timeout`.
    pub fn wait_ready(&self, timeout: Duration) -> Phase {
        let deadline = Instant::now() + timeout;
        loop {
            self.check_alive();
            let st = self.shared.state.lock().expect("not poisoned");
            if st.phase != Phase::Starting {
                return st.phase.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Phase::Starting;
            }
            drop(
                self.shared
                    .changed
                    .wait_timeout(st, left.min(Duration::from_millis(50)))
                    .expect("not poisoned"),
            );
        }
    }

    /// A host whose process has ended is gone.
    fn check_alive(&self) {
        let mut child = self.child.lock().expect("not poisoned");
        if let Ok(Some(st)) = child.try_wait() {
            let why = match st.code() {
                Some(3) => "its prelude left threads running".to_owned(),
                Some(c) => format!("it ended (exit code {c}); see its log"),
                None => "it was killed".to_owned(),
            };
            drop(child);
            self.shared.set(Phase::Gone(why));
        }
    }

    /// Mark the host unsafe: it forks no more (a forked job deadlocked, D-82).
    pub fn poison(&self) {
        self.shared.set(Phase::Unsafe(POISONED.to_owned()));
    }

    /// How long its prelude took, once it is ready.
    pub fn ready_after(&self) -> Option<Duration> {
        self.shared.state.lock().expect("not poisoned").ready_after
    }

    /// The memory its cgroup holds now (the prelude's, once it is ready).
    pub fn memory_bytes(&self) -> u64 {
        self.cg.memory_current().unwrap_or(0)
    }

    /// Its stderr so far: where a failed prelude says why.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&fs::read(self.logs.payload().join("stderr")).unwrap_or_default())
            .into_owned()
    }

    /// `path` as the host sees it, if it binds it.
    pub(crate) fn host_path(&self, path: &Path) -> Option<String> {
        self.exposed.iter().enumerate().find_map(|(i, (dir, _))| {
            let rest = path.strip_prefix(dir).ok()?;
            let rest = rest.to_str()?;
            let root = format!("/xin-{}/.host/{i}", self.nonce);
            Some(if rest.is_empty() {
                root
            } else {
                format!("{root}/{rest}")
            })
        })
    }

    /// Send a job: `spec` is its sandbox (made with this host's nonce), `body` the shell
    /// word of its body's path, `args` its arguments (D-134). `None` if it can't run here (a
    /// path the host doesn't bind, an environment or an argument that isn't text), with why.
    pub(crate) fn submit(
        &self,
        spec: &bwrap::SandboxSpec,
        body: &str,
        args: &[Vec<u8>],
        cgroup: BorrowedFd,
        cpus: Option<&[usize]>,
        logs: [BorrowedFd; 2],
    ) -> Result<std::result::Result<(u64, Receiver<Event>), String>> {
        let mut mounts = vec![
            Value::object([
                ("kind", Value::str("rw")),
                ("from", Value::str("/proc")),
                ("at", Value::str("/proc")),
            ]),
            Value::object([
                ("kind", Value::str("rw")),
                ("from", Value::str("/dev")),
                ("at", Value::str("/dev")),
            ]),
            Value::object([("kind", Value::str("dir")), ("at", Value::str("/homeless"))]),
        ];
        for m in spec.mounts() {
            let (kind, from, at) = match m {
                Mount::Ro(p, at) => ("ro", p, at),
                // No job with a prelude has a device: impure jobs have none (D-197).
                Mount::Rw(p, at) | Mount::Dev(p, at) => ("rw", p, at),
                Mount::Symlink(to, at) => {
                    mounts.push(Value::object([
                        ("kind", Value::str("symlink")),
                        ("to", Value::str(to)),
                        ("at", Value::str(at)),
                    ]));
                    continue;
                }
            };
            let Some(from) = self.host_path(&from) else {
                return Ok(Err(format!(
                    "{} is outside what the host binds",
                    from.display()
                )));
            };
            mounts.push(Value::object([
                ("kind", Value::str(kind)),
                ("from", Value::str(from)),
                ("at", Value::str(at)),
            ]));
        }
        let mut env = Vec::new();
        for (k, v) in spec.environment() {
            let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else {
                return Ok(Err(format!(
                    "the variable {} isn't text",
                    k.to_string_lossy()
                )));
            };
            env.push(Value::Array(vec![Value::str(k), Value::str(v)]));
        }
        let mut words = Vec::new();
        for a in args {
            match std::str::from_utf8(a) {
                Ok(a) => words.push(Value::str(a)),
                Err(_) => {
                    return Ok(Err(format!(
                        "the argument {} isn't text",
                        String::from_utf8_lossy(a)
                    )));
                }
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let msg = Value::object([
            ("t", Value::str("job")),
            ("id", Value::Int(id as i64)),
            ("root", Value::str(spec.fork_root())),
            ("mounts", Value::Array(mounts)),
            ("cwd", Value::str(spec.cwd())),
            ("env", Value::Array(env)),
            ("body", Value::str(body)),
            ("args", Value::Array(words)),
            (
                "cpus",
                cpus.map_or(Value::Null, |c| {
                    Value::Array(c.iter().map(|&c| Value::Int(c as i64)).collect())
                }),
            ),
        ]);
        let (tx, rx) = channel();
        {
            let mut st = self.shared.state.lock().expect("not poisoned");
            if st.phase != Phase::Ready {
                return Ok(Err(format!("the host is not ready: {}", st.phase)));
            }
            st.jobs.insert(id, tx);
            st.forked += 1;
        }
        let sent = self
            .conn
            .lock()
            .expect("not poisoned")
            .send(&msg, &[cgroup, logs[0], logs[1]]);
        if let Err(e) = sent {
            self.shared
                .set(Phase::Gone(format!("sending it a job: {e}")));
            return Ok(Err(format!("the host is gone: {e}")));
        }
        Ok(Ok((id, rx)))
    }

    /// End the host and record it: an execution record in `store` under its identity, with
    /// its logs. Once: stopping it again returns the same record. Jobs still holding it run
    /// cold.
    pub fn stop(&self, store: &Store) -> Result<HostRecord> {
        let mut stopped = self.stopped.lock().expect("not poisoned");
        if let Some(r) = &*stopped {
            return Ok(r.clone());
        }
        self.check_alive();
        let (phase, ready_after, forked) = {
            let st = self.shared.state.lock().expect("not poisoned");
            (st.phase.clone(), st.ready_after, st.forked)
        };
        let _ = self.conn.lock().expect("not poisoned").shutdown();
        self.shared.set(Phase::Gone("it was stopped".into()));
        let wall = self.start.elapsed();
        self.cg.kill_and_wait(Duration::from_secs(10)).pass()?;
        let _ = self.child.lock().expect("not poisoned").wait();
        let usage = self.cg.usage().pass()?;
        let stdout = store
            .put_log_file(&self.logs.payload().join("stdout"))
            .pass()?;
        let stderr = store
            .put_log_file(&self.logs.payload().join("stderr"))
            .pass()?;
        let record = host_record(
            &self.identity,
            &self.spec.id,
            self.start_wall,
            wall,
            ready_after,
            &phase,
            self.spec.cpus,
            forked,
            &usage,
            stdout,
            stderr,
        );
        let record = store.put_exec_record(&self.identity, &record).pass()?;
        let r = HostRecord {
            record,
            outcome: phase,
            ready_after,
            forked,
            stdout,
            stderr,
        };
        *stopped = Some(r.clone());
        Ok(r)
    }
}

fn read_events(conn: &mut Conn, shared: &Shared, start: Instant) {
    let int = |m: &std::collections::BTreeMap<String, Value>, k: &str| match m.get(k) {
        Some(Value::Int(i)) => Some(*i),
        _ => None,
    };
    loop {
        let msg = match conn.recv() {
            Ok(Some(Value::Object(m))) => m,
            Ok(Some(_)) => continue,
            Ok(None) => return shared.set(Phase::Gone("it ended; see its log".into())),
            Err(e) => return shared.set(Phase::Gone(format!("reading from it: {e}"))),
        };
        let t = match msg.get("t") {
            Some(Value::Str(t)) => t.as_str(),
            _ => continue,
        };
        match t {
            "ready" => {
                shared.state.lock().expect("not poisoned").ready_after = Some(start.elapsed());
                shared.set(Phase::Ready);
            }
            "unsafe" => {
                let names: Vec<String> = match msg.get("threads") {
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| {
                            if let Value::Str(s) = v {
                                Some(s.clone())
                            } else {
                                None
                            }
                        })
                        .collect(),
                    _ => vec![],
                };
                let hung = matches!(msg.get("hung"), Some(Value::Bool(true)));
                let why = if hung {
                    format!("a fork hung; threads running: {}", names.join(", "))
                } else {
                    format!("its prelude left threads running: {}", names.join(", "))
                };
                shared.set(Phase::Unsafe(why));
            }
            "started" | "failed" | "exit" => {
                let Some(id) = int(&msg, "id") else { continue };
                let event = match t {
                    "started" => Event::Started,
                    "failed" => Event::Failed(match msg.get("error") {
                        Some(Value::Str(e)) => e.clone(),
                        _ => "setup failed".into(),
                    }),
                    _ => Event::Exit {
                        code: int(&msg, "code").map(|c| c as i32),
                        signal: int(&msg, "signal").map(|s| s as i32),
                    },
                };
                let mut st = shared.state.lock().expect("not poisoned");
                let done = !matches!(event, Event::Started);
                let tx = if done {
                    st.jobs.remove(&(id as u64))
                } else {
                    st.jobs.get(&(id as u64)).cloned()
                };
                if let Some(tx) = tx {
                    let _ = tx.send(event);
                }
            }
            _ => {}
        }
    }
}

/// The shell word of a job's body path, as the cold script's `exec` line has it after `--`.
pub(crate) fn body_word(fork: &crate::fork::Fork) -> String {
    match &fork.body {
        crate::fork::Part::Text(_) => "/tmp/xin-script.py".to_owned(),
        crate::fork::Part::File(f) => f.clone(),
    }
}

/// Write what the cold script's here-documents would write into the job's `/tmp`.
pub(crate) fn write_parts(scratch: &Path, fork: &crate::fork::Fork) -> Result<()> {
    let text = |t: &str| {
        if t.ends_with('\n') {
            t.to_owned()
        } else {
            format!("{t}\n")
        }
    };
    fs::write(scratch.join("xin-run.py"), crate::fork::RUNNER).pass()?;
    for (i, p) in fork.prelude.iter().enumerate() {
        if let crate::fork::Part::Text(t) = p {
            fs::write(scratch.join(format!("xin-prelude-{}.py", i + 1)), text(t)).pass()?;
        }
    }
    if let crate::fork::Part::Text(t) = &fork.body {
        fs::write(scratch.join("xin-script.py"), text(t)).pass()?;
    }
    Ok(())
}

/// Whether a host of `identity` was found unsafe before (D-82): its prelude left threads
/// running at the fork. Then no host of it is started again (the verdict is the prelude's).
pub fn known_unsafe(store: &Store, identity: &Ih) -> Result<Option<String>> {
    Ok(store
        .exec_records(identity)
        .pass()?
        .into_iter()
        .rev()
        .find_map(|(_, r)| match r {
            Value::Object(m) if m.get("status") == Some(&Value::str("unsafe")) => {
                match m.get("detail") {
                    Some(Value::Str(d)) => Some(d.clone()),
                    _ => Some("its prelude left threads running".into()),
                }
            }
            _ => None,
        }))
}

#[allow(clippy::too_many_arguments)]
fn host_record(
    identity: &Ih,
    id: &str,
    start_wall: Timestamp,
    wall: Duration,
    ready_after: Option<Duration>,
    phase: &Phase,
    cpus: usize,
    forked: u64,
    usage: &Usage,
    stdout: Log,
    stderr: Log,
) -> Value {
    let ms = |d: Duration| d.as_millis().min(i64::MAX as u128) as i64;
    let int = |x: u64| x.min(xin_store::canon::MAX_SAFE_INT as u64) as i64;
    let (outcome, detail) = match phase {
        Phase::Starting => ("stopped while starting", None),
        Phase::Ready => ("ok", None),
        Phase::Unsafe(w) if w == POISONED => ("poisoned", Some(w.as_str())),
        Phase::Unsafe(w) => ("unsafe", Some(w.as_str())),
        Phase::Gone(w) => ("gone", Some(w.as_str())),
    };
    #[derive(Serialize)]
    struct Used {
        method: &'static str,
        cpu_user_usec: i64,
        cpu_system_usec: i64,
        memory_peak_bytes: i64,
    }
    #[derive(Serialize)]
    struct Record<'a> {
        v: u32,
        kind: &'a str,
        ih: &'a Ih,
        job_id: &'a str,
        start_ms: i64,
        wall_ms: i64,
        ready_ms: Option<i64>,
        status: &'a str,
        detail: Option<&'a str>,
        cpus: i64,
        forked: i64,
        used: Used,
        logs: BTreeMap<&'a str, Log>,
    }
    to_value(&Record {
        v: 1,
        kind: "fork-host",
        ih: identity,
        job_id: id,
        start_ms: start_wall.as_millisecond(),
        wall_ms: ms(wall),
        ready_ms: ready_after.map(ms),
        status: outcome,
        detail,
        cpus: cpus as i64,
        forked: int(forked),
        used: Used {
            method: "cgroup2",
            cpu_user_usec: int(usage.cpu_user_usec),
            cpu_system_usec: int(usage.cpu_system_usec),
            memory_peak_bytes: int(usage.memory_peak_bytes),
        },
        logs: [("stdout", stdout), ("stderr", stderr)].into(),
    })
    .expect("a record is plain data")
}
