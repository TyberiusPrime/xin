//! Admission of build jobs to the machine (D-46): which CPUs a job gets, and whether its
//! memory reservation fits. The evaluator asks in priority order. Behind the first job that
//! doesn't fit, only those start that can't delay it, so big jobs are not starved by a stream
//! of small ones (D-192).

use std::collections::{BTreeMap, BTreeSet};

use crate::format::Cpus;

/// What the evaluation may use: CPUs (ids) and memory for reservations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Budget {
    pub cpus: Vec<usize>,
    pub memory_bytes: u64,
}

impl Budget {
    /// The CPUs this process may run on, and 90% of the memory available now.
    pub fn detect() -> Budget {
        let avail = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|m| {
                m.lines()
                    .find(|l| l.starts_with("MemAvailable:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            })
            .map_or(4 << 30, |kib| kib * 1024);
        Budget {
            cpus: allowed_cpus(),
            memory_bytes: avail / 10 * 9,
        }
    }

    /// At most `cores` CPUs and `memory` bytes.
    pub fn limited(mut self, cores: Option<usize>, memory: Option<u64>) -> Budget {
        if let Some(n) = cores {
            self.cpus.truncate(n.max(1));
        }
        if let Some(m) = memory {
            self.memory_bytes = self.memory_bytes.min(m);
        }
        self
    }
}

/// CPUs this process may run on, ascending.
fn allowed_cpus() -> Vec<usize> {
    // SAFETY: a zeroed cpu_set_t is valid, and we pass its exact size.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return (0..std::thread::available_parallelism().map_or(1, |n| n.get())).collect();
        }
        (0..libc::CPU_SETSIZE as usize)
            .filter(|&c| libc::CPU_ISSET(c, &set))
            .collect()
    }
}

/// Run the calling thread, and the processes it starts, on `cpus` only. Best effort:
/// what ingest and Nix nodes get (builds are pinned through their cgroup, D-32).
pub fn pin_thread(cpus: &[usize]) {
    // SAFETY: a zeroed cpu_set_t is valid, CPU_SET stays within it, and pid 0 is this thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for &c in cpus {
            if c < libc::CPU_SETSIZE as usize {
                libc::CPU_SET(c, &mut set);
            }
        }
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}

#[derive(Clone, Debug)]
struct Grant {
    req: Cpus,
    cpus: Vec<usize>,
    memory: u64,
}

/// The running build jobs and what they hold.
#[derive(Debug)]
pub struct Admission {
    budget: Budget,
    running: BTreeMap<u64, Grant>,
    /// Memory held without CPUs: fork hosts' (D-91), by token.
    held: BTreeMap<u64, u64>,
    next: u64,
}

