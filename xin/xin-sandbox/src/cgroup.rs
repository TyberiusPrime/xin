//! cgroup v2 resource control (design doc D-32).
//!
//! xin must run inside a systemd scope with `Delegate=yes`. [`Supervisor::enter`] moves
//! the current process into a `supervisor/` leaf of that scope (cgroup v2 allows no
//! processes in a cgroup that distributes domain controllers), enables the controllers,
//! and then creates one sibling cgroup per job.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs_err as fs;

use xin_store::{Pass, Passed, Report, passed};

#[derive(Debug, thiserror::Error)]
pub enum CgroupError {
    #[error(
        "not running in a delegated cgroup v2 scope ({0}); start xin via \
         `systemd-run --user --scope -p Delegate=yes …`"
    )]
    NotDelegated(String),
    #[error("controller {0:?} is not available in the delegated scope")]
    MissingController(&'static str),
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("cgroup {0} did not become empty after kill")]
    KillTimeout(PathBuf),
}

type Result<T, E = Report<CgroupError>> = std::result::Result<T, E>;

fn write(path: &Path, value: &str) -> Result<()> {
    fs::write(path, value).pass()
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).pass()
}

/// How the `cores` limit is enforced (recorded in the execution record).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoresMethod {
    Cpuset,
    Affinity,
}

impl CoresMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            CoresMethod::Cpuset => "cpuset",
            CoresMethod::Affinity => "affinity",
        }
    }
}

/// The delegated scope xin runs in.
#[derive(Debug)]
pub struct Supervisor {
    scope: PathBuf,
    cores_method: CoresMethod,
}

/// The CPU time a cgroup used so far (µs) and the memory it uses now (bytes), e.g. of
/// [`Supervisor::scope`]. For a status line: `None` if its files can't be read.
pub fn cpu_and_memory(cgroup: &Path) -> Option<(u64, u64)> {
    let cpu = fs::read_to_string(cgroup.join("cpu.stat")).ok()?;
    let usec = cpu
        .lines()
        .find_map(|l| l.strip_prefix("usage_usec "))?
        .trim()
        .parse()
        .ok()?;
    let mem = fs::read_to_string(cgroup.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some((usec, mem))
}

/// The cgroup v2 path of the current process (the `0::` line).
pub fn current_cgroup() -> Result<PathBuf> {
    let p = Path::new("/proc/self/cgroup");
    let s = read(p)?;
    let rel = s
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or_else(|| CgroupError::NotDelegated("no cgroup v2 entry".into()))?;
    Ok(Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/')))
}

impl Supervisor {
    /// Take over the delegated scope the current process runs in.
    pub fn enter() -> Result<Supervisor> {
        let mut scope = current_cgroup()?;
        // Re-entering (e.g. a second Supervisor in the same process) finds us in supervisor/.
        if scope.file_name().is_some_and(|n| n == "supervisor") {
            scope.pop();
        }
        let meta = fs::metadata(&scope)
            .map_err(|e| CgroupError::NotDelegated(format!("{}: {e}", scope.display())))?;
        // systemd chowns a delegated scope to the user.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(Report::new(CgroupError::NotDelegated(format!(
                "{} is not owned by us",
                scope.display()
            ))));
        }
        // A scope we can take over contains only us. An owned cgroup with other processes
        // in it (e.g. a login session or a container's init cgroup) is not delegated to us.
        let me = std::process::id().to_string();
        let others: Vec<String> = read(&scope.join("cgroup.procs"))?
            .lines()
            .filter(|p| *p != me)
            .map(str::to_owned)
            .collect();
        if !others.is_empty() {
            return Err(Report::new(CgroupError::NotDelegated(format!(
                "{} also contains other processes ({})",
                scope.display(),
                others.len()
            ))));
        }
        let available = read(&scope.join("cgroup.controllers"))?;
        let has = |c: &str| available.split_whitespace().any(|x| x == c);
        for c in ["memory", "pids", "cpu", "io"] {
            if !has(c) {
                return Err(Report::new(CgroupError::MissingController(c)));
            }
        }
        let sup = scope.join("supervisor");
        match fs::create_dir(&sup) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(passed(e)),
        }
        // Writing "0" moves the writing process (all its threads).
        write(&sup.join("cgroup.procs"), "0")?;
        let cores_method = if has("cpuset") {
            CoresMethod::Cpuset
        } else {
            CoresMethod::Affinity
        };
        let mut enable = String::from("+memory +pids +cpu +io");
        if cores_method == CoresMethod::Cpuset {
            enable.push_str(" +cpuset");
        }
        write(&scope.join("cgroup.subtree_control"), &enable)?;
        Ok(Supervisor {
            scope,
            cores_method,
        })
    }

    pub fn cores_method(&self) -> CoresMethod {
        self.cores_method
    }

    /// The cgroup of the scope xin runs in: it holds xin and every job it runs.
    pub fn scope(&self) -> &Path {
        &self.scope
    }

    /// Create a job cgroup with the given limits.
    pub fn job(&self, name: &str, limits: &Limits) -> Result<JobCgroup> {
        let dir = self.scope.join(format!("job-{name}"));
        fs::create_dir(&dir).pass()?;
        let mut cg = JobCgroup {
            dir,
            affinity: None,
        };
        // On error, dropping `cg` removes the directory again.
        cg.affinity = cg.apply(limits, self.cores_method)?;
        Ok(cg)
    }
}

/// Resource limits of one job. `None` = unlimited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// CPUs to use (indices). Empty = all.
    pub cpus: Vec<usize>,
    pub memory_bytes: Option<u64>,
    pub pids: Option<u64>,
}

