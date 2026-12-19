//! Remote-only objects and their downloads (D-47, D-50), and the ephemeral jobs that make
//! collected outputs again (D-115): what a job waits for before it may run or finish. The
//! scheduler hands each job's missing objects to [`Transfers::need`] and goes on with the
//! jobs it returns.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::mpsc;

use xin_remote::{FetchError, Fetched};
use xin_sandbox::Ref;
use xin_store::{Oh, Report, Store, StoreError, passed_as};

use super::build::Ready;
use super::engine::{Done, Queued, Work};
use super::{Context, EvalError, Evaluation, NodeResult, SoftMisses, Status, failed_status};

/// Downloads from one remote at once (D-47, D-50).
const DOWNLOAD_SLOTS: usize = 2;

/// What a job does once the objects it waits for are downloaded.
pub(super) enum After {
    /// A build that missed: queue it for the machine.
    Run(Queued),
    /// A remote hit the user wants (a target): it is done.
    Finish(Status, Option<BTreeMap<String, Ref>>),
}

/// Remote-only objects and their downloads (D-47, D-50). An object is downloaded once
/// (with its closure), however many jobs wait for it, from the first remote that
/// announced it; a failed download tries the next one.
pub(super) struct Transfers {
    /// Per object announced in a remote's lookup answer: the remotes that have it.
    sources: HashMap<Oh, Vec<usize>>,
    /// Per object being downloaded: which of its sources is being tried.
    tried: HashMap<Oh, usize>,
    /// Per remote: objects waiting for a slot, and downloads running.
    queues: Vec<VecDeque<Oh>>,
    running: Vec<usize>,
    waiters: HashMap<Oh, Vec<String>>,
    pending: HashMap<String, (After, BTreeSet<Oh>)>,
    stats: BTreeMap<String, Fetched>,
    soft_misses: BTreeMap<String, SoftMisses>,
    /// Objects an ephemeral job made, collected since (D-115): the job that makes them again.
    makers: HashMap<Oh, Box<Ready>>,
    /// Ephemeral jobs asked to run again in this version, by job id.
    making: HashSet<String>,
    /// Those of them to queue.
    to_make: Vec<Ready>,
    /// Objects a remake should have made and didn't, this version: why. A job that needs one
    /// later fails at once (resolution spec, O-1): the remake isn't tried again.
    unmade: HashMap<Oh, String>,
}

