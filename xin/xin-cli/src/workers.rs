//! Workers (D-211): `--on`, the user's `workers.toml`, the `ssh` to a worker, and
//! `xin worker serve` at its other end.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;

use fs_err as fs;
use xin_graph::worker::{Link, Totals, Worker, Workers};
use xin_store::{Pass, Store, io_kind};

use crate::error::{Context, Wrap};
use crate::format::human;
use crate::interrupt::interrupted;
use crate::util::{parse_memory, supervisor};
use crate::{Res, err};

/// What a worker keeps between runs, if its table doesn't say.
const CACHE: u64 = 100 << 30;
/// The variable that names another file than the user's own.
const WORKERS_FILE: &str = "XIN_WORKERS_FILE";

/// `--on`, of `xin build` and `xin watch`.
#[derive(clap::Args)]
pub(crate) struct OnArgs {
    /// Run jobs on another machine too; their results come back here. `--on bigbox`: those that
    /// are too big for this machine, or would end sooner there. `--on bigbox='align/*'`: the
    /// jobs the glob matches. Repeatable: the first glob that matches counts, and xin chooses
    /// for the other jobs. The machine is a table in `~/.config/xin/workers.toml`. Fetches, Nix
    /// nodes and jobs with network access run here all the same.
    #[arg(long, value_name = "WORKER[=GLOB]", value_parser = parse_on)]
    on: Vec<On>,
}

#[derive(Clone, Debug)]
struct On {
    worker: String,
    /// `None`: what is worth it.
    glob: Option<String>,
}

fn parse_on(s: &str) -> Result<On, String> {
    match s.split_once('=') {
        None if !s.is_empty() => Ok(On {
            worker: s.into(),
            glob: None,
        }),
        Some((w, g)) if !w.is_empty() && !g.is_empty() => {
            xin_graph::glob::glob_matcher(g).map_err(|e| e.to_string())?;
            Ok(On {
                worker: w.into(),
                glob: Some(g.into()),
            })
        }
        _ => Err("neither <worker> nor <worker>=<glob>, e.g. bigbox='align/*'".into()),
    }
}

/// A worker's table in `workers.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    /// What `ssh` is told to go to.
    ssh: String,
    /// Its directory there.
    dir: String,
    cpus: Option<usize>,
    memory: Option<u64>,
    cache: u64,
    /// Of a CPU, in thousandths of one here; measured if it isn't said.
    speed: Option<u32>,
}

fn config_path() -> PathBuf {
    let var = |v| std::env::var_os(v).filter(|v| !v.is_empty());
    if let Some(f) = var(WORKERS_FILE) {
        return f.into();
    }
    let base = var("XDG_CONFIG_HOME").map_or_else(
        || PathBuf::from(var("HOME").unwrap_or_default()).join(".config"),
        PathBuf::from,
    );
    base.join("xin").join("workers.toml")
}

fn parse_config(path: &Path, text: &str) -> Res<BTreeMap<String, Config>> {
    let at = |why: String| err!("{}: {why}", path.display());
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| at(format!("{e}")))?;
    let mut out = BTreeMap::new();
    for (name, item) in doc.iter() {
        let t = item
            .as_table_like()
            .ok_or_else(|| at(format!("{name} is not a table ([{name}])")))?;
        if let Some((k, _)) = t
            .iter()
            .find(|(k, _)| !["ssh", "dir", "cpus", "memory", "cache", "speed"].contains(k))
        {
            return Err(at(format!(
                "[{name}]: unknown key {k} (known: ssh, dir, cpus, memory, cache, speed)"
            )));
        }
        let text = |k: &str| match t.get(k).map(|v| v.as_str()) {
            None => Ok(None),
            Some(Some(s)) if !s.is_empty() => Ok(Some(s.to_owned())),
            Some(_) => Err(at(format!(
                "[{name}]: {k} is not a string with something in it"
            ))),
        };
        let need = |k: &str| text(k)?.ok_or_else(|| at(format!("[{name}]: {k} is missing")));
        let size = |k: &str| {
            text(k)?
                .map(|s| match s.as_str() {
                    "0" => Ok(0),
                    s => parse_memory(s).map_err(|e| at(format!("[{name}]: {k}: {e}"))),
                })
                .transpose()
        };
        let ssh = need("ssh")?;
        if ssh.starts_with('-') {
            return Err(at(format!("[{name}]: ssh is a host, not an option")));
        }
        let cpus = match t.get("cpus").map(|v| v.as_integer()) {
            None => None,
            Some(Some(n)) if n > 0 => Some(n as usize),
            Some(_) => return Err(at(format!("[{name}]: cpus is not a number above 0"))),
        };
        let speed = match t.get("speed") {
            None => None,
            Some(v) => {
                let n = v.as_float().or(v.as_integer().map(|n| n as f64));
                let n = n.filter(|n| (0.01..=100.0).contains(n)).ok_or_else(|| {
                    at(format!("[{name}]: speed is not a number from 0.01 to 100"))
                })?;
                Some((n * f64::from(xin_graph::speed::SAME)).round() as u32)
            }
        };
        let config = Config {
            ssh,
            dir: need("dir")?,
            cpus,
            memory: size("memory")?,
            cache: size("cache")?.unwrap_or(CACHE),
            speed,
        };
        out.insert(name.to_owned(), config);
    }
    Ok(out)
}

