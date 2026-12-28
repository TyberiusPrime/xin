//! The fork hosts of an evaluation (D-91): which host a job forks from, when one starts, and
//! when it stops. Hosts live as long as the evaluation (so across `xin watch` versions, while
//! their identity is unchanged). An idle one that no job still to run needs stops after
//! [`IDLE`], or earlier when its memory is needed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use xin_sandbox::fork::{Fork, HostSpec};
use xin_sandbox::host::{self, Host, Phase};
use xin_sandbox::{BuildJob, ForkHint, Limits, Supervisor};
use xin_store::{Ih, Report, Store, StoreError};

use crate::sched::Admission;

/// How long a host is kept without jobs, once no job still to run needs it: mostly `xin
/// watch` waiting for the next change. (A host some job still needs is kept however long it
/// waits; only memory pressure stops it, see [`Hosts::free`].)
pub const IDLE: Duration = Duration::from_secs(60 * 60);

/// What the build output says about a host: a line per start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEvent {
    /// `meta.fork.host`.
    pub id: String,
    /// The CPUs of its jobs (one id has a host per CPU count).
    pub cpus: usize,
    pub what: HostWhat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostWhat {
    /// Its prelude ran in this long.
    Started(Duration),
    /// It can't be used: why, and the end of its stderr (a failed prelude's error). Its
    /// jobs run cold.
    Unusable { why: String, stderr: String },
}

struct Entry {
    host: Arc<Host>,
    /// Jobs using it now.
    running: usize,
    idle_since: Instant,
    /// Its memory in the admission (D-46).
    hold: u64,
    /// Its line was reported.
    reported: bool,
}

/// What the evaluation knows about the jobs of a host id.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    /// Another job of the host id is still to run (queued, waiting for its inputs or running):
    /// a host pays off.
    pub another: bool,
    /// The host's memory limit: the largest its jobs declare; none if one declares none.
    pub memory_bytes: Option<u64>,
}

/// A job that may fork: what is needed to find its host.
pub struct Candidate<'a> {
    pub job: &'a BuildJob,
    pub fork: &'a Fork,
    pub cpus: usize,
}

impl Candidate<'_> {
    pub fn identity(&self) -> Ih {
        HostSpec::of(self.job, self.fork, self.cpus).identity()
    }
}

#[derive(Default)]
pub struct Hosts {
    by: HashMap<Ih, Entry>,
    /// Identities no host is started for again in this evaluation, and why.
    refused: HashMap<Ih, String>,
    /// Which identity each running task forks from.
    tasks: HashMap<u64, Ih>,
}

impl Hosts {
    pub fn any(&self) -> bool {
        !self.by.is_empty()
    }

    /// The fork hint of an admitted job (task number `task`) of identity `ih`, granted
    /// `cpus`: its host if one runs, or one is worth starting (`plan.another`: another job of
    /// its host id is still to run), or why it runs cold.
    #[allow(clippy::too_many_arguments)]
    pub fn assign(
        &mut self,
        store: &Store,
        sup: &Supervisor,
        admission: &mut Admission,
        task: u64,
        c: Candidate,
        ih: Ih,
        cpus: &[usize],
        plan: Plan,
        events: &mut dyn FnMut(HostEvent),
    ) -> ForkHint {
        let cold = |why: String| ForkHint {
            fork: c.fork.clone(),
            host: None,
            cold: Some(why),
        };
        if let Some(why) = self.refused.get(&ih) {
            return cold(why.clone());
        }
        if !self.by.contains_key(&ih) {
            if !plan.another {
                return cold("it was the last job of its host to run".into());
            }
            match host::known_unsafe(store, &ih) {
                Ok(Some(why)) => {
                    let why = format!("an earlier host of it was unsafe: {why}");
                    self.refused.insert(ih, why.clone());
                    return cold(why);
                }
                Ok(None) => {}
                Err(e) => return cold(format!("reading its earlier hosts: {e}")),
            }
            let limits = Limits {
                cpus: cpus.to_vec(),
                memory_bytes: plan.memory_bytes,
                pids: None,
            };
            match Host::start(store, sup, HostSpec::of(c.job, c.fork, c.cpus), &limits) {
                Ok(h) => {
                    let hold = admission.hold();
                    self.by.insert(
                        ih,
                        Entry {
                            host: Arc::new(h),
                            running: 0,
                            idle_since: Instant::now(),
                            hold,
                            reported: false,
                        },
                    );
                }
                Err(e) => {
                    let why = format!("its host didn't start: {e}");
                    events(HostEvent {
                        id: c.fork.host.clone(),
                        cpus: c.cpus,
                        what: HostWhat::Unusable {
                            why: why.clone(),
                            stderr: String::new(),
                        },
                    });
                    self.refused.insert(ih, why.clone());
                    return cold(why);
                }
            }
        }
        let e = self.by.get_mut(&ih).expect("just started");
        e.running += 1;
        self.tasks.insert(task, ih);
        ForkHint {
            fork: c.fork.clone(),
            host: Some(e.host.clone()),
            cold: None,
        }
    }

