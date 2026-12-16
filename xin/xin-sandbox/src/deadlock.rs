//! Provable deadlocks (design doc D-82).
//!
//! A process all of whose threads wait on a *private* futex *without a timeout* can never
//! run again: only threads sharing its memory can wake it, and all of them wait. The kernel
//! shows each thread's blocking syscall and its arguments in `/proc/<pid>/task/<tid>/syscall`.
//! [`Watchdog`] reports such a process once it has stayed stuck, using no CPU time, for a
//! while, so that the thread-by-thread reads can't be a race.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use fs_err as fs;

/// How long a process must stay provably stuck before the job is killed.
pub const AFTER: Duration = Duration::from_secs(10);
/// How often the job's processes are looked at, at most: a quarter of the watchdog's
/// duration if that is shorter (which only tests use).
const SCAN: Duration = Duration::from_secs(1);

const FUTEX_PRIVATE_FLAG: u64 = 128;
const FUTEX_CLOCK_REALTIME: u64 = 256;
/// The futex operations that wait: `FUTEX_WAIT`, `FUTEX_LOCK_PI`, `FUTEX_WAIT_BITSET`,
/// `FUTEX_WAIT_REQUEUE_PI` and `FUTEX_LOCK_PI2`.
const WAITS: [u64; 5] = [0, 6, 9, 11, 13];

/// A process that can't run again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stuck {
    /// The pid as the job sees it (the innermost of `NSpid`).
    pub pid: i64,
    pub comm: String,
    pub threads: usize,
}

impl Stuck {
    pub fn describe(&self) -> String {
        let who = if self.threads == 1 {
            "its thread waits".to_owned()
        } else {
            format!("all {} threads wait", self.threads)
        };
        format!(
            "{} (pid {}): {who} on a lock nothing can release",
            self.comm, self.pid
        )
    }
}

/// Whether a line of `/proc/<pid>/task/<tid>/syscall` is a wait on a private futex without a
/// timeout. `running`, `-1 …` (blocked outside a syscall) and every other call are not.
pub fn stuck_syscall(line: &str) -> bool {
    let mut it = line.split_whitespace();
    let Some(Ok(nr)) = it.next().map(str::parse::<i64>) else {
        return false;
    };
    let args: Vec<u64> = it
        .take(6)
        .filter_map(|a| u64::from_str_radix(a.strip_prefix("0x")?, 16).ok())
        .collect();
    if nr != libc::SYS_futex || args.len() != 6 {
        return false;
    }
    let (op, timeout) = (args[1], args[3]);
    op & FUTEX_PRIVATE_FLAG != 0
        && WAITS.contains(&(op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME)))
        && timeout == 0
}

/// A non-zero pending-signal mask in a `status` file: a signal could wake the process.
fn signal_pending(status: &str) -> bool {
    status
        .lines()
        .filter_map(|l| {
            l.strip_prefix("SigPnd:")
                .or_else(|| l.strip_prefix("ShdPnd:"))
        })
        .any(|m| !u64::from_str_radix(m.trim(), 16).is_ok_and(|m| m == 0))
}

/// What identifies a process across scans (pid and start time, against pid reuse), and the
/// CPU time it has used (`utime + stime`, in clock ticks).
fn stat(pid: i32) -> Option<((i32, u64), u64)> {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The fields after the command, which is in parentheses and may contain anything.
    let f: Vec<&str> = s.get(s.rfind(')')? + 1..)?.split_whitespace().collect();
    let num = |i: usize| f.get(i)?.parse::<u64>().ok();
    // f[0] is field 3 (state): utime is field 14, stime 15, starttime 22.
    Some(((pid, num(19)?), num(11)? + num(12)?))
}

/// The process, if it is provably stuck right now; `None` if not, or if `/proc` can't tell.
pub fn probe(pid: i32) -> Option<Stuck> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut threads = 0;
    for t in fs::read_dir(format!("/proc/{pid}/task")).ok()? {
        let t = t.ok()?.path();
        if !stuck_syscall(&fs::read_to_string(t.join("syscall")).ok()?)
            || signal_pending(&fs::read_to_string(t.join("status")).ok()?)
        {
            return None;
        }
        threads += 1;
    }
    // A POSIX timer could fire and wake it (the file exists with CONFIG_CHECKPOINT_RESTORE).
    match fs::read_to_string(format!("/proc/{pid}/timers")) {
        Ok(t) if !t.trim().is_empty() => return None,
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    if threads == 0 || signal_pending(&status) {
        return None;
    }
    let field = |k: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(k))
            .map(str::trim)
    };
    Some(Stuck {
        pid: field("NSpid:")?.split_whitespace().last()?.parse().ok()?,
        comm: field("Name:")?.to_owned(),
        threads,
    })
}

/// Watches the processes of one job: [`Watchdog::poll`] returns a process that has been
/// provably stuck, with its CPU time unchanged, for the watchdog's duration.
#[derive(Debug)]
pub struct Watchdog {
    after: Duration,
    scan: Duration,
    next: Instant,
    /// Since when each stuck process has been stuck, at which CPU time.
    since: HashMap<(i32, u64), (Instant, u64)>,
}

impl Watchdog {
    pub fn new(after: Duration) -> Watchdog {
        let scan = (after / 4).min(SCAN);
        Watchdog {
            after,
            scan,
            next: Instant::now() + scan,
            since: HashMap::new(),
        }
    }