/// The workers of a build, and the jobs that go there.
pub(crate) struct Placed {
    workers: Vec<Arc<Worker>>,
    on: Vec<(String, usize)>,
    /// Those that run what is worth it.
    auto: Vec<usize>,
}

impl Placed {
    /// The workers `--on` names; an unknown one is an error before anything runs.
    pub(crate) fn new(a: &OnArgs) -> Res<Placed> {
        let mut out = Placed {
            workers: vec![],
            on: vec![],
            auto: vec![],
        };
        if a.on.is_empty() {
            return Ok(out);
        }
        let path = config_path();
        let known = match fs::read_to_string(&path) {
            Ok(t) => parse_config(&path, &t)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).pass(),
        };
        let mut names: Vec<&str> = vec![];
        for On { worker, glob } in &a.on {
            let i = match names.iter().position(|n| n == worker) {
                Some(i) => i,
                None => {
                    let config = known.get(worker).with_context(|| {
                        format!(
                            "no worker {worker}: add a [{worker}] table to {} (ssh = \"host\", dir = \"/scratch/xin\")",
                            path.display()
                        )
                    })?;
                    let (name, config) = (worker.clone(), config.clone());
                    let say = {
                        let name = name.clone();
                        move |l: &str| eprintln!("xin: {name}: {l}")
                    };
                    let speed = config.speed;
                    let mut w = Worker::new(worker, move || connect(&name, &config)).telling(say);
                    if let Some(s) = speed {
                        w = w.cpu_speed(s);
                    }
                    if a.on.iter().any(|o| o.worker == *worker && o.glob.is_none()) {
                        w = w.optional();
                    }
                    out.workers.push(Arc::new(w));
                    names.push(worker);
                    names.len() - 1
                }
            };
            match glob {
                Some(g) => out.on.push((g.clone(), i)),
                None if !out.auto.contains(&i) => out.auto.push(i),
                None => {}
            }
        }
        Ok(out)
    }

    /// For the evaluation; `None` without workers.
    pub(crate) fn workers(&self) -> Option<Workers<'_>> {
        (!self.workers.is_empty()).then(|| Workers {
            sites: self.workers.iter().map(|w| &**w as _).collect(),
            on: self
                .on
                .iter()
                .map(|(g, i)| (xin_graph::glob::glob_matcher(g).expect("parsed"), *i))
                .collect(),
            auto: self.auto.clone(),
            ..Workers::default()
        })
    }

    /// Ask each worker what it has, on a thread of its own: as the build starts, so that it is
    /// known once it is needed, and nothing waits for it before.
    pub(crate) fn ask(&self, store: &Arc<Store>) {
        use xin_graph::world::Site;
        for w in &self.workers {
            let (w, store) = (w.clone(), store.clone());
            std::thread::spawn(move || w.learn(&store, &interrupted));
        }
    }

    /// The build is over: workers needn't keep what is in `store`.
    pub(crate) fn bye(&self, store: &Store) {
        for w in &self.workers {
            w.bye(store);
        }
    }

    /// What ran where, and what moved: a line per worker that had a job.
    pub(crate) fn summary(&self) -> Vec<String> {
        use xin_graph::world::Site;
        let line = |w: &Arc<Worker>| {
            let Totals {
                jobs,
                sent,
                received,
            } = w.totals();
            (jobs > 0 || sent > 0).then(|| {
                format!(
                    "{}: {}, {} sent, {} received",
                    w.name(),
                    crate::format::plural(jobs as usize, "job", "jobs"),
                    human(sent),
                    human(received)
                )
            })
        };
        self.workers.iter().filter_map(line).collect()
    }
}