impl Transfers {
    pub(super) fn new(remotes: usize) -> Self {
        Transfers {
            sources: HashMap::new(),
            tried: HashMap::new(),
            queues: vec![VecDeque::new(); remotes],
            running: vec![0; remotes],
            waiters: HashMap::new(),
            pending: HashMap::new(),
            stats: BTreeMap::new(),
            soft_misses: BTreeMap::new(),
            makers: HashMap::new(),
            making: HashSet::new(),
            to_make: Vec::new(),
            unmade: HashMap::new(),
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.running.iter().all(|n| *n == 0)
            && self.queues.iter().all(VecDeque::is_empty)
            && self.to_make.is_empty()
    }

    /// An ephemeral job counted as cached without its outputs (D-115): `r` makes them again.
    pub(super) fn can_make(&mut self, r: &Ready, outputs: &BTreeMap<String, Oh>) {
        let maker = Box::new(Ready {
            remake: Some((outputs.clone(), String::new())),
            ..r.clone()
        });
        for oh in outputs.values() {
            self.makers.insert(*oh, maker.clone());
        }
    }

    /// Job `id` needs `missing` (objects no store here has) before `after`: they are
    /// downloaded, or made again. If nothing is missing, `after` is returned to go on now; if
    /// something can't be had, a failure is returned (resolution spec, O-4).
    pub(super) fn need(
        &mut self,
        id: String,
        after: After,
        missing: BTreeSet<Oh>,
    ) -> Option<After> {
        if missing.is_empty() {
            return Some(after);
        }
        if let Some(why) = missing.iter().find_map(|oh| self.unmade.get(oh)) {
            // As for the jobs that waited for the remake: nothing of this job ran.
            return Some(After::Finish(failed_status(None, why.clone()), None));
        }
        let lost: Vec<String> = missing
            .iter()
            .filter(|o| !self.sources.contains_key(o) && !self.makers.contains_key(o))
            .map(Oh::to_string)
            .collect();
        if !lost.is_empty() {
            let why = format!(
                "needs {}, which no store here has, no remote has announced and no job here makes again",
                lost.join(", ")
            );
            return Some(After::Finish(failed_status(ih_of(&after), why), None));
        }
        for oh in &missing {
            if !self.sources.contains_key(oh) {
                // Made again by its ephemeral job, once per version (D-115).
                let maker = &self.makers[oh];
                if self.making.insert(maker.id.clone()) {
                    let mut r = (**maker).clone();
                    if let Some((_, by)) = &mut r.remake {
                        by.clone_from(&id);
                    }
                    self.to_make.push(r);
                }
            } else if !self.tried.contains_key(oh) {
                // Queued or running already (perhaps for a superseded version): wait for it.
                let i = self.sources[oh][0];
                self.tried.insert(*oh, 0);
                self.queues[i].push_back(*oh);
            }
            self.waiters.entry(*oh).or_default().push(id.clone());
        }
        self.pending.insert(id, (after, missing));
        None
    }

    /// Keep the makers of collected objects whose job `keep` says (a new version, D-53).
    pub(super) fn keep_makers(&mut self, keep: impl Fn(&str) -> bool) {
        self.makers.retain(|_, r| keep(&r.id));
    }

    /// A new version was taken (D-53): nobody waits any more; downloads go on.
    pub(super) fn forget_jobs(&mut self) {
        self.pending.clear();
        self.waiters.clear();
        // Queued runs of ephemeral jobs are dropped with the queue; one that runs still
        // reports what it made.
        self.making.clear();
        self.to_make.clear();
        self.unmade.clear();
    }

    /// `oh` is here: the jobs that waited for nothing else.
    fn arrived(&mut self, oh: Oh) -> Vec<(String, After)> {
        self.tried.remove(&oh);
        let mut out = vec![];
        for id in self.waiters.remove(&oh).unwrap_or_default() {
            let Some((_, missing)) = self.pending.get_mut(&id) else {
                continue;
            };
            missing.remove(&oh);
            if missing.is_empty() {
                let (after, _) = self.pending.remove(&id).expect("pending");
                out.push((id, after));
            }
        }
        out
    }

    /// A download of `oh` failed: try its next source, else give up the jobs waiting for it.
    fn failed(&mut self, oh: Oh) -> Vec<(String, After)> {
        let next = self.tried.get(&oh).map_or(usize::MAX, |t| t + 1);
        if let Some(i) = self.sources.get(&oh).and_then(|s| s.get(next)) {
            self.tried.insert(oh, next);
            self.queues[*i].push_back(oh);
            return vec![];
        }
        self.tried.remove(&oh);
        self.waiters
            .remove(&oh)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| self.pending.remove(&id).map(|(after, _)| (id, after)))
            .collect()
    }

    /// Remote number `remote` announced `oh` in a lookup answer: it can be downloaded there.
    pub(super) fn announced(&mut self, oh: Oh, remote: usize) {
        let s = self.sources.entry(oh).or_default();
        if !s.contains(&remote) {
            s.push(remote);
        }
    }

    /// Remote `name` was down (`why`) while `jobs` missed everywhere else (D-47).
    pub(super) fn soft_miss(&mut self, name: String, why: String, jobs: &[String]) {
        let m = self.soft_misses.entry(name).or_default();
        m.why = why;
        m.jobs.extend(jobs.iter().cloned());
    }

    /// Interrupted: nobody waits any more, and no new download starts.
    pub(super) fn stop(&mut self) {
        self.forget_jobs();
        for q in &mut self.queues {
            q.clear();
        }
    }

