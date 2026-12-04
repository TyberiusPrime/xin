//! Running one `build` job end to end:
//! recipe → stage → bwrap inside a job cgroup → kill the tree → seal and commit
//! outputs → execution record → realisation claim (D-28 ordering).
//! Failed outputs are kept for inspection (`failed/`) and can be entered again.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use xin_store::{
    Capture, ClaimOutcome, Digest, Forbidden, HashKind, Id, ScanSpec, Stage, Store, StoreError, Value,
};

use crate::bwrap::{self, SandboxSpec};
use crate::cgroup::{CgroupError, Limits, Supervisor, Usage};

pub const PLATFORM: &str = "x86_64-linux";
/// Where the machine-readable input description lives inside the sandbox.
pub const INPUTS_FILE: &str = "/etc/xin/inputs.json";
/// A shell script re-running the job's command (for `xin failed enter`).
pub const RERUN_FILE: &str = "/etc/xin/rerun";

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Cgroup(#[from] CgroupError),
    #[error("{0}")]
    Invalid(String),
    #[error("{what}: {source}")]
    Io { what: String, source: io::Error },
}

fn io_ctx(what: impl Into<String>) -> impl FnOnce(io::Error) -> ExecError {
    let what = what.into();
    move |source| ExecError::Io { what, source }
}

type Result<T, E = ExecError> = std::result::Result<T, E>;

/// One named input of a build job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// `$in_<name>` is the object's path.
    One(Id),
    /// `$in_<name>` is the paths in order, space-separated. Order is part of IH.
    List(Vec<Id>),
    /// `$in_<name>` is the paths in label order, `$in_<name>_labels` the labels.
    Labelled(BTreeMap<String, Id>),
}

impl Input {
    pub fn ids(&self) -> Vec<Id> {
        match self {
            Input::One(id) => vec![*id],
            Input::List(v) => v.clone(),
            Input::Labelled(m) => m.values().copied().collect(),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Input::One(id) => Value::id(*id),
            Input::List(v) => Value::Array(v.iter().map(|x| Value::id(*x)).collect()),
            Input::Labelled(m) => Value::object(m.iter().map(|(k, v)| (k.clone(), Value::id(*v)))),
        }
    }

    fn from_value(v: &Value) -> Result<Self> {
        let id = |v: &Value| match v {
            Value::Str(s) => Id::parse_as(HashKind::Oh, s).map_err(|e| ExecError::Invalid(e.to_string())),
            _ => Err(ExecError::Invalid("input must be an oh_ id".into())),
        };
        Ok(match v {
            Value::Str(_) => Input::One(id(v)?),
            Value::Array(a) => Input::List(a.iter().map(id).collect::<Result<_>>()?),
            Value::Object(m) => Input::Labelled(m.iter().map(|(k, v)| Ok((k.clone(), id(v)?))).collect::<Result<_>>()?),
            _ => return Err(ExecError::Invalid("bad input value".into())),
        })
    }

    /// The paths as seen from the job's cwd, with the value for `$XIN_INPUTS`.
    fn render(&self) -> (OsString, Value) {
        let rel = |id: &Id| bwrap::relative_object_path(&id.digest.sharded_path());
        let join = |ids: &mut dyn Iterator<Item = &Id>| {
            let parts: Vec<Vec<u8>> = ids.map(|i| rel(i).into_vec()).collect();
            OsString::from_vec(parts.join(&b' '))
        };
        let as_str = |id: &Id| Value::bytes(rel(id).as_bytes());
        match self {
            Input::One(id) => (rel(id), as_str(id)),
            Input::List(v) => (join(&mut v.iter()), Value::Array(v.iter().map(as_str).collect())),
            Input::Labelled(m) => (
                join(&mut m.values()),
                Value::object(m.iter().map(|(k, v)| (k.clone(), as_str(v)))),
            ),
        }
    }
}

/// The hashed part of a `build` job (D-2, D-30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildJob {
    /// Base environment object (D-16): provides `bin/sh` etc.
    pub base: Id,
    pub argv: Vec<Vec<u8>>,
    pub env: BTreeMap<String, Vec<u8>>,
    pub inputs: BTreeMap<String, Input>,
    /// Output names. Exposed as `$out_<name>`; the job's cwd is the first output.
    pub outputs: Vec<String>,
    pub salt: String,
}

