//! Jobs that outlive their connection (D-211). Each job that runs has a directory,
//! `cache/left/<home>.<hash>` (`home`: the id of the store it runs for, `hash`: its recipe's):
//! - `about.json`: [`About`];
//! - `running`: locked by the process that runs it;
//! - `wanted`: locked (shared) by each connection that waits for it, besides the one that started it;
//! - `cancel`: nobody waits for it, as far as is known: whoever wrote it cancelled it;
//! - `stdout`, `stderr`, then `ended.json`: how it ended; or `error`: what the worker couldn't do.
//!
//! It goes once its build said that it has all ([`Left::forget`]), or after [`KEPT`]. The kernel
//! drops the locks of a process that dies. A job that is being killed is `<run>.killed`: who asks for
//! it now starts it anew. What changes a directory holds the lock of `lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use fs_err as fs;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use xin_store::{Ih, Oh, Pass, Report, Store, StoreError, Value, from_value, passed, to_value};

use super::{Ended, WorkerError};

type Result<T, E = Report<WorkerError>> = std::result::Result<T, E>;

/// How long a result nobody asked for again is kept.
const KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);

/// What isn't in the recipe, and may be why a job failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Limits {
    pub(super) memory_bytes: Option<u64>,
    pub(super) timeout_ms: Option<u64>,
    pub(super) pids: Option<u64>,
    pub(super) alone: bool,
}

/// What is asked for.
pub(super) struct Ask {
    pub(super) ih: Ih,
    /// Its record says more.
    pub(super) trace: bool,
    pub(super) limits: Limits,
    /// The last run of it whose result the other side has: it wants another.
    pub(super) had: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct About {
    /// This run.
    pub(super) run: String,
    /// What an impure job has of the host.
    pub(super) with: Vec<String>,
    limits: Limits,
}

/// How a job ended, with its logs.
pub(super) struct Finished {
    pub(super) ended: Ended,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// The jobs of one home.
pub(super) struct Left<'a> {
    store: &'a Store,
    dir: PathBuf,
    home: String,
}

/// A job that runs here; its directory goes when this is dropped, unless it is [`Ours::done`].
pub(super) struct Ours<'a> {
    left: &'a Left<'a>,
    dir: PathBuf,
    pub(super) about: About,
    _running: fs::File,
    /// Where the directory is since it was decided to kill the job.
    killed: OnceLock<PathBuf>,
    done: bool,
}

/// A job that ran or runs, started by another connection.
pub(super) struct Theirs<'a> {
    left: &'a Left<'a>,
    dir: PathBuf,
    pub(super) about: About,
    /// `None` once it is cancelled.
    wanted: Option<fs::File>,
}