    /// Nothing runs and nothing is queued, yet jobs wait for objects: nothing will bring them
    /// (a bug: resolution spec, L-1). They fail, so the version still ends.
    pub(super) fn abandon(&mut self) -> Vec<(String, After)> {
        let why =
            "waited for objects that nothing would bring: this is a bug in xin, please report it";
        self.waiters.clear();
        let mut out: Vec<(String, After)> = self
            .pending
            .drain()
            .map(|(id, (after, _))| {
                let ih = ih_of(&after);
                (id, After::Finish(failed_status(ih, why), None))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Jobs waiting for downloads.
    pub(super) fn waiting(&self) -> usize {
        self.pending.len()
    }

    /// Whether a download is running.
    pub(super) fn downloading(&self) -> bool {
        self.running.iter().any(|n| *n > 0)
    }

    /// An ephemeral job to queue: a job that has to run needs its collected outputs.
    pub(super) fn next_remake(&mut self) -> Option<Ready> {
        self.to_make.pop()
    }

    /// What was downloaded, and the soft misses, since the last version was reported.
    pub(super) fn take_into(&mut self, e: &mut Evaluation) {
        e.transfers = std::mem::take(&mut self.stats);
        e.soft_misses = std::mem::take(&mut self.soft_misses);
    }

    /// The downloads that have a slot, as tasks to start.
    pub(super) fn spawn<'a>(
        &mut self,
        cx: &'a Context<'a>,
        tx: &mpsc::Sender<Done>,
    ) -> Vec<super::engine::TaskFn<'a>> {
        let mut tasks: Vec<super::engine::TaskFn<'a>> = vec![];
        for (i, remote) in cx.remotes.iter().enumerate() {
            while self.running[i] < DOWNLOAD_SLOTS
                && let Some(oh) = self.queues[i].pop_front()
            {
                self.running[i] += 1;
                let tx = tx.clone();
                tasks.push(Box::new(move || {
                    let result = remote.fetch_closure(cx.store, oh);
                    let _ = tx.send(Done::Download {
                        oh,
                        remote: i,
                        result,
                    });
                }));
            }
        }
        tasks
    }

    /// The download of `oh` from remote number `remote` ended: the jobs that go on, or
    /// fail. A store error is returned.
    pub(super) fn downloaded(
        &mut self,
        cx: &Context,
        oh: Oh,
        remote: usize,
        result: Result<Fetched, Report<FetchError>>,
    ) -> Result<Vec<(String, After)>, Report<EvalError>> {
        self.running[remote] -= 1;
        let name = cx.remotes[remote].name();
        match result {
            Ok(f) => {
                let t = self.stats.entry(name.to_owned()).or_default();
                t.objects += f.objects;
                t.bytes += f.bytes;
                t.resumed += f.resumed;
                t.received += f.received;
                Ok(self.arrived(oh))
            }
            Err(e) if matches!(e.current_context(), FetchError::Store(_)) => {
                Err(passed_as::<StoreError, _, _>(e))
            }
            Err(e) => {
                let why = format!(
                    "needs {oh}, which is on remotes only; downloading it from {name} failed: {e}"
                );
                Ok(self
                    .failed(oh)
                    .into_iter()
                    .map(|(id, after)| {
                        let ih = ih_of(&after);
                        (id, After::Finish(failed_status(ih, why.clone()), None))
                    })
                    .collect())
            }
        }
    }

    /// Ephemeral job `id` was made again: the jobs that waited for its `expected` outputs go
    /// on, or fail (`why`: what went wrong, see [`remake_failure`]).
    pub(super) fn remade(
        &mut self,
        store: &Store,
        id: &str,
        expected: BTreeMap<String, Oh>,
        why: &str,
    ) -> Vec<(String, After)> {
        let mut go_on = vec![];
        for oh in expected.into_values() {
            if store.available(&oh) {
                go_on.extend(self.arrived(oh));
            } else {
                // Nothing of the waiting job ran: no ih, so no hints at its logs.
                let why = format!(
                    "its input {id} is ephemeral, and its outputs were collected; run again, {why}"
                );
                self.unmade.insert(oh, why.clone());
                go_on.extend(
                    self.failed(oh).into_iter().map(|(wid, _)| {
                        (wid, After::Finish(failed_status(None, why.clone()), None))
                    }),
                );
            }
        }
        go_on
    }
}

/// The IH of the job waiting with `after`, if it has one.
fn ih_of(after: &After) -> Option<xin_store::Ih> {
    match after {
        After::Run(Queued {
            work: Work::Build(r),
            ..
        }) => Some(r.ih),
        After::Finish(Status::Cached { ih, .. }, _) => Some(*ih),
        _ => None,
    }
}

/// Why ephemeral job `id`, run again to make `expected`, may not have made them.
pub(super) fn remake_failure(
    id: &str,
    expected: &BTreeMap<String, Oh>,
    result: &NodeResult,
) -> String {
    let short = |oh: &Oh| oh.to_string()[..15].to_owned();
    match result {
        Ok((Status::Built { outputs, .. }, _)) => {
            let changed: Vec<String> = expected
                .iter()
                .filter(|(n, oh)| outputs.get(*n) != Some(*oh))
                .map(|(n, oh)| {
                    format!(
                        "{n}: {} now, {} before",
                        outputs.get(n).map_or("none".into(), short),
                        short(oh)
                    )
                })
                .collect();
            format!(
                "it gave other outputs ({}).\n{id} isn't deterministic, so it can't be ephemeral: make it deterministic, or drop ephemeral=True",
                changed.join("; ")
            )
        }
        Ok((Status::Failed { why, .. }, _)) => format!("it failed: {why}"),
        Ok((s, _)) => format!("it was {}", s.state()),
        Err(e) => format!("it failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xin_store::{Digest, Ih};

    fn oh(s: &str) -> Oh {
        Oh::new(Digest::of(s.as_bytes()))
    }

    fn finish() -> After {
        After::Finish(
            Status::Skipped {
                because: String::new(),
            },
            None,
        )
    }

    fn ids(v: Vec<(String, After)>) -> Vec<String> {
        v.into_iter().map(|(id, _)| id).collect()
    }

    #[test]
    fn a_job_goes_on_once_everything_it_needs_arrived() {
        let mut t = Transfers::new(2);
        let (a, b) = (oh("a"), oh("b"));
        t.announced(a, 1);
        t.announced(b, 0);
        assert!(
            t.need("j".into(), finish(), [a, b].into()).is_none(),
            "waits"
        );
        assert_eq!((t.queues[0].len(), t.queues[1].len()), (1, 1));
        assert!(
            t.need("k".into(), finish(), [a].into()).is_none(),
            "waits too"
        );
        assert_eq!(t.queues[1].len(), 1, "downloaded once");
        assert_eq!(t.waiting(), 2);
        assert_eq!(ids(t.arrived(a)), ["k"]);
        assert_eq!(ids(t.arrived(b)), ["j"]);
        assert_eq!(t.waiting(), 0);
    }

    #[test]
    fn objects_nothing_can_bring_fail_the_job_at_once() {
        let mut t = Transfers::new(1);
        let Some(After::Finish(Status::Failed { why, .. }, None)) =
            t.need("j".into(), finish(), [oh("x")].into())
        else {
            panic!("fails")
        };
        assert!(why.contains("no remote has announced"), "{why}");
        assert!(t.idle() && t.waiting() == 0);
        assert!(
            t.need("j".into(), finish(), BTreeSet::new()).is_some(),
            "nothing missing"
        );
    }

    #[test]
    fn a_failed_download_tries_the_next_remote_then_gives_up() {
        let mut t = Transfers::new(2);
        let a = oh("a");
        t.announced(a, 0);
        t.announced(a, 1);
        assert!(t.need("j".into(), finish(), [a].into()).is_none());
        assert_eq!(t.queues[0].pop_front(), Some(a));
        assert!(t.failed(a).is_empty(), "tries remote 1");
        assert_eq!(t.queues[1].pop_front(), Some(a));
        assert_eq!(ids(t.failed(a)), ["j"]);
        assert_eq!(t.waiting(), 0);
    }

    #[test]
    fn abandoned_jobs_fail_and_say_it_is_a_bug() {
        let mut t = Transfers::new(1);
        let a = oh("a");
        t.announced(a, 0);
        assert!(t.need("j".into(), finish(), [a].into()).is_none());
        let [(id, After::Finish(Status::Failed { why, .. }, None))] = &t.abandon()[..] else {
            panic!("one failed job")
        };
        assert_eq!(id, "j");
        assert!(why.contains("a bug in xin"), "{why}");
        assert_eq!(t.waiting(), 0);
    }

    #[test]
    fn remake_failure_names_the_changed_outputs() {
        let expected: BTreeMap<String, Oh> = [("out".to_owned(), oh("1"))].into();
        let built = Status::Built {
            ih: Ih::new(Digest::of(b"ih")),
            outputs: [("out".to_owned(), oh("2"))].into(),
            claim: xin_store::ClaimOutcome::New,
            wall: std::time::Duration::ZERO,
            into: None,
            again_for: None,
        };
        let why = remake_failure("e", &expected, &Ok((built, None)));
        assert!(why.starts_with("it gave other outputs (out: "), "{why}");
        assert!(why.contains("e isn't deterministic"), "{why}");
    }
}
