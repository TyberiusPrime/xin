//! The bytes a version demands and doesn't have (D-146): downloads (D-47, D-50) and jobs made
//! again (D-115), what a job waits for before it may run or finish. The scheduler hands each
//! job's missing objects to [`Transfers::need`] and goes on with the jobs it returns.
//!
//! A missing object's sources, in order (Q-20, download first): a remote that announced it
//! and hasn't failed for it; else the remotes not asked yet are asked for its producer's IH
//! (a probe, [`Transfers::probes`]; also after a failed download, resolution spec O-7); else
//! its producer is made again; else what needs it fails, naming it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use xin_remote::{FetchError, Fetched};
use xin_sandbox::Ref;
use xin_store::{Ih, Oh, Pass, Report, Store, StoreError, passed_as};

use super::build::Ready;
use super::engine::{Done, Queued, Work};
use super::{Context, EvalError, Evaluation, NodeResult, SoftMisses, Status, failed_status};
use crate::world::{RemoteTier, Site};

/// Downloads from one remote at once (D-47, D-50).
const DOWNLOAD_SLOTS: usize = 2;

/// What a job does once the objects it waits for are downloaded.
pub(super) enum After {
    /// A build that missed: queue it for the machine.
    Run(Queued),
    /// A remote hit the user wants (a target): it is done.
    Finish(Status, Option<BTreeMap<String, Ref>>),
}

/// What makes a known job's outputs again when no remote has them (D-146).
#[derive(Clone)]
pub(super) enum Maker {
    /// A build, run again: `remake` holds its expected outputs, and one job that needs them.
    Build(Box<Ready>),
    /// A pinned fetch, downloaded again (our remotes, then upstream: resolution spec O-6),
    /// checked against its pin; it gives `expected`.
    Fetch { id: String, expected: Oh },
}

impl Maker {
    pub(super) fn id(&self) -> &str {
        match self {
            Maker::Build(r) => &r.id,
            Maker::Fetch { id, .. } => id,
        }
    }

    /// The outputs it makes.
    pub(super) fn expected(&self) -> BTreeMap<String, Oh> {
        match self {
            Maker::Build(r) => r
                .remake
                .as_ref()
                .map(|(o, _)| o.clone())
                .unwrap_or_default(),
            Maker::Fetch { expected, .. } => [("out".to_owned(), *expected)].into(),
        }
    }
}

/// Missing objects and how they come (module docs). Sources are numbered: the remotes, then the
/// workers (D-211), which have the outputs made there. An object is downloaded once (with its
/// closure), however many jobs wait for it.
pub(super) struct Transfers {
    /// Remotes among the sources: the first ones.
    remotes: usize,
    /// Set once the workers' downloads are to end.
    cancel: Arc<AtomicBool>,
    /// Per object announced in a remote's lookup answer, or made at a worker: who has it.
    sources: HashMap<Oh, Vec<usize>>,
    /// Per object being downloaded: from which remote.
    downloading: HashMap<Oh, usize>,
    /// Per object, the remotes its download failed from this version, and the last error.
    failures: HashMap<Oh, (BTreeSet<usize>, String)>,
    /// Per object: an IH whose lookup announces it (its producer, or a hit whose closure
    /// it is in).
    producer: HashMap<Oh, Ih>,
    /// Per IH: the number of remotes asked for it so far, in order, this version.
    asked: HashMap<Ih, usize>,
    /// Objects waiting for their producer's IH to be asked of the remotes not asked yet.
    probing: BTreeSet<Oh>,
    /// Per remote: objects waiting for a slot, and downloads running.
    queues: Vec<VecDeque<Oh>>,
    /// Objects whose producer is placed in an attached store (D-43): downloaded there, and
    /// glued into the project store (Q-23).
    placed: HashMap<Oh, String>,
    /// Stores jobs are placed in that we can't write to, with those jobs (Q-23).
    unplaced: BTreeMap<String, BTreeSet<String>>,
    /// Remote hits used, to claim here once their outputs are (D-50): where (the attached
    /// store the job is placed in, else the project store).
    to_claim: HashMap<Ih, (BTreeMap<String, Oh>, Option<String>)>,
    running: Vec<usize>,
    waiters: HashMap<Oh, Vec<String>>,
    pending: HashMap<String, (After, BTreeSet<Oh>)>,
    stats: BTreeMap<String, Fetched>,
    soft_misses: BTreeMap<String, SoftMisses>,
    /// Objects of known jobs, not here (D-146): the job that makes them again.
    /// Every job that makes an object: jobs with the same outputs make the same objects.
    makers: HashMap<Oh, Vec<Maker>>,
    /// Jobs asked to run again in this version, by job id.
    /// The jobs being made again, each with who asked first (a job, or a remake's key).
    making: HashMap<String, String>,
    /// Those of them to queue.
    to_make: Vec<Maker>,
    /// Objects a remake should have made and didn't, this version: why. A job that needs one
    /// later fails at once (resolution spec, O-1): the remake isn't tried again.
    unmade: HashMap<Oh, String>,
    /// Outputs of impure jobs that are known, not here (D-197): those jobs, each with its recipe
    /// hash. Nothing here makes them again.
    by_hand: HashMap<Oh, BTreeMap<String, Ih>>,
    /// Outputs of jobs that can't be made again, as the results of these impure jobs, which
    /// they need, are gone; this version.
    held: HashMap<Oh, BTreeSet<String>>,
    /// What the remotes' lookup answers said of each object: its size and references. A dry
    /// run (D-147) plans a download's closure and size with it.
    infos: HashMap<Oh, (u64, Vec<Oh>)>,
}