impl Admission {
    pub fn new(budget: Budget) -> Self {
        Admission {
            budget,
            running: BTreeMap::new(),
            held: BTreeMap::new(),
            next: 0,
        }
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn idle(&self) -> bool {
        self.running.is_empty()
    }

    /// Could `req` ever run here?
    pub fn possible(&self, req: Cpus) -> bool {
        match req {
            Cpus::Count(n) => n <= self.budget.cpus.len(),
            Cpus::All | Cpus::Exclusive => true,
        }
    }

    /// Admit a job needing `req` CPUs and a reservation of `memory` bytes now, if it fits:
    /// returns a token for [`Admission::release`] and the CPUs to pin it to.
    /// - `Count(n)`: n CPUs no other counted job holds. While an `All` job runs, only one
    ///   single-CPU job may run alongside it.
    /// - `All`: every CPU, when nothing runs or only one single-CPU job.
    /// - `Exclusive`: every CPU, when nothing runs; nothing else is admitted meanwhile.
    ///
    /// Memory: the reservations of running jobs plus this one must fit the budget, except
    /// when nothing runs (a job bigger than the budget still gets its turn, alone).
    pub fn try_admit(&mut self, req: Cpus, memory: u64) -> Option<(u64, Vec<usize>)> {
        let running: Vec<&Grant> = self.running.values().collect();
        let grant = self.grant(req, memory, &running)?;
        Some(self.start(grant))
    }

    /// [`Admission::try_admit`] for a job behind `head`, the first in the queue, which doesn't
    /// fit now: only if it can't delay the head (see [`Admission::overtaking`]).
    pub fn try_overtake(
        &mut self,
        req: Cpus,
        memory: u64,
        head: (Cpus, u64),
    ) -> Option<(u64, Vec<usize>)> {
        let grant = self.overtaking(req, memory, head)?;
        Some(self.start(grant))
    }

    /// Could any job at all overtake `head` now? If not, there's no need to try each.
    pub fn may_overtake(&self, head: (Cpus, u64)) -> bool {
        self.overtaking(Cpus::Count(1), 0, head).is_some()
    }

    /// What a job overtaking `head` gets, if it fits now and can't delay the head (D-192).
    /// Some running jobs block the head each by itself: it can't start before all of these
    /// have ended. The job may start if the head then fits beside it and everything else that
    /// runs now, so the head starts as soon as it would have without it.
    fn overtaking(&self, req: Cpus, memory: u64, head: (Cpus, u64)) -> Option<Grant> {
        let running: Vec<&Grant> = self.running.values().collect();
        let grant = self.grant(req, memory, &running)?;
        let mut beside: Vec<&Grant> = running
            .into_iter()
            .filter(|g| self.grant(head.0, head.1, &[g]).is_some())
            .collect();
        beside.push(&grant);
        self.grant(head.0, head.1, &beside)?;
        Some(grant)
    }

    /// What a job would get if `running` were the jobs that run ([`Admission::try_admit`]).
    fn grant(&self, req: Cpus, memory: u64, running: &[&Grant]) -> Option<Grant> {
        let all = &self.budget.cpus;
        if running.iter().any(|g| g.req == Cpus::Exclusive) {
            return None;
        }
        let reserved: u64 =
            running.iter().map(|g| g.memory).sum::<u64>() + self.held.values().sum::<u64>();
        if !running.is_empty() && reserved + memory > self.budget.memory_bytes {
            return None;
        }
        let all_running = running.iter().any(|g| g.req == Cpus::All);
        let cpus = match req {
            Cpus::Exclusive => running.is_empty().then(|| all.clone())?,
            Cpus::All => {
                let only_one_single = running.len() == 1 && running[0].req == Cpus::Count(1);
                (running.is_empty() || only_one_single).then(|| all.clone())?
            }
            Cpus::Count(n) if all_running => {
                // Beside an `All` job: one single-CPU job.
                (n == 1 && running.len() == 1).then(|| vec![all[0]])?
            }
            Cpus::Count(n) => {
                let used: BTreeSet<usize> = running
                    .iter()
                    .flat_map(|g| g.cpus.iter().copied())
                    .collect();
                let free: Vec<usize> = all.iter().copied().filter(|c| !used.contains(c)).collect();
                (free.len() >= n).then(|| free[..n].to_vec())?
            }
        };
        Some(Grant { req, cpus, memory })
    }

    fn start(&mut self, grant: Grant) -> (u64, Vec<usize>) {
        let token = self.next;
        self.next += 1;
        let cpus = grant.cpus.clone();
        self.running.insert(token, grant);
        (token, cpus)
    }

    pub fn release(&mut self, token: u64) {
        self.running.remove(&token);
        self.held.remove(&token);
    }

    /// Hold `memory` bytes without CPUs (a fork host's, D-91): later jobs' reservations must
    /// fit beside it. It doesn't make the machine busy ([`Admission::idle`]), and a job bigger
    /// than the budget still runs when no other job does. [`Admission::release`] ends it.
    pub fn hold(&mut self) -> u64 {
        let token = self.next;
        self.next += 1;
        self.held.insert(token, 0);
        token
    }

    /// Change what a [`Admission::hold`] holds.
    pub fn set_held(&mut self, token: u64, memory: u64) {
        if let Some(m) = self.held.get_mut(&token) {
            *m = memory;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adm(cpus: usize, mem: u64) -> Admission {
        Admission::new(Budget {
            cpus: (0..cpus).collect(),
            memory_bytes: mem,
        })
    }

    #[test]
    fn counted_jobs_get_disjoint_cpus() {
        let mut a = adm(4, 100);
        let (t1, c1) = a.try_admit(Cpus::Count(1), 10).unwrap();
        let (_, c2) = a.try_admit(Cpus::Count(2), 10).unwrap();
        assert_eq!((c1, c2), (vec![0], vec![1, 2]));
        assert!(a.try_admit(Cpus::Count(2), 10).is_none(), "one CPU left");
        a.release(t1);
        assert_eq!(a.try_admit(Cpus::Count(2), 10).unwrap().1, vec![0, 3]);
        assert!(!a.possible(Cpus::Count(5)));
    }

    #[test]
    fn all_allows_one_single_job_beside_it() {
        let mut a = adm(4, 100);
        let (single, _) = a.try_admit(Cpus::Count(1), 1).unwrap();
        let (all, cpus) = a.try_admit(Cpus::All, 1).unwrap();
        assert_eq!(cpus, vec![0, 1, 2, 3]);
        assert!(
            a.try_admit(Cpus::Count(1), 1).is_none(),
            "only one beside it"
        );
        a.release(single);
        assert!(
            a.try_admit(Cpus::Count(2), 1).is_none(),
            "only single-CPU jobs beside it"
        );
        assert!(a.try_admit(Cpus::Count(1), 1).is_some());
        a.release(all);
        // Two singles running: no room for `All`.
        let mut a = adm(4, 100);
        a.try_admit(Cpus::Count(1), 1).unwrap();
        a.try_admit(Cpus::Count(1), 1).unwrap();
        assert!(a.try_admit(Cpus::All, 1).is_none());
    }

    #[test]
    fn a_single_job_overtakes_when_the_head_waits_for_a_big_one() {
        for big in [Cpus::All, Cpus::Count(3)] {
            let mut a = adm(4, 100);
            let head = (big, 10);
            let (running, _) = a.try_admit(big, 10).unwrap();
            assert!(a.try_admit(head.0, head.1).is_none());
            assert!(a.may_overtake(head));
            assert!(a.try_overtake(Cpus::Count(2), 1, head).is_none(), "{big:?}");
            a.try_overtake(Cpus::Count(1), 1, head).unwrap();
            assert!(
                !a.may_overtake(head),
                "{big:?}: one is all there is room for"
            );
            a.release(running);
            assert!(
                a.try_admit(head.0, head.1).is_some(),
                "{big:?}: not delayed"
            );
        }
    }

    /// Small jobs that end one by one make room for the head: nothing may take it.
    #[test]
    fn nothing_overtakes_a_head_that_waits_for_small_jobs() {
        let mut a = adm(4, 100);
        let head = (Cpus::Count(3), 1);
        let (one, _) = a.try_admit(Cpus::Count(1), 1).unwrap();
        a.try_admit(Cpus::Count(1), 1).unwrap();
        assert!(!a.may_overtake(head));
        assert!(a.try_overtake(Cpus::Count(1), 1, head).is_none());
        a.release(one);
        assert!(a.try_admit(head.0, head.1).is_some());
        // Beside the job that blocks the head runs one that doesn't: it counts, too.
        let mut a = adm(4, 100);
        a.try_admit(Cpus::Count(2), 1).unwrap();
        a.try_admit(Cpus::Count(1), 1).unwrap();
        assert!(!a.may_overtake(head));
    }

    #[test]
    fn nothing_overtakes_an_exclusive_head() {
        let mut a = adm(4, 100);
        a.try_admit(Cpus::Count(3), 1).unwrap();
        assert!(!a.may_overtake((Cpus::Exclusive, 1)));
    }

    #[test]
    fn overtaking_leaves_the_head_its_memory() {
        let mut a = adm(4, 100);
        a.try_admit(Cpus::Count(1), 60).unwrap();
        let head = (Cpus::Count(1), 70);
        assert!(a.try_overtake(Cpus::Count(1), 31, head).is_none());
        let h = a.hold();
        a.set_held(h, 10);
        assert!(a.try_overtake(Cpus::Count(1), 21, head).is_none());
        assert!(a.try_overtake(Cpus::Count(1), 20, head).is_some());
        // One that reserves everything (an OOM retry, D-51) is not overtaken.
        assert!(
            a.try_overtake(Cpus::Count(1), 1, (Cpus::Count(1), 100))
                .is_none()
        );
    }

    #[test]
    fn exclusive_runs_alone() {
        let mut a = adm(4, 100);
        let (t, _) = a.try_admit(Cpus::Count(1), 1).unwrap();
        assert!(a.try_admit(Cpus::Exclusive, 1).is_none());
        a.release(t);
        let (_, cpus) = a.try_admit(Cpus::Exclusive, 1).unwrap();
        assert_eq!(cpus.len(), 4);
        assert!(a.try_admit(Cpus::Count(1), 1).is_none());
    }

    #[test]
    fn memory_reservations_fit_the_budget_but_a_big_job_may_run_alone() {
        let mut a = adm(8, 100);
        let (t, _) = a.try_admit(Cpus::Count(1), 60).unwrap();
        assert!(a.try_admit(Cpus::Count(1), 50).is_none());
        assert!(a.try_admit(Cpus::Count(1), 40).is_some());
        let mut b = adm(8, 100);
        assert!(
            b.try_admit(Cpus::Count(1), 500).is_some(),
            "alone, even if too big"
        );
        a.release(t);
    }

    #[test]
    fn held_memory_counts_for_jobs_but_not_for_idleness() {
        let mut a = adm(4, 100);
        let h = a.hold();
        a.set_held(h, 70);
        assert!(a.idle());
        let (t, _) = a.try_admit(Cpus::Count(1), 20).unwrap();
        assert!(
            a.try_admit(Cpus::Count(1), 20).is_none(),
            "70 + 20 + 20 > 100"
        );
        a.release(h);
        assert!(a.try_admit(Cpus::Count(1), 20).is_some());
        a.release(t);
    }

    #[test]
    fn the_machine_is_measured_and_a_thread_pinned() {
        let b = Budget::detect();
        let kib = |field: &str| -> u64 {
            let m = fs_err::read_to_string("/proc/meminfo").unwrap();
            let l = m.lines().find(|l| l.starts_with(field)).unwrap().to_owned();
            l.split_whitespace().nth(1).unwrap().parse().unwrap()
        };
        let total = kib("MemTotal:") * 1024;
        assert!(b.memory_bytes > total / 1000 && b.memory_bytes <= total / 10 * 9);
        let n = std::thread::available_parallelism().unwrap().get();
        assert!(!b.cpus.is_empty() && b.cpus.len() >= n);
        assert!(b.cpus.is_sorted());
        std::thread::spawn(move || {
            let last = *b.cpus.last().unwrap();
            pin_thread(&[last, libc::CPU_SETSIZE as usize]);
            assert_eq!(allowed_cpus(), [last]);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn limits() {
        let b = Budget {
            cpus: vec![0, 1, 2, 3],
            memory_bytes: 100,
        }
        .limited(Some(2), Some(50));
        assert_eq!(
            b,
            Budget {
                cpus: vec![0, 1],
                memory_bytes: 50
            }
        );
    }
}