/// `s` as one word for the shell at the other end, which still expands a leading `~/`.
fn quoted(s: &str) -> String {
    let (home, rest) = match s.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None => ("", s),
    };
    format!("{home}'{}'", rest.replace('\'', r"'\''"))
}

/// What the worker's shell is told to run.
fn remote_command(c: &Config) -> String {
    let mut cmd = format!("xin worker serve --cache {}", c.cache);
    if let Some(n) = c.cpus {
        cmd.push_str(&format!(" --cores {n}"));
    }
    if let Some(m) = c.memory {
        cmd.push_str(&format!(" --memory {m}"));
    }
    format!("{cmd} {}", quoted(&c.dir))
}

/// Start `xin worker serve` at the other end of an `ssh`.
fn connect(name: &str, c: &Config) -> io::Result<Link> {
    let mut ssh = match std::env::var("XIN_SSH") {
        Ok(s) => {
            let mut words = s.split_whitespace();
            let program = words
                .next()
                .ok_or_else(|| io::Error::other("XIN_SSH is empty"))?;
            let mut cmd = Command::new(program);
            cmd.args(words);
            cmd
        }
        Err(_) => {
            // Nobody is asked anything: the terminal is the build's.
            let mut cmd = Command::new("ssh");
            cmd.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
            // We compress what is worth it.
            cmd.args(["-o", "Compression=no"]);
            cmd
        }
    };
    let mut child = ssh
        .arg(&c.ssh)
        .arg(remote_command(c))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Ctrl-C is for us: we cancel the jobs there, and hang up after.
        .process_group(0)
        .spawn()?;
    let (r, w, e) = (
        child.stdout.take().expect("piped"),
        child.stdin.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let name = name.to_owned();
    std::thread::spawn(move || {
        use io::BufRead;
        for l in io::BufReader::new(e).lines().map_while(Result::ok) {
            eprintln!("xin: {name}: {}", l.trim_end());
        }
    });
    Ok(Link {
        r: Box::new(r),
        w: Box::new(w),
        child: Some(child),
    })
}

/// `xin worker …`.
#[derive(clap::Subcommand)]
pub(crate) enum WorkerCmd {
    /// Run the jobs another machine's `xin build --on` sends (it starts this over ssh).
    ///
    /// Speaks with it on stdin and stdout, and ends with the connection. What is left in the
    /// directory is a cache: whatever was used longest ago goes first.
    Serve(ServeArgs),
}

/// `xin worker serve`'s arguments.
#[derive(clap::Args)]
pub(crate) struct ServeArgs {
    /// The worker's directory: made if missing, and nobody else's, as xin empties it.
    dir: PathBuf,
    /// Use at most this many CPUs (default: all this process may use).
    #[arg(long)]
    cores: Option<usize>,
    /// Reserve at most this much memory, e.g. `16G` (default: 90% of what is available now).
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
    /// Keep at most this much between runs, e.g. `100G`; `0`: nothing.
    #[arg(long, value_parser = parse_cache, default_value = "100G")]
    cache: u64,
}

fn parse_cache(s: &str) -> Result<u64, String> {
    if s == "0" { Ok(0) } else { parse_memory(s) }
}

/// Whether systemd ends this user's processes with the last login: our scope is one of the
/// user's manager, which stays only for users that linger.
fn ends_with_login() -> bool {
    let uid = unsafe { libc::getuid() };
    let own = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    if !own.contains(&format!("/user@{uid}.service/")) {
        return false;
    }
    let name = unsafe {
        let p = libc::getpwuid(uid);
        if p.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr((*p).pw_name).to_owned()
    };
    !Path::new("/var/lib/systemd/linger")
        .join(name.to_string_lossy().as_ref())
        .exists()
}

/// Nobody reads what we print any more: `eprintln!` would panic.
fn quiet() {
    if let Ok(null) = fs::OpenOptions::new().write(true).open("/dev/null") {
        unsafe { libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

/// `xin worker …`.
pub(crate) fn run(c: WorkerCmd) -> Res<ExitCode> {
    let WorkerCmd::Serve(a) = c;
    // First: it may re-execute us in a delegated scope.
    let sup = supervisor()?;
    let budget = xin_graph::Budget::detect().limited(a.cores, a.memory);
    let store = match xin_graph::worker::open(&a.dir) {
        Ok(s) => s,
        Err(e) if io_kind(&e) == Some(io::ErrorKind::PermissionDenied) => {
            return Err(e).wrap(|e| format!("the worker's directory: {e}"));
        }
        Err(e) => return Err(e).pass(),
    };
    // What a run that was killed left.
    xin_graph::worker::clean(&store, &Default::default(), a.cache).pass()?;
    // A job goes on without the connection (D-211). Its own processes get the default again.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let host = xin_graph::worker::Host {
        ends_with_login: ends_with_login(),
        lost: Some(Box::new(quiet)),
    };
    // Not `io::stdout()`, which looks for lines.
    let out = io::stdout().as_fd().try_clone_to_owned().pass()?;
    let used = xin_graph::worker::serve(
        &store,
        &sup,
        budget,
        host,
        io::stdin(),
        std::fs::File::from(out),
    );
    xin_graph::worker::clean(&store, &used, a.cache).pass()?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<BTreeMap<String, Config>, String> {
        parse_config(Path::new("w.toml"), text).map_err(|e| e.to_string())
    }

    #[test]
    fn a_workers_table() {
        let all = parse(
            "[big]\nssh = \"me@big\"\ndir = \"~/x y\"\ncpus = 64\nmemory = \"2G\"\ncache = \"0\"\n\
             [b2]\nssh = \"b2\"\ndir = \"/s/it's\"\n",
        )
        .unwrap();
        let big = &all["big"];
        assert_eq!(
            remote_command(big),
            "xin worker serve --cache 0 --cores 64 --memory 2147483648 ~/'x y'"
        );
        assert_eq!(big.ssh, "me@big");
        assert_eq!(
            remote_command(&all["b2"]),
            r"xin worker serve --cache 107374182400 '/s/it'\''s'"
        );
    }

    #[test]
    fn a_wrong_table_is_named() {
        let wrong = |t: &str| parse(t).unwrap_err();
        assert_eq!(wrong("a = 1"), "w.toml: a is not a table ([a])");
        assert_eq!(wrong("[a]\nssh = \"h\""), "w.toml: [a]: dir is missing");
        let base = "[a]\nssh = \"h\"\ndir = \"d\"\n";
        assert_eq!(
            wrong(&format!("{base}cpu = 3")),
            "w.toml: [a]: unknown key cpu (known: ssh, dir, cpus, memory, cache, speed)"
        );
        assert_eq!(
            wrong(&format!("{base}speed = 0")),
            "w.toml: [a]: speed is not a number from 0.01 to 100"
        );
        let speed = |s: &str| parse(&format!("{base}speed = {s}")).unwrap()["a"].speed;
        assert_eq!((speed("1.6"), speed("2")), (Some(1600), Some(2000)));
        assert_eq!(
            wrong(&format!("{base}cpus = 0")),
            "w.toml: [a]: cpus is not a number above 0"
        );
        assert_eq!(
            wrong(&format!("{base}cache = \"much\"")),
            "w.toml: [a]: cache: not a size: much (e.g. 512M, 16G)"
        );
        assert_eq!(
            wrong("[a]\nssh = \"-oProxyCommand=x\"\ndir = \"d\""),
            "w.toml: [a]: ssh is a host, not an option"
        );
    }

    #[test]
    fn on_names_a_worker_and_a_glob() {
        let on = parse_on("big=a/b=*").unwrap();
        assert_eq!(
            (on.worker.as_str(), on.glob.as_deref()),
            ("big", Some("a/b=*"))
        );
        assert_eq!(parse_on("big").unwrap().glob, None);
        for bad in ["", "=x", "big=", "big=[a"] {
            assert!(parse_on(bad).is_err(), "{bad}");
        }
    }
}
