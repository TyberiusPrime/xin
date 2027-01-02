//! What xin goes by when it chooses where a job runs (D-211): when it could start on a machine,
//! and what would travel. All of it is expected, from earlier runs and measured speeds: a wrong
//! guess costs time, nothing else.

use std::time::Duration;

use xin_remote::mux::ASSUMED_SPEED;
use xin_sandbox::BuildJob;
use xin_store::{NixPath, Oh, Report, Store, StoreError, Value};

use crate::format::Cpus;
use crate::speed::{SAME, count, power};
use crate::world::{Room, Site};

/// What a job elsewhere costs beyond all else, in ms: a job isn't sent to gain less.
const TRIP: u64 = 1000;
/// How long a job takes of which nothing is known.
const UNKNOWN: u64 = 60_000;

/// What a job takes of a machine.
#[derive(Clone, Copy)]
pub(super) struct Share {
    pub(super) need: (Cpus, u64),
    /// Its wall time there, in ms.
    pub(super) wall: u64,
    /// That is a guess: nothing is known of it.
    pub(super) guess: bool,
}

/// How long a job takes of which nothing is known, on `room`, in ms: what takes a minute here,
/// with `here` CPUs.
pub(super) fn guess(need: Cpus, room: &Room, here: usize) -> u64 {
    let all = power(count(need, here), SAME);
    (UNKNOWN as f64 * all / power(count(need, room.cpus), room.speed)).round() as u64
}

/// How long a job goes on, in ms, that runs for `elapsed`. One that takes longer than expected
/// goes on for as long as it has already.
pub(super) fn left(share: &Share, elapsed: Duration) -> u64 {
    let elapsed = elapsed.as_millis() as u64;
    match share.wall {
        w if share.guess => elapsed.max(w),
        w if w > elapsed => w - elapsed,
        _ => elapsed,
    }
}

/// What a job that runs takes of a machine, until `end`.
struct Held {
    end: u64,
    cpus: usize,
    memory: u64,
}

/// A machine, as it is expected to go on: times are in ms from now. Jobs start in turn.
pub(super) struct Machine {
    room: Room,
    /// The last start.
    now: u64,
    held: Vec<Held>,
}

impl Machine {
    pub(super) fn new(room: Room) -> Machine {
        Machine {
            room,
            now: 0,
            held: vec![],
        }
    }

    /// A job bigger than the machine has it for itself.
    fn hold(&self, (cpus, memory): (Cpus, u64), end: u64) -> Held {
        Held {
            end,
            cpus: match cpus {
                Cpus::Count(n) => n.min(self.room.cpus),
                Cpus::All | Cpus::Exclusive => self.room.cpus,
            },
            memory: memory.min(self.room.memory_bytes),
        }
    }

    /// A job runs for another `left`.
    pub(super) fn runs(&mut self, need: (Cpus, u64), left: u64) {
        let h = self.hold(need, left);
        self.held.push(h);
    }

    /// When a job that is next would start.
    pub(super) fn start(&self, need: (Cpus, u64)) -> u64 {
        let need = self.hold(need, 0);
        let mut held: Vec<&Held> = self.held.iter().filter(|h| h.end > self.now).collect();
        held.sort_unstable_by_key(|h| std::cmp::Reverse(h.end));
        let mut cpus: usize = held.iter().map(|h| h.cpus).sum();
        let mut memory: u64 = held.iter().map(|h| h.memory).sum();
        let mut at = self.now;
        while cpus + need.cpus > self.room.cpus
            || memory.saturating_add(need.memory) > self.room.memory_bytes
        {
            let Some(h) = held.pop() else { break };
            at = h.end;
            cpus -= h.cpus;
            memory -= h.memory;
        }
        at
    }

    /// A job that takes `wall` is next.
    pub(super) fn queue(&mut self, need: (Cpus, u64), wall: u64) {
        self.now = self.start(need);
        let now = self.now;
        self.held.retain(|h| h.end > now);
        let h = self.hold(need, now.saturating_add(wall));
        self.held.push(h);
    }
}

/// What a job needs, with the sizes.
pub(super) struct Moves {
    objects: Vec<(Oh, u64)>,
    nix: Vec<(NixPath, u64)>,
}