    /// Call often; it looks at the processes `pids` lists at most once per scan interval.
    pub fn poll<E>(
        &mut self,
        pids: impl FnOnce() -> Result<Vec<i32>, E>,
    ) -> Result<Option<Stuck>, E> {
        let now = Instant::now();
        if now < self.next {
            return Ok(None);
        }
        self.next = now + self.scan;
        let mut since = HashMap::new();
        let mut found = None;
        for pid in pids()? {
            let Some(stuck) = probe(pid) else { continue };
            let Some((key, cpu)) = stat(pid) else {
                continue;
            };
            let start = match self.since.get(&key) {
                Some(&(t, c)) if c == cpu => t,
                _ => now,
            };
            since.insert(key, (start, cpu));
            if found.is_none() && now.duration_since(start) >= self.after {
                found = Some(stuck);
            }
        }
        self.since = since;
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syscall_lines() {
        // FUTEX_WAIT_BITSET | PRIVATE, no timeout (std::sync::Mutex, glibc's mutex).
        assert!(stuck_syscall(
            "202 0x7ffd5d1c 0x89 0x2 0x0 0x0 0xffffffff 0x7ffd 0x7f"
        ));
        // FUTEX_WAIT | PRIVATE, no timeout.
        assert!(stuck_syscall(
            "202 0x7ffd5d1c 0x80 0x2 0x0 0x0 0x0 0x7ffd 0x7f"
        ));
        // FUTEX_WAIT_BITSET | PRIVATE | CLOCK_REALTIME, no timeout.
        assert!(stuck_syscall(
            "202 0x7ffd5d1c 0x189 0x2 0x0 0x0 0xffffffff 0x7ffd 0x7f"
        ));
        // With a timeout.
        assert!(!stuck_syscall(
            "202 0x7ffd5d1c 0x89 0x2 0x7ffd5d00 0x0 0xffffffff 0x7ffd 0x7f"
        ));
        // Shared: another process could wake it (pthread_join waits like this).
        assert!(!stuck_syscall(
            "202 0x7ffd5d1c 0x9 0x2 0x0 0x0 0xffffffff 0x7ffd 0x7f"
        ));
        // FUTEX_WAKE is not a wait.
        assert!(!stuck_syscall(
            "202 0x7ffd5d1c 0x81 0x1 0x0 0x0 0x0 0x7ffd 0x7f"
        ));
        // nanosleep, wait4, running, blocked outside a syscall, garbage.
        assert!(!stuck_syscall(
            "35 0x7fff0f995b58 0x7fff0f995b58 0x0 0x0 0x0 0x0 0x7fff 0x4e"
        ));
        assert!(!stuck_syscall(
            "61 0xffffffffffffffff 0x7ffdf005c5c4 0x0 0x0 0x0 0x0 0x7ffd 0x7f"
        ));
        assert!(!stuck_syscall("running"));
        assert!(!stuck_syscall("-1 0x7ffd 0x7f"));
        assert!(!stuck_syscall("202 0x1 0x89"));
    }

    #[test]
    fn pending_signals() {
        assert!(!signal_pending(
            "Name:\tx\nSigQ:\t0/1\nSigPnd:\t0000000000000000\nShdPnd:\t0000000000000000\n"
        ));
        assert!(signal_pending(
            "SigPnd:\t0000000000000000\nShdPnd:\t0000000000004000\n"
        ));
    }

    /// Fork a child that runs `f` and never returns.
    fn child(f: impl FnOnce()) -> i32 {
        // SAFETY: the child only runs `f`, then blocks or exits.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            f();
            unsafe { libc::_exit(0) };
        }
        pid
    }

    fn reap(pid: i32) {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
    }

    /// The failure mode of D-82: a thread holds a lock when the process forks, and the child
    /// takes it.
    #[test]
    fn a_lock_held_at_fork_is_found() {
        use std::sync::{Arc, Barrier, Condvar, Mutex};
        let lock = Arc::new(Mutex::new(()));
        let held = Arc::new(Barrier::new(2));
        let (l, h) = (lock.clone(), held.clone());
        std::thread::spawn(move || {
            let _g = l.lock().unwrap();
            h.wait();
            std::thread::park();
        });
        held.wait();
        let stuck = child(|| drop(lock.lock()));
        let sleeping = child(|| {
            unsafe { libc::pause() };
        });
        let timed = child(|| {
            let (m, cv) = (Mutex::new(()), Condvar::new());
            let mut g = m.lock().unwrap();
            loop {
                g = cv.wait_timeout(g, Duration::from_secs(60)).unwrap().0;
            }
        });
        let start = Instant::now();
        while probe(stuck).is_none() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = probe(stuck).expect("the child is stuck");
        assert_eq!((s.pid, s.threads), (i64::from(stuck), 1));
        assert_eq!(probe(sleeping), None);
        assert_eq!(probe(timed), None);

        let mut w = Watchdog::new(Duration::from_millis(300));
        let found = loop {
            if let Some(s) = w
                .poll(|| Ok::<_, ()>(vec![sleeping, timed, stuck]))
                .unwrap()
            {
                break s;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the watchdog reports it"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(found.pid, i64::from(stuck));
        for p in [stuck, sleeping, timed] {
            reap(p);
        }
    }

    #[test]
    fn describe() {
        let s = Stuck {
            pid: 7,
            comm: "python3".into(),
            threads: 1,
        };
        assert_eq!(
            s.describe(),
            "python3 (pid 7): its thread waits on a lock nothing can release"
        );
        let s = Stuck { threads: 4, ..s };
        assert_eq!(
            s.describe(),
            "python3 (pid 7): all 4 threads wait on a lock nothing can release"
        );
    }
}