impl Transfers {
    pub(super) fn new(remotes: usize, workers: usize) -> Self {
        Transfers {
            remotes,
            cancel: Arc::default(),
            sources: HashMap::new(),
            downloading: HashMap::new(),
            failures: HashMap::new(),
            producer: HashMap::new(),
            asked: HashMap::new(),
            probing: BTreeSet::new(),
            queues: vec![VecDeque::new(); remotes + workers],
            placed: HashMap::new(),
            unplaced: BTreeMap::new(),
            to_claim: HashMap::new(),
            running: vec![0; remotes + workers],
            waiters: HashMap::new(),
            pending: HashMap::new(),
            stats: BTreeMap::new(),
            soft_misses: BTreeMap::new(),
            makers: HashMap::new(),
            making: HashMap::new(),
            to_make: Vec::new(),
            unmade: HashMap::new(),
            by_hand: HashMap::new(),
            held: HashMap::new(),
            infos: HashMap::new(),
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.running.iter().all(|n| *n == 0)
            && self.queues.iter().all(VecDeque::is_empty)
            && self.to_make.is_empty()
            && self.probing.is_empty()
    }

    /// A job known without its outputs here (D-146): `r` makes them again, and its IH is what
    /// a remote is asked for them.
    pub(super) fn can_make(&mut self, r: &Ready, outputs: &BTreeMap<String, Oh>) {
        let maker = Maker::Build(Box::new(Ready {
            remake: Some((outputs.clone(), String::new())),
            ..r.clone()
        }));
        for oh in outputs.values() {
            add_maker(self.makers.entry(*oh).or_default(), maker.clone());
            self.producer.entry(*oh).or_insert(r.ih);
            if let Some(name) = &r.store {
                self.placed.insert(*oh, name.clone());
            }
        }
    }

    /// An impure job known without its output here (D-197): a remote may have it, but no build
    /// makes it again.
    pub(super) fn by_hand(&mut self, r: &Ready, outputs: &BTreeMap<String, Oh>) {
        let recipe = r.job.recipe().encode_with_id::<Ih>().1;
        for oh in outputs.values() {
            let jobs = self.by_hand.entry(*oh).or_default();
            jobs.insert(r.id.clone(), recipe);
            self.producer.entry(*oh).or_insert(r.ih);
        }
    }

    /// Impure job `id`, whose pinned output is gone, as it waits.
    pub(super) fn gone(&self, id: &str) -> Option<Status> {
        self.by_hand.iter().find_map(|(oh, jobs)| {
            Some(Status::Waiting {
                ih: *jobs.get(id)?,
                gone: Some(*oh),
            })
        })
    }

    /// The status of job `id`, which needs `oh`, which nothing brings, if that is because the
    /// result of an impure job is gone: its own, or one it needs.
    fn without(&self, oh: &Oh, id: &str) -> Option<Status> {
        if let Some(by) = self.held.get(oh) {
            return Some(Status::Held { by: by.clone() });
        }
        let jobs = self.by_hand.get(oh)?;
        Some(match jobs.get(id) {
            Some(ih) => Status::Waiting {
                ih: *ih,
                gone: Some(*oh),
            },
            None => Status::Held {
                by: jobs.keys().cloned().collect(),
            },
        })
    }

    /// Job `id` can't be made again, as the results of the impure jobs `by` are gone: what waits
    /// for its outputs is held by them too.
    pub(super) fn hold(&mut self, id: &str, by: &BTreeSet<String>) -> Vec<(String, After)> {
        let mut out = vec![];
        for oh in self.expected_of(id).into_values() {
            self.held.insert(oh, by.clone());
            let s = Status::Held { by: by.clone() };
            let waiters = self.give_up(oh).into_iter();
            out.extend(waiters.map(|(w, _)| (w, After::Finish(s.clone(), None))));
        }
        out
    }

    /// Remote number `remote` was asked for `asked` and gave `answer`: its hits' closures can
    /// be downloaded there, and those IHs need not be asked of it again.
    pub(super) fn answered(&mut self, remote: usize, asked: &[Ih], answer: &xin_remote::Lookup) {
        for ih in asked {
            let n = self.asked.entry(*ih).or_default();
            *n = (*n).max(remote + 1);
        }
        for (ih, hit) in &answer.hits {
            if hit.conflicted {
                continue;
            }
            // The hit's closure, within the answer.
            let closure = xin_store::walk::reach(hit.outputs.values().copied(), |oh| {
                let info = answer.objects.get(oh);
                Ok::<_, std::convert::Infallible>(info.map_or(vec![], |i| i.refs.clone()))
            })
            .unwrap_or_else(|e| match e {});
            for oh in closure {
                if answer.objects.contains_key(&oh) {
                    self.producer.entry(oh).or_insert(*ih);
                    self.announced(oh, remote);
                }
            }
        }
        for (oh, info) in &answer.objects {
            self.announced(*oh, remote);
            self.infos
                .entry(*oh)
                .or_insert_with(|| (info.size, info.refs.clone()));
        }
    }

    /// The remote a download of `oh` can be tried from next.
    fn next_source(&self, oh: &Oh) -> Option<usize> {
        let failed = self.failures.get(oh).map(|f| &f.0);
        self.sources
            .get(oh)?
            .iter()
            .copied()
            .find(|r| failed.is_none_or(|f| !f.contains(r)))
    }

    /// Whether remotes not asked yet could be asked for `oh`'s producer.
    fn can_probe(&self, oh: &Oh, remotes: usize) -> bool {
        self.producer
            .get(oh)
            .is_some_and(|ih| self.asked.get(ih).copied().unwrap_or(0) < remotes)
    }

    /// Bring `oh`, which jobs wait for, in the order of the module docs. False: nothing can.
    fn seek(&mut self, oh: Oh, by: &str) -> bool {
        if self.downloading.contains_key(&oh) || self.probing.contains(&oh) {
            return true;
        }
        if let Some(i) = self.next_source(&oh) {
            self.downloading.insert(oh, i);
            self.queues[i].push_back(oh);
            return true;
        }
        if self.can_probe(&oh, self.remotes) {
            self.probing.insert(oh);
            return true;
        }
        // A job whose remake waits, directly or through others, for this one can't make it:
        // it would wait for itself (several jobs can make the same object).
        let mut above = HashSet::new();
        let mut key = by;
        while let Some(j) = remake_of(key)
            && above.insert(j)
        {
            key = self.making.get(j).map_or("", String::as_str);
        }
        let Some(maker) = self
            .makers
            .get(&oh)
            .and_then(|ms| ms.iter().find(|m| !above.contains(m.id())))
        else {
            return false;
        };
        if !self.making.contains_key(maker.id()) {
            self.making.insert(maker.id().to_owned(), by.to_owned());
            let mut m = maker.clone();
            if let Maker::Build(r) = &mut m
                && let Some((_, b)) = &mut r.remake
            {
                b.clear();
                b.push_str(remake_of(by).unwrap_or(by));
            }
            self.to_make.push(m);
        }
        true
    }

    /// The IHs to ask the remotes for now, each with the number of remotes asked for it
    /// already (those aren't asked again). Then [`Self::answered`] per remote asked, and
    /// [`Self::probed`].
    pub(super) fn probes(&self) -> Vec<(Ih, usize)> {
        let ihs: BTreeSet<Ih> = self
            .probing
            .iter()
            .filter_map(|oh| self.producer.get(oh).copied())
            .collect();
        ihs.into_iter()
            .map(|ih| (ih, self.asked.get(&ih).copied().unwrap_or(0)))
            .collect()
    }

    /// The remotes were asked ([`Self::probes`]): each object probed for is downloaded, asked
    /// of the next remotes, made again, or fails its waiters.
    pub(super) fn probed(&mut self) -> Vec<(String, After)> {
        let mut out = vec![];
        for oh in std::mem::take(&mut self.probing) {
            // Asked up to the first remote with a hit ([`Self::answered`]): if that one has
            // nothing for `oh` after all, the probe goes on from the next.
            let by = self
                .waiters
                .get(&oh)
                .and_then(|w| w.first())
                .cloned()
                .unwrap_or_default();
            if !self.seek(oh, &by) {
                if !self.failures.contains_key(&oh) && self.by_hand.contains_key(&oh) {
                    let waiters = self.give_up(oh).into_iter();
                    let held = waiters.map(|(id, _)| {
                        // A job made again waits under a key of its own.
                        let s = self.without(&oh, &id).expect("it is known by hand");
                        (id, After::Finish(s, None))
                    });
                    out.extend(held.collect::<Vec<_>>());
                    continue;
                }
                let why = self.failures.get(&oh).map_or_else(
                    || {
                        format!(
                            "needs {oh}, which no store here has, no remote has and no job here makes again"
                        )
                    },
                    |f| f.1.clone(),
                );
                out.extend(self.give_up(oh).into_iter().map(|(id, after)| {
                    let ih = ih_of(&after);
                    (id, After::Finish(failed_status(ih, why.clone()), None))
                }));
            }
        }
        out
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
        if let Some(by) = missing.iter().find_map(|oh| self.held.get(oh)) {
            return Some(After::Finish(Status::Held { by: by.clone() }, None));
        }
        let remotes = self.remotes;
        let lost: Vec<Oh> = missing
            .iter()
            .filter(|o| {
                !self.downloading.contains_key(o)
                    && self.next_source(o).is_none()
                    && !self.can_probe(o, remotes)
                    && !self.makers.contains_key(o)
            })
            .copied()
            .collect();
        if !lost.is_empty() {
            // Only results of impure jobs: it waits for those (D-197).
            if !missing.iter().any(|oh| self.failures.contains_key(oh)) {
                let without: Option<Vec<Status>> =
                    lost.iter().map(|oh| self.without(oh, &id)).collect();
                if let Some(s) = without.and_then(|all| all.into_iter().reduce(both)) {
                    return Some(After::Finish(s, None));
                }
            }
            let lost: Vec<String> = lost.iter().map(Oh::to_string).collect();
            let why = match missing.iter().find_map(|oh| self.failures.get(oh)) {
                Some((_, why)) => why.clone(),
                None => format!(
                    "needs {}, which no store here has, no remote has and no job here makes again",
                    lost.join(", ")
                ),
            };
            return Some(After::Finish(failed_status(ih_of(&after), why), None));
        }
        for oh in &missing {
            // Queued, running or asked for already (perhaps for a superseded version): wait.
            let brought = self.seek(*oh, &id);
            debug_assert!(brought, "checked above");
            self.waiters.entry(*oh).or_default().push(id.clone());
        }
        self.pending.insert(id, (after, missing));
        None
    }

    /// Keep the makers of objects whose job `keep` says (a new version, D-53).
    pub(super) fn keep_makers(&mut self, keep: impl Fn(&str) -> bool) {
        self.makers.retain(|_, ms| {
            ms.retain(|m| keep(m.id()));
            !ms.is_empty()
        });
        self.by_hand.retain(|_, jobs| {
            jobs.retain(|id, _| keep(id));
            !jobs.is_empty()
        });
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
        self.held.clear();
        self.failures.clear();
        self.asked.clear();
        self.probing.clear();
    }

    /// `oh` is here: the jobs that waited for nothing else.
    fn arrived(&mut self, oh: Oh) -> Vec<(String, After)> {
        self.downloading.remove(&oh);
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

    /// A download of `oh` from remote number `remote` failed (`why`): its next source, else
    /// the jobs waiting for it fail.
    fn failed(&mut self, oh: Oh, remote: usize, why: String) -> Vec<(String, After)> {
        self.downloading.remove(&oh);
        let f = self.failures.entry(oh).or_default();
        f.0.insert(remote);
        f.1 = why;
        let by = self
            .waiters
            .get(&oh)
            .and_then(|w| w.first())
            .cloned()
            .unwrap_or_default();
        if self.waiters.contains_key(&oh) && self.seek(oh, &by) {
            return vec![];
        }
        self.give_up(oh)
    }

    /// Nothing brings `oh`: the jobs waiting for it, to fail.
    fn give_up(&mut self, oh: Oh) -> Vec<(String, After)> {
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

    /// Worker number `worker` made `outputs`, and has them.
    pub(super) fn made_at(&mut self, worker: usize, outputs: &BTreeMap<String, Oh>) {
        for oh in outputs.values() {
            self.at_worker(worker, *oh);
        }
    }

    /// Worker number `worker` has `oh`.
    pub(super) fn at_worker(&mut self, worker: usize, oh: Oh) {
        self.announced(oh, self.remotes + worker);
    }

    /// The jobs that ran, and whose outputs are not here yet.
    pub(super) fn coming(&self) -> Vec<String> {
        let built = self
            .pending
            .iter()
            .filter(|(_, (after, _))| matches!(after, After::Finish(Status::Built { .. }, _)));
        built.map(|(id, _)| id.clone()).collect()
    }

    /// Interrupted: nobody waits any more, and no new download starts. What comes from a worker
    /// stops: it goes away with this process.
    pub(super) fn stop(&mut self) {
        std::mem::take(&mut self.cancel).store(true, Ordering::Relaxed);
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

    /// Whether objects wait for the remotes to be asked ([`Self::probes`]).
    pub(super) fn probing(&self) -> bool {
        !self.probing.is_empty()
    }

    /// Jobs waiting for downloads.
    pub(super) fn waiting(&self) -> usize {
        self.pending.len()
    }

    /// Whether a download is running.
    pub(super) fn downloading(&self) -> bool {
        self.running.iter().any(|n| *n > 0)
    }

    /// Whether [`Self::next_remake`] has one.
    pub(super) fn to_remake(&self) -> bool {
        !self.to_make.is_empty()
    }

    /// An ephemeral job to queue: a job that has to run needs its collected outputs.
    pub(super) fn next_remake(&mut self) -> Option<Maker> {
        self.to_make.pop()
    }

    /// What was downloaded, and the soft misses, since the last version was reported.
    pub(super) fn take_into(&mut self, e: &mut Evaluation) {
        e.transfers = std::mem::take(&mut self.stats);
        e.soft_misses = std::mem::take(&mut self.soft_misses);
        e.unplaced = std::mem::take(&mut self.unplaced);
    }

    /// The downloads that have a slot, as tasks to start; `remotes`: also those from remotes.
    pub(super) fn spawn<'a>(
        &mut self,
        cx: &'a Context<'a>,
        tx: &mpsc::Sender<Done>,
        remotes: bool,
    ) -> Vec<super::engine::TaskFn<'a>> {
        let mut tasks: Vec<super::engine::TaskFn<'a>> = vec![];
        if let Some(plan) = cx.plan {
            return self.plan_downloads(cx, plan, tx);
        }
        let first = if remotes { 0 } else { self.remotes };
        for i in first..self.queues.len() {
            let source = source(cx, i);
            while self.running[i] < source.slots()
                && let Some(oh) = self.queues[i].pop_front()
            {
                self.running[i] += 1;
                let tx = tx.clone();
                // Where its producer is placed, if we can write there (else at home, and
                // the user hears of it).
                let into = self.placed.get(&oh).and_then(|name| {
                    let s = cx
                        .attached
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, s)| s)
                        .filter(|s| s.writable());
                    if s.is_none() {
                        let jobs = self
                            .makers
                            .get(&oh)
                            .into_iter()
                            .flatten()
                            .map(|m| m.id().to_owned());
                        self.unplaced.entry(name.clone()).or_default().extend(jobs);
                    }
                    s
                });
                let cancel = self.cancel.clone();
                tasks.push(Box::new(move || {
                    let fetch = |s: &Store| match source {
                        Source::Remote(r) => r.fetch_closure(s, oh),
                        Source::Worker(w) => w.fetch(s, oh, &|| cancel.load(Ordering::Relaxed)),
                    };
                    let result = match into {
                        None => fetch(cx.store),
                        Some(s) => fetch(s).and_then(|f| {
                            if cx.store.glue_closure(s, &[oh]).pass()? {
                                return Ok(f);
                            }
                            // Its GC took it as it came: the next source.
                            Err(Report::new(FetchError::Remote {
                                name: source.name().to_owned(),
                                why: format!(
                                    "{oh} left {} before it was glued in",
                                    s.root().display()
                                ),
                            }))
                        }),
                    };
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

    /// A dry run (D-147): the queued downloads don't happen. Each object's closure (as the
    /// remote's answer gave it) counts as here, downloaded from that remote; the tasks only
    /// say so.
    fn plan_downloads<'a>(
        &mut self,
        cx: &Context,
        plan: &super::Plan,
        tx: &mpsc::Sender<Done>,
    ) -> Vec<super::engine::TaskFn<'a>> {
        let mut tasks: Vec<super::engine::TaskFn<'a>> = vec![];
        for (i, remote) in cx.remotes.iter().enumerate() {
            while let Some(oh) = self.queues[i].pop_front() {
                self.running[i] += 1;
                let mut todo = vec![oh];
                let mut seen = HashSet::new();
                let mut fetched = Fetched::default();
                while let Some(o) = todo.pop() {
                    if !seen.insert(o) || cx.available(&o) {
                        continue;
                    }
                    let (bytes, refs) = self.infos.get(&o).cloned().unwrap_or_default();
                    let how = super::Source::Download {
                        remote: remote.name().to_owned(),
                        bytes,
                    };
                    plan.bring([o], &how);
                    fetched.objects += 1;
                    fetched.bytes += bytes;
                    todo.extend(refs);
                }
                let tx = tx.clone();
                tasks.push(Box::new(move || {
                    let _ = tx.send(Done::Download {
                        oh,
                        remote: i,
                        result: Ok(fetched),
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
        let source = source(cx, remote);
        let name = source.name();
        match result {
            Ok(f) => {
                // A worker counts what it moves itself.
                if let Source::Remote(_) = source {
                    let t = self.stats.entry(name.to_owned()).or_default();
                    t.objects += f.objects;
                    t.bytes += f.bytes;
                    t.resumed += f.resumed;
                    t.received += f.received;
                }
                self.claim_arrived(cx)?;
                Ok(self.arrived(oh))
            }
            Err(e) if matches!(e.current_context(), FetchError::Store(_)) => {
                Err(passed_as::<StoreError, _, _>(e))
            }
            Err(e) => {
                let why = match source {
                    Source::Remote(_) => format!(
                        "needs {oh}, which is on remotes only; downloading it from {name} failed: {e}"
                    ),
                    Source::Worker(_) => {
                        format!("needs {oh}, which worker {name} has; bringing it here failed: {e}")
                    }
                };
                Ok(self
                    .failed(oh, remote, why.clone())
                    .into_iter()
                    .map(|(id, after)| {
                        let ih = ih_of(&after);
                        (id, After::Finish(failed_status(ih, why.clone()), None))
                    })
                    .collect())
            }
        }
    }

    /// Job `id` couldn't be made again, as its inputs can't be had (`why`): what waited for
    /// its outputs fails.
    pub(super) fn unmake(&mut self, cx: &Context, id: &str, why: &str) -> Vec<(String, After)> {
        let expected = self.expected_of(id);
        self.remade(cx, id, expected, &format!("it couldn't: {why}"))
    }

    /// The outputs job `id`'s maker makes.
    pub(super) fn expected_of(&self, id: &str) -> BTreeMap<String, Oh> {
        self.makers
            .values()
            .flatten()
            .find(|m| m.id() == id)
            .map(Maker::expected)
            .unwrap_or_default()
    }

    /// A remote hit was used for job or fetch `ih` (D-50): it is claimed here as soon as its outputs
    /// are, in the store the job is placed in (`store`) if they are there, else in the project
    /// store. A later run finds it here; `xin check` compares with it.
    pub(super) fn remote_hit(
        &mut self,
        cx: &Context,
        ih: Ih,
        outputs: BTreeMap<String, Oh>,
        store: Option<String>,
    ) -> Result<(), Report<EvalError>> {
        self.to_claim.insert(ih, (outputs, store));
        self.claim_arrived(cx)
    }

    /// Claim the remote hits whose outputs are here now.
    fn claim_arrived(&mut self, cx: &Context) -> Result<(), Report<EvalError>> {
        // A dry run claims nothing (D-147).
        if cx.plan.is_some() {
            return Ok(());
        }
        let mut done = vec![];
        for (ih, (outputs, store)) in &self.to_claim {
            let has = |s: &Store| outputs.values().all(|oh| s.has_object(oh));
            let placed = store
                .as_ref()
                .and_then(|name| cx.attached.iter().find(|(n, _)| n == name))
                .map(|(_, s)| s)
                .filter(|s| s.writable() && has(s));
            let Some(target) = placed.or_else(|| Some(cx.store).filter(|s| has(s))) else {
                continue;
            };
            target.claim(ih, outputs, None).pass()?;
            done.push(*ih);
        }
        for ih in done {
            self.to_claim.remove(&ih);
        }
        Ok(())
    }

    /// A pinned fetch known without its bytes (D-146): downloading it again gives `oh`, and
    /// its IH is what a remote is asked for it.
    /// `place`: the attached store it is placed in (D-43), where a download of it goes.
    pub(super) fn can_fetch(&mut self, id: &str, ih: Ih, oh: Oh, place: Option<&str>) {
        if let Some(name) = place {
            self.placed.insert(oh, name.to_owned());
        }
        add_maker(
            self.makers.entry(oh).or_default(),
            Maker::Fetch {
                id: id.to_owned(),
                expected: oh,
            },
        );
        self.producer.entry(oh).or_insert(ih);
    }

    /// Job `id` was made again: the jobs that waited for its `expected` outputs go on, or
    /// fail (`why`: what went wrong, see [`remake_failure`]).
    pub(super) fn remade(
        &mut self,
        cx: &Context,
        id: &str,
        expected: BTreeMap<String, Oh>,
        why: &str,
    ) -> Vec<(String, After)> {
        let mut go_on = vec![];
        for oh in expected.into_values() {
            if cx.available(&oh) {
                go_on.extend(self.arrived(oh));
            } else {
                // Nothing of the waiting job ran: no ih, so no hints at its logs.
                let theirs = format!(
                    "its input {id} had to run again (its outputs aren't here, and no remote has them), and {why}"
                );
                let own = format!(
                    "its outputs aren't here, and no remote has them; it had to run again, and {why}"
                );
                self.unmade.insert(oh, theirs.clone());
                go_on.extend(self.give_up(oh).into_iter().map(|(wid, _)| {
                    let why = if wid == id { &own } else { &theirs };
                    (wid, After::Finish(failed_status(None, why.clone()), None))
                }));
            }
        }
        go_on
    }
}

/// Where an object is downloaded from.
#[derive(Clone, Copy)]
enum Source<'a> {
    Remote(&'a dyn RemoteTier),
    Worker(&'a dyn Site),
}

/// Source number `i` (see [`Transfers`]).
fn source<'a>(cx: &'a Context<'a>, i: usize) -> Source<'a> {
    match cx.remotes.get(i) {
        Some(r) => Source::Remote(*r),
        None => Source::Worker(
            cx.workers.expect("the sources after the remotes").sites[i - cx.remotes.len()],
        ),
    }
}

impl Source<'_> {
    fn name(&self) -> &str {
        match self {
            Source::Remote(r) => r.name(),
            Source::Worker(w) => w.name(),
        }
    }

    fn slots(&self) -> usize {
        match self {
            Source::Remote(_) => DOWNLOAD_SLOTS,
            // One fills the link, the second lets a small output past a big one.
            Source::Worker(_) => 2,
        }
    }
}

/// One job held by the jobs of both.
fn both(a: Status, b: Status) -> Status {
    match (a, b) {
        (Status::Held { by: mut a }, Status::Held { by: b }) => {
            a.extend(b);
            Status::Held { by: a }
        }
        (a, _) => a,
    }
}

/// `m` is (also) a maker: once per job, the latest kept.
fn add_maker(ms: &mut Vec<Maker>, m: Maker) {
    match ms.iter_mut().find(|o| o.id() == m.id()) {
        Some(o) => *o = m,
        None => ms.push(m),
    }
}

/// The key a job made again (D-115, D-146) waits under: not a job id, as the job itself may
/// wait for its outputs too.
pub(super) fn again(id: &str) -> String {
    format!("{id}\0again")
}

/// The job a key of [`again`] is for.
pub(super) fn remake_of(key: &str) -> Option<&str> {
    key.strip_suffix("\0again")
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
                "it gave other outputs ({}).\n{id} isn't deterministic, so its outputs can't be made again: make it deterministic, or keep its outputs (drop ephemeral=True)",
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
    use xin_store::Digest;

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
        let mut t = Transfers::new(2, 0);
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
        let mut t = Transfers::new(1, 0);
        let Some(After::Finish(Status::Failed { why, .. }, None)) =
            t.need("j".into(), finish(), [oh("x")].into())
        else {
            panic!("fails")
        };
        assert!(why.contains("no remote has"), "{why}");
        assert!(t.idle() && t.waiting() == 0);
        assert!(
            t.need("j".into(), finish(), BTreeSet::new()).is_some(),
            "nothing missing"
        );
    }

    #[test]
    fn a_failed_download_tries_the_next_remote_then_gives_up() {
        let mut t = Transfers::new(2, 0);
        let a = oh("a");
        t.announced(a, 0);
        t.announced(a, 1);
        assert!(t.need("j".into(), finish(), [a].into()).is_none());
        assert_eq!(t.queues[0].pop_front(), Some(a));
        assert!(t.failed(a, 0, "x".into()).is_empty(), "tries remote 1");
        assert_eq!(t.queues[1].pop_front(), Some(a));
        assert_eq!(ids(t.failed(a, 1, "y".into())), ["j"]);
        assert_eq!(t.waiting(), 0);
    }

    fn answer(ih: Ih, a: Oh) -> xin_remote::Lookup {
        xin_remote::Lookup {
            hits: [(
                ih,
                xin_remote::Hit {
                    outputs: [("out".to_owned(), a)].into(),
                    conflicted: false,
                    key: String::new(),
                },
            )]
            .into(),
            objects: [(
                a,
                xin_remote::ObjectInfo {
                    size: 0,
                    files: 0,
                    refs: vec![],
                    nix_refs: vec![],
                },
            )]
            .into(),
            ..Default::default()
        }
    }

    /// Objects that share references: each is looked at once, not once per way to it.
    #[test]
    fn an_answer_with_many_ways_to_an_object_is_read_once() {
        let ih = Ih::new(Digest::of(b"ih"));
        let at = |level: usize| ["l", "r"].map(|side| oh(&format!("{side}{level}")));
        let mut answer = answer(ih, oh("top"));
        let info = answer.objects[&oh("top")].clone();
        let refs = |level| xin_remote::ObjectInfo {
            refs: at(level).to_vec(),
            ..info.clone()
        };
        answer.objects.insert(oh("top"), refs(0));
        for level in 0..60 {
            for o in at(level) {
                answer.objects.insert(o, refs(level + 1));
            }
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut t = Transfers::new(1, 0);
            t.answered(0, &[ih], &answer);
            let _ = tx.send(t);
        });
        let t = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("it ends");
        assert_eq!(t.producer.get(&at(59)[1]), Some(&ih));
        assert_eq!(t.sources.len(), 121);
    }

    #[test]
    fn a_failed_download_asks_the_remotes_not_asked_yet() {
        // Resolution spec O-7: remote 0 had the hit, so remote 1 was never asked.
        let mut t = Transfers::new(2, 0);
        let (a, ih) = (oh("a"), Ih::new(Digest::of(b"ih")));
        t.answered(0, &[ih], &answer(ih, a));
        assert!(t.need("j".into(), finish(), [a].into()).is_none());
        assert_eq!(t.queues[0].pop_front(), Some(a));
        assert!(t.failed(a, 0, "x".into()).is_empty(), "asks remote 1");
        assert_eq!(t.probes(), [(ih, 1)]);
        t.answered(1, &[ih], &answer(ih, a));
        assert!(t.probed().is_empty());
        assert_eq!(t.queues[1].pop_front(), Some(a), "downloads from remote 1");
        let failed = t.failed(a, 1, "y".into());
        assert_eq!(ids(failed), ["j"], "nothing left");
    }

    #[test]
    fn a_known_object_is_asked_for_before_anyone_gives_up() {
        // D-146: known here, its bytes not: the remotes are asked for its producer.
        let mut t = Transfers::new(1, 0);
        let (a, ih) = (oh("a"), Ih::new(Digest::of(b"ih")));
        t.producer.insert(a, ih);
        assert!(t.need("j".into(), finish(), [a].into()).is_none());
        assert!(!t.idle() && t.probing());
        assert_eq!(t.probes(), [(ih, 0)]);
        t.answered(0, &[ih], &xin_remote::Lookup::default());
        let [(id, After::Finish(Status::Failed { why, .. }, None))] = &t.probed()[..] else {
            panic!("fails: no remote has it, nothing makes it")
        };
        assert_eq!(id, "j");
        assert!(why.contains("no remote has"), "{why}");
    }

    #[test]
    fn abandoned_jobs_fail_and_say_it_is_a_bug() {
        let mut t = Transfers::new(1, 0);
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

    /// The user is pointed at the logs of the job that failed: it has an IH once looked up.
    #[test]
    fn a_waiting_jobs_ih_is_known() {
        let ih = Ih::new(Digest::of(b"job"));
        let hit = Status::Cached {
            ih,
            outputs: BTreeMap::new(),
            from: None,
            into: None,
        };
        assert_eq!(ih_of(&After::Finish(hit, None)), Some(ih));
        assert_eq!(ih_of(&finish()), None);
    }
}
