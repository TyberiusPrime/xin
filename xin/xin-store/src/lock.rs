//! The lock file `xin.lock` (D-23): TOFU pins keyed by the unpinned spec.
//!
//! Format: one JSON document, one canonical entry per line, sorted by key, so diffs
//! and merge conflicts stay local:
//! ```text
//! {"v":1,"entries":[
//! {"first_pinned":…,"key":"lock_…","kind":"nix","pin":{…},"spec":{…},"used_by":[…]},
//! …
//! ]}
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;

use serde::{Deserialize, Serialize};

use crate::canon::{CanonError, Value};
use crate::codec::{from_slice, to_value};
use crate::hash::Lock;
use crate::place::{Opts, place_atomically_overwrite, sibling_tmp};
use crate::report::{Pass, Passed, Report, passed};

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error(transparent)]
    Io(#[from] Passed<io::Error>),
    #[error("{path}: {source}")]
    Canon { path: PathBuf, source: CanonError },
    #[error("{path}: corrupt lock file: {why}")]
    Corrupt { path: PathBuf, why: String },
}

/// The file: `{"v": 1, "entries": […]}`.
#[derive(Serialize, Deserialize)]
struct LockDoc {
    #[serde(default)]
    v: i64,
    entries: Vec<EntryRec>,
}

/// One entry as written (`kind` is a copy of the spec's, for readers of the file).
#[derive(Serialize, Deserialize)]
struct EntryRec {
    key: Lock,
    kind: Option<Value>,
    spec: Value,
    pin: Value,
    #[serde(default)]
    used_by: BTreeSet<String>,
    #[serde(default)]
    first_pinned: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockEntry {
    /// The unpinned spec; its hash is the key. Contains `"kind"`.
    pub spec: Value,
    pub pin: Value,
    /// Job ids that used this entry (annotation, not part of the key).
    pub used_by: BTreeSet<String>,
    /// Unix seconds when the current pin was made.
    pub first_pinned: i64,
}

/// What this process did to a key since the lock was last read or written (D-108): what a
/// save writes over the file as it is then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Touch {
    /// Found pinned and used as it was: only its `used_by` may have grown.
    Used,
    /// Pinned anew (a new key, or a different pin).
    Pinned,
    /// Removed (`xin lock update`).
    Removed,
}

#[derive(Clone, Debug)]
pub struct LockFile {
    path: PathBuf,
    entries: BTreeMap<Lock, LockEntry>,
    /// What this process used: job id → the keys it pinned or found pinned. Not written to
    /// the file; the snapshot result records it per job (D-100).
    used: BTreeMap<String, BTreeSet<Lock>>,
    /// The keys this process touched since it last read or wrote the file (D-108).
    touched: BTreeMap<Lock, Touch>,
}