pub(super) enum Start<'a> {
    Ours(Ours<'a>),
    Theirs(Theirs<'a>),
}

fn open_lock(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Whether `r`, of trying for a lock, took it.
fn took(r: std::result::Result<(), TryLockError>) -> io::Result<bool> {
    match r {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn unless_missing<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Does a process run the job of `dir`?
fn runs(dir: &Path) -> Result<bool> {
    match unless_missing(fs::File::open(dir.join("running"))).pass()? {
        Some(f) => Ok(!took(f.file().try_lock_shared()).pass()?),
        None => Ok(false),
    }
}

/// A JSON file of a directory; `None`: it isn't there, or isn't whole.
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = unless_missing(fs::read(path)).pass()?;
    Ok(bytes
        .and_then(|b| Value::decode_lenient(&b).ok())
        .and_then(|v| from_value(&v).ok()))
}

fn dir_of(store: &Store) -> PathBuf {
    store.root().join("cache/left")
}

impl<'a> Left<'a> {
    pub(super) fn new(store: &'a Store, home: &str) -> Result<Left<'a>> {
        // It names files here.
        if home.is_empty() || !home.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(Report::new(WorkerError::Home(home.to_owned())));
        }
        let dir = dir_of(store);
        fs::create_dir_all(&dir).pass()?;
        Ok(Left {
            store,
            dir,
            home: home.to_owned(),
        })
    }

    fn locked(&self) -> Result<fs::File> {
        let f = open_lock(&self.dir.join("lock")).pass()?;
        f.file().lock().pass()?;
        Ok(f)
    }

    fn write<T: Serialize>(&self, path: &Path, t: &T) -> Result<()> {
        let v = to_value(t).pass::<StoreError>().pass()?;
        self.store.write_cache_entry(path, &v.pretty()).pass()
    }

    fn of(&self, ih: &Ih, trace: bool) -> PathBuf {
        let t = if trace { ".trace" } else { "" };
        self.dir
            .join(format!("{}.{}{t}", self.home, ih.digest.to_hex()))
    }

    /// The run `ask` is about, if there is one it can use; another one that ended goes.
    fn look(&self, ask: &Ask) -> Result<Option<Theirs<'_>>> {
        let dir = self.of(&ask.ih, ask.trace);
        let about: Option<About> = read(&dir.join("about.json"))?;
        let Some(about) = about else {
            if dir.exists() && !runs(&dir)? {
                fs::remove_dir_all(&dir).pass()?;
            }
            return Ok(None);
        };
        if !runs(&dir)? {
            let usable = match read::<Ended>(&dir.join("ended.json"))? {
                // Without an error, the process was killed, or the machine went down.
                None => dir.join("error").exists(),
                Some(e) => {
                    ask.had.as_ref() != Some(&about.run)
                        && (e.failure.is_none() || ask.limits == about.limits)
                }
            };
            if !usable {
                fs::remove_dir_all(&dir).pass()?;
                return Ok(None);
            }
        }
        let wanted = open_lock(&dir.join("wanted")).pass()?;
        wanted.file().lock_shared().pass()?;
        unless_missing(fs::remove_file(dir.join("cancel"))).pass()?;
        Ok(Some(Theirs {
            left: self,
            dir,
            about,
            wanted: Some(wanted),
        }))
    }

    pub(super) fn find(&self, ask: &Ask) -> Result<Option<Theirs<'_>>> {
        let _lock = self.locked()?;
        self.look(ask)
    }

    /// Start a run; or the one that is there.
    pub(super) fn start(&self, ask: &Ask, with: Vec<String>) -> Result<Start<'_>> {
        let _lock = self.locked()?;
        if let Some(t) = self.look(ask)? {
            return Ok(Start::Theirs(t));
        }
        let dir = self.of(&ask.ih, ask.trace);
        fs::create_dir(&dir).pass()?;
        let running = open_lock(&dir.join("running")).pass()?;
        running.file().lock().pass()?;
        let about = About {
            run: xin_store::store::new_uuid(),
            with,
            limits: ask.limits.clone(),
        };
        self.write(&dir.join("about.json"), &about)?;
        Ok(Start::Ours(Ours {
            left: self,
            dir,
            about,
            _running: running,
            killed: OnceLock::new(),
            done: false,
        }))
    }

    /// The runs there are, with their outputs once they ended.
    pub(super) fn list(&self) -> Result<BTreeMap<Ih, Option<Vec<Oh>>>> {
        let _lock = self.locked()?;
        let mut out = BTreeMap::new();
        for e in fs::read_dir(&self.dir).pass()? {
            let e = e.pass()?;
            let name = e.file_name().to_string_lossy().into_owned();
            let ih = name
                .strip_prefix(&format!("{}.", self.home))
                .and_then(|n| Ih::parse(&format!("ih_{}", n.trim_end_matches(".trace"))).ok());
            let Some(ih) = ih else { continue };
            if runs(&e.path())? {
                out.insert(ih, None);
            } else if let Some(e) = read::<Ended>(&e.path().join("ended.json"))? {
                out.insert(ih, Some(e.outputs.into_values().collect()));
            }
        }
        Ok(out)
    }

    /// Their results are at home.
    pub(super) fn forget(&self, ihs: &[Ih]) -> Result<()> {
        let _lock = self.locked()?;
        for ih in ihs {
            for trace in [false, true] {
                let dir = self.of(ih, trace);
                if dir.exists() && !runs(&dir)? {
                    fs::remove_dir_all(&dir).pass()?;
                }
            }
        }
        Ok(())
    }
}

/// Nobody waits for the job of `dir`, besides who started it: the lock is free.
fn no_others(dir: &Path) -> Result<bool> {
    match unless_missing(fs::File::open(dir.join("wanted"))).pass()? {
        Some(f) => took(f.file().try_lock()).pass(),
        None => Ok(true),
    }
}

/// The connection a job was started from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Starter {
    Waits,
    Cancelled,
    /// It may come back, as another one.
    Lost,
}