impl BuildJob {
    /// The resolved recipe whose hash is the IH.
    pub fn recipe(&self) -> Value {
        Value::object([
            ("v", Value::Int(1)),
            ("kind", Value::str("build")),
            ("platform", Value::str(PLATFORM)),
            ("sandbox", Value::str(bwrap::PROFILE)),
            ("base", Value::id(self.base)),
            (
                "builder",
                Value::object([
                    ("argv", Value::Array(self.argv.iter().map(|a| Value::bytes(a)).collect())),
                    (
                        "env",
                        Value::object(self.env.iter().map(|(k, v)| (k.clone(), Value::bytes(v)))),
                    ),
                ]),
            ),
            ("inputs", Value::object(self.inputs.iter().map(|(k, v)| (k.clone(), v.to_value())))),
            ("outputs", Value::Array(self.outputs.iter().map(Value::str).collect())),
            ("salt", Value::str(&self.salt)),
        ])
    }

    /// Parse a stored recipe back (for `xin failed enter`).
    pub fn from_recipe(v: &Value) -> Result<Self> {
        let bad = |w: &str| ExecError::Invalid(format!("recipe: {w}"));
        let Value::Object(m) = v else { return Err(bad("not an object")) };
        if m.get("kind") != Some(&Value::str("build")) {
            return Err(bad("not a build recipe"));
        }
        let str_of = |k: &str| match m.get(k) {
            Some(Value::Str(s)) => Ok(s.clone()),
            _ => Err(bad(k)),
        };
        let Some(Value::Object(builder)) = m.get("builder") else { return Err(bad("builder")) };
        let Some(Value::Array(argv)) = builder.get("argv") else { return Err(bad("argv")) };
        let Some(Value::Object(env)) = builder.get("env") else { return Err(bad("env")) };
        let Some(Value::Object(inputs)) = m.get("inputs") else { return Err(bad("inputs")) };
        let Some(Value::Array(outputs)) = m.get("outputs") else { return Err(bad("outputs")) };
        Ok(BuildJob {
            base: Id::parse_as(HashKind::Oh, &str_of("base")?).map_err(|e| bad(&e.to_string()))?,
            argv: argv.iter().map(|a| a.as_bytes().map_err(|e| bad(&e.to_string()))).collect::<Result<_>>()?,
            env: env
                .iter()
                .map(|(k, v)| Ok((k.clone(), v.as_bytes().map_err(|e| bad(&e.to_string()))?)))
                .collect::<Result<_>>()?,
            inputs: inputs.iter().map(|(k, v)| Ok((k.clone(), Input::from_value(v)?))).collect::<Result<_>>()?,
            outputs: outputs
                .iter()
                .map(|o| match o {
                    Value::Str(s) => Ok(s.clone()),
                    _ => Err(bad("output name")),
                })
                .collect::<Result<_>>()?,
            salt: str_of("salt")?,
        })
    }

    fn validate(&self) -> Result<()> {
        let name_ok = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let label_ok = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if self.outputs.is_empty() {
            return Err(ExecError::Invalid("a build job needs at least one output".into()));
        }
        for n in self.inputs.keys().chain(&self.outputs) {
            if !name_ok(n) {
                return Err(ExecError::Invalid(format!("invalid input/output name {n:?} ([A-Za-z0-9_]+)")));
            }
        }
        for input in self.inputs.values() {
            if let Input::Labelled(m) = input
                && let Some(l) = m.keys().find(|l| !label_ok(l))
            {
                return Err(ExecError::Invalid(format!("invalid label {l:?} ([A-Za-z0-9._-]+)")));
            }
        }
        let mut seen = BTreeSet::new();
        for n in &self.outputs {
            if !seen.insert(n) {
                return Err(ExecError::Invalid(format!("duplicate output {n:?}")));
            }
        }
        if self.argv.is_empty() {
            return Err(ExecError::Invalid("empty argv".into()));
        }
        Ok(())
    }

    fn input_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.inputs.values().flat_map(Input::ids).chain([self.base])
    }
}