impl LockFile {
    /// Load `path`; a missing file is an empty lock.
    pub fn load(path: &Path) -> Result<Self, Report<LockError>> {
        match fs::read(path) {
            Ok(d) => Self::parse(path, &d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(LockFile {
                path: path.to_owned(),
                entries: BTreeMap::new(),
                used: BTreeMap::new(),
                touched: BTreeMap::new(),
            }),
            Err(e) => Err(passed(e)),
        }
    }

    /// A lock file's content (`path`: where it belongs, for messages and [`LockFile::save`]).
    pub fn parse(path: &Path, data: &[u8]) -> Result<Self, Report<LockError>> {
        let mut lock = LockFile {
            path: path.to_owned(),
            entries: BTreeMap::new(),
            used: BTreeMap::new(),
            touched: BTreeMap::new(),
        };
        let corrupt = |why: &str| LockError::Corrupt {
            path: path.to_owned(),
            why: why.to_owned(),
        };
        let doc: LockDoc = from_slice(data).map_err(|source| LockError::Canon {
            path: path.to_owned(),
            source,
        })?;
        if doc.v != 1 {
            return Err(Report::new(corrupt("unsupported version")));
        }
        for e in doc.entries {
            let key = Self::key(&e.spec);
            if e.key != key {
                return Err(Report::new(corrupt(&format!(
                    "key does not match the spec (expected {key})"
                ))));
            }
            lock.entries.insert(
                key,
                LockEntry {
                    spec: e.spec,
                    pin: e.pin,
                    used_by: e.used_by,
                    first_pinned: e.first_pinned,
                },
            );
        }
        Ok(lock)
    }

    /// The lock key of a spec: `lock_` + BLAKE3 of its canonical encoding.
    pub fn key(spec: &Value) -> Lock {
        spec.encode_with_id::<Lock>().1
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, spec: &Value) -> Option<&LockEntry> {
        self.entries.get(&Self::key(spec))
    }

    pub fn entries(&self) -> impl Iterator<Item = (&Lock, &LockEntry)> {
        self.entries.iter()
    }

    /// Record `pin` for `spec`. Keeps `first_pinned` if the pin is unchanged.
    pub fn pin(&mut self, spec: &Value, pin: Value, used_by: Option<&str>) {
        let now = jiff::Timestamp::now().as_second();
        let key = Self::key(spec);
        let touch = match self.entries.get(&key) {
            Some(e) if e.pin == pin => Touch::Used,
            _ => Touch::Pinned,
        };
        self.touch(key, touch);
        let e = self.entries.entry(key).or_insert_with(|| LockEntry {
            spec: spec.clone(),
            pin: pin.clone(),
            used_by: BTreeSet::new(),
            first_pinned: now,
        });
        if e.pin != pin {
            e.pin = pin;
            e.first_pinned = now;
        }
        if let Some(j) = used_by {
            e.used_by.insert(j.to_owned());
            self.used
                .entry(j.to_owned())
                .or_default()
                .insert(Self::key(spec));
        }
    }

    /// The keys each job used in this process: pinned, or found pinned (every use of a pin
    /// goes through [`LockFile::pin`]).
    pub fn used(&self) -> &BTreeMap<String, BTreeSet<Lock>> {
        &self.used
    }

    /// Keep only the entries with these keys. Returns how many were dropped.
    pub fn retain_keys(&mut self, keep: &BTreeSet<Lock>) -> usize {
        self.remove_where(|k, _| !keep.contains(k))
    }

    /// A copy for a parallel task, to [`LockFile::merge`] back: it starts with nothing done.
    pub fn fork(&self) -> Self {
        LockFile {
            touched: BTreeMap::new(),
            used: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// Remember what was done to `key`: pinning it anew outweighs using it, removing it
    /// outweighs both, and pinning after removing is pinning.
    fn touch(&mut self, key: Lock, t: Touch) {
        let e = self.touched.entry(key).or_insert(t);
        *e = match (*e, t) {
            (Touch::Removed, Touch::Used) => Touch::Removed,
            (Touch::Pinned, Touch::Used) => Touch::Pinned,
            _ => t,
        };
    }

    /// Take over what `other` (a copy of this lock a parallel task worked on) did: its new
    /// pins, and changed pins if newer than ours; job ids are merged. Only the keys it
    /// touched (D-108): a copy made before a key was removed doesn't bring it back.
    pub fn merge(&mut self, other: LockFile) {
        for (job, keys) in other.used {
            self.used.entry(job).or_default().extend(keys);
        }
        let LockFile {
            mut entries,
            touched,
            ..
        } = other;
        for (k, t) in touched {
            let theirs = entries.remove(&k);
            if Self::apply(&mut self.entries, k, t, theirs) {
                self.touch(k, t);
            }
        }
    }

    /// Apply to `entries` what was done to key `k` elsewhere (`t`, leaving it as `e`).
    /// False if it changed nothing because the key is gone here and was only used there.
    fn apply(
        entries: &mut BTreeMap<Lock, LockEntry>,
        k: Lock,
        t: Touch,
        e: Option<LockEntry>,
    ) -> bool {
        match (t, e, entries.get_mut(&k)) {
            (Touch::Removed, ..) | (_, None, _) => {
                entries.remove(&k);
            }
            (Touch::Used, Some(_), None) => return false,
            (_, Some(e), None) => {
                entries.insert(k, e);
            }
            (t, Some(e), Some(m)) => {
                if m.pin == e.pin {
                    m.used_by.extend(e.used_by);
                } else if t == Touch::Pinned && e.first_pinned >= m.first_pinned {
                    *m = e;
                }
                // Else someone else pinned it anew since: theirs stays.
            }
        }
        true
    }

    /// Drop the entries used by `job_id` (to re-pin them on the next run). Returns how
    /// many were removed.
    pub fn unpin_job(&mut self, job_id: &str) -> usize {
        self.remove_where(|_, e| e.used_by.contains(job_id))
    }

    /// Drop every entry (`xin lock update --all`). Returns how many were removed.
    pub fn unpin_all(&mut self) -> usize {
        self.remove_where(|_, _| true)
    }

    fn remove_where(&mut self, mut gone: impl FnMut(&Lock, &LockEntry) -> bool) -> usize {
        let keys: Vec<Lock> = self
            .entries
            .iter()
            .filter(|(k, e)| gone(k, e))
            .map(|(k, _)| *k)
            .collect();
        for k in &keys {
            self.entries.remove(k);
            self.touch(*k, Touch::Removed);
        }
        keys.len()
    }

    /// The file as it is now, with what this process did since it last read or wrote it
    /// applied over it (D-108).
    fn merged(&self) -> Result<BTreeMap<Lock, LockEntry>, Report<LockError>> {
        let mut now = Self::load(&self.path)?.entries;
        for (k, t) in &self.touched {
            Self::apply(&mut now, *k, *t, self.entries.get(k).cloned());
        }
        Ok(now)
    }

    /// Read the file again (`xin watch`, before a new version): others' changes since, with
    /// this process's unsaved ones over them (D-108).
    pub fn reload(&mut self) -> Result<(), Report<LockError>> {
        self.entries = self.merged()?;
        Ok(())
    }

    /// Whether this process pinned or removed something since it last read or wrote the file.
    pub fn pinned_anew(&self) -> bool {
        self.touched.values().any(|t| *t != Touch::Used)
    }

    /// The deterministic serialization: entries sorted by key, pretty-printed (D-40).
    pub fn render(&self) -> Vec<u8> {
        let entries = self
            .entries
            .iter()
            .map(|(key, e)| EntryRec {
                key: *key,
                kind: match &e.spec {
                    Value::Object(m) => m.get("kind").cloned(),
                    _ => None,
                },
                spec: e.spec.clone(),
                pin: e.pin.clone(),
                used_by: e.used_by.clone(),
                first_pinned: e.first_pinned,
            })
            .collect();
        to_value(&LockDoc { v: 1, entries })
            .expect("lock file")
            .pretty()
    }

    /// Write what this process did over the file as it is now (D-108), atomically (temp file
    /// + rename next to it); not at all if that changes nothing.
    pub fn save(&mut self) -> Result<(), Report<LockError>> {
        self.entries = self.merged()?;
        self.touched.clear();
        let text = self.render();
        if fs::read(&self.path).is_ok_and(|now| now == text) {
            return Ok(());
        }
        let tmp = sibling_tmp(&self.path);
        place_atomically_overwrite(&tmp, &self.path, &text, Opts::default()).pass()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xin.lock");
        let mut l = LockFile::load(&path).unwrap();
        let spec = |f: &str| Value::object([("kind", Value::str("nix")), ("flake", Value::str(f))]);
        l.pin(&spec("b"), Value::str("pin-b"), Some("job2"));
        l.pin(&spec("a"), Value::str("pin-a"), Some("job1"));
        l.save().unwrap();
        let text = fs::read(&path).unwrap();
        assert!(text.starts_with(b"{\n  \"entries\": [\n"), "pretty-printed");
        assert_eq!(
            Value::decode_lenient(&text).unwrap().pretty(),
            text,
            "the one pretty form"
        );

        let mut again = LockFile::load(&path).unwrap();
        assert_eq!(again.get(&spec("a")).unwrap().pin, Value::str("pin-a"));
        assert_eq!(again.render(), text, "deterministic");
        let t0 = again.get(&spec("a")).unwrap().first_pinned;
        again.pin(&spec("a"), Value::str("pin-a"), Some("job3"));
        let e = again.get(&spec("a")).unwrap();
        assert_eq!((e.first_pinned, e.used_by.len()), (t0, 2));

        // A tampered key is detected.
        let bad = String::from_utf8(text)
            .unwrap()
            .replacen("lock_", "lock_0", 1);
        fs::write(&path, bad).unwrap();
        assert!(LockFile::load(&path).is_err());
    }

    #[test]
    fn unpin_by_job_and_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = LockFile::load(&dir.path().join("xin.lock")).unwrap();
        let spec = |f: &str| Value::object([("kind", Value::str("nix")), ("flake", Value::str(f))]);
        l.pin(&spec("a"), Value::str("pin-a"), Some("job1"));
        l.pin(&spec("b"), Value::str("pin-b"), Some("job2"));
        l.pin(&spec("c"), Value::str("pin-c"), Some("job2"));
        assert_eq!(l.unpin_job("job3"), 0);
        assert_eq!(l.unpin_job("job2"), 2);
        assert!(l.get(&spec("a")).is_some());
        l.pin(&spec("b"), Value::str("pin-b"), None);
        assert_eq!(l.unpin_all(), 2);
        assert_eq!(l.entries().count(), 0);
    }

    fn nix(f: &str) -> Value {
        Value::object([("kind", Value::str("nix")), ("flake", Value::str(f))])
    }

    fn keys_on_disk(path: &Path) -> BTreeSet<String> {
        let l = LockFile::load(path).unwrap();
        l.entries()
            .map(|(_, e)| e.used_by.iter().cloned().collect::<Vec<_>>().join(","))
            .collect()
    }

    /// D-108: a save changes only what this process pinned, re-used or removed; what
    /// someone else wrote meanwhile (`xin lock update`, an IFD round's `xin build`) stays.
    #[test]
    fn a_save_keeps_what_others_wrote_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xin.lock");
        let mut first = LockFile::load(&path).unwrap();
        first.pin(&nix("dl"), Value::str("pin-dl"), Some("dl"));
        first.pin(&nix("old"), Value::str("pin-old"), Some("old"));
        first.save().unwrap();

        // The watcher's evaluator holds the lock; meanwhile `xin lock update dl` and `old`,
        // and an IFD round pins `ifd`.
        let mut watcher = LockFile::load(&path).unwrap();
        let mut update = LockFile::load(&path).unwrap();
        update.unpin_job("dl");
        update.unpin_job("old");
        update.save().unwrap();
        let mut ifd = LockFile::load(&path).unwrap();
        ifd.pin(&nix("ifd"), Value::str("pin-ifd"), Some("ifd"));
        ifd.save().unwrap();

        // The watcher re-uses `dl`'s pin it still holds, pins `old` anew (a new download)
        // and pins `new`.
        watcher.pin(&nix("dl"), Value::str("pin-dl"), Some("dl"));
        watcher.pin(&nix("old"), Value::str("pin-old-2"), Some("old"));
        watcher.pin(&nix("new"), Value::str("pin-new"), Some("new"));
        watcher.save().unwrap();
        assert_eq!(
            keys_on_disk(&path),
            ["ifd", "new", "old"].map(String::from).into()
        );
        let l = LockFile::load(&path).unwrap();
        assert_eq!(l.get(&nix("old")).unwrap().pin, Value::str("pin-old-2"));

        // Removing goes through the same merge: what was pinned meanwhile stays.
        let mut update = LockFile::load(&path).unwrap();
        watcher.pin(&nix("later"), Value::str("pin-later"), Some("later"));
        watcher.save().unwrap();
        update.unpin_job("new");
        update.save().unwrap();
        assert_eq!(
            keys_on_disk(&path),
            ["ifd", "later", "old"].map(String::from).into()
        );
    }

    /// D-108: a task's copy of the lock, made before a pin was removed, doesn't bring it
    /// back when merged.
    #[test]
    fn a_merged_task_brings_back_only_what_it_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xin.lock");
        let mut l = LockFile::load(&path).unwrap();
        l.pin(&nix("dl"), Value::str("pin-dl"), Some("dl"));
        l.save().unwrap();

        let mut main = LockFile::load(&path).unwrap();
        let mut task = main.clone();
        let mut update = LockFile::load(&path).unwrap();
        update.unpin_job("dl");
        update.save().unwrap();
        main.save().unwrap();
        assert_eq!(keys_on_disk(&path), BTreeSet::new());
        task.pin(&nix("t"), Value::str("pin-t"), Some("t"));
        main.merge(task);
        main.save().unwrap();
        assert_eq!(keys_on_disk(&path), ["t"].map(String::from).into());
    }

