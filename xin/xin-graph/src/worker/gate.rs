//! Who runs when on a worker (D-211): the jobs that are there wait for its CPUs and memory, by
//! the rules of the evaluator's own queue ([`Admission`], D-46, D-198).

use std::cmp::Reverse;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::format::Cpus;
use crate::sched::{Admission, Budget};

pub(super) struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    admission: Admission,
    waiting: Vec<Waiting>,
    next: u64,
}

struct Waiting {
    /// The highest priority first, then who came first.
    rank: (Reverse<u64>, u64),
    need: (Cpus, u64),
}

/// A running job's CPUs and memory, until it is dropped.
pub(super) struct Grant<'a> {
    gate: &'a Gate,
    token: u64,
    pub(super) cpus: Vec<usize>,
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        self.gate.lock().admission.release(self.token);
        self.gate.changed.notify_all();
    }
}

impl Gate {
    pub(super) fn new(budget: Budget) -> Gate {
        Gate {
            state: Mutex::new(State {
                admission: Admission::new(budget),
                waiting: vec![],
                next: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn budget(&self) -> Budget {
        self.lock().admission.budget().clone()
    }

    /// Wait for `cpus` and `memory` (`None`: all there is, so nothing runs beside it).
    /// `Ok(None)`: `cancelled` said so. `Err`: it could never run here.
    pub(super) fn enter(
        &self,
        cpus: Cpus,
        memory: Option<u64>,
        priority: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Grant<'_>>, String> {
        let mut s = self.lock();
        let budget = s.admission.budget();
        if !s.admission.possible(cpus) {
            let Cpus::Count(n) = cpus else {
                unreachable!("all there are is always possible")
            };
            return Err(format!(
                "requests {n} cpus, but only {} are available",
                budget.cpus.len()
            ));
        }
        let need = (cpus, memory.unwrap_or(budget.memory_bytes));
        let rank = (Reverse(priority), s.next);
        s.next += 1;
        s.waiting.push(Waiting { rank, need });
        loop {
            let head = s.waiting.iter().min_by_key(|w| w.rank).expect("we wait");
            let (head, first) = (head.need, head.rank == rank);
            let granted = match cancelled() {
                true => None,
                false if first => s.admission.try_admit(need.0, need.1),
                false => s.admission.try_overtake(need.0, need.1, head),
            };
            if granted.is_some() || cancelled() {
                s.waiting.retain(|w| w.rank != rank);
                // Another one may be first now.
                self.changed.notify_all();
                return Ok(granted.map(|(token, cpus)| Grant {
                    gate: self,
                    token,
                    cpus,
                }));
            }
            // A cancel doesn't notify.
            (s, _) = self
                .changed
                .wait_timeout(s, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn gate(cpus: usize) -> Gate {
        Gate::new(Budget {
            cpus: (0..cpus).collect(),
            memory_bytes: 100,
        })
    }

    #[test]
    fn the_highest_priority_starts_first() {
        let g = gate(2);
        let order = Mutex::new(vec![]);
        let never = || false;
        std::thread::scope(|s| {
            let all = g.enter(Cpus::Count(2), Some(1), 0, &never).unwrap();
            for p in [1, 3, 2] {
                let (g, order) = (&g, &order);
                s.spawn(move || {
                    let _grant = g.enter(Cpus::Count(2), Some(1), p, &|| false).unwrap();
                    order.lock().unwrap().push(p);
                });
            }
            while g.lock().waiting.len() < 3 {
                std::thread::yield_now();
            }
            drop(all);
        });
        assert_eq!(order.into_inner().unwrap(), [3, 2, 1]);
    }

    #[test]
    fn what_cannot_run_or_is_cancelled_does_not_wait() {
        let g = gate(2);
        let e = g.enter(Cpus::Count(3), Some(1), 0, &|| false).err();
        assert_eq!(
            e.as_deref(),
            Some("requests 3 cpus, but only 2 are available")
        );
        let held = g.enter(Cpus::Count(1), None, 0, &|| false).unwrap();
        assert!(held.is_some());
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let waits = s.spawn(|| {
                let r = g.enter(Cpus::Count(1), Some(1), 0, &|| stop.load(Ordering::Relaxed));
                r.unwrap().is_none()
            });
            while g.lock().waiting.is_empty() {
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Relaxed);
            assert!(waits.join().unwrap(), "all the memory is taken");
        });
        assert!(g.lock().waiting.is_empty());
    }
}