impl Moves {
    /// Of `job`. What isn't here is at one of `sites`.
    pub(super) fn of(
        store: &Store,
        job: &BuildJob,
        sites: &[&dyn Site],
    ) -> Result<Moves, Report<StoreError>> {
        let away = super::build::job_objects(job);
        let away: crate::worker::Objects =
            away.into_iter().filter(|oh| !store.available(oh)).collect();
        let (objects, nix) = crate::worker::needs(store, job, &away)?;
        let mut out = Moves {
            objects: vec![],
            nix: vec![],
        };
        for oh in objects {
            out.objects.push((oh, size(store, &oh)?));
        }
        for oh in away {
            let size = sites.iter().find_map(|s| s.size(&oh));
            out.objects.push((oh, size.unwrap_or(0)));
        }
        for p in nix {
            let size = store.nix_import(&p)?.map_or(0, |r| r.nar_size);
            out.nix.push((p, size));
        }
        Ok(out)
    }

    /// The bytes that would go to `site`.
    pub(super) fn to(&self, site: &dyn Site) -> u64 {
        let objects = self.objects.iter().filter(|(oh, _)| !site.has(oh));
        let nix = self.nix.iter().filter(|(p, _)| !site.has_nix(p));
        objects.map(|o| o.1).chain(nix.map(|p| p.1)).sum()
    }
}

/// The bytes of an object that is here.
pub(crate) fn size(store: &Store, oh: &Oh) -> Result<u64, Report<StoreError>> {
    Ok(match store.manifest(oh)?.get("size") {
        Some(Value::Int(n)) => *n as u64,
        _ => 0,
    })
}

/// How long `bytes` take to or from `site`, in ms.
pub(super) fn travel(site: &dyn Site, bytes: u64) -> u64 {
    let speed = site.speed().unwrap_or(ASSUMED_SPEED).max(1);
    (u128::from(bytes) * 1000 / u128::from(speed)) as u64
}

/// A worker, as it is expected to go on.
pub(super) struct There<'a> {
    pub(super) site: &'a dyn Site,
    pub(super) machine: Machine,
    /// The bytes that are still on their way, or go before.
    pub(super) going: u64,
}

impl There<'_> {
    /// When a job's result would be here: `up` bytes go there first, and `down` come back.
    pub(super) fn end(&self, job: &Share, up: u64, down: u64) -> u64 {
        let ready = travel(self.site, self.going.saturating_add(up));
        self.machine.start(job.need).max(ready) + job.wall + travel(self.site, down) + TRIP
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(cpus: usize, speed: u32) -> Room {
        Room {
            cpus,
            memory_bytes: 100,
            speed,
        }
    }

    fn machine(cpus: usize) -> Machine {
        Machine::new(room(cpus, SAME))
    }

    #[test]
    fn a_job_starts_once_it_fits() {
        let mut m = machine(4);
        let one = (Cpus::Count(1), 10);
        assert_eq!(m.start(one), 0);
        m.runs((Cpus::Count(3), 10), 50);
        m.runs(one, 20);
        assert_eq!(m.start(one), 20);
        assert_eq!(m.start((Cpus::Count(2), 10)), 50);
        assert_eq!(m.start((Cpus::All, 10)), 50);
        // Memory: 10 each are held.
        assert_eq!(m.start((Cpus::Count(1), 95)), 50);
        // More than there is: alone.
        assert_eq!(m.start((Cpus::Count(9), 900)), 50);
    }

    #[test]
    fn jobs_start_in_turn() {
        let mut m = machine(2);
        let (one, two) = ((Cpus::Count(1), 1), (Cpus::Count(2), 1));
        m.runs(one, 30);
        m.queue(one, 100);
        assert_eq!(m.start(one), 30);
        m.queue(two, 5);
        // Nothing overtakes it.
        assert_eq!(m.start(one), 105);
        m.queue(one, 10);
        m.queue(one, 20);
        assert_eq!(m.start(one), 115);
    }

    #[test]
    fn a_job_that_takes_longer_goes_on_for_long() {
        let left = |wall, guess, secs| {
            let need = (Cpus::Count(1), 1);
            left(&Share { need, wall, guess }, Duration::from_secs(secs))
        };
        assert_eq!(left(5000, false, 2), 3000);
        assert_eq!(left(5000, false, 7), 7000);
        assert_eq!(left(UNKNOWN, true, 7), UNKNOWN);
        assert_eq!(left(UNKNOWN, true, 70), 70_000);
    }

    #[test]
    fn an_unknown_job_takes_less_on_a_faster_machine() {
        let one = Cpus::Count(1);
        assert_eq!(guess(one, &room(4, SAME), 4), UNKNOWN);
        assert_eq!(guess(one, &room(64, 2000), 4), 30_000);
        assert_eq!(guess(Cpus::All, &room(64, SAME), 4), 4948);
    }
}