    /// D-108: what a merged task only used doesn't undo a removal here.
    #[test]
    fn a_removed_pin_stays_removed_when_a_task_used_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xin.lock");
        let mut l = LockFile::load(&path).unwrap();
        l.pin(&nix("dl"), Value::str("pin-dl"), Some("dl"));
        l.save().unwrap();

        let mut main = LockFile::load(&path).unwrap();
        main.unpin_job("dl");
        let key = LockFile::key(&nix("dl"));
        main.touch(key, Touch::Used);
        assert_eq!(main.touched[&key], Touch::Removed);
        main.save().unwrap();
        assert_eq!(keys_on_disk(&path), BTreeSet::new());
        // Pinning it is more than using it, in either order.
        for order in [[Touch::Pinned, Touch::Used], [Touch::Used, Touch::Pinned]] {
            let mut l = LockFile::load(&path).unwrap();
            order.into_iter().for_each(|t| l.touch(key, t));
            assert_eq!(l.touched[&key], Touch::Pinned);
        }
    }

    /// D-108: a fork starts with nothing done, so merging it back says only what it did.
    #[test]
    fn a_fork_has_done_nothing_yet() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = LockFile::load(&dir.path().join("xin.lock")).unwrap();
        l.pin(&nix("a"), Value::str("pin-a"), Some("a"));
        let fork = l.fork();
        assert!(fork.touched.is_empty() && fork.used().is_empty());
        assert_eq!(fork.entries, l.entries);
        // A pin made earlier than ours, for another value, doesn't replace it.
        let key = LockFile::key(&nix("a"));
        let mut older = fork.entries[&key].clone();
        older.pin = Value::str("older");
        older.first_pinned -= 10;
        for t in [Touch::Pinned, Touch::Used] {
            LockFile::apply(&mut l.entries, key, t, Some(older.clone()));
            assert_eq!(l.entries[&key].pin, Value::str("pin-a"));
        }
        let mut newer = older;
        newer.first_pinned += 20;
        LockFile::apply(&mut l.entries, key, Touch::Used, Some(newer.clone()));
        assert_eq!(l.entries[&key].pin, Value::str("pin-a"), "only used there");
        LockFile::apply(&mut l.entries, key, Touch::Pinned, Some(newer));
        assert_eq!(l.entries[&key].pin, Value::str("older"));
    }

    #[test]
    fn an_unreadable_lock_is_an_error_and_an_entry_says_its_kind() {
        let dir = tempfile::tempdir().unwrap();
        assert!(LockFile::load(dir.path()).is_err());
        let mut l = LockFile::load(&dir.path().join("xin.lock")).unwrap();
        l.pin(&nix("a"), Value::str("pin-a"), None);
        let text = String::from_utf8(l.render()).unwrap();
        assert_eq!(text.matches("\"kind\": \"nix\"").count(), 2, "{text}");
    }
}