/// Measured usage (D-32), read after the job's processes are gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub cpu_user_usec: u64,
    pub cpu_system_usec: u64,
    pub memory_peak_bytes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub pids_peak: u64,
    /// Processes killed by the OOM killer (`oom_kill` in `memory.events`).
    pub oom_kills: u64,
}

#[derive(Debug)]
pub struct JobCgroup {
    dir: PathBuf,
    /// CPUs to pin to with sched_setaffinity (affinity method only).
    affinity: Option<Vec<usize>>,
}

impl JobCgroup {
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The CPUs a process of the job pins itself to (the `affinity` method only).
    pub fn affinity(&self) -> Option<&[usize]> {
        self.affinity.as_deref()
    }

    fn apply(&self, l: &Limits, method: CoresMethod) -> Result<Option<Vec<usize>>> {
        let d = &self.dir;
        if let Some(m) = l.memory_bytes {
            write(&d.join("memory.max"), &m.to_string())?;
            // Without these, an over-limit job is pushed into swap and keeps running.
            write(&d.join("memory.swap.max"), "0")?;
            if d.join("memory.zswap.max").exists() {
                write(&d.join("memory.zswap.max"), "0")?;
            }
        }
        // An OOM kills the whole job, never half a process tree.
        write(&d.join("memory.oom.group"), "1")?;
        if let Some(p) = l.pids {
            write(&d.join("pids.max"), &p.to_string())?;
        }
        if l.cpus.is_empty() {
            return Ok(None);
        }
        match method {
            CoresMethod::Cpuset => {
                let list: Vec<String> = l.cpus.iter().map(usize::to_string).collect();
                write(&d.join("cpuset.cpus"), &list.join(","))?;
                Ok(None)
            }
            CoresMethod::Affinity => {
                let period = 100_000u64;
                write(
                    &d.join("cpu.max"),
                    &format!("{} {period}", period * l.cpus.len() as u64),
                )?;
                Ok(Some(l.cpus.clone()))
            }
        }
    }

    /// The processes in the cgroup (pids as xin sees them).
    pub fn procs(&self) -> Result<Vec<i32>> {
        Ok(read(&self.dir.join("cgroup.procs"))?
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect())
    }

    /// An open handle on `cgroup.procs`, for the child to move itself in before exec.
    pub fn procs_fd(&self) -> Result<OwnedFd> {
        let p = self.dir.join("cgroup.procs");
        let f = fs::OpenOptions::new().write(true).open(&p).pass()?;
        Ok(f.into_file().into())
    }

    /// Returns a closure suitable for `CommandExt::pre_exec`: it moves the child into
    /// this cgroup and applies the CPU affinity. Only async-signal-safe calls.
    pub fn pre_exec_hook(&self) -> Result<impl FnMut() -> io::Result<()> + Send + Sync + 'static> {
        let fd = self.procs_fd()?;
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        let pin = self.affinity.is_some();
        for &c in self.affinity.iter().flatten() {
            unsafe { libc::CPU_SET(c, &mut set) };
        }
        Ok(move || {
            let r = unsafe { libc::write(fd.as_raw_fd(), b"0".as_ptr().cast(), 1) };
            if r != 1 {
                return Err(io::Error::last_os_error());
            }
            if pin
                && unsafe {
                    libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set)
                } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }

    /// Kill every process in the cgroup and wait until it is empty.
    pub fn kill_and_wait(&self, timeout: Duration) -> Result<()> {
        write(&self.dir.join("cgroup.kill"), "1")?;
        let start = Instant::now();
        loop {
            let events = read(&self.dir.join("cgroup.events"))?;
            if events.lines().any(|l| l == "populated 0") {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(Report::new(CgroupError::KillTimeout(self.dir.clone())));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The memory it holds now (`memory.current`).
    pub fn memory_current(&self) -> Result<u64> {
        Ok(read(&self.dir.join("memory.current"))?
            .trim()
            .parse()
            .unwrap_or(0))
    }

    pub fn usage(&self) -> Result<Usage> {
        let d = &self.dir;
        let kv = |file: &str| -> Result<Vec<(String, u64)>> {
            Ok(read(&d.join(file))?
                .split_whitespace()
                .collect::<Vec<_>>()
                .chunks(2)
                .filter_map(|c| Some((c.first()?.to_string(), c.get(1)?.parse().ok()?)))
                .collect())
        };
        let get =
            |v: &[(String, u64)], k: &str| v.iter().find(|(n, _)| n == k).map_or(0, |(_, x)| *x);
        let cpu = kv("cpu.stat")?;
        let mem_events = kv("memory.events")?;
        let mut u = Usage {
            cpu_user_usec: get(&cpu, "user_usec"),
            cpu_system_usec: get(&cpu, "system_usec"),
            memory_peak_bytes: read(&d.join("memory.peak"))?.trim().parse().unwrap_or(0),
            pids_peak: read(&d.join("pids.peak"))?.trim().parse().unwrap_or(0),
            oom_kills: get(&mem_events, "oom_kill"),
            ..Usage::default()
        };
        // io.stat: "<maj:min> rbytes=… wbytes=… …" per device.
        for tok in read(&d.join("io.stat"))?.split_whitespace() {
            if let Some(v) = tok.strip_prefix("rbytes=") {
                u.read_bytes += v.parse::<u64>().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("wbytes=") {
                u.write_bytes += v.parse::<u64>().unwrap_or(0);
            }
        }
        Ok(u)
    }
}

impl Drop for JobCgroup {
    fn drop(&mut self) {
        let _ = fs::write(self.dir.join("cgroup.kill"), "1");
        for _ in 0..100 {
            if fs::remove_dir(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
