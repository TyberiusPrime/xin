//! Several job ids with one recipe (D-190): one of them is evaluated, the others wait for it. If
//! it succeeds they find its result; if not, they end as it did, rather than fail again each.

use std::collections::HashMap;

use super::build::Ready;

/// A job that waits for another one with the same recipe.
pub(super) enum Twin {
    Build(Box<Ready>),
    Leaf(String),
}

impl Twin {
    pub(super) fn id(&self) -> &str {
        match self {
            Twin::Build(r) => &r.id,
            Twin::Leaf(id) => id,
        }
    }
}

#[derive(Default)]
pub(super) struct Twins {
    /// What identifies the recipe → the job under way that has it.
    under_way: HashMap<String, String>,
    /// That job → those waiting for it.
    waiting: HashMap<String, Vec<Twin>>,
}

impl Twins {
    /// `twin` is ready, and its recipe is `key`: returned if it is to be evaluated now, kept if
    /// another job with that recipe is under way.
    pub(super) fn ready(&mut self, key: String, twin: Twin) -> Option<Twin> {
        let first = self
            .under_way
            .entry(key)
            .or_insert_with(|| twin.id().to_owned());
        if first == twin.id() {
            return Some(twin);
        }
        self.waiting.entry(first.clone()).or_default().push(twin);
        None
    }

    /// `id` is done: those that waited for it.
    pub(super) fn done(&mut self, id: &str) -> Vec<Twin> {
        self.under_way.retain(|_, first| first != id);
        self.waiting.remove(id).unwrap_or_default()
    }

    /// Jobs that wait.
    pub(super) fn waiting(&self) -> usize {
        self.waiting.values().map(Vec::len).sum()
    }

    /// Nothing waits any more (a new version, an interrupt); of the jobs under way, those `runs`
    /// names go on.
    pub(super) fn forget(&mut self, runs: impl Fn(&str) -> bool) {
        self.waiting.clear();
        self.under_way.retain(|_, first| runs(first));
    }
}