impl Ours<'_> {
    /// Nobody wants it any more: it is to be killed, and nobody finds it from now on. `build` is
    /// the one that started it.
    pub(super) fn unwanted(&self, starter: Starter, build: &str) -> Result<bool> {
        let cancel = self.dir.join("cancel");
        if starter != Starter::Cancelled && !cancel.exists() {
            return Ok(false);
        }
        let _lock = self.left.locked()?;
        let unwanted = if starter == Starter::Cancelled {
            no_others(&self.dir)?
        } else {
            // Cancelled over a later connection of the same build, before we noticed that ours
            // is lost.
            let by = unless_missing(fs::read(cancel)).pass()?;
            by.is_some_and(|by| starter == Starter::Lost || by == build.as_bytes())
        };
        if unwanted {
            let to = self.left.dir.join(format!("{}.killed", self.about.run));
            fs::rename(&self.dir, &to).pass()?;
            let _ = self.killed.set(to);
        }
        Ok(unwanted)
    }

    /// The worker couldn't run it, or keep its result: told once.
    pub(super) fn failed(mut self, why: &str) {
        if self.killed.get().is_none() {
            self.done = fs::write(self.dir.join("error"), why).is_ok();
        }
    }

    /// It ended: kept until the build has it.
    pub(super) fn done(&mut self, f: &Finished) -> Result<()> {
        if self.killed.get().is_some() {
            return Ok(());
        }
        fs::write(self.dir.join("stdout"), &f.stdout).pass()?;
        fs::write(self.dir.join("stderr"), &f.stderr).pass()?;
        self.left.write(&self.dir.join("ended.json"), &f.ended)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Ours<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _lock = self.left.locked();
            let _ = fs::remove_dir_all(self.killed.get().unwrap_or(&self.dir));
        }
    }
}

impl Theirs<'_> {
    pub(super) fn over(&self) -> Result<bool> {
        Ok(!runs(&self.dir)?)
    }

    /// Once it is over; `None`: it has no result.
    pub(super) fn finished(&self) -> Result<Option<Finished>> {
        let _lock = self.left.locked()?;
        let Some(ended) = read(&self.dir.join("ended.json"))? else {
            let why = unless_missing(fs::read_to_string(self.dir.join("error"))).pass()?;
            return match why {
                Some(why) => {
                    fs::remove_dir_all(&self.dir).pass()?;
                    Err(Report::new(WorkerError::There(why)))
                }
                None => Ok(None),
            };
        };
        Ok(Some(Finished {
            ended,
            stdout: fs::read(self.dir.join("stdout")).pass()?,
            stderr: fs::read(self.dir.join("stderr")).pass()?,
        }))
    }

    /// `build` doesn't want it any more: unless another one does, whoever runs it kills it.
    pub(super) fn cancel(&mut self, build: &str) -> Result<()> {
        let _lock = self.left.locked()?;
        self.wanted = None;
        if runs(&self.dir)? && no_others(&self.dir)? {
            fs::write(self.dir.join("cancel"), build).pass()?;
        }
        Ok(())
    }
}

/// While nothing runs in `store`: what was left too long ago, or has no result, goes. Returns
/// the outputs of the others.
pub(super) fn clean(store: &Store) -> Result<BTreeSet<Oh>> {
    let mut outputs = BTreeSet::new();
    let entries = match fs::read_dir(dir_of(store)) {
        Ok(it) => it,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(outputs),
        Err(e) => return Err(passed(e)),
    };
    for e in entries {
        let dir = e.pass()?.path();
        if !dir.is_dir() {
            continue;
        }
        let path = dir.join("ended.json");
        let ended: Option<Ended> = read(&path)?;
        let old = |p: &Path| -> Result<bool> {
            let at = fs::metadata(p).pass()?.modified().pass()?;
            let at = jiff::Timestamp::try_from(at).unwrap_or(jiff::Timestamp::MIN);
            Ok(jiff::Timestamp::now().duration_since(at) > KEPT)
        };
        match ended {
            Some(e) if !old(&path)? => outputs.extend(e.outputs.into_values()),
            _ => fs::remove_dir_all(&dir).pass()?,
        }
    }
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask() -> Ask {
        Ask {
            ih: Ih::parse(&format!("ih_{}", "0".repeat(64))).unwrap(),
            trace: false,
            limits: Limits {
                memory_bytes: None,
                timeout_ms: None,
                pids: None,
                alone: false,
            },
            had: None,
        }
    }

    fn ours<'a>(left: &'a Left<'a>) -> Ours<'a> {
        match left.start(&ask(), vec![]).unwrap() {
            Start::Ours(o) => o,
            Start::Theirs(_) => panic!("it is there already"),
        }
    }

    /// Ctrl-C, and the same build again at once: it doesn't wait for the job that is killed.
    #[test]
    fn a_job_that_is_killed_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let left = Left::new(&store, "home").unwrap();

        // By the connection that started it, or by a later one.
        for starter in [Starter::Cancelled, Starter::Lost] {
            let first = ours(&left);
            let mut other = left.find(&ask()).unwrap().unwrap();
            assert!(!first.unwanted(starter, "a").unwrap());
            other.cancel("b").unwrap();
            assert!(first.unwanted(starter, "a").unwrap());

            assert!(left.find(&ask()).unwrap().is_none());
            let second = ours(&left);
            drop(first);
            assert!(left.find(&ask()).unwrap().is_some());
            drop(second);
            assert!(left.find(&ask()).unwrap().is_none());
        }
        // Only `lock` is left.
        assert_eq!(fs::read_dir(&left.dir).unwrap().count(), 1);
    }
}