/// Unhashed execution hints (D-2).
#[derive(Clone, Debug, Default)]
pub struct Hints {
    pub job_id: Option<String>,
    pub limits: Limits,
    pub walltime: Option<Duration>,
    /// Extra strings that must not appear in outputs (project root, `$HOME`, …).
    pub forbidden: Vec<Forbidden>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Exit(i32),
    Signal(i32),
    /// Killed by the OOM killer: the memory limit was too small (D-32).
    OutOfMemory,
    Timeout,
    /// The outputs could not be committed (capture, closure violation, …).
    Commit(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Built {
        outputs: BTreeMap<String, Id>,
        claim: ClaimOutcome,
    },
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ih: Id,
    pub status: Status,
    pub usage: Usage,
    pub wall: Duration,
    /// Store-relative path of the execution record.
    pub record: String,
    pub stdout: Id,
    pub stderr: Id,
    /// Store-relative path of the kept failed outputs (`failed/<ih>/<attempt>`).
    pub failed: Option<String>,
    /// Captured absolute paths (at most [`xin_store::MAX_CAPTURES`]) and their total.
    pub captures: Vec<Capture>,
    pub captures_total: u64,
}

/// Per-run sandbox setup shared by builds and `enter_failed`.
struct Prepared {
    spec: SandboxSpec,
    closure: BTreeSet<Id>,
    _scratch: Stage,
    _etc: Stage,
}

fn prepare(
    store: &Store,
    job: &BuildJob,
    nonce: &str,
    outputs: Vec<(String, PathBuf)>,
    limits: &Limits,
    argv: Vec<OsString>,
    interactive: bool,
) -> Result<Prepared> {
    for oh in job.input_ids() {
        if !store.available(&oh) {
            return Err(ExecError::Invalid(format!("{oh} is not available in this store")));
        }
    }
    let closure = store.closure(job.input_ids())?;
    let scratch = dir_stage(store)?;
    let etc = dir_stage(store)?;
    for (name, content) in bwrap::etc_files() {
        let p = etc.payload().join(name);
        fs::write(&p, content).map_err(io_ctx(p.display().to_string()))?;
    }
    let xin_etc = etc.payload().join("xin");
    fs::create_dir(&xin_etc).map_err(io_ctx("etc/xin"))?;

    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let mut described = BTreeMap::new();
    for (name, input) in &job.inputs {
        let (val, json) = input.render();
        env.push((format!("in_{name}").into(), val));
        if let Input::Labelled(m) = input {
            let labels: Vec<&str> = m.keys().map(String::as_str).collect();
            env.push((format!("in_{name}_labels").into(), labels.join(" ").into()));
        }
        described.insert(name.clone(), json);
    }
    fs::write(xin_etc.join("inputs.json"), Value::Object(described).encode()).map_err(io_ctx("inputs.json"))?;
    fs::write(xin_etc.join("rerun"), shell_script(&job.argv)).map_err(io_ctx("rerun"))?;
    env.push(("XIN_INPUTS".into(), INPUTS_FILE.into()));
    env.push(("XIN_ROOT".into(), format!("/xin-{nonce}/o").into()));
    for name in &job.outputs {
        env.push((format!("out_{name}").into(), format!("../{name}").into()));
    }
    if !limits.cpus.is_empty() {
        let n = limits.cpus.len().to_string();
        for k in ["XIN_CORES", "OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"] {
            env.push((k.into(), n.clone().into()));
        }
    }
    for (k, v) in &job.env {
        env.push((k.into(), OsString::from_vec(v.clone())));
    }

    let objects = closure
        .iter()
        .map(|oh| Ok((store.mount_source(oh)?, oh.digest.sharded_path())))
        .collect::<Result<_>>()?;
    let spec = SandboxSpec {
        nonce: nonce.to_owned(),
        objects,
        base: Some(store.mount_source(&job.base)?),
        outputs,
        scratch: scratch.payload(),
        etc: etc.payload(),
        env,
        argv,
        interactive,
    };
    Ok(Prepared {
        spec,
        closure,
        _scratch: scratch,
        _etc: etc,
    })
}

/// Run one build job in the sandbox and commit its outputs to `store`.
pub fn run_build(store: &Store, sup: &Supervisor, job: &BuildJob, hints: &Hints) -> Result<Outcome> {
    job.validate()?;
    let ih = store.put_recipe(&job.recipe())?;
    let nonce = random_hex(8);

    let out_stages: Vec<(String, Stage)> = job
        .outputs
        .iter()
        .map(|n| Ok((n.clone(), dir_stage(store)?)))
        .collect::<Result<_>>()?;
    let argv = job.argv.iter().map(|a| OsString::from_vec(a.clone())).collect();
    let outputs = out_stages.iter().map(|(n, st)| (n.clone(), st.payload())).collect();
    let prep = prepare(store, job, &nonce, outputs, &hints.limits, argv, false)?;

    let logs = dir_stage(store)?;
    let (stdout_p, stderr_p) = (logs.payload().join("stdout"), logs.payload().join("stderr"));
    let cg = sup.job(&nonce, &hints.limits)?;
    let open_log = |p: &Path| fs::File::create(p).map_err(io_ctx(p.display().to_string()));
    let mut cmd = Command::new("bwrap");
    cmd.args(bwrap::args(&prep.spec))
        .stdin(Stdio::null())
        .stdout(open_log(&stdout_p)?)
        .stderr(open_log(&stderr_p)?);
    let hook = cg.pre_exec_hook()?;
    // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
    unsafe { cmd.pre_exec(hook) };

    let start_wall = SystemTime::now();
    let start = Instant::now();
    let mut child = cmd.spawn().map_err(io_ctx("spawning bwrap"))?;
    let mut timed_out = false;
    let exit = loop {
        if let Some(st) = child.try_wait().map_err(io_ctx("waiting for bwrap"))? {
            break st;
        }
        if hints.walltime.is_some_and(|w| start.elapsed() > w) {
            timed_out = true;
            cg.kill_and_wait(Duration::from_secs(10))?;
            break child.wait().map_err(io_ctx("waiting for bwrap"))?;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let wall = start.elapsed();
    // Sealing requires that no process of the job survives (D-28 step 2).
    cg.kill_and_wait(Duration::from_secs(10))?;
    let usage = cg.usage()?;
    drop(cg);

    let stdout = store.put_log_file(&stdout_p)?;
    let stderr = store.put_log_file(&stderr_p)?;

    let mut failure = if usage.oom_kills > 0 {
        Some(Failure::OutOfMemory)
    } else if timed_out {
        Some(Failure::Timeout)
    } else if let Some(code) = exit.code() {
        (code != 0).then_some(Failure::Exit(code))
    } else {
        Some(Failure::Signal(exit.signal().unwrap_or(0)))
    };

    // Commit outputs (only on success).
    let mut outputs = BTreeMap::new();
    let (mut captures, mut captures_total) = (Vec::new(), 0);
    if failure.is_none() {
        let mut forbidden = vec![
            Forbidden::new("sandbox root", format!("/xin-{nonce}").into_bytes()),
            Forbidden::new("store root", store.root().as_os_str().as_bytes().to_vec()),
        ];
        forbidden.extend(hints.forbidden.iter().cloned());
        let scan = ScanSpec {
            candidates: prep.closure.iter().map(|oh| oh.digest).collect(),
            forbidden,
        };
        for (name, st) in &out_stages {
            match store.commit(st, &scan) {
                Ok(c) => {
                    outputs.insert(name.clone(), c.oh);
                }
                Err(e) => {
                    if let StoreError::Capture { captures: c, total } = &e {
                        captures = c.clone();
                        captures_total = *total;
                    }
                    failure = Some(Failure::Commit(format!("output {name}: {e}")));
                    break;
                }
            }
        }
    }

    // Keep what the failed job left behind, for `xin failed enter`.
    let mut failed = None;
    if failure.is_some() {
        let attempt = format!("{}-{}", unix_now(), random_hex(4));
        for (name, st) in out_stages {
            failed = Some(store.keep_failed(st, &ih, &attempt, &name)?);
        }
    }

    let record = exec_record(&ExecInfo {
        ih: &ih,
        hints,
        sup,
        usage: &usage,
        wall,
        start: start_wall,
        failure: &failure,
        outputs: &outputs,
        stdout,
        stderr,
        failed: failed.as_deref(),
        captures: &captures,
        captures_total,
    });
    let record_path = store.put_exec_record(&ih, &record)?;

    let status = match failure {
        Some(f) => Status::Failed(f),
        None => {
            let claim = store.claim(&ih, &outputs, Some(&record_path))?;
            Status::Built { outputs, claim }
        }
    };
    Ok(Outcome {
        ih,
        status,
        usage,
        wall,
        record: record_path,
        stdout,
        stderr,
        failed,
        captures,
        captures_total,
    })
}

/// Re-create the sandbox of a failed attempt (`failed/<ih>/<attempt>`), with its
/// outputs mounted **writable** from the kept failure, and run `argv` in it
/// (default: an interactive shell). The job's own command is in `/etc/xin/rerun`.
pub fn enter_failed(store: &Store, sup: &Supervisor, failed: &str, argv: Option<Vec<OsString>>) -> Result<ExitStatus> {
    let bad = || ExecError::Invalid(format!("not a failed attempt: {failed:?} (expected failed/<ih>/<attempt>)"));
    let mut parts = failed.trim_end_matches('/').split('/');
    let (Some("failed"), Some(ih_hex), Some(_attempt), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let ih = Id::new(HashKind::Ih, Digest::from_hex(ih_hex).map_err(|_| bad())?);
    let rpath = store.root().join("d").join(format!("{}.json", ih.digest.sharded_path()));
    let data = fs::read(&rpath).map_err(io_ctx(rpath.display().to_string()))?;
    let job = BuildJob::from_recipe(&Value::decode_canonical(&data).map_err(StoreError::from)?)?;

    let dir = store.root().join(failed);
    let mut outputs = Vec::new();
    for name in &job.outputs {
        let p = dir.join(name);
        if !p.exists() {
            fs::create_dir(&p).map_err(io_ctx(p.display().to_string()))?;
        }
        outputs.push((name.clone(), p));
    }
    let interactive = argv.is_none();
    let argv = argv.unwrap_or_else(|| vec!["/bin/sh".into(), "-i".into()]);
    let nonce = random_hex(8);
    let mut prep = prepare(store, &job, &nonce, outputs, &Limits::default(), argv, interactive)?;
    prep.spec.env.push((
        "PS1".into(),
        format!("[xin failed {}] \\w $ ", &ih.digest.to_hex()[..12]).into(),
    ));

    if interactive {
        eprintln!(
            "xin: entering failed attempt {failed}\n     outputs are writable; the job's command is in {RERUN_FILE} (`sh {RERUN_FILE}`)"
        );
    }
    let cg = sup.job(&nonce, &Limits::default())?;
    let mut cmd = Command::new("bwrap");
    cmd.args(bwrap::args(&prep.spec));
    let hook = cg.pre_exec_hook()?;
    // SAFETY: the hook only calls write(2) and sched_setaffinity(2).
    unsafe { cmd.pre_exec(hook) };
    let status = cmd.status().map_err(io_ctx("spawning bwrap"))?;
    cg.kill_and_wait(Duration::from_secs(10))?;
    Ok(status)
}

struct ExecInfo<'a> {
    ih: &'a Id,
    hints: &'a Hints,
    sup: &'a Supervisor,
    usage: &'a Usage,
    wall: Duration,
    start: SystemTime,
    failure: &'a Option<Failure>,
    outputs: &'a BTreeMap<String, Id>,
    stdout: Id,
    stderr: Id,
    failed: Option<&'a str>,
    captures: &'a [Capture],
    captures_total: u64,
}

fn exec_record(i: &ExecInfo) -> Value {
    let int = |x: u64| Value::Int(i64::try_from(x).unwrap_or(i64::MAX).min(xin_store::canon::MAX_SAFE_INT));
    let (status, detail) = match i.failure {
        None => ("ok", Value::Null),
        Some(Failure::Exit(c)) => ("exit", Value::Int(i64::from(*c))),
        Some(Failure::Signal(s)) => ("signal", Value::Int(i64::from(*s))),
        Some(Failure::OutOfMemory) => ("oom", Value::Null),
        Some(Failure::Timeout) => ("timeout", Value::Null),
        Some(Failure::Commit(e)) => ("commit", Value::str(e)),
    };
    let start_ms = i.start.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let (l, u) = (&i.hints.limits, i.usage);
    Value::object([
        ("v", Value::Int(1)),
        ("ih", Value::id(*i.ih)),
        ("job_id", i.hints.job_id.as_deref().map_or(Value::Null, Value::str)),
        ("start_ms", int(start_ms)),
        ("wall_ms", int(i.wall.as_millis() as u64)),
        ("status", Value::str(status)),
        ("detail", detail),
        ("host", Value::str(fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim())),
        ("uid", Value::Int(i64::from(unsafe { libc::getuid() }))),
        ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
        ("scanner", Value::str(env!("CARGO_PKG_VERSION"))),
        (
            "resources",
            Value::object([
                (
                    "requested",
                    Value::object([
                        ("cpus", Value::Array(l.cpus.iter().map(|c| int(*c as u64)).collect())),
                        ("memory_bytes", l.memory_bytes.map_or(Value::Null, int)),
                        ("pids", l.pids.map_or(Value::Null, int)),
                        ("walltime_ms", i.hints.walltime.map_or(Value::Null, |w| int(w.as_millis() as u64))),
                    ]),
                ),
                (
                    "used",
                    Value::object([
                        ("method", Value::str("cgroup2")),
                        ("cores_method", Value::str(i.sup.cores_method().as_str())),
                        ("cpu_user_us", int(u.cpu_user_usec)),
                        ("cpu_system_us", int(u.cpu_system_usec)),
                        ("memory_peak_bytes", int(u.memory_peak_bytes)),
                        ("read_bytes", int(u.read_bytes)),
                        ("write_bytes", int(u.write_bytes)),
                        ("pids_peak", int(u.pids_peak)),
                        ("oom_kills", int(u.oom_kills)),
                    ]),
                ),
            ]),
        ),
        ("logs", Value::object([("stdout", Value::id(i.stdout)), ("stderr", Value::id(i.stderr))])),
        (
            "outputs",
            if i.failure.is_some() {
                Value::Null
            } else {
                Value::object(i.outputs.iter().map(|(k, v)| (k.clone(), Value::id(*v))))
            },
        ),
        ("failed", i.failed.map_or(Value::Null, Value::str)),
        (
            "captures",
            Value::Array(
                i.captures
                    .iter()
                    .map(|c| {
                        Value::object([
                            ("path", Value::bytes(c.path.as_os_str().as_bytes())),
                            ("offset", int(c.offset)),
                            ("pattern", Value::str(&c.pattern)),
                            ("excerpt", Value::str(&c.excerpt)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("captures_total", int(i.captures_total)),
        ("accessed", Value::Null),
    ])
}

/// Single-quote each argument for /bin/sh.
fn shell_script(argv: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"#!/bin/sh\n# the command of this job\n".to_vec();
    for (i, a) in argv.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.push(b'\'');
        for &b in a {
            if b == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(b);
            }
        }
        out.push(b'\'');
    }
    out.push(b'\n');
    out
}

fn dir_stage(store: &Store) -> Result<Stage> {
    let st = store.stage()?;
    fs::create_dir(st.payload()).map_err(io_ctx("creating stage"))?;
    Ok(st)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("/dev/urandom");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Build a base environment object (D-16) from a static busybox: `bin/busybox` plus
/// one symlink per applet.
pub fn ingest_busybox(store: &Store, busybox: &Path, applets: &[&str]) -> Result<Id> {
    let st = store.stage()?;
    let bin = st.payload().join("bin");
    fs::create_dir_all(&bin).map_err(io_ctx("creating base"))?;
    fs::copy(busybox, bin.join("busybox")).map_err(io_ctx(busybox.display().to_string()))?;
    for a in applets {
        std::os::unix::fs::symlink("busybox", bin.join(a)).map_err(io_ctx(format!("applet {a}")))?;
    }
    Ok(store.commit(&st, &ScanSpec::default())?.oh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting() {
        let s = shell_script(&[b"/bin/sh".to_vec(), b"-c".to_vec(), b"echo 'hi' $x".to_vec()]);
        assert!(s.ends_with(b"'/bin/sh' '-c' 'echo '\\''hi'\\'' $x'\n"));
    }

    #[test]
    fn recipe_roundtrip() {
        let oh = |s: &[u8]| Id::new(HashKind::Oh, Digest::of(s));
        let job = BuildJob {
            base: oh(b"base"),
            argv: vec![b"/bin/sh".to_vec(), vec![0xff]],
            env: [("A".to_string(), b"1".to_vec())].into(),
            inputs: [
                ("one".to_string(), Input::One(oh(b"1"))),
                ("list".to_string(), Input::List(vec![oh(b"2"), oh(b"1")])),
                ("lab".to_string(), Input::Labelled([("s1".to_string(), oh(b"3"))].into())),
            ]
            .into(),
            outputs: vec!["out".into(), "plots".into()],
            salt: "x".into(),
        };
        let v = Value::decode_canonical(&job.recipe().encode()).unwrap();
        assert_eq!(BuildJob::from_recipe(&v).unwrap(), job);
    }
}
