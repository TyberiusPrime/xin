//! What the evaluator asks of the world it doesn't control (resolution spec, Part V): the
//! sandbox that runs builds, and the remotes. The real ones are [`Supervisor`] and
//! [`Remote`]; the simulator ([`crate::sim`]) brings its own, so the engine can be run
//! against a scripted world without bubblewrap, cgroups or HTTP.

use xin_remote::{FetchError, Fetched, Lookup, Remote};
use xin_sandbox::exec::ExecError;
use xin_sandbox::{BuildJob, Hints, Outcome, Supervisor};
use xin_store::{Ih, NixPath, Oh, Report, Store};

use crate::format::Cpus;

/// Runs a build that missed: in the sandbox, or in the simulator.
pub trait Builder: Sync {
    /// Run `job`, commit its outputs into `target` and claim them (as
    /// [`xin_sandbox::run_build_into`]).
    fn run_build_into(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
    ) -> Result<Outcome, Report<ExecError>>;

    /// The sandbox's supervisor, which fork hosts (D-91) need; `None`: no fork hosts.
    fn supervisor(&self) -> Option<&Supervisor>;
}

impl Builder for Supervisor {
    fn run_build_into(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
    ) -> Result<Outcome, Report<ExecError>> {
        xin_sandbox::run_build_into(store, target, self, job, hints)
    }

    fn supervisor(&self) -> Option<&Supervisor> {
        Some(self)
    }
}

/// A remote store tier (D-47, D-50): a xin server, or a simulated one.
pub trait RemoteTier: Sync {
    fn name(&self) -> &str;

    /// The trusted hits among `ihs`, with their outputs' runtime closure; or that the remote
    /// is down (every miss is then a soft miss).
    fn lookup_many(&self, ihs: &[Ih]) -> Lookup;

    /// Download `oh` and its runtime closure into `store`.
    fn fetch_closure(&self, store: &Store, oh: Oh) -> Result<Fetched, Report<FetchError>>;
}

impl RemoteTier for Remote {
    fn name(&self) -> &str {
        &self.name
    }

    fn lookup_many(&self, ihs: &[Ih]) -> Lookup {
        Remote::lookup_many(self, ihs)
    }

    fn fetch_closure(&self, store: &Store, oh: Oh) -> Result<Fetched, Report<FetchError>> {
        Remote::fetch_closure(self, store, [oh])
    }
}

/// `remotes` as the tiers a [`crate::Context`] takes.
pub fn tiers(remotes: &[Remote]) -> Vec<&dyn RemoteTier> {
    remotes.iter().map(|r| r as &dyn RemoteTier).collect()
}

/// What a job asks of the machine it runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Need {
    pub cpus: Cpus,
    /// The memory it is expected to use (D-46), in bytes.
    pub reserve: u64,
    /// It runs with nothing beside it (D-51).
    pub alone: bool,
    /// Where jobs wait, the highest starts first.
    pub priority: u64,
    /// The result counts only with its outputs here. Otherwise it is known, and they stay there
    /// until [`Site::fetch`] brings them.
    pub bring: bool,
    /// Its outputs aren't to come here, as far as is known.
    pub stays: bool,
    /// It can run here as well: if the connection is lost before it starts, it doesn't wait for
    /// another one.
    pub either: bool,
}

/// What a machine gives its jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    pub cpus: usize,
    pub memory_bytes: u64,
    /// Of each CPU, in thousandths of one of this machine's ([`crate::speed::SAME`]).
    pub speed: u32,
}

/// Another machine that runs jobs (D-211): a [`crate::worker::Worker`], or a simulated one.
pub trait Site: Sync {
    fn name(&self) -> &str;

    /// Run `job` there, once it has what it `need`s, and bring its record and logs here (and its
    /// outputs, if it says so), as if it had run here ([`Builder::run_build_into`]). `started`: called when it starts
    /// (it waited for its inputs or the machine before), with what an impure job has of that
    /// machine, a word each. Its holes (D-197) are opened there: `hints` has them as declared.
    fn run(
        &self,
        store: &Store,
        target: &Store,
        job: &BuildJob,
        hints: &Hints,
        need: &Need,
        started: &dyn Fn(Vec<String>),
    ) -> Result<Outcome, Report<ExecError>>;

    /// Ask what is there, if nobody did, and wait until it is known, or that it can't be. `store`:
    /// the project's.
    fn learn(&self, store: &Store, cancelled: &dyn Fn() -> bool);

    /// Whether [`Site::learn`] wouldn't wait.
    fn learned(&self) -> bool;

    /// Is `oh` there, as far as is known here? A job that runs there needs no copy of it here.
    fn has(&self, oh: &Oh) -> bool;

    /// The size of `oh` in bytes, if it is there.
    fn size(&self, oh: &Oh) -> Option<u64>;

    /// Is `p` there, as far as is known here?
    fn has_nix(&self, p: &NixPath) -> bool;

    /// What it has for all its jobs; `None`: it isn't known yet, or it can't be reached.
    fn room(&self) -> Option<Room>;

    /// Of the connection, in bytes a second, once it is measured.
    fn speed(&self) -> Option<u64>;

    /// Bring `oh`, which is there, into `store`, with its closure.
    fn fetch(
        &self,
        store: &Store,
        oh: Oh,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Fetched, Report<FetchError>>;
}

/// The builder of a dry run (D-147): the engine never asks it to run anything.
pub struct Dry;

impl Builder for Dry {
    fn run_build_into(
        &self,
        _: &Store,
        _: &Store,
        _: &BuildJob,
        _: &Hints,
    ) -> Result<Outcome, Report<ExecError>> {
        unreachable!("a dry run runs no build")
    }

    fn supervisor(&self) -> Option<&Supervisor> {
        None
    }
}
