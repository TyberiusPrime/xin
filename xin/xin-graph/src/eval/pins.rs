//! Whose lock file holds a node's pins: ours, or that of the nested project it is from (D-205).
//! There, its pin is as that project makes it alone: under its own paths, flakes and job ids.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use xin_store::{Lock, LockFile, Pass, Report, Value};

use super::{Context, EvalError};
use crate::format::{Graph, Nested};

/// The lock files of an evaluation: ours, and the nested projects' by folder.
pub(super) struct Pins {
    ours: LockFile,
    nested: BTreeMap<String, LockFile>,
    /// What our nodes from nested projects used, by our ids.
    used: BTreeMap<String, BTreeSet<Lock>>,
}

/// One node's lock, a copy to work on in a task ([`Pins::merge`] takes it back).
pub(super) struct NodePins {
    /// Our id of the node.
    id: String,
    pub(super) lock: LockFile,
    nested: Option<Nested>,
}

fn lock_of(cx: &Context, project: &str) -> PathBuf {
    match cx.check.and_then(|c| c.nested_locks.get(project)) {
        Some(p) => p.clone(),
        None => cx.root.join(project).join("xin.lock"),
    }
}

/// The lock file with the pins of node `id`.
pub(super) fn path_of(cx: &Context, graph: &Graph, id: &str) -> PathBuf {
    match graph.nested.get(id) {
        Some(n) => lock_of(cx, &n.project),
        None => cx.lock.to_owned(),
    }
}

impl Pins {
    pub(super) fn load(cx: &Context, graph: &Graph) -> Result<Self, Report<EvalError>> {
        let mut pins = Pins {
            ours: LockFile::load(cx.lock).pass()?,
            nested: BTreeMap::new(),
            used: BTreeMap::new(),
        };
        pins.open_nested(cx, graph)?;
        Ok(pins)
    }

    fn open_nested(&mut self, cx: &Context, graph: &Graph) -> Result<(), Report<EvalError>> {
        for n in graph.nested.values() {
            if !self.nested.contains_key(&n.project) {
                let lock = LockFile::load(&lock_of(cx, &n.project)).pass()?;
                self.nested.insert(n.project.clone(), lock);
            }
        }
        Ok(())
    }

    fn file(&self, nested: Option<&Nested>) -> &LockFile {
        nested
            .and_then(|n| self.nested.get(&n.project))
            .unwrap_or(&self.ours)
    }

    /// The lock with the pins of node `id`.
    pub(super) fn of(&self, graph: &Graph, id: &str) -> &LockFile {
        self.file(graph.nested.get(id))
    }

    /// A copy of the lock of node `id`, for a task.
    pub(super) fn fork(&self, graph: &Graph, id: &str) -> NodePins {
        let nested = graph.nested.get(id).cloned();
        NodePins {
            id: id.to_owned(),
            lock: self.file(nested.as_ref()).fork(),
            nested,
        }
    }

    /// Take over what a task did.
    pub(super) fn merge(&mut self, task: NodePins) {
        match task.nested.and_then(|n| self.nested.get_mut(&n.project)) {
            None => self.ours.merge(task.lock),
            Some(lock) => {
                let keys = task.lock.used().values().flatten();
                self.used.entry(task.id).or_default().extend(keys);
                lock.merge(task.lock);
            }
        }
    }

    /// Node `id` uses the pin `pin` of `spec`.
    pub(super) fn pin(&mut self, graph: &Graph, id: &str, spec: &Value, pin: Value) {
        let mut task = self.fork(graph, id);
        let job = task.job(id).to_owned();
        task.lock.pin(spec, pin, Some(&job));
        self.merge(task);
    }

    /// The keys each job used so far (D-100).
    pub(super) fn used(&self) -> BTreeMap<String, BTreeSet<Lock>> {
        let mut used = self.ours.used().clone();
        for (id, keys) in &self.used {
            used.entry(id.clone()).or_default().extend(keys);
        }
        used
    }

    /// Write what was done, and say what the nested projects' locks hold. One that nothing was
    /// done to isn't written: its folder may be read-only.
    pub(super) fn save(&mut self) -> Result<BTreeMap<String, Vec<u8>>, Report<EvalError>> {
        self.ours.save().pass()?;
        for lock in self.nested.values_mut().filter(|l| l.pinned_anew()) {
            lock.save().pass()?;
        }
        let texts = self.nested.iter();
        Ok(texts
            .filter(|(_, l)| l.entries().next().is_some())
            .map(|(project, l)| (project.clone(), l.render()))
            .collect())
    }

    /// Read the files again, for a new version (D-108).
    pub(super) fn reload(&mut self, cx: &Context, graph: &Graph) -> Result<(), Report<EvalError>> {
        self.ours.reload().pass()?;
        for lock in self.nested.values_mut() {
            lock.reload().pass()?;
        }
        self.open_nested(cx, graph)
    }
}

impl NodePins {
    /// The node's id where its pins are: `id` is ours.
    pub(super) fn job<'i>(&'i self, id: &'i str) -> &'i str {
        self.nested.as_ref().map_or(id, |n| &n.job)
    }

    /// The root of the project its pins are of, which their paths are relative to.
    pub(super) fn root(&self, cx: &Context) -> PathBuf {
        match &self.nested {
            Some(n) => cx.root.join(&n.project),
            None => cx.root.to_owned(),
        }
    }

    /// `path`, ours, as that project has it.
    pub(super) fn own_path(&self, path: &Path) -> PathBuf {
        match (&self.nested, path.to_str()) {
            (Some(n), Some(p)) => n.own_path(p).into(),
            _ => path.to_owned(),
        }
    }

    /// The flake reference `flake`, ours, as that project has it.
    pub(super) fn own_flake(&self, flake: &str) -> String {
        match &self.nested {
            Some(n) => n.own_flake(flake),
            None => flake.to_owned(),
        }
    }
}
