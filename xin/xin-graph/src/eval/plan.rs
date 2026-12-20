//! A dry run (D-147, `xin build -n`): the evaluator as it is, with its effects replaced. A build
//! that misses doesn't run, and what needs it is unknown; a demanded object isn't glued,
//! downloaded or made again, but [`Plan`] notes where it would come from and counts it as
//! here from then on, so the evaluation goes on as a build's would. Nothing is written.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Mutex;

use xin_store::{AttachedHit, Ih, Oh, Pass, Report, Store};

use super::{Context, EvalError};

/// Where a demanded object would come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Glued in from this attached store (D-42).
    Glue(String),
    /// Downloaded from this remote (D-50); `bytes`: its size.
    Download { remote: String, bytes: u64 },
    /// Made again by this job (D-146); a pinned fetch: downloaded again.
    Again(String),
}

/// What a dry run would bring, and what it counts as here because of that.
#[derive(Default)]
pub struct Plan {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Objects not in the project store that the plan counts as here: brought, ingested,
    /// written.
    here: HashSet<Oh>,
    /// How each brought object would come (the first way found).
    sources: BTreeMap<Oh, Source>,
}

impl Plan {
    pub fn new() -> Self {
        Plan::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the plan counts `oh` as here.
    pub(super) fn has(&self, oh: &Oh) -> bool {
        self.state().here.contains(oh)
    }

    /// `ohs` would come this way, and count as here from now on.
    pub(super) fn bring(&self, ohs: impl IntoIterator<Item = Oh>, how: &Source) {
        // Collected first: `ohs` may ask [`Self::has`], which takes the lock too.
        let ohs: Vec<Oh> = ohs.into_iter().collect();
        let mut s = self.state();
        for oh in ohs {
            if s.here.insert(oh) {
                s.sources.insert(oh, how.clone());
            }
        }
    }

    /// `oh` would be made here by a leaf (ingested, written): it counts as here.
    pub(super) fn made(&self, oh: Oh) {
        self.state().here.insert(oh);
    }

    /// How each object the plan would bring comes.
    pub fn sources(&self) -> BTreeMap<Oh, Source> {
        self.state().sources.clone()
    }
}

impl Context<'_> {
    /// Whether `oh` can be given to a job in the project store: present (or glued), or, in a
    /// dry run, brought by the plan.
    pub(super) fn available(&self, oh: &Oh) -> bool {
        self.store.available(oh) || self.plan.is_some_and(|p| p.has(oh))
    }
}

/// The first attached store that has `ohs` with their runtime closure (what
/// [`Store::glue_closure`] would glue in): its name and that closure.
pub(super) fn attached_with(
    attached: &[(String, Store)],
    ohs: &[Oh],
) -> Result<Option<(String, BTreeSet<Oh>)>, Report<EvalError>> {
    for (name, s) in attached {
        if !ohs.iter().all(|o| s.has_object(o)) {
            continue;
        }
        // Its closure is there too: references are committed first (resolution spec, A-1).
        let closure = s.closure(ohs.iter().copied()).pass()?;
        return Ok(Some((name.clone(), closure)));
    }
    Ok(None)
}

/// [`Store::glue_from_attached`], planned: the store it would be glued from, noted in `plan`.
pub(super) fn glue_from_attached(
    cx: &Context,
    plan: &Plan,
    oh: &Oh,
) -> Result<Option<String>, Report<EvalError>> {
    let Some((name, closure)) = attached_with(cx.attached, &[*oh])? else {
        return Ok(None);
    };
    let fresh = closure.into_iter().filter(|o| !cx.available(o));
    plan.bring(fresh, &Source::Glue(name.clone()));
    Ok(Some(name))
}

/// [`Store::lookup_attached`], planned: a realisation whose outputs an attached store has
/// would be glued in from there (noted in `plan`), nothing is glued.
pub(super) fn lookup_attached(
    cx: &Context,
    plan: &Plan,
    ih: &Ih,
    fit: impl Fn(&BTreeMap<String, Oh>) -> bool,
) -> Result<AttachedHit, Report<EvalError>> {
    let mut known = None;
    for (i, (name, other)) in cx.attached.iter().enumerate() {
        let Some(r) = other.lookup(ih).pass()? else {
            continue;
        };
        if r.conflicted {
            return Ok(known.unwrap_or(AttachedHit::Blocked));
        }
        if !fit(&r.outputs) {
            continue;
        }
        let outs: Vec<Oh> = r.outputs.values().copied().collect();
        if let Some((_, closure)) = attached_with(&cx.attached[i..=i], &outs)? {
            let fresh = closure.into_iter().filter(|o| !cx.available(o));
            plan.bring(fresh, &Source::Glue(name.clone()));
            return Ok(AttachedHit::Glued {
                from: name.clone(),
                outputs: r.outputs,
            });
        }
        known.get_or_insert(AttachedHit::Known {
            from: name.clone(),
            outputs: r.outputs,
        });
    }
    Ok(known.unwrap_or(AttachedHit::Miss))
}