    /// Task `task` is done.
    pub fn finished(&mut self, task: u64) {
        if let Some(ih) = self.tasks.remove(&task)
            && let Some(e) = self.by.get_mut(&ih)
        {
            e.running -= 1;
            if e.running == 0 {
                e.idle_since = Instant::now();
            }
        }
    }

    /// Look at the hosts: report starts and failures, count a ready host's memory, stop hosts
    /// that are idle too long or can't be used (once their jobs are done). `needed(identity,
    /// host id)`: a job still to run may use it (queued, or waiting for its inputs); then it
    /// isn't stopped for being idle.
    pub fn poll(
        &mut self,
        store: &Store,
        admission: &mut Admission,
        needed: &dyn Fn(&Ih, &str) -> bool,
        events: &mut dyn FnMut(HostEvent),
    ) -> Result<(), Report<StoreError>> {
        let mut stop = vec![];
        for (ih, e) in &mut self.by {
            let phase = e.host.phase();
            let spec = e.host.spec();
            let (id, cpus) = (spec.id.clone(), spec.cpus);
            match &phase {
                Phase::Starting => {}
                Phase::Ready => {
                    admission.set_held(e.hold, e.host.memory_bytes());
                    if !e.reported {
                        e.reported = true;
                        let after = e.host.ready_after().unwrap_or_default();
                        events(HostEvent {
                            id: id.clone(),
                            cpus,
                            what: HostWhat::Started(after),
                        });
                    }
                    if e.running == 0 && e.idle_since.elapsed() > IDLE && !needed(ih, &id) {
                        stop.push(*ih);
                    }
                }
                Phase::Unsafe(_) | Phase::Gone(_) => {
                    if !e.reported {
                        e.reported = true;
                        events(HostEvent {
                            id,
                            cpus,
                            what: HostWhat::Unusable {
                                why: phase.to_string(),
                                stderr: tail(&e.host.stderr()),
                            },
                        });
                    }
                    self.refused
                        .entry(*ih)
                        .or_insert_with(|| format!("its host: {phase}"));
                    if e.running == 0 {
                        stop.push(*ih);
                    }
                }
            }
        }
        for ih in stop {
            self.stop(store, admission, &ih)?;
        }
        Ok(())
    }

    /// Stop idle hosts no queued job needs (`wanted`: the identities of the queue): their
    /// memory is needed. Whether any was stopped.
    pub fn free(
        &mut self,
        store: &Store,
        admission: &mut Admission,
        wanted: &[Ih],
    ) -> Result<bool, Report<StoreError>> {
        let idle: Vec<Ih> = self
            .by
            .iter()
            .filter(|(ih, e)| e.running == 0 && !wanted.contains(ih))
            .map(|(ih, _)| *ih)
            .collect();
        for ih in &idle {
            self.stop(store, admission, ih)?;
        }
        Ok(!idle.is_empty())
    }

    /// Stop every host (the evaluation is done).
    pub fn stop_all(
        &mut self,
        store: &Store,
        admission: &mut Admission,
    ) -> Result<(), Report<StoreError>> {
        let all: Vec<Ih> = self.by.keys().copied().collect();
        let mut first = Ok(());
        for ih in all {
            if let Err(e) = self.stop(store, admission, &ih) {
                first = first.and(Err(e));
            }
        }
        first
    }

    fn stop(
        &mut self,
        store: &Store,
        admission: &mut Admission,
        ih: &Ih,
    ) -> Result<(), Report<StoreError>> {
        let Some(e) = self.by.remove(ih) else {
            return Ok(());
        };
        admission.release(e.hold);
        match e.host.stop(store) {
            Ok(_) => Ok(()),
            Err(e) if matches!(e.current_context(), xin_sandbox::exec::ExecError::Store(_)) => {
                let why = e.to_string();
                Err(e.change_context(StoreError::Invalid(why)))
            }
            // Recording it failed otherwise (its cgroup, say): nothing to do about it.
            Err(_) => Ok(()),
        }
    }
}

/// The end of a log: the last lines, where a Python traceback ends.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(15)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_a_log_is_fifteen_lines() {
        let log = |from: usize| {
            (from..=20)
                .map(|n| format!("line {n}\n"))
                .collect::<String>()
        };
        assert_eq!(tail(&log(1)), log(6).trim_end());
        assert_eq!(tail("a\n b\n\n"), "a\n b");
        assert_eq!(tail(""), "");
    }
}
